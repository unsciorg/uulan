use super::*;

const W: usize = 1920;
const H: usize = 1080;

struct Image {
    y: Vec<u8>,
    uv: Vec<u8>,
}

impl Image {
    fn new() -> Self {
        let y = (0..W * H).map(|i| (32 + (i % W / 3 + i / W / 5) % 128) as u8).collect();
        Image { y, uv: vec![128; W * H / 2] }
    }

    /// Noise (nothing to predict, nothing that moved) in a `w`×`h` box at (`x`, `y`).
    fn noise(&mut self, x: usize, y: usize, w: usize, h: usize, seed: u32) {
        let mut s = seed;
        for row in y..y + h {
            for col in x..x + w {
                s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                self.y[row * W + col] = 32 + (s >> 25) as u8;
            }
        }
    }

    fn view(&self) -> Nv12<'_> {
        Nv12::new(&self.y, W, &self.uv, W, W as u16, H as u16).unwrap()
    }
}

/// A coder sending region updates whatever they cost (plain pictures believed to cost more than
/// anything): for the tests of the updates themselves.
fn regions_coder() -> RegionCoder {
    let mut c = RegionCoder::new(W as u16, H as u16, true);
    c.chooser.mode = Mode::Regions;
    c.chooser.plain = Some((1 << 32, 0));
    c.chooser.next[Mode::Plain as usize] = u64::MAX;
    c
}

fn encode(step: Step) -> Job {
    match step {
        Step::Encode(j) => j,
        other => panic!("expected an encode, got {other:?}"),
    }
}

#[test]
fn starts_with_a_full_idr_and_then_sends_only_changes() {
    let mut c = regions_coder();
    let a = Image::new();
    let job = encode(c.plan(None, a.view(), false, 80_000, 0, false));
    assert_eq!((job.atlas, job.key, job.kbps), (None, true, 80_000));
    // An IDR was due: a P picture doesn't do.
    assert!(c.finish(job, &[0, 0, 1, 2], false).is_none());
    let job = encode(c.plan(None, a.view(), false, 80_000, 0, false));
    let p = c.finish(job, &[0, 0, 1, 2], true).unwrap();
    assert_eq!(p, Packet { data: vec![0, 0, 1, 2], key: true, region: false });
    c.commit(1);

    assert_eq!(c.plan(Some(a.view()), a.view(), false, 80_000, 0, false), Step::Still);

    let mut b = Image::new();
    b.noise(300, 200, 400, 300, 7);
    let job = encode(c.plan(Some(a.view()), b.view(), false, 80_000, 0, false));
    let size = job.atlas.expect("an atlas picture");
    assert!(job.key && job.close.is_empty());
    assert!(job.kbps >= ATLAS_MIN_KBPS && job.kbps < 80_000);
    let (aw, ah) = (size.0 as usize, size.1 as usize);
    let (mut y, mut uv) = (vec![0; aw * ah], vec![0; aw * ah / 2]);
    assert!(c.pack(&job, b.view(), &mut y, aw, &mut uv, aw));
    // The changed pixels are in the atlas.
    assert!(y.windows(16).any(|w| w == &b.y[200 * W + 300..200 * W + 316]));
    let Packet { data, key, region } = c.finish(job, &[0, 0, 0, 1, 9], true).unwrap();
    assert!(!key && region);
    assert_eq!(&data[..4], b"UHR2");
    assert_eq!(u32::from_le_bytes(data[4..8].try_into().unwrap()), 1);
    assert_eq!((data[16], data[17] & 1), (Route::Atlas as u8, 1));
    assert!(data.ends_with(&[0, 0, 0, 1, 9]));
    let update = regions::Update::decode(&data, (W as u32, H as u32), 2).unwrap();
    assert!(update.intra && update.plan.route == Route::Atlas);
    c.commit(2);

    // The same atlas size again: no IDR.
    let mut d = Image::new();
    d.noise(300, 200, 400, 300, 8);
    let job = encode(c.plan(Some(b.view()), d.view(), false, 80_000, 0, false));
    assert_eq!((job.atlas, job.key), (Some(size), false));
    let s = c.take_stats();
    assert_eq!((s.packets[Route::Full as usize], s.packets[Route::Still as usize], s.packets[Route::Atlas as usize]), (1, 1, 1));
    assert!(s.summary().starts_with("full 1/1KB still 1 moves 0 atlas 1/"), "{}", s.summary());
}

#[test]
fn a_keyframe_request_and_a_failed_encoder_start_over() {
    let mut c = regions_coder();
    let a = Image::new();
    let job = encode(c.plan(None, a.view(), false, 80_000, 0, false));
    c.finish(job, &[0, 0, 1], true).unwrap();
    c.commit(1);
    let mut b = Image::new();
    b.noise(0, 0, 400, 300, 1);
    let job = encode(c.plan(Some(a.view()), b.view(), true, 80_000, 0, false));
    assert_eq!((job.atlas, job.key, job.plan.is_none()), (None, true, true));
    c.finish(job, &[0, 0, 1], true).unwrap();
    c.commit(2);

    // Atlas encoder failed: its next picture is an IDR again.
    let job = encode(c.plan(Some(a.view()), b.view(), false, 80_000, 0, false));
    let size = job.atlas.unwrap();
    c.failed(&job);
    let job = encode(c.plan(Some(a.view()), b.view(), false, 80_000, 0, false));
    assert_eq!((job.atlas, job.key), (Some(size), true));
}

#[test]
fn an_atlas_that_cannot_open_goes_masked_and_waits() {
    let mut c = regions_coder();
    let a = Image::new();
    let job = encode(c.plan(None, a.view(), false, 80_000, 0, false));
    c.finish(job, &[0, 0, 1], true).unwrap();
    c.commit(1);
    let mut b = Image::new();
    b.noise(64, 64, 500, 400, 3);
    let mut job = encode(c.plan(Some(a.view()), b.view(), false, 80_000, 10, false));
    assert!(job.atlas.is_some());
    c.unavailable(&mut job, 10);
    assert_eq!((job.atlas, job.key, job.kbps), (None, false, 80_000));
    let Packet { data, key, region } = c.finish(job, &[0, 0, 1, 5], false).unwrap();
    assert!(!key && region);
    let update = regions::Update::decode(&data, (W as u32, H as u32), 2).unwrap();
    assert_eq!(update.plan.route, Route::Masked);
    assert!(update.plan.copies.iter().all(|m| (m.src_x, m.src_y) == (m.dst.x, m.dst.y)));
    // Still waiting: masked again, without trying the encoder.
    let job = encode(c.plan(Some(a.view()), b.view(), false, 80_000, 1_000_000, false));
    assert_eq!(job.atlas, None);
    let job = encode(c.plan(Some(a.view()), b.view(), false, 80_000, 10 + RETRY_US + 1, false));
    assert!(job.atlas.is_some());
}

#[test]
fn at_most_three_atlas_encoders_least_recently_used_closed() {
    let mut c = regions_coder();
    let a = Image::new();
    let job = encode(c.plan(None, a.view(), false, 80_000, 0, false));
    c.finish(job, &[0, 0, 1], true).unwrap();
    c.commit(1);
    let mut sizes = Vec::new();
    for (i, (w, h)) in [(200, 150), (400, 300), (700, 450), (1000, 700)].into_iter().enumerate() {
        let mut b = Image::new();
        b.noise(0, 0, w, h, i as u32);
        let job = encode(c.plan(Some(a.view()), b.view(), false, 80_000, 0, false));
        let size = job.atlas.unwrap();
        assert!(!sizes.contains(&size));
        if i == 3 {
            assert_eq!(job.close, vec![sizes[0]]);
        } else {
            assert!(job.close.is_empty());
        }
        sizes.push(size);
        c.finish(job, &[0, 0, 1], true).unwrap();
    }
}

#[test]
fn atlas_bitrate_follows_its_area() {
    assert_eq!(atlas_kbps(80_000, (256, 192), (3840, 2160)), ATLAS_MIN_KBPS);
    assert_eq!(atlas_kbps(80_000, (1024, 768), (3840, 2160)), (80_000u64 * 1024 * 768 * 2 / (3840 * 2160)) as u32);
    assert_eq!(atlas_kbps(3_000, (2560, 2048), (3840, 2160)), 3_000);
}

/// A coder past its first IDR (base frame 1), and the atlas size `b` needs against `a` there.
fn started(a: &Image) -> RegionCoder {
    let mut c = regions_coder();
    let job = encode(c.plan(None, a.view(), false, 80_000, 0, false));
    c.finish(job, &[0, 0, 1], true).unwrap();
    c.commit(1);
    c
}

fn needs(a: &Image, b: &Image) -> (u16, u16) {
    encode(started(a).plan(Some(a.view()), b.view(), false, 80_000, 0, false)).atlas.unwrap()
}

#[test]
fn an_open_atlas_one_size_up_takes_a_smaller_picture() {
    let a = Image::new();
    let change = |w, h, seed| {
        let mut b = Image::new();
        b.noise(0, 0, w, h, seed);
        b
    };
    let (big, mid, small) = (change(1000, 700, 1), change(700, 450, 2), change(400, 300, 3));
    let (bs, ms, ss) = (needs(&a, &big), needs(&a, &mid), needs(&a, &small));
    assert!(bs.0 > ms.0 && ms.0 > ss.0);
    // Two sizes up is too big a picture: the small change opens its own encoder.
    let mut c = started(&a);
    let job = encode(c.plan(Some(a.view()), big.view(), false, 80_000, 0, false));
    c.finish(job, &[0, 0, 1], true).unwrap();
    let job = encode(c.plan(Some(a.view()), small.view(), false, 80_000, 0, false));
    assert_eq!((job.atlas, job.key), (Some(ss), true));
    // One size up is open (and the small one isn't): the small change goes there, no IDR.
    let mut c = started(&a);
    let job = encode(c.plan(Some(a.view()), mid.view(), false, 80_000, 0, false));
    c.finish(job, &[0, 0, 1], true).unwrap();
    let job = encode(c.plan(Some(a.view()), small.view(), false, 80_000, 0, false));
    assert_eq!((job.atlas, job.key), (Some(ms), false));
    let (aw, ah) = (ms.0 as usize, ms.1 as usize);
    let (mut y, mut uv) = (vec![0; aw * ah], vec![0; aw * ah / 2]);
    assert!(c.pack(&job, small.view(), &mut y, aw, &mut uv, aw));
    let p = c.finish(job, &[0, 0, 0, 1, 9], false).unwrap();
    let update = regions::Update::decode(&p.data, (W as u32, H as u32), 2).unwrap();
    assert_eq!(update.plan.dimensions(W as u16, H as u16), Some(ms));
}

/// The viewer's side, lossless: moves from the canvas before, copies from the atlas (or the
/// full picture, or the inline row).
fn apply(canvas: &mut Image, data: &[u8], id: u32, atlas: Option<(&[u8], &[u8], usize)>, full: &Image) {
    let u = regions::Update::decode(data, (W as u32, H as u32), id).unwrap_or_else(|| panic!("a valid packet: id {id} header {:?} len {}", &data[..18.min(data.len())], data.len()));
    let before = Image { y: canvas.y.clone(), uv: canvas.uv.clone() };
    let inline = (u.plan.route == Route::Inline).then(|| regions::unpack_inline(u.data, W as u16, H as u16).unwrap());
    let stride = regions::atlas_size(W as u16, H as u16).0 as usize;
    for (i, m) in u.plan.moves.iter().chain(&u.plan.copies).enumerate() {
        let (sy_plane, suv_plane, ss): (&[u8], &[u8], usize) = if i < u.plan.moves.len() {
            (&before.y, &before.uv, W)
        } else {
            match u.plan.route {
                Route::Atlas => atlas.unwrap(),
                Route::Masked => (&full.y, &full.uv, W),
                Route::Inline => {
                    let row = inline.as_ref().unwrap();
                    (&row[..stride * 32], &row[stride * 32..], stride)
                }
                r => panic!("copies in a {r:?} packet"),
            }
        };
        let r = m.dst;
        let (x, y, w, h) = (r.x as usize, r.y as usize, r.w as usize, r.h as usize);
        let (sx, sy) = (m.src_x as usize, m.src_y as usize);
        for row in 0..h {
            canvas.y[(y + row) * W + x..][..w].copy_from_slice(&sy_plane[(sy + row) * ss + sx..][..w]);
        }
        for row in 0..h / 2 {
            canvas.uv[(y / 2 + row) * W + x..][..w].copy_from_slice(&suv_plane[(sy / 2 + row) * ss + (sx & !1)..][..w]);
        }
    }
}

#[test]
fn a_moving_window_keeps_the_canvas_exact() {
    // A window of repeated text-like rows (the same strings on many lines, as in code or a
    // table) bouncing over a textured desktop, a counter in its corner, typing now and then.
    let desktop = Image::new();
    let (ww, wh) = (900usize, 600usize);
    let mut window = vec![0u8; ww * wh];
    for (i, px) in window.iter_mut().enumerate() {
        let (x, y) = (i % ww, i / ww);
        let line = y / 18;
        let glyph = ((x + (line % 3) * 40) / 9) % 7;
        *px = if y % 18 < 12 && (x / 3 + glyph) % 4 != 0 { 40 + (glyph * 25) as u8 } else { 230 };
    }
    let frame = |t: usize, (px, py): (usize, usize)| {
        let mut img = Image { y: desktop.y.clone(), uv: desktop.uv.clone() };
        for row in 0..wh {
            img.y[(py + row) * W + px..][..ww].copy_from_slice(&window[row * ww..][..ww]);
            for col in 0..ww / 2 {
                img.uv[((py + row) / 2) * W + px + col * 2] = 90 + (row / 18 % 5) as u8 * 10;
            }
        }
        // The counter and, every 7th picture, a typed glyph: small changes for the inline route.
        img.noise(px + 10, py + 10, 40, 16, t as u32);
        if t % 7 == 0 {
            img.noise(1500, 900 + t % 100, 8, 14, 99 + t as u32);
        }
        img
    };
    let mut c = regions_coder();
    let (mut pos, mut vel) = ((100i32, 80i32), (8i32, 4i32));
    let mut prev: Option<Image> = None;
    let mut canvas = Image { y: vec![0; W * H], uv: vec![0; W * H / 2] };
    let (mut id, mut routes) = (0u32, [0u32; 6]);
    for t in 0..240 {
        if t == 120 {
            vel = (vel.0 * 2, -vel.1 * 3); // faster, and up: other vectors, a second capture's worth
        }
        pos = (pos.0 + vel.0, pos.1 + vel.1);
        if pos.0 < 0 || pos.0 as usize + ww > W {
            vel.0 = -vel.0;
            pos.0 += 2 * vel.0;
        }
        if pos.1 < 0 || pos.1 as usize + wh > H {
            vel.1 = -vel.1;
            pos.1 += 2 * vel.1;
        }
        let cur = frame(t, (pos.0 as usize, pos.1 as usize));
        let now = t as u64 * 8_333;
        id += 1;
        match c.plan(prev.as_ref().map(|p| p.view()), cur.view(), false, 80_000, now, false) {
            Step::Still => {
                id -= 1;
                continue;
            }
            Step::Packet(data) => {
                routes[data[16] as usize] += 1;
                apply(&mut canvas, &data, id, None, &cur);
            }
            Step::Wait => unreachable!("nothing in flight"),
            Step::Encode(job) => match job.atlas {
                Some((aw, ah)) => {
                    let (aw, ah) = (aw as usize, ah as usize);
                    let (mut y, mut uv) = (vec![0; aw * ah], vec![0; aw * ah / 2]);
                    assert!(c.pack(&job, cur.view(), &mut y, aw, &mut uv, aw));
                    let key = job.key;
                    let p = c.finish(job, &[0, 0, 0, 1, 2], key).unwrap();
                    routes[p.data[16] as usize] += 1;
                    apply(&mut canvas, &p.data, id, Some((&y, &uv, aw)), &cur);
                }
                None => {
                    let key = job.key;
                    let p = c.finish(job, &[0, 0, 0, 1, 2], key).unwrap();
                    if p.region {
                        routes[p.data[16] as usize] += 1;
                        apply(&mut canvas, &p.data, id, None, &cur);
                    } else {
                        routes[0] += 1;
                        canvas = Image { y: cur.y.clone(), uv: cur.uv.clone() };
                    }
                }
            },
        }
        c.commit(id);
        assert!(canvas.y == cur.y && canvas.uv == cur.uv, "canvas differs after picture {t} (routes so far {routes:?})");
        prev = Some(cur);
    }
    // Most pictures moved the window instead of sending it again.
    assert_eq!(routes[Route::Full as usize], 1, "{routes:?}");
    assert!(routes[Route::Atlas as usize] + routes[Route::Inline as usize] + routes[Route::Moves as usize] >= 230, "{routes:?}");
}

#[test]
fn the_atlas_qp_follows_the_stream_rate() {
    let mut c = regions_coder();
    let a = Image::new();
    let job = encode(c.plan(None, a.view(), false, 8_000, 0, false));
    c.finish(job, &[0; 10], true).unwrap();
    c.commit(1);
    let mut b = Image::new();
    b.noise(0, 0, 300, 200, 1);
    let mut now = 0;
    // 1 MB every 50 ms (160 Mbit/s) against an 8 Mbit/s stream: up to the most.
    for _ in 0..40 {
        now += 50_000;
        let job = encode(c.plan(Some(a.view()), b.view(), false, 8_000, now, false));
        assert_eq!(job.qp, c.qp());
        assert!(job.atlas.is_some() && job.qp >= ATLAS_QP_MIN);
        let key = job.key;
        c.finish(job, &vec![0; 1 << 20], key).unwrap();
    }
    assert_eq!(c.qp(), ATLAS_QP_MAX);
    // Then little: back down to the best.
    for _ in 0..100 {
        now += 50_000;
        let job = encode(c.plan(Some(a.view()), b.view(), false, 8_000, now, false));
        let key = job.key;
        c.finish(job, &[0; 100], key).unwrap();
    }
    assert_eq!(c.qp(), ATLAS_QP_MIN);
    // The full-size encoder keeps its rate control.
    let job = encode(c.plan(Some(a.view()), b.view(), true, 8_000, now, false));
    assert_eq!((job.atlas, job.qp), (None, 0));
}

/// A textured desktop, a window to drag over it, a box to play noise in.
struct Scene {
    desktop: Image,
    window: Image,
}

const WW: usize = 900;
const WH: usize = 600;

impl Scene {
    fn new() -> Self {
        let mut s = 5u32;
        let y = (0..WW * WH)
            .map(|_| {
                s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                40 + (s >> 25) as u8
            })
            .collect();
        let uv = (0..WW * WH / 2).map(|i| if i % 2 == 0 { 90 + (i / WW / 9 % 5) as u8 * 10 } else { 128 }).collect();
        Scene { desktop: Image::new(), window: Image { y, uv } }
    }

    /// The window dragged at 8×4 pixels a picture, bouncing off the edges.
    fn drag(&self, t: usize) -> Image {
        let bounce = |p: usize, span: usize| if (p / span) % 2 == 0 { p % span } else { span - p % span };
        let (px, py) = (bounce(100 + t * 8, W - WW) & !1, bounce(80 + t * 4, H - WH) & !1);
        let mut img = Image { y: self.desktop.y.clone(), uv: self.desktop.uv.clone() };
        for row in 0..WH {
            img.y[(py + row) * W + px..][..WW].copy_from_slice(&self.window.y[row * WW..][..WW]);
        }
        for row in 0..WH / 2 {
            img.uv[(py / 2 + row) * W + px..][..WW].copy_from_slice(&self.window.uv[row * WW..][..WW]);
        }
        img
    }

    /// A video: new noise in a 600×400 box every picture.
    fn video(&self, t: usize) -> Image {
        let mut img = Image { y: self.desktop.y.clone(), uv: self.desktop.uv.clone() };
        img.noise(400, 300, 600, 400, 1 + t as u32);
        img
    }
}

/// A run of pictures through a coder as the encoders would make them (30 a second): an atlas
/// picture costs `atlas` bytes per 1000 changed pixels, a whole capture `plain` bytes, times the
/// pictures since the full-size encoder's last one (its reference is that old), an IDR 10 times.
/// The full-size encoder keeps up to two pictures in flight, as the Mac's does.
struct Sim {
    c: RegionCoder,
    prev: Option<Image>,
    /// Full-size pictures not finished yet: the job, its capture, its size.
    flight: std::collections::VecDeque<(Job, Image, usize)>,
    /// The viewer's picture, checked against each capture.
    canvas: Image,
    t: usize,
    id: u32,
    last_full: usize,
    /// Bytes sent, pictures sent as region updates and as plain pictures, all in this run.
    bytes: u64,
    regions: u32,
    plain: u32,
}

impl Sim {
    fn new() -> Self {
        Sim {
            c: RegionCoder::new(W as u16, H as u16, true),
            prev: None,
            flight: Default::default(),
            canvas: Image { y: vec![0; W * H], uv: vec![0; W * H / 2] },
            t: 0,
            id: 0,
            last_full: 0,
            bytes: 0,
            regions: 0,
            plain: 0,
        }
    }

    /// `n` pictures more; returns what plain video alone would have sent for them.
    fn run(&mut self, n: usize, picture: impl Fn(usize) -> Image, atlas: u64, plain: u64) -> u64 {
        (self.bytes, self.regions, self.plain) = (0, 0, 0);
        let mut alone = 0;
        for _ in 0..n {
            self.t += 1;
            let cur = picture(self.t);
            let now = self.t as u64 * 33_333;
            let step = loop {
                let busy = !self.flight.is_empty();
                match self.c.plan(self.prev.as_ref().map(|p| p.view()), cur.view(), false, 40_000, now, busy) {
                    Step::Wait => {
                        assert!(busy, "a wait with nothing in flight");
                        while !self.flight.is_empty() {
                            self.land();
                        }
                    }
                    step => break step,
                }
            };
            alone += match &step {
                Step::Still => 0,
                Step::Encode(job) if job.key && job.atlas.is_none() => plain * 10,
                _ => plain,
            };
            match step {
                Step::Still | Step::Wait => continue,
                Step::Packet(data) => {
                    assert!(self.flight.is_empty(), "a region update with pictures in flight");
                    self.bytes += data.len() as u64;
                    self.regions += 1;
                    self.id += 1;
                    apply(&mut self.canvas, &data, self.id, None, &cur);
                    self.check(&cur);
                }
                Step::Encode(job) if job.atlas.is_some() => {
                    assert!(self.flight.is_empty(), "a region update with pictures in flight");
                    let (aw, ah) = job.atlas.map(|(w, h)| (w as usize, h as usize)).unwrap();
                    let (mut y, mut uv) = (vec![0; aw * ah], vec![0; aw * ah / 2]);
                    assert!(self.c.pack(&job, cur.view(), &mut y, aw, &mut uv, aw));
                    let size = (job.pixels * atlas / 1000) as usize;
                    let key = job.key;
                    let p = self.c.finish(job, &au(size), key).unwrap();
                    self.bytes += p.data.len() as u64;
                    self.regions += 1;
                    self.id += 1;
                    apply(&mut self.canvas, &p.data, self.id, Some((&y, &uv, aw)), &cur);
                    self.check(&cur);
                }
                Step::Encode(job) => {
                    let size = if job.key { plain as usize * 10 } else { plain as usize * (self.t - self.last_full).clamp(1, 30) };
                    self.last_full = self.t;
                    self.flight.push_back((job, Image { y: cur.y.clone(), uv: cur.uv.clone() }, size));
                    if self.flight.len() == 2 {
                        self.land();
                    }
                }
            }
            self.prev = Some(cur);
        }
        while !self.flight.is_empty() {
            self.land();
        }
        alone
    }

    /// The full-size encoder's oldest picture in flight comes out.
    fn land(&mut self) {
        let (job, cur, size) = self.flight.pop_front().unwrap();
        let key = job.key;
        let p = self.c.finish(job, &au(size), key).unwrap();
        self.bytes += p.data.len() as u64;
        self.id += 1;
        if p.region {
            self.regions += 1;
            apply(&mut self.canvas, &p.data, self.id, None, &cur);
        } else {
            self.plain += 1;
            self.canvas = Image { y: cur.y.clone(), uv: cur.uv.clone() };
        }
        self.check(&cur);
    }

    fn check(&mut self, cur: &Image) {
        assert!(self.canvas.y == cur.y && self.canvas.uv == cur.uv, "canvas differs after picture {}", self.t);
        self.c.commit(self.id);
    }
}

/// A fake access unit of `size` bytes.
fn au(size: usize) -> Vec<u8> {
    let mut au = vec![0; size.max(4)];
    au[3] = 1; // a start code
    au
}

#[test]
fn plain_pictures_when_they_cost_less() {
    // A video: every atlas picture new (300 bytes per 1000 pixels: 72 KB), plain pictures predict
    // it from the one before (20 KB).
    let scene = Scene::new();
    let mut sim = Sim::new();
    // The estimate from the plain pictures is higher: region updates aren't even tried, exactly
    // what plain video alone sends.
    let alone = sim.run(900, |t| scene.video(t), 300, 20_000);
    assert_eq!(sim.c.mode(), Mode::Plain);
    assert_eq!((sim.regions, sim.bytes), (0, alone));
}

#[test]
fn region_updates_when_they_cost_less() {
    // A dragged window: moves and a few blocks, plain pictures 40 KB each.
    let scene = Scene::new();
    let mut sim = Sim::new();
    let alone = sim.run(450, |t| scene.drag(t), 300, 40_000);
    assert_eq!(sim.c.mode(), Mode::Regions);
    // Plain pictures for the first half second only: region updates cost far less, no checks.
    assert!(sim.regions >= 420, "{} region updates, {} plain", sim.regions, sim.plain);
    assert!(sim.bytes < alone / 4, "{} vs {alone} plain alone", sim.bytes);
    let alone = sim.run(450, |t| scene.drag(t), 300, 40_000);
    assert_eq!(sim.plain, 0);
    assert!(sim.bytes < alone / 5, "{} vs {alone} plain alone", sim.bytes);
}

#[test]
fn back_to_region_updates_when_the_content_changes() {
    let scene = Scene::new();
    let mut sim = Sim::new();
    let mut alone = sim.run(450, |t| scene.video(t), 300, 20_000);
    let mut bytes = sim.bytes;
    assert_eq!(sim.c.mode(), Mode::Plain);
    // A window dragged instead: the estimate from plain pictures says region updates cost less.
    alone += sim.run(30, |t| scene.drag(t), 300, 40_000);
    bytes += sim.bytes;
    assert_eq!(sim.c.mode(), Mode::Regions);
    alone += sim.run(300, |t| scene.drag(t), 300, 40_000);
    bytes += sim.bytes;
    assert!(sim.plain <= 30, "{} plain", sim.plain);
    // And the video again: plain pictures at once (the plain rate measured is believed).
    alone += sim.run(60, |t| scene.video(t), 300, 20_000);
    bytes += sim.bytes;
    assert_eq!(sim.c.mode(), Mode::Plain);
    assert!(bytes < alone, "{bytes} vs {alone} plain alone");
}

#[test]
fn about_the_same_cost_switches_little() {
    // Region updates of the dragged window cost about 6.4 KB a picture: plain pictures a little
    // more or less. Whichever is used, at most a few percent more than plain video alone.
    let scene = Scene::new();
    for plain in [6_000, 6_500, 7_000] {
        let mut sim = Sim::new();
        let (mut alone, mut bytes) = (0, 0);
        for _ in 0..3 {
            alone += sim.run(300, |t| scene.drag(t), 300, plain);
            bytes += sim.bytes;
        }
        assert!(bytes * 100 < alone * 104, "plain {plain}: {bytes} vs {alone} plain alone");
        assert!(sim.c.chooser.switches <= 6, "plain {plain}: {} switches", sim.c.chooser.switches);
    }
}

#[test]
fn a_burst_is_paid_from_what_was_saved() {
    // A dragged window, then 20 pictures all new (72 KB each, nearly twice what plain pictures
    // take), then the dragged window again.
    let scene = Scene::new();
    let mut sim = Sim::new();
    sim.run(90, |t| scene.drag(t), 300, 40_000);
    assert_eq!(sim.c.mode(), Mode::Regions);
    let mut alone = sim.run(20, |t| scene.video(t), 300, 40_000);
    let mut bytes = sim.bytes;
    assert_eq!((sim.c.mode(), sim.plain), (Mode::Regions, 0));
    alone += sim.run(90, |t| scene.drag(t), 300, 40_000);
    bytes += sim.bytes;
    assert_eq!((sim.c.mode(), sim.plain), (Mode::Regions, 0));
    assert!(bytes < alone, "{bytes} vs {alone} plain alone");
    // Video that stays: what was saved doesn't last.
    sim.run(60, |t| scene.video(t), 300, 20_000);
    assert_eq!(sim.c.mode(), Mode::Plain);
}

#[test]
fn a_try_spoilt_by_a_burst_is_repeated() {
    // A dragged window; the first try of region updates meets pictures that are all new. It loses,
    // but says little about the dragged window: region updates get another try within 15 s.
    let scene = Scene::new();
    let mut sim = Sim::new();
    let mut n = 0;
    while sim.c.mode() == Mode::Plain {
        sim.run(1, |t| scene.drag(t), 200, 6_000);
        n += 1;
        assert!(n < 60, "no try");
    }
    sim.run(6, |t| scene.video(t), 200, 6_000);
    assert_eq!(sim.c.mode(), Mode::Plain);
    sim.run(450, |t| scene.drag(t), 200, 6_000);
    assert_eq!(sim.c.mode(), Mode::Regions);
}

#[test]
fn pictures_in_flight_take_one_idr() {
    let scene = Scene::new();
    let mut c = RegionCoder::new(W as u16, H as u16, true);
    let (a, b, d) = (scene.video(1), scene.video(2), scene.video(3));
    // The IDR, then the next capture while it's in flight: a P picture, not a second IDR.
    let idr = encode(c.plan(None, a.view(), false, 40_000, 0, false));
    let next = encode(c.plan(Some(a.view()), b.view(), false, 40_000, 33_333, true));
    assert!(idr.key && !next.key && next.atlas.is_none());
    // The IDR comes out a P picture (an encoder that failed): the next capture is an IDR again.
    assert!(c.finish(idr, &au(10), false).is_none());
    assert!(c.finish(next, &au(10), false).is_some());
    let again = encode(c.plan(Some(b.view()), d.view(), false, 40_000, 66_666, true));
    assert!(again.key);
    assert_eq!(c.finish(again, &au(10), true).map(|p| (p.key, p.region)), Some((true, false)));
    c.commit(3);
    // A keyframe request with a picture in flight: one IDR.
    let p = encode(c.plan(Some(d.view()), a.view(), true, 40_000, 99_999, false));
    let q = encode(c.plan(Some(a.view()), b.view(), false, 40_000, 133_333, true));
    assert!(p.key && !q.key);
}

/// Runs `step` for `cur` on `canvas` as the viewer would, the encoders lossy: every pixel of an
/// atlas, masked or IDR picture comes out `blur` brighter, except refinements' (as good as the
/// source) and plain video's (sharpened by the pictures before it).
/// Returns the route and whether it was a refinement.
fn lossy(c: &mut RegionCoder, step: Step, canvas: &mut Image, cur: &Image, id: &mut u32, blur: u8) -> Option<(u8, bool)> {
    let blurred = |img: &Image| Image { y: img.y.iter().map(|v| v.saturating_add(blur)).collect(), uv: img.uv.clone() };
    *id += 1;
    let route = match step {
        Step::Still => {
            *id -= 1;
            return None;
        }
        Step::Wait => unreachable!("nothing in flight"),
        Step::Packet(data) => {
            apply(canvas, &data, *id, None, cur);
            (data[16], false)
        }
        Step::Encode(job) => {
            let (refine, key) = (job.refine, job.key);
            match job.atlas {
                Some((aw, ah)) => {
                    let (aw, ah) = (aw as usize, ah as usize);
                    let (mut y, mut uv) = (vec![0; aw * ah], vec![0; aw * ah / 2]);
                    assert!(c.pack(&job, cur.view(), &mut y, aw, &mut uv, aw));
                    if !refine {
                        y.iter_mut().for_each(|v| *v = v.saturating_add(blur));
                    }
                    let p = c.finish(job, &[0, 0, 0, 1, 2], key).unwrap();
                    apply(canvas, &p.data, *id, Some((&y, &uv, aw)), cur);
                    (p.data[16], refine)
                }
                None => {
                    let p = c.finish(job, &[0, 0, 0, 1, 2], key).unwrap();
                    if p.region {
                        apply(canvas, &p.data, *id, None, &if refine { Image { y: cur.y.clone(), uv: cur.uv.clone() } } else { blurred(cur) });
                        (p.data[16], refine)
                    } else {
                        *canvas = if p.key { blurred(cur) } else { Image { y: cur.y.clone(), uv: cur.uv.clone() } };
                        (Route::Full as u8, false)
                    }
                }
            }
        }
    };
    c.commit(*id);
    Some(route)
}

#[test]
fn blurred_blocks_are_sent_again_sharp_once_they_stop_changing() {
    // A window moving (moves carry its blurred blocks along) with a counter changing in it, then
    // still: everything the lossy atlas pictures sent comes back exact, the counter only once it
    // stops.
    let desktop = Image::new();
    let frame = |t: usize, x: usize| {
        let mut img = Image { y: desktop.y.clone(), uv: desktop.uv.clone() };
        img.noise(x, 200, 300, 200, 7); // the window: the same content, moved
        img.noise(x + 16, 216, 160, 48, 1000 + t as u32); // its counter (too much to go inline)
        img
    };
    let mut c = regions_coder();
    let mut canvas = Image { y: vec![0; W * H], uv: vec![0; W * H / 2] };
    let mut id = 0;
    let mut prev: Option<Image> = None;
    let mut now = 0;
    let mut refinements = 0;
    for t in 0..60 {
        let cur = frame(t, 100 + 8 * t.min(30));
        now = t as u64 * 8_333;
        let step = c.plan(prev.as_ref().map(|p| p.view()), cur.view(), false, 80_000, now, false);
        lossy(&mut c, step, &mut canvas, &cur, &mut id, 3);
        // Blocks still changing aren't refined yet; the window, still from picture 30 on, is.
        if let Some(due) = c.refine_due(now) {
            assert!(due >= 1_000);
            let step = c_refine(&mut c, &cur, now);
            if lossy(&mut c, step, &mut canvas, &cur, &mut id, 3).is_some() {
                refinements += 1;
            }
        }
        prev = Some(cur);
    }
    assert!(canvas.y != prev.as_ref().unwrap().y, "the counter is still blurred");
    // Still from now on: the platform's timer.
    let cur = prev.unwrap();
    let mut rounds = 0;
    while let Some(due) = c.refine_due(now) {
        now += due;
        let step = c_refine(&mut c, &cur, now);
        if let Some((route, refine)) = lossy(&mut c, step, &mut canvas, &cur, &mut id, 3) {
            assert!(refine || route == Route::Inline as u8, "route {route}");
            refinements += 1;
        }
        rounds += 1;
        assert!(rounds < 50, "refinement never ends");
    }
    assert!(canvas.y == cur.y && canvas.uv == cur.uv, "the canvas is exact once refined");
    assert!(refinements >= 2, "{refinements}");
    // Nothing more to do: refine sends nothing.
    assert_eq!(c.refine(cur.view(), 80_000, now + 10_000_000, false), Step::Still);
}

fn c_refine(c: &mut RegionCoder, cur: &Image, now: u64) -> Step {
    c.refine(cur.view(), 80_000, now, false)
}

#[test]
fn refinement_waits_its_share_of_the_rate() {
    // A big blurred area on a slow stream: a picture at a time, as far apart as a quarter of the
    // rate needs to carry them.
    let a = Image::new();
    let mut b = Image::new();
    b.noise(0, 0, 1200, 800, 5);
    let mut c = regions_coder();
    let mut canvas = Image { y: vec![0; W * H], uv: vec![0; W * H / 2] };
    let mut id = 0;
    let kbps = 8_000;
    let step = c.plan(None, a.view(), false, kbps, 0, false);
    lossy(&mut c, step, &mut canvas, &a, &mut id, 3);
    c.canvas.clear(); // only the change to refine here
    let step = c.plan(Some(a.view()), b.view(), false, kbps, 10_000, false);
    assert_eq!(lossy(&mut c, step, &mut canvas, &b, &mut id, 3), Some((Route::Atlas as u8, false)));
    // Not before it has been still for a while.
    assert_eq!(c.refine(b.view(), kbps, 100_000, false), Step::Still);
    assert_eq!(c.refine_due(100_000), Some(110_000));
    let mut now = 210_000;
    let mut sent = Vec::new();
    while let Some(due) = c.refine_due(now) {
        now += due;
        let step = c.refine(b.view(), kbps, now, false);
        let Step::Encode(job) = step else { panic!("an atlas picture, got {step:?}") };
        let blocks = job.pixels / 64;
        assert_eq!(job.qp, REFINE_QP);
        // Each picture's bytes: 0.6 per pixel.
        let mut au = vec![1u8; (job.pixels * 6 / 10) as usize];
        au[..4].copy_from_slice(&[0, 0, 0, 1]);
        let key = job.key;
        let p = c.finish(job, &au, key).unwrap();
        id += 1;
        c.commit(id);
        sent.push((now, blocks, p.data.len()));
        assert!(sent.len() < 100);
    }
    assert!(sent.len() >= 5, "{sent:?}");
    // Over the whole refinement: about a quarter of the rate.
    let (first, last) = (sent[0], sent[sent.len() - 1]);
    let bytes: usize = sent[..sent.len() - 1].iter().map(|s| s.2).sum();
    let kbit_s = bytes as u64 * 8_000 / (last.0 - first.0);
    assert!((kbps as u64 * 20 / 100..=kbps as u64 * 30 / 100).contains(&kbit_s), "{kbit_s} kbit/s: {sent:?}");
    assert_eq!(c.canvas.blurred, 0);
}

#[test]
fn an_idr_is_refined_plain_video_is_not() {
    let a = Image::new();
    let mut b = Image::new();
    b.noise(300, 300, 200, 100, 9);
    let mut c = regions_coder();
    let mut canvas = Image { y: vec![0; W * H], uv: vec![0; W * H / 2] };
    let mut id = 0;
    let step = c.plan(None, a.view(), false, 80_000, 0, false);
    lossy(&mut c, step, &mut canvas, &a, &mut id, 3);
    let step = c.plan(Some(a.view()), b.view(), false, 80_000, 10_000, false);
    lossy(&mut c, step, &mut canvas, &b, &mut id, 3);
    assert!(c.refine_due(10_000).is_some());
    // A keyframe request: the IDR replaces the canvas, all of it blurred.
    let step = c.plan(Some(a.view()), b.view(), true, 80_000, 20_000, false);
    assert_eq!(lossy(&mut c, step, &mut canvas, &b, &mut id, 3), Some((Route::Full as u8, false)));
    assert_eq!(c.canvas.blurred, c.canvas.qp.len());
    assert!(c.refine_due(20_000).is_some_and(|due| due <= REFINE_AFTER_US));
    // Plain video: its next picture leaves nothing blurred.
    c.chooser.mode = Mode::Plain;
    let step = c.plan(Some(b.view()), a.view(), false, 80_000, 30_000, false);
    let Step::Encode(job) = step else { panic!("a plain picture") };
    assert!(job.estimate && !job.key);
    c.finish(job, &[0, 0, 0, 1, 2], false).unwrap();
    c.commit(id + 1);
    assert_eq!(c.refine_due(30_000), None);
    assert_eq!(c.refine(a.view(), 80_000, 5_000_000, false), Step::Still);
}
