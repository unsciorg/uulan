use super::*;

struct Image {
    w: usize,
    h: usize,
    stride: usize,
    /// 4:4:4: the chroma plane's rows are twice as wide, and as many as the luma's.
    chroma_444: bool,
    y: Vec<u8>,
    uv: Vec<u8>,
}
impl Image {
    fn new(w: usize, h: usize, pad: usize) -> Self {
        let stride = w + pad;
        Self {
            w,
            h,
            stride,
            chroma_444: false,
            y: vec![40; stride * h],
            uv: vec![128; stride * h / 2],
        }
    }
    fn new_444(w: usize, h: usize, pad: usize) -> Self {
        Self { chroma_444: true, uv: vec![128; (w + pad) * 2 * h], ..Self::new(w, h, pad) }
    }
    /// Noise in all three samples of a 4:4:4 picture.
    fn coloured(&mut self, x: usize, y: usize, w: usize, h: usize, seed: u32) {
        self.window(x, y, w, h, seed);
        let mut s = !seed;
        for row in y..y + h {
            for p in &mut self.uv[2 * (row * self.stride + x)..][..2 * w] {
                s = s.wrapping_mul(1664525).wrapping_add(1013904223);
                *p = (s >> 24) as u8;
            }
        }
    }
    fn planes(&mut self) -> Planes<'_> {
        Planes { y: &mut self.y, ys: self.stride, uv: &mut self.uv, uvs: self.stride }
    }
    fn window(&mut self, x: usize, y: usize, w: usize, h: usize, seed: u32) {
        let mut s = seed;
        for row in y..y + h {
            for p in &mut self.y[row * self.stride + x..row * self.stride + x + w] {
                s = s.wrapping_mul(1664525).wrapping_add(1013904223);
                *p = (s >> 24) as u8;
            }
        }
    }
    fn view(&self) -> BiPlanar<'_> {
        BiPlanar::new(
            &self.y,
            self.stride,
            &self.uv,
            if self.chroma_444 { 2 * self.stride } else { self.stride },
            self.w as u16,
            self.h as u16,
            self.chroma_444,
        )
        .unwrap()
    }
}
fn check(prev: &Image, cur: &Image, route: Route) {
    check_plan(prev, cur, route, analyze(prev.view(), cur.view()).unwrap());
}
fn check_plan(prev: &Image, cur: &Image, route: Route, plan: Plan) {
    assert_eq!(plan.route, route);
    if matches!(route, Route::Still | Route::Full) {
        return;
    }
    let (w, h) = (cur.w as u16, cur.h as u16);
    let mut wire = plan.header(41, w, h);
    let (aw, ah) = plan.dimensions(w, h).unwrap_or((2, 2));
    let mut atlas = Image::new(aw as usize, ah as usize, 24);
    if route == Route::Atlas {
        pack(&plan, cur.view(), atlas.planes()).unwrap();
    }
    if route != Route::Moves {
        wire.extend_from_slice(&[0, 0, 0, 1, 0x26, 1, 2]);
    }
    let size = (w as u32, h as u32);
    let update = Update::decode(&wire, size, 42).unwrap();
    assert_eq!(masked(&wire), route == Route::Masked);
    assert!(Update::decode(&wire, size, 43).is_none());
    assert!(Update::decode(&wire, (size.0 + 2, size.1), 42).is_none());
    let mut bad = wire.clone();
    bad[18..20].copy_from_slice(&u16::MAX.to_le_bytes());
    assert!(Update::decode(&bad, size, 42).is_none());
    for end in 0..18 {
        assert!(Update::decode(&wire[..end], size, 42).is_none());
    }
    let mut result = Image {
        w: prev.w,
        h: prev.h,
        stride: prev.stride,
        chroma_444: false,
        y: prev.y.clone(),
        uv: prev.uv.clone(),
    };
    for (runs, image) in [
        (&update.plan.moves, prev),
        (
            &update.plan.copies,
            if route == Route::Atlas { &atlas } else { cur },
        ),
    ] {
        for m in runs {
            let r = m.dst;
            for (src, dst, div) in [(&image.y, &mut result.y, 1), (&image.uv, &mut result.uv, 2)] {
                for y in 0..r.h as usize / div {
                    let from = (m.src_y as usize / div + y) * image.stride
                        + (m.src_x as usize / div * div);
                    let to = (r.y as usize / div + y) * result.stride + r.x as usize;
                    dst[to..to + r.w as usize].copy_from_slice(&src[from..from + r.w as usize]);
                }
            }
        }
    }
    for (expected, actual, rows) in [(&cur.y, &result.y, cur.h), (&cur.uv, &result.uv, cur.h / 2)] {
        for y in 0..rows {
            assert_eq!(
                &expected[y * cur.stride..y * cur.stride + cur.w],
                &actual[y * result.stride..y * result.stride + cur.w]
            );
        }
    }
}

#[test]
fn nv12_edges_chroma_moves_and_overflow() {
    let mut old = Image::new(1282, 722, 14);
    let mut new = Image::new(1282, 722, 46);
    check(&old, &new, Route::Still);
    new.uv[360 * new.stride + 1281] = 89;
    check(&old, &new, Route::Atlas);
    old.window(128, 96, 800, 512, 7);
    new.window(153, 109, 800, 512, 7);
    let p = analyze(old.view(), new.view()).unwrap();
    assert!(p.moves.iter().any(|m| m.dst.w >= 736 && m.dst.h >= 448));
    check(&old, &new, Route::Atlas);
    new.window(0, 0, 950, 702, 9);
    check(&old, &new, Route::Masked);
    new.window(0, 0, 1282, 722, 31);
    check(&old, &new, Route::Full);
    assert!(BiPlanar::new(&old.y, 100, &old.uv, 1296, 1282, 722, false).is_none());
}

/// Dark "text" on light ground, `dy` px further down the same page, dithered by the place on the
/// screen (`dither` samples in 256 by 1, some by 2).
fn page(image: &mut Image, x: usize, y: usize, w: usize, h: usize, dy: usize, dither: u32) {
    let mix = |a: usize, b: usize| (a as u32).wrapping_mul(0x9e3779b1).wrapping_add(b as u32).wrapping_mul(0x85ebca6b).rotate_left(13).wrapping_mul(0xc2b2ae35) >> 24;
    for r in 0..h {
        for c in 0..w {
            let (line, inside) = ((r + dy) / 24, (r + dy) % 24 < 14);
            let ink = inside && mix(line * 977 + c / 3, (r + dy) % 24 / 3) < 110;
            let noise = mix((y + r) * 3 + dy * 7919, x + c);
            let value = if ink { 60 + (mix(line, c / 3) / 4) as u8 } else { 210 };
            image.y[(y + r) * image.stride + x + c] = match noise {
                n if n < dither / 2 => value - 1 - (n < dither / 16) as u8,
                n if n < dither => value + 1,
                _ => value,
            };
        }
    }
}

#[test]
fn dithered_moves() {
    let shot = |dx: usize, dy: usize, scroll: usize, dither| {
        let mut image = Image::new(1920, 1080, 0);
        page(&mut image, 300 + dx, 200 + dy, 1000, 600, scroll, dither);
        image
    };
    let area = |list: &[Move]| list.iter().map(|m| m.dst.w as usize * m.dst.h as usize).sum::<usize>();
    // A scroll (the whole window, 12 px) and a drag.
    for (name, prev, cur, left) in [
        ("scroll", shot(0, 0, 0, 16), shot(0, 0, 12, 16), 1000 * 48),
        ("drag", shot(0, 0, 0, 16), shot(8, 6, 0, 16), 1000 * 64 + 600 * 64),
        ("rough", shot(0, 0, 0, 64), shot(8, 6, 0, 64), 1000 * 64 + 600 * 64),
    ] {
        let exact = analyze_tiered(prev.view(), cur.view()).unwrap();
        assert!(area(&exact.copies) > 400_000, "{name}");
        let plan = analyze_near(prev.view(), cur.view()).unwrap();
        assert!(plan.near && area(&plan.copies) < left, "{name}: {} copied", area(&plan.copies));
        for m in &plan.moves {
            let r = m.dst;
            for y in 0..r.h as usize {
                let at = |image: &Image, x: u16, y0: u16| (y0 as usize + y) * image.stride + x as usize;
                let (a, b) = (at(&cur, r.x, r.y), at(&prev, m.src_x, m.src_y));
                let n = r.w as usize;
                assert!(cur.y[a..a + n].iter().zip(&prev.y[b..b + n]).all(|(a, b)| a.abs_diff(*b) <= 3));
            }
        }
    }
    // The same without dithering: as ever.
    let (prev, cur) = (shot(0, 0, 0, 0), shot(0, 0, 12, 0));
    let plan = analyze_near(prev.view(), cur.view()).unwrap();
    assert!(!plan.near && area(&plan.copies) < 1000 * 48);
    check_plan(&prev, &cur, plan.route, plan);
    // Scrolled while all of it gets a little darker: that adds up, so it is sent.
    let (prev, mut cur) = (shot(0, 0, 0, 16), shot(0, 0, 12, 16));
    cur.y.iter_mut().for_each(|p| *p -= 1);
    let plan = analyze_near(prev.view(), cur.view()).unwrap();
    assert!(area(&plan.moves) < 20_000, "{} moved", area(&plan.moves));
    // Or only the text.
    let mut cur = shot(0, 0, 12, 16);
    cur.y.iter_mut().filter(|p| **p > 58 && **p < 130).for_each(|p| *p -= 1);
    let plan = analyze_near(prev.view(), cur.view()).unwrap();
    assert!(area(&plan.moves) < 200_000, "{} moved", area(&plan.moves));
}

#[test]
fn move_only_and_bad_headers() {
    let mut prev = Image::new(1600, 960, 0);
    prev.window(0, 0, 640, 960, 103);
    let mut cur = Image::new(1600, 960, 0);
    cur.window(0, 0, 640, 960, 103);
    cur.window(640, 0, 640, 960, 103);
    check(&prev, &cur, Route::Moves);
    let mut p = analyze(prev.view(), cur.view()).unwrap();
    p.moves.push(p.moves[0]);
    assert!(Update::decode(&p.header(2, 1600, 960), (1600, 960), 3).is_none());
}

#[test]
fn inline_updates_are_bounded_and_preserve_chroma() {
    let prev = Image::new(3840, 2160, 0);
    let mut cur = Image::new(3840, 2160, 64);
    cur.y[2130 * cur.stride + 3839] = 224;
    cur.uv[1079 * cur.stride + 3839] = 65;
    let p = analyze(prev.view(), cur.view()).unwrap();
    let bytes = inline(&p, cur.view(), 41).unwrap();
    assert!(bytes.len() <= 4096);
    let update = Update::decode(&bytes, (3840, 2160), 42).unwrap();
    assert_eq!(update.plan.route, Route::Inline);
    let (pixels, size) = unpack_inline(update.data, 3840, 2160, false).unwrap();
    assert_eq!(size, (1024, 32));
    assert_eq!(pixels[18 * 1024 + 31], 224);
    assert_eq!(pixels[32 * 1024 + 7 * 1024 + 63], 65);
    assert!(unpack_inline(&update.data[..update.data.len() / 2], 3840, 2160, false).is_none());
    let mut corrupt = bytes;
    corrupt[17] = 1;
    assert!(Update::decode(&corrupt, (3840, 2160), 42).is_none());
}

#[test]
fn tiered_strided_nv12_roundtrips_and_corrupt_tags() {
    let mut old = Image::new(1282, 722, 14);
    let mut new = Image::new(1282, 722, 46);
    let run = |a: &Image, b: &Image, route| {
        check_plan(a, b, route, analyze_tiered(a.view(), b.view()).unwrap())
    };
    run(&old, &new, Route::Still);
    new.uv[360 * new.stride + 1281] = 89;
    run(&old, &new, Route::Atlas);
    old.window(128, 96, 800, 512, 7);
    new.window(153, 109, 800, 512, 7);
    run(&old, &new, Route::Atlas);
    let plan = analyze_tiered(old.view(), new.view()).unwrap();
    let mut wire = plan.header(u32::MAX, 1282, 722);
    assert!(Update::atlas_header(&wire, 1282, 722, u32::MAX).is_some());
    assert!(Update::decode(&wire, (1282, 722), 0).is_none());
    wire.extend_from_slice(&[0, 0, 1, 38, 1]);
    wire[17] |= 1;
    assert!(Update::decode(&wire, (1282, 722), 0).unwrap().intra);
    for flags in [0, 1, 10, 14, 16, 0xff] {
        wire[17] = flags;
        assert!(Update::decode(&wire, (1282, 722), 0).is_none());
    }
    wire[3] = b'1';
    wire[17] = 2;
    assert!(Update::decode(&wire, (1282, 722), 0).is_none());
    new.window(0, 0, 1220, 690, 9);
    run(&old, &new, Route::Masked);
    new.window(0, 0, 1282, 722, 31);
    run(&old, &new, Route::Full);
}

#[test]
fn tiered_scroll_drag_and_edits_reduce_hardware_work() {
    let mut old = Image::new(3840, 2160, 16);
    let mut new = Image::new(3840, 2160, 96);
    new.window(130, 92, 168, 48, 1);
    let plan = analyze_tiered(old.view(), new.view()).unwrap();
    assert_eq!(plan.tier, Some(1));
    let area: usize = plan
        .copies
        .iter()
        .map(|m| m.dst.w as usize * m.dst.h as usize)
        .sum();
    assert!(area <= 176 * 56);
    check_plan(&old, &new, Route::Atlas, plan);
    new.window(0, 0, 1280, 800, 5);
    assert_eq!(
        analyze(old.view(), new.view()).unwrap().route,
        Route::Masked
    );
    let p = analyze_tiered(old.view(), new.view()).unwrap();
    assert_eq!(p.tier, Some(5));
    check_plan(&old, &new, Route::Atlas, p);
    old.window(0, 0, 3840, 2160, 99);
    new.window(0, 48, 3840, 2112, 99);
    // Odd colored chroma changes cannot be treated as luma-only motion.
    new.uv[80 * new.stride + 3823] = 100;
    let p = analyze_tiered(old.view(), new.view()).unwrap();
    assert_eq!(p.tier, Some(2));
    assert!(!p.moves.is_empty());
    check_plan(&old, &new, Route::Atlas, p);
}

#[test]
fn tiered_inline_multiple_rows_and_legacy_rejection() {
    let old = Image::new(1920, 1080, 0);
    let mut new = Image::new(1920, 1080, 0);
    for i in 0..40 {
        new.y[(i * 8 + 3) * 1920 + i * 8 + 3] = 206;
    }
    let plan = analyze_tiered(old.view(), new.view()).unwrap();
    let bytes = inline(&plan, new.view(), 12).unwrap();
    let update = Update::decode(&bytes, (1920, 1080), 13).unwrap();
    assert_eq!(update.plan.tier, Some(0));
    let (row, _) = unpack_inline(update.data, 1920, 1080, false).unwrap();
    assert!(update.plan.copies.iter().any(|m| m.src_y > 0));
    for m in update.plan.copies {
        assert_eq!(
            row[(m.src_y as usize + 3) * 512 + m.src_x as usize + 3],
            206
        );
    }
    let mut legacy = bytes;
    legacy[3] = b'1';
    assert!(Update::decode(&legacy, (1920, 1080), 13).is_none());
}

/// A window with a soft shadow over a smooth wallpaper, at (`x0`, `y0`).
fn shadowed(img: &mut Image, x0: usize, y0: usize, w: usize, h: usize) {
    let (width, height, stride) = (img.w, img.h, img.stride);
    for y in 0..height {
        for x in 0..width {
            let wall = 120.0 + 60.0 * ((x as f32 / 310.0).sin() + (y as f32 / 170.0).cos() * 0.7);
            let (dx, dy) = ((x0.saturating_sub(x)).max(x.saturating_sub(x0 + w)), (y0.saturating_sub(y)).max(y.saturating_sub(y0 + h)));
            let far = ((dx * dx + dy * dy) as f32).sqrt();
            img.y[y * stride + x] = match (dx, dy) {
                (0, 0) => (40 + (((x - x0) / 7 * 31 + (y - y0) / 11 * 17) % 160)) as u8,
                _ => (wall * (1.0 - 0.45 * (-far / 30.0).exp())) as u8,
            };
        }
    }
}

#[test]
fn a_dragged_window_goes_in_large_pieces() {
    let (w, h) = (1920, 1080);
    let mut prev = Image::new(w, h, 0);
    let mut cur = Image::new(w, h, 0);
    shadowed(&mut prev, 500, 260, 800, 500);
    shadowed(&mut cur, 522, 270, 800, 500);
    let plan = analyze_tiered(prev.view(), cur.view()).unwrap();
    assert!(!plan.moves.is_empty());
    let (pieces, thin) = (plan.copies.len(), plan.copies.iter().filter(|c| c.dst.w.min(c.dst.h) < 32).count());
    let pair = paired_atlases(&plan, w as u16, h as u16);
    check_plan(&prev, &cur, Route::Atlas, plan);
    assert!(pieces <= 100 && thin * 4 <= pieces, "{pieces} pieces, {thin} thin");
    if let Some(pair) = pair {
        assert!(pair[0].copies.len() + pair[1].copies.len() <= 140);
    }
    // Little new in each changed block (dots, thin lines): only that is sent.
    let mut dots = Image::new(w, h, 0);
    shadowed(&mut dots, 500, 260, 800, 500);
    for y in (8..h).step_by(64) {
        for x in (8..w).step_by(64) {
            dots.y[y * dots.stride + x] ^= 64;
        }
    }
    let plan = analyze_tiered(prev.view(), dots.view()).unwrap();
    assert_eq!(sent(&plan), 64 * h.div_ceil(64) * w.div_ceil(64));
    check_plan(&prev, &dots, Route::Atlas, plan);
}

/// Three runs over identical synthetic NV12 captures. Includes the first full
/// intra picture, region metadata and any fallback images. No network framing.
/// Text-like rows in a `w`×`h` box at (`x0`, `y0`), scrolled up `scroll` rows: the same glyphs on
/// every line, each line shifted (code, tables), so most patches repeat all over.
fn text(img: &mut Image, x0: usize, y0: usize, w: usize, h: usize, scroll: usize) {
    for row in 0..h {
        let y = row + scroll;
        let line = y / 18;
        for col in 0..w {
            let glyph = ((col + (line % 3) * 40) / 9) % 7;
            img.y[(y0 + row) * img.stride + x0 + col] =
                if y % 18 < 12 && (col / 3 + glyph) % 4 != 0 { 40 + (glyph * 25) as u8 } else { 230 };
        }
    }
}

/// The pixels a plan sends as new (not moved).
fn sent(plan: &Plan) -> usize {
    plan.copies.iter().map(|c| c.dst.w as usize * c.dst.h as usize).sum()
}

#[test]
fn repeated_text_moves_instead_of_being_sent_again() {
    let (w, h) = (1920, 1080);
    // A window of repeated text dragged 8 right and 4 down.
    let mut prev = Image::new(w, h, 0);
    prev.window(0, 0, w, h, 3);
    let mut cur = Image::new(w, h, 0);
    cur.window(0, 0, w, h, 3);
    text(&mut prev, 300, 200, 900, 600, 0);
    text(&mut cur, 308, 204, 900, 600, 0);
    let plan = analyze_tiered(prev.view(), cur.view()).unwrap();
    let (moved, new) = (plan.moves.len(), sent(&plan));
    check_plan(&prev, &cur, plan.route, plan);
    assert!(moved > 0 && new < 900 * 600 / 10, "{new} pixels sent");
    // A page of it scrolled 7 rows: only the new rows at the bottom are new.
    let mut prev = Image::new(w, h, 0);
    let mut cur = Image::new(w, h, 0);
    text(&mut prev, 0, 40, w, 1000, 100);
    text(&mut cur, 0, 40, w, 1000, 107);
    let plan = analyze_tiered(prev.view(), cur.view()).unwrap();
    let new = sent(&plan);
    check_plan(&prev, &cur, plan.route, plan);
    assert!(new < w * 64, "{new} pixels sent");
}

#[test]
#[ignore = "requires UULAN_TEST_FFMPEG with hevc_nvenc and NVIDIA hardware"]
fn nvenc_drag_payload_comparison() {
    use std::io::{Read, Write};
    use std::process::{Command, Stdio};
    struct Pipe {
        child: std::process::Child,
        reader: std::thread::JoinHandle<u64>,
    }
    impl Pipe {
        fn new(size: &str) -> Self {
            let mut child = Command::new(std::env::var_os("UULAN_TEST_FFMPEG").unwrap())
                .args([
                    "-v",
                    "error",
                    "-f",
                    "rawvideo",
                    "-pix_fmt",
                    "nv12",
                    "-s",
                    size,
                    "-framerate",
                    "144",
                    "-i",
                    "pipe:0",
                    "-an",
                    "-c:v",
                    "hevc_nvenc",
                    "-preset",
                    "p2",
                    "-tune",
                    "ull",
                    "-bf",
                    "0",
                    "-rc",
                    "constqp",
                    "-qp",
                    "23",
                    "-g",
                    "120",
                    "-f",
                    "hevc",
                    "pipe:1",
                ])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let mut stdout = child.stdout.take().unwrap();
            let reader = std::thread::spawn(move || {
                let mut data = vec![];
                stdout.read_to_end(&mut data).unwrap() as u64
            });
            Self { child, reader }
        }

        fn push(&mut self, img: &Image) {
            let out = self.child.stdin.as_mut().unwrap();
            out.write_all(&img.y).unwrap();
            out.write_all(&img.uv).unwrap();
        }

        fn finish(mut self) -> u64 {
            drop(self.child.stdin.take());
            assert!(self.child.wait().unwrap().success());
            self.reader.join().unwrap()
        }
    }

    let mut background = Image::new(3840, 2160, 0);
    for (i, v) in background.y.iter_mut().enumerate() {
        let (x, y) = (i % 3840, i / 3840);
        *v = (64 + ((x / 8 + y / 4) % 110) + ((x / 73 + y / 47) % 2) * 22) as u8;
    }
    // A high-contrast glyph-like pattern with repeated margins, gaps and lines.
    let mut area = Image::new(1920, 1080, 0);
    let mut state = 7u32;
    for line in 0..52 {
        for col in 0..(55 + line * 37 % 99) {
            for y in 0..8 {
                state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                for x in 0..5 {
                    if state & (1 << (x + 20)) != 0 {
                        let i = (18 + 20 * line + y * 2) * 1920 + 32 + col * 12 + x * 2;
                        area.y[i..i + 2].fill(218);
                        area.y[i + 1920..i + 1922].fill(218);
                    }
                }
            }
        }
    }
    for mode in 0..=2 {
        let regions = mode != 0;
        let mut main = Pipe::new("3840x2160");
        let mut small = HashMap::new();
        let mut submitted = 0;
        let mut prev = Image::new(3840, 2160, 0);
        let mut cur = Image::new(3840, 2160, 0);
        let (mut meta, mut full, mut tiles) = (0u64, 0, 0);
        for n in 0..60 {
            cur.y.copy_from_slice(&background.y);
            for y in 0..1080 {
                let to = (220 + n * 10 + y) * 3840 + 320 + n * 20;
                cur.y[to..to + 1920].copy_from_slice(&area.y[y * 1920..(y + 1) * 1920]);
            }
            if n == 0 || !regions {
                main.push(&cur);
                full += 1;
            } else {
                let p = plan_regions(prev.view(), cur.view(), mode == 2, false).unwrap();
                if let Some(data) = inline(&p, cur.view(), n as u32) {
                    meta += data.len() as u64;
                } else {
                    if !matches!(p.route, Route::Full | Route::Still) {
                        meta += p.header(n as u32, 3840, 2160).len() as u64;
                    }
                    match p.route {
                        Route::Atlas => {
                            let (aw, ah) = p.dimensions(3840, 2160).unwrap();
                            let mut atlas = Image::new(aw as usize, ah as usize, 0);
                            pack(&p, cur.view(), atlas.planes())
                            .unwrap();
                            submitted += atlas.w * atlas.h;
                            small
                                .entry((aw, ah))
                                .or_insert_with(|| Pipe::new(&format!("{aw}x{ah}")))
                                .push(&atlas);
                            tiles += 1;
                        }
                        Route::Full | Route::Masked => {
                            main.push(&cur);
                            full += 1;
                        }
                        _ => {}
                    }
                }
            }
            std::mem::swap(&mut prev, &mut cur);
        }
        submitted += full * 3840 * 2160;
        let payload = main.finish() + small.into_values().map(Pipe::finish).sum::<u64>() + meta;
        if regions {
            assert_eq!(
                (full, tiles),
                (1, 59),
                "the repeated glyphs must not defeat motion detection"
            );
        }
        println!("mode={mode} pixels={submitted}, full={full} atlas={tiles} metadata={meta} bytes={payload} at 144 fps {:.2} Mbps",payload as f64*8.0*144.0/60e6);
    }
}

#[test]
#[ignore = "release-mode NV12 planning benchmark"]
fn uhd_region_benchmark() {
    let (w, h) = (3840, 2160);
    for (name, a, b, rect, seed) in [
        ("idle", (0, 0), (0, 0), (0, 0), 1),
        ("caret", (0, 0), (36, 52), (2, 18), 1),
        ("edit", (0, 0), (130, 92), (168, 48), 2),
        ("drag", (440, 310), (478, 332), (1920, 1080), 1),
        ("scroll", (0, 0), (0, 48), (3840, 2112), 1),
        ("pane", (0, 0), (0, 0), (1280, 800), 2),
        ("video", (0, 0), (0, 0), (3840, 2160), 2),
    ] {
        let mut prev = Image::new(w, h, 0);
        let mut cur = Image::new(w, h, 0);
        if name == "drag" || name == "scroll" {
            prev.window(0, 0, w, h, 47);
            cur.window(0, 0, w, h, 47);
        }
        prev.window(a.0, a.1, rect.0, rect.1, 1);
        cur.window(b.0, b.1, rect.0, rect.1, seed);
        let old = analyze(prev.view(), cur.view()).unwrap();
        let old_pixels = match old.route {
            Route::Still | Route::Moves => 0,
            Route::Atlas if inline(&old, cur.view(), 100).is_some() => 0,
            Route::Atlas => 1024 * 768,
            _ => w * h,
        };
        let new = analyze_tiered(prev.view(), cur.view()).unwrap();
        let (aw, ah) = new.dimensions(w as u16, h as u16).unwrap_or((2, 2));
        let mut atlas = Image::new(aw as usize, ah as usize, 0);
        let mut times = vec![];
        let mut pixels = 0;
        let mut route = Route::Full;
        for _ in 0..64 {
            let start = std::time::Instant::now();
            let plan = analyze_tiered(prev.view(), cur.view()).unwrap();
            route = plan.route;
            if let Some(bytes) = inline(&plan, cur.view(), 100) {
                std::hint::black_box(bytes);
                route = Route::Inline;
            }
            pixels = match route {
                Route::Still | Route::Moves | Route::Inline => 0,
                Route::Atlas => {
                    pack(&plan, cur.view(), atlas.planes()).unwrap();
                    std::hint::black_box(&atlas);
                    atlas.w * atlas.h
                }
                _ => w * h,
            };
            std::hint::black_box(plan.header(100, w as u16, h as u16));
            times.push(start.elapsed().as_micros());
        }
        times.sort();
        println!(
            "{name}: {route:?}, HEVC pixels {old_pixels} -> {pixels} ({:.2}%), plan+pack us p50={} p95={}",
            pixels as f64 * 100. / (w * h) as f64,
            times[32],
            times[60]
        );
    }
}

#[test]
fn paired_atlases_round_trip_edges_and_validate_both_sources() {
    let (w, h) = (1922, 1082);
    let mut prev = Image::new(w, h, 24);
    let mut cur = Image::new(w, h, 16);
    cur.window(64, 64, 1280, 800, 17);
    cur.uv[(h / 2 - 1) * cur.stride + w - 1] = 17;
    let single = analyze_tiered(prev.view(), cur.view()).unwrap();
    let size = (w as u32, h as u32);
    let (w, h) = (w as u16, h as u16);
    let [a, b] = paired_atlases(&single, w, h).unwrap();
    let mut wire = a.paired_header(&b, 41, w, h);
    assert!(Update::decode(&wire, size, 42).is_none());
    for (second, expected) in [(false, &a), (true, &b)] {
        let plan = Update::atlas_part(&wire, w, h, 41, second).unwrap();
        assert_eq!(plan.copies, expected.copies);
        let (aw, ah) = plan.dimensions(w, h).unwrap();
        let mut atlas = Image::new(aw as usize, ah as usize, 32);
        pack(&plan, cur.view(), atlas.planes()).unwrap();
        for m in &plan.copies {
            for (from, to, scale) in [(&atlas.y, &mut prev.y, 1), (&atlas.uv, &mut prev.uv, 2)] {
                for row in 0..m.dst.h as usize / scale {
                    let src = (m.src_y as usize / scale + row) * atlas.stride + m.src_x as usize;
                    let dst = (m.dst.y as usize / scale + row) * prev.stride + m.dst.x as usize;
                    let n = m.dst.w as usize;
                    to[dst..dst + n].copy_from_slice(&from[src..src + n]);
                }
            }
        }
    }
    assert_eq!(analyze_tiered(prev.view(), cur.view()).unwrap().route, Route::Still);
    let au = [0, 0, 0, 1, 38, 1];
    wire[22..26].copy_from_slice(&(au.len() as u32).to_le_bytes());
    wire.extend_from_slice(&au);
    wire.extend_from_slice(&au);
    let update = Update::decode(&wire, size, 42).unwrap();
    assert_eq!(update.data, au);
    assert_eq!(update.second.unwrap().data, au);
    let second = 26 + 12 * (a.moves.len() + a.copies.len());
    for (i, value) in [(16, 4), (19, 255), (20, wire[17]), (20, 254), (21, 1),
                       (22, 0), (25, 255), (27, 255), (second + 1, 255)] {
        let mut bad = wire.clone();
        bad[i] = value;
        assert!(Update::decode(&bad, size, 42).is_none(), "offset {i}");
    }
    let mut overlap = wire.clone();
    overlap.copy_within(30..38, second + 4);
    assert!(Update::decode(&overlap, size, 42).is_none());
    for end in 0..wire.len() {
        assert!(Update::decode(&wire[..end], size, 42).is_none());
    }
}

#[test]
fn paired_atlases_keep_moves_and_skip_small_or_tightly_packed_regions() {
    let rect = |x, y, w, h| Move { src_x: 0, src_y: 0, dst: Rect { x, y, w, h } };
    let mut plan = Plan {
        route: Route::Atlas,
        tier: Some(3),
        moves: vec![rect(0, 2048, 512, 64)],
        copies: vec![rect(0, 0, 512, 480)],
        near: false,
        packed_444: false,
    };
    assert!(paired_atlases(&plan, 3840, 2160).is_none());
    plan.tier = Some(5);
    plan.copies = vec![rect(0, 0, 1536, 992)];
    assert!(paired_atlases(&plan, 3840, 2160).is_none());
    plan.route = Route::Masked;
    plan.tier = Some(0);
    plan.copies = vec![rect(0, 0, 3072, 1792)];
    let [a, b] = paired_atlases(&plan, 3840, 2160).unwrap();
    assert_eq!(a.moves, plan.moves);
    assert!(b.moves.is_empty());
    let header = a.paired_header(&b, 1, 3840, 2160);
    assert!(Update::atlas_part(&header, 3840, 2160, 1, false).is_some());
    assert!(Update::atlas_part(&header, 3840, 2160, 1, true).is_some());
}

/// A 4:4:4 canvas after `plan` took it from `prev` to `cur`, by way of the wire and (lossless) atlases,
/// as the viewer pastes it: and that it is `cur`, where an atlas with full chroma carried it.
fn check_444(prev: &Image, cur: &Image, plan: &Plan) {
    let (w, h) = (cur.w as u16, cur.h as u16);
    let inlined = inline(plan, cur.view(), 41);
    let mut wire = inlined.clone().unwrap_or_else(|| plan.header(41, w, h));
    if inlined.is_none() && plan.route != Route::Moves {
        wire.extend_from_slice(&[0, 0, 0, 1, 0x26, 1, 2]);
    }
    let update = Update::decode(&wire, (w as u32, h as u32), 42).unwrap();
    assert_eq!(update.plan.packed_444, plan.packed_444);
    let (atlas, (aw, ah)) = match update.plan.route {
        Route::Inline => unpack_inline(update.data, w, h, plan.packed_444).unwrap(),
        Route::Atlas => {
            let size = plan.dimensions(w, h).unwrap();
            let (aw, ah) = (size.0 as usize, size.1 as usize);
            let mut out = vec![7; aw * ah * 3 / 2];
            let (y, uv) = out.split_at_mut(aw * ah);
            pack(plan, cur.view(), Planes { y, ys: aw, uv, uvs: aw }).unwrap();
            (out, size)
        }
        _ => (vec![], (0, 0)),
    };
    let (aw, ah) = (aw as usize, ah as usize);
    // Y, Cb and Cr of a pixel.
    let of = |image: &Image, x: usize, y: usize| {
        let at = y * image.stride + x;
        [image.y[at], image.uv[2 * at], image.uv[2 * at + 1]]
    };
    let mut canvas: Vec<[u8; 3]> = (0..cur.w * cur.h).map(|i| of(prev, i % cur.w, i / cur.w)).collect();
    let pixels = |m: &Move| {
        let (d, sx, sy) = (m.dst, m.src_x as usize, m.src_y as usize);
        (0..d.h as usize).flat_map(move |r| (0..d.w as usize).map(move |c| (d.x as usize + c, d.y as usize + r, sx + c, sy + r)))
    };
    for (x, y, sx, sy) in update.plan.moves.iter().flat_map(pixels) {
        canvas[y * cur.w + x] = of(prev, sx, sy);
    }
    for (x, y, sx, sy) in update.plan.copies.iter().flat_map(pixels) {
        canvas[y * cur.w + x] = if plan.packed_444 {
            assert!(sy < ah / 2);
            [atlas[sy * aw + sx], atlas[(ah + sy) * aw + sx], atlas[(ah / 2 + sy) * aw + sx]]
        } else {
            let (x, y) = (x & !1, y & !1);
            let mean = |c: usize| ([(0, 0), (1, 0), (0, 1), (1, 1)].map(|(i, j)| of(cur, x + i, y + j)[c] as u32).iter().sum::<u32>() + 2) / 4;
            let uv = (ah + sy / 2) * aw + (sx & !1);
            assert_eq!([atlas[uv], atlas[uv + 1]], [mean(1) as u8, mean(2) as u8]);
            [atlas[sy * aw + sx], 0, 0]
        };
    }
    for y in 0..cur.h {
        for x in 0..cur.w {
            let (got, want) = (canvas[y * cur.w + x], of(cur, x, y));
            assert!(got == want || got == [want[0], 0, 0] && !plan.packed_444, "({x}, {y}): {got:?} {want:?}");
        }
    }
}

#[test]
fn full_chroma_survives_every_small_route() {
    let mut old = Image::new_444(1922, 1082, 14);
    let mut new = Image::new_444(1922, 1082, 46);
    let plan = |a: &Image, b: &Image| analyze_tiered(a.view(), b.view()).unwrap();
    assert_eq!(plan(&old, &new).route, Route::Still);
    assert!(analyze_tiered(Image::new(1922, 1082, 14).view(), new.view()).is_none());
    // One sample of the last pixel, and one of an odd pixel: inline.
    new.uv[2 * (1081 * new.stride + 1921) + 1] = 60;
    new.uv[2 * (501 * new.stride + 333)] = 200;
    let p = plan(&old, &new);
    assert!(p.packed_444 && inline(&p, new.view(), 41).is_some());
    check_444(&old, &new, &p);
    // Too much for that: an atlas.
    new.coloured(1700, 900, 222, 182, 5);
    let p = plan(&old, &new);
    assert!(p.packed_444 && inline(&p, new.view(), 41).is_none());
    check_444(&old, &new, &p);
    // A window moved by an odd offset: no chroma shared with the next pixel keeps it from moving.
    old.coloured(128, 96, 800, 512, 7);
    new.coloured(153, 109, 800, 512, 7);
    let p = plan(&old, &new);
    let area = |list: &[Move]| list.iter().map(|m| m.dst.w as usize * m.dst.h as usize).sum::<usize>();
    assert!(area(&p.moves) > 800 * 512 * 9 / 10, "{}", area(&p.moves));
    check_444(&old, &new, &p);
    // Flags no packet may have: unknown ones, and full chroma of what has none.
    let wire = p.header(41, 1922, 1082);
    assert!(Update::atlas_header(&wire, 1922, 1082, 41).unwrap().packed_444);
    for (at, value) in [(17, wire[17] | 32), (16, Route::Masked as u8), (3, b'1')] {
        let mut bad = wire.clone();
        bad[at] = value;
        assert!(Update::atlas_header(&bad, 1922, 1082, 41).is_none());
    }
    let mut low = wire.clone();
    let (_, ah) = p.dimensions(1922, 1082).unwrap();
    low[18 + 12 * p.moves.len() + 2..][..2].copy_from_slice(&(ah / 2).to_le_bytes());
    assert!(Update::atlas_header(&low, 1922, 1082, 41).is_none());
}

/// Y, Cb and Cr of an sRGB colour in studio range, exactly, in the matrix with these weights of R and B.
fn studio([r, g, b]: [f64; 3], (kr, kb): (f64, f64)) -> [f64; 3] {
    let y = kr * r + (1.0 - kr - kb) * g + kb * b;
    let c = |v: f64, k: f64| 128.0 + 224.0 * (v - y) / (2.0 * (1.0 - k));
    [16.0 + 219.0 * y, c(b, kb), c(r, kr)]
}

#[test]
fn a_bt601_capture_goes_out_as_bt709() {
    // 18³ colours, 2×2 pixels each: as macOS captures them, and as every viewer reads them.
    let steps = || (0..18).map(|i| i as f64 / 17.0);
    let colours: Vec<[f64; 3]> = steps().flat_map(|r| steps().flat_map(move |g| steps().map(move |b| [r, g, b]))).collect();
    let (w, h) = (216, 108);
    let of = |x: usize, y: usize| colours[y / 2 * (w / 2) + x / 2];
    let mut shot = Image::new_444(w, h, 10);
    for (x, y) in (0..h).flat_map(|y| (0..w).map(move |x| (x, y))) {
        let [l, cb, cr] = studio(of(x, y), (0.299, 0.114)).map(|v| v.round() as u8);
        let at = y * shot.stride + x;
        (shot.y[at], shot.uv[2 * at], shot.uv[2 * at + 1]) = (l, cb, cr);
    }
    let all = Move { src_x: 0, src_y: 0, dst: Rect { x: 0, y: 0, w: w as u16, h: h as u16 } };
    let (mut packed, mut half) = (Image::new(w, 2 * h, 6), Image::new(w, h, 6));
    put(shot.view().bt601(true), &all, &mut packed.planes(), Some(h));
    put(shot.view().bt601(true), &all, &mut half.planes(), None);
    let stride = packed.stride;
    for (x, y) in (0..h).flat_map(|y| (0..w).map(move |x| (x, y))) {
        let (colour, at, c) = (of(x, y), y * stride + x, y / 2 * stride + (x & !1));
        let want = studio(colour, (0.2126, 0.0722));
        for got in [[packed.y[at], packed.uv[at], packed.y[h * stride + at]], [half.y[at], half.uv[c], half.uv[c + 1]]] {
            for (got, want) in got.iter().zip(want) {
                assert!((*got as f64 - want).abs() < 1.3, "{colour:?}: {got} instead of {want}");
            }
            if colour[0] == colour[1] && colour[1] == colour[2] {
                assert_eq!(got, want.map(|v| v.round() as u8), "a grey");
            }
        }
    }
    // Any other picture stays as it is.
    put(shot.view(), &all, &mut packed.planes(), Some(h));
    assert!((0..h).all(|y| packed.y[y * stride..][..w] == shot.y[y * shot.stride..][..w]));
    let nv12 = Image::new(w, h, 0);
    assert!(!nv12.view().bt601(true).bt601);
}

#[test]
fn large_changes_go_without_full_chroma() {
    let old = Image::new_444(3840, 2160, 0);
    let mut new = Image::new_444(3840, 2160, 0);
    new.coloured(160, 64, 960, 640, 3);
    let p = analyze_tiered(old.view(), new.view()).unwrap();
    assert_eq!((p.packed_444, p.dimensions(3840, 2160)), (true, Some((1536, 1024))));
    check_444(&old, &new, &p);
    new.coloured(160, 64, 1600, 1200, 4);
    let p = analyze_tiered(old.view(), new.view()).unwrap();
    assert_eq!((p.route, p.packed_444), (Route::Atlas, false));
    check_444(&old, &new, &p);
    let whole = {
        let mut out = Image::new(3840, 2160, 64);
        halve(new.view(), out.planes()).unwrap();
        assert!(halve(new.view(), Planes { uvs: 3838, ..out.planes() }).is_none());
        out
    };
    let one = Rect { x: 0, y: 0, w: 3840, h: 2160 };
    let mut alone = Image::new(3840, 2160, 64);
    put(new.view(), &Move { src_x: 0, src_y: 0, dst: one }, &mut alone.planes(), None);
    assert!(whole.y == alone.y && whole.uv == alone.uv);
}

#[test]
fn refinement_always_has_full_chroma() {
    let mut image = Image::new_444(1280, 720, 0);
    image.coloured(0, 0, 1280, 720, 9);
    let blocks: Vec<Rect> = (0..90).flat_map(|y| (0..160).map(move |x| Rect { x: x * 8, y: y * 8, w: 8, h: 8 })).collect();
    let most = refinement_blocks(1280, 720, true);
    assert_eq!((most, refinement_blocks(1280, 720, false)), (1024 * 768 / 128, 1024 * 768 / 64));
    for n in [1, 60, 700, most] {
        let plan = refinement(&blocks[..n], 1280, 720, true);
        assert!(plan.route == Route::Atlas && plan.packed_444, "{n}");
        let mut before = Image::new_444(1280, 720, 0);
        for (i, r) in blocks.iter().enumerate().skip(n) {
            assert!(i >= n);
            for row in r.y as usize..(r.y + 8) as usize {
                let at = row * 1280 + r.x as usize;
                before.y[at..at + 8].copy_from_slice(&image.y[at..at + 8]);
                before.uv[2 * at..2 * at + 16].copy_from_slice(&image.uv[2 * at..2 * at + 16]);
            }
        }
        check_444(&before, &image, &plan);
    }
    assert!(refinement_blocks(256, 192, true) == 0 && refinement(&blocks[..1], 256, 192, true).route != Route::Atlas);
}

#[test]
fn paired_atlases_with_full_chroma_share_the_flag() {
    let (w, h) = (3840u16, 2160u16);
    let old = Image::new_444(3840, 2160, 0);
    let mut new = Image::new_444(3840, 2160, 0);
    new.coloured(64, 64, 800, 560, 3);
    let single = analyze_tiered(old.view(), new.view()).unwrap();
    assert_eq!(single.dimensions(w, h), Some((1536, 1024)));
    let [a, b] = paired_atlases(&single, w, h).unwrap();
    let wire = a.paired_header(&b, 41, w, h);
    for (second, expected) in [(false, &a), (true, &b)] {
        let plan = Update::atlas_part(&wire, w, h, 41, second).unwrap();
        assert!(plan.packed_444 && plan.copies == expected.copies);
        let (aw, ah) = plan.dimensions(w, h).unwrap();
        assert!(pack(&plan, new.view(), Image::new(aw as usize, ah as usize, 0).planes()).is_some());
    }
    let mut mixed = wire.clone();
    mixed[20] &= !16;
    assert!(Update::atlas_part(&mixed, w, h, 41, true).is_none());
}

#[test]
fn a_strong_colours_dithering_is_no_change() {
    // One pixel in 200 of a moved window has its chroma off by up to `most`, as many up as down.
    let shot = |dx: usize, most: usize| {
        let mut image = Image::new_444(1920, 1080, 0);
        image.coloured(200 + dx, 160, 960, 640, 11);
        for (i, v) in image.uv.iter_mut().enumerate() {
            let k = i.wrapping_mul(2654435761) >> 7;
            *v = (*v).clamp(16, 240);
            if most > 0 && k % 400 == 0 {
                let by = (k / 400 % most + 1) as u8;
                *v = if k / 4000 % 2 == 0 { *v + by } else { *v - by };
            }
        }
        image
    };
    let area = |list: &[Move]| list.iter().map(|m| m.dst.w as usize * m.dst.h as usize).sum::<usize>();
    let prev = shot(0, 0);
    let plan = analyze_near(prev.view(), shot(37, 6).view()).unwrap();
    assert!(plan.near && area(&plan.moves) > 960 * 640 * 9 / 10, "{} moved", area(&plan.moves));
    // Any more is one.
    let plan = analyze_near(prev.view(), shot(37, 12).view()).unwrap();
    assert!(area(&plan.moves) < 960 * 640 / 2, "{} moved", area(&plan.moves));
}

#[test]
fn a_fade_of_cb_against_cr_is_a_change() {
    // Moved, and one Cb in three a step down, one Cr in three a step up: that adds up over a drag.
    for full in [false, true] {
        let shot = |dx: usize, fade: bool| {
            let mut image = if full { Image::new_444(1920, 1080, 0) } else { Image::new(1920, 1080, 0) };
            if full { image.coloured(200 + dx, 160, 960, 640, 11) } else { image.window(200 + dx, 160, 960, 640, 11) }
            if fade {
                for (i, v) in image.uv.iter_mut().enumerate() {
                    if (i / 2).wrapping_mul(2654435761) >> 7 & 0xff < 85 {
                        *v = if i % 2 == 0 { v.saturating_sub(1) } else { v.saturating_add(1) };
                    }
                }
            }
            image
        };
        let area = |fade| {
            let plan = analyze_near(shot(0, false).view(), shot(38, fade).view()).unwrap();
            plan.moves.iter().map(|m| m.dst.w as usize * m.dst.h as usize).sum::<usize>()
        };
        assert!(area(false) > 960 * 640 * 9 / 10, "4:4:4 {full}: {} moved", area(false));
        assert!(area(true) < 960 * 640 / 20, "4:4:4 {full}: {} moved", area(true));
    }
}

#[test]
#[ignore = "release-mode 4:4:4 planning benchmark"]
fn uhd_444_benchmark() {
    let (w, h) = (3840, 2160);
    for full in [false, true] {
        for (name, a, b, rect) in [
            ("still", (0, 0), (0, 0), (1920, 1080)),
            ("drag", (440, 310), (478, 332), (1920, 1080)),
            ("pane", (0, 0), (900, 700), (900, 560)),
            ("large", (0, 0), (700, 100), (1800, 1400)),
        ] {
            let image = |at: (usize, usize)| {
                let mut i = if full { Image::new_444(w, h, 0) } else { Image::new(w, h, 0) };
                shadowed(&mut i, at.0 + 8, at.1 + 8, rect.0, rect.1);
                i
            };
            let (prev, cur) = (image(a), image(b));
            let time = |f: &mut dyn FnMut()| {
                let mut t: Vec<_> = (0..48).map(|_| { let s = std::time::Instant::now(); f(); s.elapsed().as_micros() }).collect();
                t.sort();
                (t[24], t[45])
            };
            let plan = analyze_near(prev.view(), cur.view()).unwrap();
            let (aw, ah) = plan.dimensions(w as u16, h as u16).unwrap_or((2, 2));
            let mut atlas = Image::new(aw as usize, ah as usize, 0);
            // (4:4:4 as macOS captures it.)
            let shot = cur.view().bt601(full);
            let analysis = time(&mut || { std::hint::black_box(analyze_near(prev.view(), shot)); });
            let packing = time(&mut || { std::hint::black_box(pack(&plan, shot, atlas.planes())); });
            let mut whole = Image::new(w, h, 0);
            let halving = if full { time(&mut || { halve(shot, whole.planes()); }) } else { (0, 0) };
            println!("444={full} {name}: {:?} {aw}x{ah} packed={} moves {} copies {}, us p50/p95: analyze {analysis:?} pack {packing:?} halve {halving:?}",
                     plan.route, plan.packed_444, plan.moves.len(), plan.copies.len());
        }
    }
}

/// Where `parts` put each 8 px cell of the canvas: (part, atlas x, atlas y). Each cell once, inside
/// its atlas, and no two over the same atlas pixels.
fn cells_placed(parts: &[&Plan], w: u16, h: u16) -> HashMap<(u16, u16), (usize, u16, u16)> {
    let mut at = HashMap::new();
    for (part, p) in parts.iter().enumerate() {
        let (aw, ah) = room(p.dimensions(w, h).unwrap(), p.packed_444);
        let mut taken = vec![false; aw as usize / 8 * (ah as usize / 8)];
        for m in &p.copies {
            assert!(m.dst.valid(w, h) && Rect { x: m.src_x, y: m.src_y, ..m.dst }.valid(aw, ah), "{m:?}");
            for dy in (0..m.dst.h).step_by(8) {
                for dx in (0..m.dst.w).step_by(8) {
                    let (ax, ay) = (m.src_x + dx, m.src_y + dy);
                    let cell = &mut taken[ay as usize / 8 * (aw as usize / 8) + ax as usize / 8];
                    assert!(!*cell, "atlas {part} {ax},{ay} twice");
                    *cell = true;
                    assert!(at.insert((m.dst.x + dx, m.dst.y + dy), (part, ax, ay)).is_none(), "canvas cell twice");
                }
            }
        }
    }
    at
}

#[test]
fn what_changes_again_in_place_goes_where_it_was_in_the_atlas() {
    // A translucent panel whose pixels change every picture over scrolling text, and new lines
    // coming in elsewhere each time.
    let (w, h) = (1920, 1080);
    let prev = Image::new(w, h, 24);
    let mut first = Image::new(w, h, 24);
    first.window(1104, 200, 480, 320, 1);
    first.window(96, 904, 1600, 96, 2);
    let mut second = Image::new(w, h, 24);
    second.y.clone_from(&first.y);
    second.window(1104, 200, 480, 320, 3);
    second.window(96, 104, 1600, 96, 4);
    let before = analyze_tiered(prev.view(), first.view()).unwrap();
    let mut plan = analyze_tiered(first.view(), second.view()).unwrap();
    assert_eq!((before.route, plan.route), (Route::Atlas, Route::Atlas));
    assert_eq!(before.tier, plan.tier);
    let (w, h) = (w as u16, h as u16);
    let then = cells_placed(&[&before], w, h);
    let fresh = cells_placed(&[&plan], w, h);
    let panel = |&(x, y): &(u16, u16)| (1104..1584).contains(&x) && (200..520).contains(&y);
    // Placed afresh, the panel moves in the atlas (the new lines are as large and go first).
    assert!(fresh.iter().filter(|(c, _)| panel(c)).any(|(c, at)| then[c] != *at));
    assert!(stick(&mut [&mut plan], &[&before.copies], w, h));
    let now = cells_placed(&[&plan], w, h);
    assert_eq!(now.len(), fresh.len());
    let cells: Vec<_> = now.keys().filter(|c| panel(c)).collect();
    assert_eq!(cells.len(), 60 * 40);
    for c in cells {
        assert_eq!(now[c], then[c], "{c:?}");
    }
    check_plan(&first, &second, Route::Atlas, plan);
    // UHR1 (a 16 px grid): as it was.
    let mut legacy = analyze(first.view(), second.view()).unwrap();
    let copies = legacy.copies.clone();
    assert!(!stick(&mut [&mut legacy], &[&before.copies], w, h));
    assert_eq!(legacy.copies, copies);
    // Nothing of it was there before: as it was.
    let mut plan = analyze_tiered(first.view(), second.view()).unwrap();
    let far = [Move { src_x: 0, src_y: 0, dst: Rect { x: 0, y: 0, w: 64, h: 64 } }];
    assert!(!stick(&mut [&mut plan], &[&far], w, h));
    // Nor where only a shard of it was (fewer than STICK_LEAST cells in one piece).
    let shard = [Move { src_x: 0, src_y: 0, dst: Rect { x: 1104, y: 200, w: 32, h: 32 } }];
    assert!(!stick(&mut [&mut plan], &[&shard], w, h));
    assert_eq!(cells_placed(&[&plan], w, h), fresh);
}

#[test]
fn both_atlases_of_a_pair_keep_what_was_in_them() {
    let (w, h) = (3840, 2160);
    let prev = Image::new(w, h, 0);
    let mut first = Image::new(w, h, 0);
    first.window(64, 64, 2000, 1000, 5);
    let mut second = Image::new(w, h, 0);
    second.y.clone_from(&first.y);
    second.window(64, 64, 2000, 1000, 6);
    second.window(64, 1600, 1024, 64, 7);
    let (w, h) = (w as u16, h as u16);
    let [a, b] = paired_atlases(&analyze_tiered(prev.view(), first.view()).unwrap(), w, h).unwrap();
    let [mut c, mut d] = paired_atlases(&analyze_tiered(first.view(), second.view()).unwrap(), w, h).unwrap();
    assert_eq!((a.tier, b.tier), (c.tier, d.tier));
    let then = cells_placed(&[&a, &b], w, h);
    assert!(stick(&mut [&mut c, &mut d], &[&a.copies, &b.copies], w, h));
    let now = cells_placed(&[&c, &d], w, h);
    let kept = now.iter().filter(|(cell, at)| then.get(cell) == Some(at)).count();
    assert_eq!(kept, then.len());
    assert_eq!(now.len(), then.len() + 128 * 8);
    assert!(!c.copies.is_empty() && !d.copies.is_empty());
}
