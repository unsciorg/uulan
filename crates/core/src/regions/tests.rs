use super::*;

struct Image {
    w: usize,
    h: usize,
    stride: usize,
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
            y: vec![40; stride * h],
            uv: vec![128; stride * h / 2],
        }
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
    fn view(&self) -> Nv12<'_> {
        Nv12::new(
            &self.y,
            self.stride,
            &self.uv,
            self.stride,
            self.w as u16,
            self.h as u16,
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
        pack(
            &plan,
            cur.view(),
            &mut atlas.y,
            atlas.stride,
            &mut atlas.uv,
            atlas.stride,
        )
        .unwrap();
    }
    if route != Route::Moves {
        wire.extend_from_slice(&[0, 0, 0, 1, 0x26, 1, 2]);
    }
    let size = (w as u32, h as u32);
    let update = Update::decode(&wire, size, 42).unwrap();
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
    assert!(Nv12::new(&old.y, 100, &old.uv, 1296, 1282, 722).is_none());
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
    let pixels = unpack_inline(update.data, 3840, 2160).unwrap();
    assert_eq!(pixels[18 * 1024 + 31], 224);
    assert_eq!(pixels[32 * 1024 + 7 * 1024 + 63], 65);
    assert!(unpack_inline(&update.data[..update.data.len() / 2], 3840, 2160).is_none());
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
    let row = unpack_inline(update.data, 1920, 1080).unwrap();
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
                let p = plan_regions(prev.view(), cur.view(), mode == 2).unwrap();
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
                            pack(
                                &p,
                                cur.view(),
                                &mut atlas.y,
                                atlas.stride,
                                &mut atlas.uv,
                                atlas.stride,
                            )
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
                    pack(
                        &plan,
                        cur.view(),
                        &mut atlas.y,
                        atlas.stride,
                        &mut atlas.uv,
                        atlas.stride,
                    )
                    .unwrap();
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
