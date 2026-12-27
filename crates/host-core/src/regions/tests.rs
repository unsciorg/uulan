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

    fn view(&self) -> BiPlanar<'_> {
        BiPlanar::new(&self.y, W, &self.uv, W, W as u16, H as u16, false).unwrap()
    }
}

/// A coder sending region updates whatever they cost (plain pictures believed to cost more than
/// anything): for the tests of the updates themselves.
fn regions_coder() -> RegionCoder {
    let mut c = RegionCoder::new(W as u16, H as u16, true);
    c.chooser.mode = Mode::Regions;
    c.chooser.plain = Some(Plain { rate: 1 << 32, then: 0, cost: ATLAS_COST_START, every: 1000 });
    c.chooser.next[Mode::Plain as usize] = u64::MAX;
    c
}

/// What the platform does for a job with an atlas.
fn pack(c: &RegionCoder, job: &Job, cur: BiPlanar, y: &mut [u8], ys: usize, uv: &mut [u8], uvs: usize) -> bool {
    c.part(job, false).and_then(|plan| regions::pack(&plan, cur, regions::Planes { y, ys, uv, uvs })).is_some()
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
    assert!(pack(&c, &job, b.view(), &mut y, aw, &mut uv, aw));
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

fn next_region(c: &mut RegionCoder, prev: &Image, cur: &Image, now: u64, prior: Option<&Job>) -> Job {
    assert_eq!(c.begin(true, false, 80_000, now, prior.is_some_and(|j| !j.region())), None);
    let plan = analyze(true, true, prev.view(), cur.view());
    encode(c.decide_after(plan, cur.view(), 80_000, now, prior))
}

#[test]
fn two_atlases_one_idr_and_only_committed_bases() {
    let a = Image::new();
    let mut b = Image::new();
    b.noise(64, 64, 400, 300, 17);
    let mut d = Image::new();
    d.noise(64, 64, 400, 300, 18);
    let mut c = started(&a);
    let first = next_region(&mut c, &a, &b, 10_000, None);
    let second = next_region(&mut c, &b, &d, 20_000, Some(&first));
    assert!(first.atlas.is_some() && first.key);
    assert_eq!((second.atlas, second.key), (first.atlas, false));
    assert_eq!(c.base, Some(1));
    assert_eq!(c.refine(b.view(), 80_000, 500_000, true), Step::Wait);
    for (i, job) in [first, second].into_iter().enumerate() {
        let id = i as u32 + 2;
        let p = c.finish(job, &[0, 0, 1, 5], i == 0).unwrap();
        let update = regions::Update::decode(&p.data, (W as u32, H as u32), id).unwrap();
        assert_eq!(update.intra, i == 0);
        c.sent();
        assert_eq!(c.canvas.changed[8 * c.canvas.cols + 8], (i as u32 + 1) * 10);
        c.commit(id);
    }
}

#[test]
fn two_tracks_commit_as_one_and_share_the_provisional_base() {
    let a = Image::new();
    let mut b = Image::new();
    let mut d = Image::new();
    b.noise(64, 64, 1280, 800, 17);
    d.noise(64, 64, 1280, 800, 18);
    let single = next_region(&mut started(&a), &a, &b, 10_000, None);
    assert_eq!(single.atlas, Some((1536, 1024)));
    assert!(single.second.is_none());
    let mut c = started(&a).with_dual_atlas(true);
    let first = next_region(&mut c, &a, &b, 10_000, None);
    let second = next_region(&mut c, &b, &d, 20_000, Some(&first));
    assert_eq!(first.atlas, Some((1024, 768)));
    let other = first.second.as_ref().unwrap();
    assert_eq!(other.size, (768, 512));
    assert!(first.key && other.key);
    assert!(!second.key && !second.second.as_ref().unwrap().key);
    assert_eq!(c.base, Some(1));
    for (i, job) in [first, second].into_iter().enumerate() {
        let id = i as u32 + 2;
        let key = i == 0;
        let au = [0, 0, 1, 38, 1];
        let extra = [0, 0, 0, 1, 38, 1];
        let p = c.finish_parts(job, &au, key, Some((&extra, key))).unwrap();
        let update = regions::Update::decode(&p.data, (W as u32, H as u32), id).unwrap();
        let tail = update.second.unwrap();
        assert!(update.plan.copies.len() <= 10);
        assert_eq!((update.intra, tail.intra), (key, key));
        assert_eq!((update.data, tail.data), (au.as_slice(), extra.as_slice()));
        c.sent();
        assert_eq!(c.canvas.changed[8 * c.canvas.cols + 8], (i as u32 + 1) * 10);
        assert_eq!(c.canvas.changed[107 * c.canvas.cols + 167], (i as u32 + 1) * 10);
        c.commit(id);
    }
}

#[test]
fn paired_track_failure_never_commits_half_a_picture() {
    let a = Image::new();
    let mut b = Image::new();
    b.noise(64, 64, 1280, 800, 17);
    let mut c = started(&a).with_dual_atlas(true);
    let first = next_region(&mut c, &a, &b, 10_000, None);
    let au = [0, 0, 1, 38, 1];
    assert!(c.finish_parts(first, &au, true, Some((&au, false))).is_none());
    assert!(c.tracks.is_empty());
    assert_eq!(c.base, Some(1));
    let mut retry = next_region(&mut c, &a, &b, 20_000, None);
    assert!(retry.key && retry.second.as_ref().unwrap().key);
    c.unavailable(&mut retry, 20_000);
    assert!(retry.second.is_none() && retry.atlas.is_none());
    let p = c.finish(retry, &au, false).unwrap();
    let update = regions::Update::decode(&p.data, (W as u32, H as u32), 2).unwrap();
    assert_eq!(update.plan.route, Route::Masked);
    assert!(update.plan.copies.iter().all(|m| (m.src_x, m.src_y) == (m.dst.x, m.dst.y)));
    assert_eq!(pixels(&update.plan), 1280 * 800);
}

#[test]
fn ready_packet_waits_for_its_base_even_across_id_wrap() {
    let a = Image::new();
    let mut b = Image::new();
    b.noise(64, 64, 400, 300, 17);
    let mut d = Image { y: b.y.clone(), uv: b.uv.clone() };
    d.noise(64, 64, 8, 8, 19);
    let mut c = started(&a);
    c.commit(u32::MAX);
    let first = next_region(&mut c, &a, &b, 10_000, None);
    let second = next_region(&mut c, &b, &d, 20_000, Some(&first));
    assert!(second.ready());
    assert_eq!(c.take_stats().packets[Route::Inline as usize], 0);
    let p = c.finish(first, &[0, 0, 1, 5], true).unwrap();
    assert!(regions::Update::decode(&p.data, (W as u32, H as u32), 0).is_some());
    c.commit(0);
    let p = c.finish(second, &[], false).unwrap();
    assert!(regions::Update::decode(&p.data, (W as u32, H as u32), 1).is_some());
    assert_eq!(c.take_stats().packets[Route::Inline as usize], 1);
    c.sent();
    assert_eq!(c.canvas.qp[8 * c.canvas.cols + 8], 0);
}

#[test]
fn a_callback_during_comparison_uses_the_newly_committed_base() {
    let a = Image::new();
    let mut b = Image::new();
    b.noise(64, 64, 400, 300, 17);
    let mut d = Image { y: b.y.clone(), uv: b.uv.clone() };
    d.noise(640, 320, 8, 8, 18);
    let mut c = started(&a);
    let first = next_region(&mut c, &a, &b, 10_000, None);
    assert_eq!(c.begin(true, false, 80_000, 20_000, false), None);
    let plan = analyze(true, true, b.view(), d.view());
    c.finish(first, &[0, 0, 1, 5], true).unwrap();
    c.commit(2);
    let Step::Packet(bytes) = c.decide_after(plan, d.view(), 80_000, 20_000, None) else { panic!("expected inline") };
    let update = regions::Update::decode(&bytes, (W as u32, H as u32), 3).unwrap();
    assert_eq!(update.plan.route, Route::Inline);
}

#[test]
fn lost_atlas_discards_dependent_picture_and_restarts_full() {
    let a = Image::new();
    let mut b = Image::new();
    b.noise(64, 64, 400, 300, 17);
    let mut d = Image::new();
    d.noise(64, 64, 1024, 700, 19);
    let mut c = started(&a);
    let first = next_region(&mut c, &a, &b, 10_000, None);
    let second = next_region(&mut c, &b, &d, 20_000, Some(&first));
    assert_ne!(first.atlas, second.atlas);
    assert!(c.finish(first, &[0, 0, 1, 5], false).is_none());
    assert!(c.finish(second, &[0, 0, 1, 5], true).is_none());
    assert_eq!(c.base, Some(1));
    c.reset();
    assert!(c.tracks.is_empty());
    let recovery = encode(c.plan(Some(b.view()), d.view(), false, 80_000, 30_000, false));
    assert!(recovery.key && !recovery.region());
    c.finish(recovery, &[0, 0, 1, 5], true).unwrap();
    c.commit(2);
    let resumed = next_region(&mut c, &d, &b, 40_000, None);
    assert!(resumed.atlas.is_some() && resumed.key);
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
    assert!(pack(&c, &job, small.view(), &mut y, aw, &mut uv, aw));
    let p = c.finish(job, &[0, 0, 0, 1, 9], false).unwrap();
    let update = regions::Update::decode(&p.data, (W as u32, H as u32), 2).unwrap();
    assert_eq!(update.plan.dimensions(W as u16, H as u16), Some(ms));
}

/// The viewer's side, lossless: moves from the canvas before, copies from the atlas (or the
/// full picture, or the inline row).
fn apply(canvas: &mut Image, data: &[u8], id: u32, atlas: Option<(&[u8], &[u8], usize)>, full: &Image) {
    let u = regions::Update::decode(data, (W as u32, H as u32), id).unwrap_or_else(|| panic!("a valid packet: id {id} header {:?} len {}", &data[..18.min(data.len())], data.len()));
    let before = Image { y: canvas.y.clone(), uv: canvas.uv.clone() };
    let inline = (u.plan.route == Route::Inline).then(|| regions::unpack_inline(u.data, W as u16, H as u16, false).unwrap().0);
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
                    assert!(pack(&c, &job, cur.view(), &mut y, aw, &mut uv, aw));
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
fn the_atlas_qp_is_fixed_whatever_the_rate() {
    // 60 KB every 50 ms (9.6 Mbit/s) against an 8 Mbit/s stream: no blurrier for it. (Raised to fit,
    // each piece of an atlas came out a level or more off on its own on dark backgrounds: a mosaic.)
    let mut c = regions_coder();
    let a = Image::new();
    let job = encode(c.plan(None, a.view(), false, 8_000, 0, false));
    c.finish(job, &[0; 10], true).unwrap();
    c.commit(1);
    let mut b = Image::new();
    b.noise(0, 0, 300, 200, 1);
    let mut now = 0;
    for _ in 0..50 {
        now += 50_000;
        let job = encode(c.plan(Some(a.view()), b.view(), false, 8_000, now, false));
        assert!(job.atlas.is_some() && job.qp == ATLAS_QP);
        let key = job.key;
        c.finish(job, &vec![0; 60_000], key).unwrap();
    }
    // The full-size encoder keeps its rate control.
    let job = encode(c.plan(Some(a.view()), b.view(), true, 8_000, now, false));
    assert_eq!((job.atlas, job.qp), (None, 0));
}

/// What an atlas picture costs at `qp` against [`ATLAS_QP`]: half every 6 steps.
fn at_qp(qp: u8) -> f64 {
    2f64.powf((ATLAS_QP as f64 - qp as f64) / 6.0)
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
/// picture costs `atlas` bytes per 1000 changed pixels at ATLAS_QP, a whole capture `plain` bytes, times the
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
                    assert!(pack(&self.c, &job, cur.view(), &mut y, aw, &mut uv, aw));
                    let size = ((job.pixels * atlas / 1000) as f64 * at_qp(job.qp)) as usize;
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
    // What an atlas picture costs here is several times the first guess: region updates are tried
    // once, shortly...
    let alone = sim.run(900, |t| scene.video(t), 300, 20_000);
    assert_eq!(sim.c.mode(), Mode::Plain);
    assert!(sim.regions <= 70 && sim.bytes * 10 <= alone * 11, "{}: {} vs {alone}", sim.regions, sim.bytes);
    // ...and never again: exactly what plain video alone sends.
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
    // And the video again: plain pictures as soon as it has cost far more than those did.
    alone += sim.run(90, |t| scene.video(t), 300, 20_000);
    bytes += sim.bytes;
    assert_eq!(sim.c.mode(), Mode::Plain);
    assert!(bytes < alone, "{bytes} vs {alone} plain alone");
}

#[test]
fn about_the_same_cost_switches_little() {
    // Region updates of the dragged window cost about 6.4 KB a picture: plain pictures a little
    // more or less. Whichever is used, little more than plain video alone.
    let scene = Scene::new();
    for plain in [6_000, 6_500, 7_000] {
        let mut sim = Sim::new();
        let (mut alone, mut bytes) = (0, 0);
        for _ in 0..3 {
            alone += sim.run(300, |t| scene.drag(t), 300, plain);
            bytes += sim.bytes;
        }
        assert!(bytes * 100 < alone * 110, "plain {plain}: {bytes} vs {alone} plain alone");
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
    sim.run(90, |t| scene.video(t), 300, 20_000);
    assert_eq!(sim.c.mode(), Mode::Plain);
}

#[test]
fn a_try_spoilt_by_a_burst_is_repeated() {
    // A dragged window; the first try of region updates meets pictures that are all new, which says
    // little about the dragged window: whether it loses or not, region updates are back within 15 s.
    let scene = Scene::new();
    let mut sim = Sim::new();
    let mut n = 0;
    while sim.c.mode() == Mode::Plain {
        sim.run(1, |t| scene.drag(t), 200, 6_000);
        n += 1;
        assert!(n < 60, "no try");
    }
    sim.run(20, |t| scene.video(t), 200, 6_000);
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
                    assert!(pack(&c, &job, cur.view(), &mut y, aw, &mut uv, aw));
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

#[test]
fn a_short_drag_from_a_settled_canvas_repairs_both_planes() {
    // After a pause the viewer starts with a sharp canvas. A single move can
    // copy a different dithering pattern, even without a new atlas picture.
    let a = Image { y: vec![43; W * H], uv: vec![128; W * H / 2] };
    let mut b = Image { y: a.y.clone(), uv: a.uv.clone() };
    for row in (64..192).step_by(4) {
        for x in (96..352).step_by(4) {
            b.y[row * W + x] += 1;
            b.uv[(row / 2) * W + x] -= 1;
            b.uv[(row / 2) * W + x + 1] += 1;
        }
    }
    let mut c = regions_coder();
    let mut id = 1;
    c.full_key = false;
    c.commit(id);
    let plan = Plan {
        route: Route::Moves, tier: Some(0), near: true, packed_444: false, copies: vec![],
        moves: vec![regions::Move { src_x: 64, src_y: 32, dst: Rect { x: 96, y: 64, w: 256, h: 128 } }],
    };
    let mut canvas = a;
    let step = c.decide(Some(plan), b.view(), 80_000, 10_000);
    assert_eq!(lossy(&mut c, step, &mut canvas, &b, &mut id, 0), Some((Route::Moves as u8, false)));
    assert!(canvas.y != b.y && canvas.uv != b.uv);
    assert!(c.refine_due(10_000).is_some());
    assert_eq!(c_refine(&mut c, &b, 100_000), Step::Still);
    let step = c_refine(&mut c, &b, 250_000);
    lossy(&mut c, step, &mut canvas, &b, &mut id, 0);
    assert!(canvas.y == b.y && canvas.uv == b.uv);
    assert_eq!(c.refine_due(250_000), None);
}

#[test]
fn overlapping_plans_keep_their_own_motion_accuracy() {
    let a = Image::new();
    let mut c = started(&a);
    c.canvas.clear();
    let plan = |near, x| Plan {
        route: Route::Moves, tier: Some(0), near, packed_444: false, copies: vec![],
        moves: vec![regions::Move { src_x: 0, src_y: 0, dst: Rect { x, y: 0, w: 32, h: 32 } }],
    };
    // A ready packet can wait behind an atlas job. Its inexact move must
    // not change the quality of the earlier job's exact move.
    let mut first = plan(false, 64);
    first.route = Route::Atlas;
    first.tier = Some(2);
    first.copies.push(regions::Move { src_x: 0, src_y: 0, dst: Rect { x: 256, y: 64, w: 256, h: 128 } });
    let first = encode(c.decide(Some(first), a.view(), 80_000, 10_000));
    let second = encode(c.decide_after(Some(plan(true, 128)), a.view(), 80_000, 20_000, Some(&first)));
    assert!(second.ready());
    c.finish(first, &[0, 0, 1, 5], true).unwrap();
    c.commit(2);
    c.finish(second, &[], false).unwrap();
    c.commit(3);
    c.sent();
    assert_eq!(c.canvas.qp[64 / 8], 0);
    assert!(c.canvas.qp[128 / 8] > REFINE_QP);
}

#[test]
fn a_dithered_window_is_exact_again_once_it_stands_still() {
    // Dragged 60 steps, dithered by the place on the screen: moved all the same, nearly right, and
    // sent again when it stands still.
    let frame = |t: usize| {
        let mut img = Image::new();
        let x = 40 + 4 * t;
        img.noise(x, 200, 300, 200, 7);
        for (i, v) in img.y.iter_mut().enumerate() {
            if (x..x + 300).contains(&(i % W)) && (200..400).contains(&(i / W)) && i.wrapping_mul(0x9e3779b1) >> 7 & 15 == 0 {
                *v = v.saturating_add(1);
            }
        }
        img
    };
    let mut c = regions_coder();
    let mut canvas = Image { y: vec![0; W * H], uv: vec![0; W * H / 2] };
    let (mut id, mut now, mut prev, mut pixels) = (0, 0, None::<Image>, 0);
    for t in 0..60 {
        let cur = frame(t);
        now = t as u64 * 8_333;
        let step = c.plan(prev.as_ref().map(|p| p.view()), cur.view(), false, 80_000, now, false);
        if let (Step::Encode(job), true) = (&step, t > 0) {
            pixels += job.pixels;
        }
        lossy(&mut c, step, &mut canvas, &cur, &mut id, 0);
        assert!(canvas.y.iter().zip(&cur.y).all(|(a, b)| a.abs_diff(*b) <= 3), "step {t}");
        prev = Some(cur);
    }
    let cur = prev.unwrap();
    assert!(canvas.y != cur.y, "nothing was moved inexactly");
    assert!(pixels < 59 * 300 * 200 / 2, "{pixels} pixels sent");
    let mut rounds = 0;
    while let Some(due) = c.refine_due(now) {
        now += due;
        let step = c_refine(&mut c, &cur, now);
        lossy(&mut c, step, &mut canvas, &cur, &mut id, 0);
        rounds += 1;
        assert!(rounds < 50, "refinement never ends");
    }
    assert!(canvas.y == cur.y && canvas.uv == cur.uv, "exact once it stands still");
}

fn c_refine(c: &mut RegionCoder, cur: &Image, now: u64) -> Step {
    c.refine(cur.view(), 80_000, now, false)
}

#[test]
fn refinement_waits_its_share_of_the_rate() {
    // A big blurred area on a slow stream: a picture at a time, as far apart as the share of the
    // rate needs to carry them: three quarters once the screen stands still, and while something
    // large moves elsewhere what it leaves, keeping twice what it takes (here 15% and 40% of the
    // rate), but a quarter at least. Soon in any case.
    for (still, others, share) in [(true, 0, 75), (false, 15, 70), (false, 40, 25)] {
        let first_at = 160_000;
        let a = Image::new();
        let mut b = Image::new();
        b.noise(0, 0, 1200, 800, 5);
        let mut c = regions_coder();
        let mut canvas = Image { y: vec![0; W * H], uv: vec![0; W * H / 2] };
        let mut id = 0;
        let kbps = 8_000;
        let step = c.plan(None, a.view(), false, kbps, 0, false);
        lossy(&mut c, step, &mut canvas, &a, &mut id, 3);
        c.sent();
        c.canvas.clear(); // only the change to refine here
        let step = c.plan(Some(a.view()), b.view(), false, kbps, 10_000, false);
        assert_eq!(lossy(&mut c, step, &mut canvas, &b, &mut id, 3), Some((Route::Atlas as u8, false)));
        // Not before it has been still for a while.
        assert_eq!(c.refine(b.view(), kbps, 150_000, false), Step::Still);
        assert_eq!(c.refine_due(150_000), Some(10_000));
        let mut now = 150_000;
        let mut sent = Vec::new();
        let mut qps = Vec::new();
        while let Some(due) = c.refine_due(now) {
            now += due;
            if !still {
                c.canvas.moved = now;
                let before = kbps as u64 * others / 100 * RATE_WINDOW_US / 8_000;
                c.canvas.others = Rate { start: now, bytes: 0, before };
            }
            let Step::Encode(job) = c.refine(b.view(), kbps, now, false) else {
                assert!(sent.is_empty() && !still, "nothing at {now}");
                continue;
            };
            let blocks = job.pixels / 64;
            qps.push(job.qp);
            // Each picture's bytes: 0.6 per pixel (as text).
            let mut au = vec![1u8; (job.pixels * 600 / 1000) as usize];
            au[..4].copy_from_slice(&[0, 0, 0, 1]);
            let key = job.key;
            c.chooser.win = Some(Window::at(now));
            let p = c.finish(job, &au, key).unwrap();
            // What a motion left is no reason for whole pictures.
            assert_eq!(c.chooser.win.as_ref().unwrap().bytes, 0);
            id += 1;
            c.commit(id);
            sent.push((now, blocks, p.data.len()));
            assert!(sent.len() < 100);
        }
        assert!(sent.len() >= 5 && sent[0].0 == first_at, "{sent:?}");
        // No picture takes more than the next capture can wait for.
        assert!(sent.iter().all(|s| s.2 < kbps as usize * 1000 / 8 / 50), "{sent:?}");
        // Over the whole refinement: about that share of the rate.
        let (first, last) = (sent[0], sent[sent.len() - 1]);
        let bytes: usize = sent[..sent.len() - 1].iter().map(|s| s.2).sum();
        let kbit_s = bytes as u64 * 8_000 / (last.0 - first.0);
        let part = kbit_s * 100 / kbps as u64;
        assert!((share * 8 / 10..=share * 12 / 10).contains(&part), "{kbit_s} kbit/s: {sent:?}");
        c.sent();
        assert_eq!(c.canvas.blurred, 0);
        assert!(qps.iter().all(|&qp| qp == REFINE_QP), "{qps:?}");
    }
}

#[test]
fn what_a_motion_left_is_sent_again_at_refine_qp() {
    // A window dragged over a large part of the screen, then let go: what the atlas pictures left
    // goes straight to REFINE_QP, all of it within half a second.
    let (first, sharp, qps) = refined_after(1000, 600);
    assert!(qps.iter().all(|&qp| qp == REFINE_QP), "{qps:?}");
    assert!(sharp - first <= 500_000, "{} ms", (sharp - first) / 1000);
}

#[test]
fn what_whole_pictures_left_goes_straight_to_refine_qp() {
    // Too large a change for an atlas: masked pictures, at the rate control's QP. Sent again at a QP
    // in between first, block by block, it came out a level or two off from one block to the next
    // (squares all over a dark background) for most of a second. Straight at REFINE_QP, all of it is
    // sharp sooner (in 0.52 s, not 0.68).
    let (first, sharp, qps) = refined_after(1600, 1000);
    assert!(qps.iter().all(|&qp| qp == REFINE_QP), "{qps:?}");
    assert!(sharp - first <= 550_000, "{} ms", (sharp - first) / 1000);
}

/// A `w`×`h` change on a still screen at 20 Mbit/s, then refined to the end: when the first
/// refinement went and when nothing was left above REFINE_QP (µs), and the refinements' QPs.
fn refined_after(w: usize, h: usize) -> (u64, u64, Vec<u8>) {
    let a = Image::new();
    let mut b = Image::new();
    b.noise(0, 0, w, h, 5);
    let mut c = regions_coder();
    let mut canvas = Image { y: vec![0; W * H], uv: vec![0; W * H / 2] };
    let mut id = 0;
    let kbps = 20_000;
    let step = c.plan(None, a.view(), false, kbps, 0, false);
    lossy(&mut c, step, &mut canvas, &a, &mut id, 3);
    c.sent();
    c.canvas.clear();
    let step = c.plan(Some(a.view()), b.view(), false, kbps, 10_000, false);
    lossy(&mut c, step, &mut canvas, &b, &mut id, 3);
    c.sent();
    assert!(c.canvas.large() && c.refine_rough());
    let (mut now, mut first, mut qps) = (10_000, None, Vec::new());
    while let Some(due) = c.refine_due(now) {
        now += due;
        match c.refine(b.view(), kbps, now, false) {
            Step::Encode(job) => {
                // Bytes per pixel: 0.6 (as text).
                let mut au = vec![1u8; (job.pixels * 600 / 1000) as usize];
                au[..4].copy_from_slice(&[0, 0, 0, 1]);
                let key = job.key;
                qps.push(job.qp);
                c.finish(job, &au, key).unwrap();
            }
            Step::Packet(_) => {}
            _ => continue,
        }
        first.get_or_insert(now);
        id += 1;
        c.commit(id);
        c.sent();
        assert!(now < 10_000_000);
    }
    assert_eq!(c.canvas.blurred, 0);
    (first.unwrap(), now, qps)
}

#[test]
fn an_animation_holds_back_nothing_a_drag_left() {
    // A drag let go, while text comes in somewhere and a flat patch blinks elsewhere (144 times a
    // second, for good): all else is sharp soon all the same. What keeps changing is no part of
    // the motion: refinement doesn't wait for it.
    refined_beside(Rect { x: 1600, y: 1008, w: 128, h: 64 }, false, 500);
}

#[test]
fn a_window_scrolling_on_holds_back_nothing_a_drag_left() {
    // The same beside a large change that goes on (a window scrolling, more than a 64th of the
    // screen with each capture), on a slow stream, the pictures as large as text's: what stands
    // still is sent again as soon, with what the motion leaves of the rate. (It took 1.4 s while all
    // waited for the screen to stand still, then went at a quarter of the rate.)
    let window = Rect { x: 1300, y: 1008, w: 600, h: 64 };
    refined_beside(window, true, 1000);
    // Pictures that cost next to nothing (flat blocks): sent again at once, not as small refinements
    // are.
    refined_beside(window, false, 300);
}

/// A drag let go while `text` changes with each capture (and a flat patch blinks): all else is
/// sharp within `ms`. `text_cost`: refinement's pictures as large as text's (else next to nothing).
fn refined_beside(text: Rect, text_cost: bool, ms: u64) {
    let mut a = Image::new();
    a.noise(0, 0, 1600, 1000, 5);
    let mut b = Image::new();
    b.noise(0, 0, 800, 1000, 6);
    // (Too large to go inline: atlas pictures.)
    let patch = Rect { x: 900, y: 1008, w: 256, h: 64 };
    let frame = |n: u32| {
        let mut img = Image { y: b.y.clone(), uv: b.uv.clone() };
        img.noise(text.x as usize, text.y as usize, text.w as usize, text.h as usize, 100 + n);
        // Smooth: a dithered shade, lighter and darker by turns.
        for row in patch.y as usize..(patch.y + patch.h) as usize {
            for x in patch.x as usize..(patch.x + patch.w) as usize {
                img.y[row * W + x] = (if n % 2 == 0 { 100 } else { 120 } + (x + row + n as usize) % 3) as u8;
            }
        }
        img
    };
    let mut c = regions_coder();
    let mut canvas = Image { y: vec![0; W * H], uv: vec![0; W * H / 2] };
    let mut id = 0;
    let kbps = 20_000;
    let step = c.plan(None, a.view(), false, kbps, 0, false);
    lossy(&mut c, step, &mut canvas, &a, &mut id, 3);
    c.sent();
    c.canvas.clear();
    let step = match c.begin_paced(true, false, kbps, 144, 1, true, 10_000, false) {
        Some(step) => step,
        None => c.decide(analyze(true, c.near(), a.view(), b.view()), b.view(), kbps, 10_000),
    };
    lossy(&mut c, step, &mut canvas, &b, &mut id, 3);
    c.sent();
    // Blocks with nothing of the animation in them still blurred.
    let near = |r: Rect, x: usize, y: usize| x + 16 > r.x as usize && x < (r.x + r.w) as usize + 8 && y + 16 > r.y as usize && y < (r.y + r.h) as usize + 8;
    let blurred = |c: &RegionCoder| {
        let cols = W.div_ceil(8);
        (0..c.canvas.qp.len())
            .filter(|&i| c.canvas.qp[i] > REFINE_QP)
            .filter(|&i| !near(text, i % cols * 8, i / cols * 8) && !near(patch, i % cols * 8, i / cols * 8))
            .count()
    };
    let (mut now, mut n, mut prev) = (10_000, 0, Image { y: b.y.clone(), uv: b.uv.clone() });
    while blurred(&c) > 0 {
        assert!(now < ms * 1000, "{} blocks still blurred after {} ms", blurred(&c), now / 1000);
        let next = now + 7_000;
        while let Some(due) = c.refine_due(now).filter(|&due| now + due < next) {
            now += due;
            let Step::Encode(job) = c.refine(prev.view(), kbps, now, false) else { continue };
            // 0.6 bytes per pixel (as text), or next to nothing.
            let per_mille = if text_cost { 600 } else { 20 };
            let mut au = vec![1u8; (job.pixels * per_mille / 1000) as usize];
            au[..4].copy_from_slice(&[0, 0, 0, 1]);
            let key = job.key;
            c.finish(job, &au, key).unwrap();
            id += 1;
            c.commit(id);
            c.sent();
        }
        (now, n) = (next, n + 1);
        let cur = frame(n);
        let step = c.plan(Some(prev.view()), cur.view(), false, kbps, now, false);
        lossy(&mut c, step, &mut canvas, &cur, &mut id, 3);
        c.sent();
        prev = cur;
    }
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
    // All of it blurred: what is sent again first is in a hurry.
    c.sent();
    assert!(c.refine_rough());
    c.canvas.clear();
    let step = c.plan(Some(a.view()), b.view(), false, 80_000, 10_000, false);
    lossy(&mut c, step, &mut canvas, &b, &mut id, 3);
    assert!(c.refine_due(10_000).is_some());
    // A small change: not.
    assert!(!c.refine_rough());
    // A keyframe request: the IDR replaces the canvas, all of it blurred.
    let step = c.plan(Some(a.view()), b.view(), true, 80_000, 20_000, false);
    assert_eq!(lossy(&mut c, step, &mut canvas, &b, &mut id, 3), Some((Route::Full as u8, false)));
    c.sent();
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

#[test]
fn plain_pictures_in_time_give_way_to_region_updates_of_about_the_same_cost() {
    // Plain hits 100 fps (or encodes every frame of slow 25 fps content on a 144 Hz screen). Local
    // changes are with the viewer sooner as region updates where they cost about the same; at twice
    // the cost not (only a blurrier QP made that fit: a mosaic on dark backgrounds), nor if most of
    // the screen changes.
    for (region, local, mode) in [(14_000, true, Mode::Regions), (40_000, true, Mode::Plain), (40_000, false, Mode::Plain)] {
        for (target, step, n) in [(100, 10_000, 60), (144, 40_000, 25)] {
            let mut c = Chooser { target_fps: target, ..Chooser::new() };
            for i in 0..n {
                let now = i * step;
                c.tick(now, true);
                if c.mode == Mode::Regions {
                    break;
                }
                c.note_offered(1);
                c.count(20_000, false, now);
                c.estimated(region, !local, local);
            }
            assert_eq!(c.mode, mode, "{region} bytes, local {local}, {target} fps");
        }
    }
}

#[test]
fn a_drag_leaves_a_throttled_full_encoder_whatever_region_updates_cost() {
    // The controller already throttled captures to 90 fps: none are missed
    // now, but each whole picture still costs about 11 ms to encode. What region updates cost
    // against the session's rate doesn't matter in a drag (432 Mbit/s of 80).
    for (motion, local, cost, expected) in [
        (true, true, 60_000, Mode::Regions),
        (false, true, 60_000, Mode::Plain),
        (true, false, 60_000, Mode::Plain),
        (true, true, 600_000, Mode::Regions),
    ] {
        let mut c = Chooser { target_fps: 90, interacting: motion, motion: Some((0, NOTCH_US)), kbps: 80_000, ..Chooser::new() };
        for i in 0..60 {
            let now = i * 11_111;
            c.tick(now, true);
            if c.mode == Mode::Regions {
                assert!(now < 200_000);
                break;
            }
            c.note_offered(1);
            c.count(20_000, false, now);
            c.estimated(cost, !local, local);
        }
        assert_eq!(c.mode, expected, "motion {motion}, local {local}, cost {cost}");
    }
}

#[test]
fn defer_a_full_size_probe_during_drag_but_give_way_where_region_updates_are_no_faster() {
    // Far less changes than when plain pictures were measured: at rest that is worth a look.
    for (motion, bytes, wide, expected) in [
        (false, 16_000, false, Mode::Plain),
        (true, 16_000, false, Mode::Regions),
        // Five times the session's rate: whole pictures would fall behind, and cost a lot too.
        (true, 400_000, false, Mode::Regions),
        // Whole pictures where region updates are no faster.
        (true, 100_000, true, Mode::Plain),
    ] {
        let mut c = Chooser {
            mode: Mode::Regions, target_fps: 144, interacting: motion, kbps: 80_000,
            plain: Some(Plain { rate: 20_000, then: 60_000, cost: ATLAS_COST_START, every: 1000 }),
            ..Chooser::new()
        };
        for i in 0..=50 {
            let now = i * 10_000;
            c.tick(now, true);
            if c.mode == Mode::Plain { break }
            c.count(bytes, false, now);
            c.expected(bytes, wide);
        }
        assert_eq!(c.mode, expected, "motion {motion}, bytes {bytes}, wide {wide}");
    }
}

#[test]
fn a_drag_is_not_held_to_what_slow_whole_pictures_cost() {
    // Whole pictures took 5 Mbit/s. The first atlas pictures are large (keys), those after them
    // 22 KB: 25 Mbit/s of the session's 80.
    for (motion, expected) in [(false, Mode::Plain), (true, Mode::Regions)] {
        let mut c = Chooser { target_fps: 144, kbps: 80_000, ..Chooser::new() };
        c.interact(motion, 0);
        c.measured(5_000, Some(5_000), 1000);
        c.start(5_000, 0);
        let mut now = 0;
        let mut send = |c: &mut Chooser, bytes: u64| {
            now += 6_944;
            c.tick(now, true);
            if c.mode == Mode::Regions {
                c.count(bytes, false, now);
                c.expected(bytes, false);
            }
        };
        for i in 0..300 {
            send(&mut c, if i < 2 { 250_000 } else { 22_000 });
        }
        assert_eq!(c.mode, expected, "motion {motion}");
        // Let go: what the drag took isn't held against the small changes after it.
        c.interact(false, 3_000_000);
        for _ in 0..200 {
            send(&mut c, 500);
        }
        assert_eq!(c.mode, expected, "motion {motion}, after it");
    }
}

#[test]
fn what_lost_at_rest_is_tried_in_a_drag() {
    for (motion, expected) in [(false, Mode::Plain), (true, Mode::Regions)] {
        let mut c = Chooser { target_fps: 144, kbps: 80_000, ..Chooser::new() };
        // Sending small changes again sharp cost more than whole pictures.
        c.switch(Mode::Plain, Some(6_000), 0);
        c.judge(Mode::Plain, Mode::Regions, false, 600_000);
        c.k[0] = 2_900;
        let mut now = 700_000;
        while now < 950_000 {
            c.interact(motion, now);
            c.tick(now, true);
            c.note_offered(3);
            c.count(20_000, false, now);
            c.estimated(40_000, false, true);
            now += 10_400;
        }
        assert_eq!(c.mode, expected, "motion {motion}");
    }
}

/// 120 captures a second while `change` gives what one costs (region updates, plain pictures), with
/// remote input while `moving`. How often the mode changed, and what was sent in the
/// last second (kbit/s).
fn session(c: &mut RegionCoder, kbps: u32, until: u64, moving: impl Fn(u64) -> bool, change: impl Fn(u64) -> Option<(u64, u64)>) -> (u32, u64) {
    session_on(c, kbps, None, until, moving, change)
}

/// [`session`] over a link that carries `link` kbit/s, if any (otherwise one that carries
/// everything): the encoder holds captures while more than 25 ms waits to be sent, as the platform's
/// does, and the next picture brings them all.
fn session_on(
    c: &mut RegionCoder,
    kbps: u32,
    link: Option<u64>,
    until: u64,
    moving: impl Fn(u64) -> bool,
    change: impl Fn(u64) -> Option<(u64, u64)>,
) -> (u32, u64) {
    (c.base, c.full_key) = (Some(1), false);
    let (mut switches, mut sent) = (0, 0);
    let (mut queued, mut at, mut held) = (0u64, 0u64, 0u32);
    for now in (0..until).step_by(8_333) {
        let Some((region, plain)) = change(now) else { continue };
        let mode = c.mode();
        if let Some(link) = link {
            queued = queued.saturating_sub(link * now.saturating_sub(std::mem::replace(&mut at, now)) / 8_000);
            if queued * 8_000 / link > 25_000 {
                held += 1;
                continue;
            }
        }
        c.begin_paced(true, false, kbps, 120, std::mem::take(&mut held) + 1, moving(now), now, false);
        switches += (c.mode() != mode) as u32;
        let bytes = match c.mode() {
            Mode::Regions => {
                c.count_update(region as usize, region as usize, 0, now);
                region
            }
            Mode::Plain => {
                c.count(plain as usize, false, now);
                c.chooser.estimated(region, false, true);
                plain
            }
        };
        queued += bytes;
        sent += if now + 1_000_000 >= until { bytes * 8 / 1000 } else { 0 };
    }
    (switches, sent)
}

#[test]
fn a_slow_wheel_does_not_go_back_and_forth() {
    // A notch now and then, the page moving for 250 ms after it. Whole pictures cost an eighth.
    for (every, video) in [(300_000, false), (600_000, false), (900_000, true), (1_500_000, false), (1_500_000, true), (5_000_000, true)] {
        let mut c = RegionCoder::new(3840, 2160, true);
        let (switches, _) = session(
            &mut c,
            80_000,
            30_000_000,
            |now| now % every < 120_000,
            |now| if now % every < 250_000 { Some((80_000, 10_000)) } else { video.then_some((60_000, 10_000)) },
        );
        assert!(switches <= 1, "a notch every {every} us, video {video}: {switches} switches");
    }
}

#[test]
fn a_drag_gets_region_updates_again_each_time() {
    // Two seconds of dragging, two of a small animation that is cheaper as whole pictures.
    let mut c = RegionCoder::new(3840, 2160, true);
    let drag = |now: u64| now % 4_000_000 < 2_000_000;
    let mut late = 0;
    (c.base, c.full_key) = (Some(1), false);
    for now in (0..32_000_000u64).step_by(8_333) {
        let region = if drag(now) { 40_000 } else { 20_000 };
        c.begin_paced(true, false, 80_000, 120, 1, drag(now), now, false);
        match c.mode() {
            Mode::Regions => c.count_update(region, region, 0, now),
            Mode::Plain => {
                late += (drag(now) && now % 4_000_000 > 400_000) as u32;
                c.count(8_000, false, now);
                c.chooser.estimated(region as u64, false, true);
            }
        }
    }
    assert_eq!(late, 0, "whole pictures later than 0.4 s into a drag");
}

#[test]
fn a_fast_scroll_keeps_region_updates_whatever_they_cost() {
    // A 4K page flung with the wheel while region updates run: what it uncovers, sharp, costs 1.8 to 7
    // times the session's rate. Whole pictures would cost as much and fall behind.
    for region in [150_000, 250_000, 600_000] {
        let mut c = RegionCoder::new(3840, 2160, true);
        c.chooser.measured(40_000, Some(40_000), 1000);
        c.chooser.start(40_000, 0);
        let (switches, _) = session(&mut c, 80_000, 5_000_000, |_| true, |_| Some((region, 80_000)));
        assert_eq!(c.mode(), Mode::Regions, "{region} bytes a picture");
        assert_eq!(switches, 0, "{region} bytes a picture");
    }
}

#[test]
fn a_drag_gives_way_where_a_slow_link_holds_region_updates_back() {
    // 150 KB a picture, held back by the link: over 100 Mbit/s still 70 % of the pictures, over 20
    // fewer than a fifth, where whole pictures of 20 KB keep up.
    for (link, mode) in [(150_000, Mode::Regions), (100_000, Mode::Regions), (20_000, Mode::Plain)] {
        let mut c = RegionCoder::new(3840, 2160, true);
        c.chooser.measured(15_000, Some(15_000), 1000);
        c.chooser.start(15_000, 0);
        let (_, rate) = session_on(&mut c, 80_000, Some(link), 5_000_000, |_| true, |_| Some((150_000, 20_000)));
        assert_eq!(c.mode(), mode, "a link of {link} kbit/s: {rate} kbit/s");
    }
}

/// A 4K window dragged on a 144 Hz screen: plain pictures manage 80 fps, `plain` bytes each, region
/// updates all of them, at `region` bytes each. Returns when region updates were tried, and the
/// bytes of every picture after that against what plain ones cost.
fn dragged(c: &mut Chooser, plain: u64, region: u64, local: bool, until: u64) -> (Option<u64>, u64, u64) {
    let (mut now, mut tried, mut sent, mut alone) = (0u64, None, 0, 0);
    while now < until {
        c.tick(now, true);
        if c.mode == Mode::Regions {
            tried = tried.or(Some(now));
        }
        let (bytes, step) = match c.mode {
            Mode::Plain => {
                c.note_offered(2);
                c.estimated(region, !local, local);
                (plain, 12_500)
            }
            Mode::Regions => {
                c.note_offered(1);
                (region, 6_944)
            }
        };
        c.count(bytes, false, now);
        if tried.is_some() {
            sent += bytes;
            alone += plain * step / 12_500;
        }
        now += step;
    }
    (tried, sent, alone)
}

#[test]
fn a_frame_rate_gap_tries_region_updates_that_cost_about_the_same() {
    let chooser = || Chooser { target_fps: 144, ..Chooser::new() };
    // All 144 cost about what the 80 plain pictures do.
    let mut c = chooser();
    let (tried, sent, alone) = dragged(&mut c, 25_000, 13_000, true, 6_000_000);
    assert!(tried.unwrap() < 200_000, "{tried:?}");
    assert_eq!(c.mode, Mode::Regions);
    assert!(sent * 1000 <= alone * ALLOWANCE, "{sent} of {alone}");
    // Dearer: not (a blurrier QP made that fit, a mosaic on dark backgrounds).
    let mut c = chooser();
    assert_eq!(dragged(&mut c, 25_000, 32_000, true, 6_000_000).0, None);
    // The whole screen changes: region updates wouldn't be any faster.
    let mut c = chooser();
    assert_eq!(dragged(&mut c, 25_000, 32_000, false, 6_000_000).0, None);
}

#[test]
fn nearly_twice_the_pictures_may_cost_more() {
    // 80 plain pictures a second of 25 KB, 144 region updates of 23 KB (taken for 14 KB): more a
    // second, but less each. They stay, with no check on plain pictures every few seconds.
    let mut c = Chooser { target_fps: 144, kbps: 80_000, ..Chooser::new() };
    let mut now = 0;
    while now < 30_000_000 {
        c.tick(now, true);
        let (bytes, step) = match c.mode {
            Mode::Plain => {
                c.note_offered(2);
                c.estimated(14_000, false, true);
                (25_000, 12_500)
            }
            Mode::Regions => {
                c.note_offered(1);
                if let Some(w) = &mut c.win {
                    w.shadow += 23_000;
                }
                (23_000, 6_944)
            }
        };
        c.count(bytes, false, now);
        now += step;
    }
    assert_eq!((c.mode, c.switches), (Mode::Regions, 1));
}

#[test]
fn few_plain_pictures_are_measured_once_the_screen_is_sharp() {
    // 8 small changes a second: 25 KB each with region updates, 12 KB as plain pictures once they
    // have sharpened the whole screen, which takes the first 12.
    let mut c = Chooser { target_fps: 120, ..Chooser::new() };
    let mut regions = 0;
    for i in 0..160 {
        let now = i * 125_000;
        c.sharpened(i >= 12);
        c.tick(now, true);
        c.note_offered(1);
        let bytes = match c.mode {
            Mode::Plain if i < 12 => 60_000,
            Mode::Plain => 12_000,
            Mode::Regions => 25_000,
        };
        if c.mode == Mode::Plain {
            c.estimated(25_000, false, true);
        }
        c.count(bytes, false, now);
        regions += (c.mode == Mode::Regions) as u32;
    }
    assert_eq!(regions, 0);
    // A screen that never gets sharp is measured all the same.
    let mut c = Chooser { target_fps: 120, sharp: false, ..Chooser::new() };
    for i in 0..40 {
        c.tick(i * 125_000, true);
        c.note_offered(1);
        if c.mode == Mode::Plain {
            c.estimated(5_000, false, true);
        }
        c.count(if c.mode == Mode::Plain { 60_000 } else { 5_000 }, false, i * 125_000);
    }
    assert_eq!(c.mode, Mode::Regions);
}

#[test]
fn region_updates_are_held_to_what_plain_pictures_cost() {
    let mut c = regions_coder();
    let a = Image::new();
    let job = encode(c.plan(None, a.view(), false, 80_000, 0, false));
    c.finish(job, &[0; 10], true).unwrap();
    c.commit(1);
    c.chooser.plain = Some(Plain { rate: 24_000, then: 40_000, cost: ATLAS_COST_START, every: 1000 });
    let mut b = Image::new();
    b.noise(0, 0, 300, 200, 1);
    // 40 Mbit/s where plain pictures cost 24: whole pictures, never a blurrier QP.
    let mut now = 0;
    for _ in 0..150 {
        now += 20_000;
        c.chooser.last_switch = Some(now);
        let job = encode(c.plan(Some(a.view()), b.view(), false, 80_000, now, false));
        assert!(job.atlas.is_none() || job.qp == ATLAS_QP);
        let key = job.key;
        c.finish(job, &au(100_000), key).unwrap();
        if c.mode() == Mode::Plain {
            break;
        }
    }
    assert_eq!(c.mode(), Mode::Plain);
}

#[test]
fn intermittent_updates_try_regions_and_refinements_are_paid_for() {
    // What was sent again sharp counts: where it is little, region updates stay.
    for (refined, mode) in [(60_000, Mode::Regions), (900_000, Mode::Plain)] {
        let scene = Scene::new();
        let mut c = RegionCoder::new(W as u16, H as u16, true);
        let first = scene.drag(0);
        let idr = encode(c.plan(None, first.view(), false, 80_000, 0, false));
        c.finish(idr, &au(80_000), true).unwrap();
        c.commit(1);

        // 10 fps intermittent drag (< 8 frames per 500 ms): window keeps accumulating past 500 ms and
        // switches once 8 frames are observed, after two windows in which they may still sharpen the screen.
        let mut prev = first;
        let mut now = 0;
        let mut id = 1;
        for t in 1..=26 {
            now += 100_000;
            let cur = scene.drag(t);
            assert_eq!(c.mode(), Mode::Plain);
            let job = encode(c.plan(Some(prev.view()), cur.view(), false, 80_000, now, false));
            let key = job.key;
            c.finish(job, &au(40_000), key).unwrap();
            id += 1;
            c.commit(id);
            prev = cur;
        }
        now += 100_000;
        let cur = scene.drag(27);
        let step = c.plan(Some(prev.view()), cur.view(), false, 80_000, now, false);
        assert_eq!(c.mode(), Mode::Regions);
        // Cold-start atlas IDR spike (180 KB) doesn't evict region mode.
        let job = encode(step);
        assert!(job.atlas.is_some() && job.key);
        c.finish(job, &au(180_000), true).unwrap();
        id += 1;
        c.commit(id);
        prev = cur;

        now += REFINE_AFTER_US + 10_000;
        if let Step::Encode(ref_job) = c.refine(prev.view(), 80_000, now, false) {
            let key = ref_job.key;
            c.finish(ref_job, &au(refined), key).unwrap();
            id += 1;
            c.commit(id);
        }
        for t in 28..40 {
            now += 33_333;
            let cur = scene.drag(t);
            match c.plan(Some(prev.view()), cur.view(), false, 80_000, now, false) {
                Step::Packet(_) | Step::Still => {}
                Step::Encode(job) => {
                    let key = job.key;
                    c.finish(job, &au(6_000), key).unwrap();
                }
                Step::Wait => unreachable!(),
            }
            id += 1;
            c.commit(id);
            prev = cur;
        }
        assert_eq!(c.mode(), mode, "{refined} bytes sent again");
    }
}

#[test]
fn transient_spike_and_decayed_multiplier_recover_without_extra_backoff() {
    let mut c = Chooser::new();
    let mut now = 0;
    // Plain at ~24 Mbit/s, shadow estimate ~6 Mbit/s -> switches to Regions.
    for _ in 0..16 {
        c.tick(now, true);
        c.note_offered(1);
        c.count(93_750, false, now);
        c.estimated(23_000, false, true);
        now += 33_333;
    }
    c.tick(now, true);
    assert_eq!(c.mode, Mode::Regions);

    // Regions wins its trial window (~6 Mbit/s), then hits a short 64 Mbit/s burst and leaves.
    for _ in 0..16 {
        c.note_offered(1);
        c.count(24_000, false, now);
        now += 33_333;
        c.tick(now, true);
    }
    assert_eq!(c.mode, Mode::Regions);
    for _ in 0..30 {
        c.note_offered(1);
        c.count(500_000, false, now);
        now += 33_333;
        c.tick(now, true);
    }
    assert_eq!(c.mode, Mode::Plain);

    // Burst already ended before Plain's check window finishes: switches right back without
    // convicting Regions into exponential backoff (the first 250 ms aren't measured).
    for i in 0..25 {
        c.note_offered(1);
        c.count(93_750, false, now);
        if i > 0 {
            c.estimated(20_000, false, true);
        }
        now += 33_333;
        c.tick(now, true);
    }
    assert_eq!(c.mode, Mode::Regions);
    let regions = Mode::Regions as usize;
    assert_eq!(c.backoff[regions], BACKOFF_US[regions]);

    // Also verify `k` decay switches immediately once the decayed guess beats Plain.
    let mut d = Chooser::new();
    d.k[0] = 3000;
    d.next[Mode::Regions as usize] = 4_000_000;
    let mut t = 4_000_000;
    for _ in 0..16 {
        d.tick(t, true);
        d.note_offered(1);
        d.count(100_000, false, t); // ~24 Mbit/s
        d.estimated(60_000, false, true); // raw ~14.4 Mbit/s; ×3.0 loses, decayed ×1.5 (21.6) wins
        t += 33_333;
    }
    d.tick(t, true);
    assert_eq!(d.mode, Mode::Regions);
}

/// Typing on `Scene`'s first picture: a glyph (20×28) a picture, along a line.
fn typed(t: usize) -> Image {
    let mut image = Image::new();
    for k in 0..t % 60 {
        image.noise(200 + 24 * k, 300 + 40 * (t / 60 % 10), 20, 28, (t / 60 * 60 + k) as u32 + 1);
    }
    image
}

/// Pictures 100 ms apart, each finished before the next, held to plain pictures ([`Quick`] alone).
struct Sparse {
    c: RegionCoder,
    prev: Option<Image>,
    canvas: Image,
    now: u64,
    id: u32,
    bytes: u64,
    regions: u32,
    plain: u32,
    /// Plain pictures that waited for a comparison first.
    late: u32,
}

impl Sparse {
    fn new() -> Self {
        let mut c = RegionCoder::new(W as u16, H as u16, true);
        c.chooser.last_switch = Some(u64::MAX / 2);
        Sparse {
            c,
            prev: None,
            canvas: Image { y: vec![0; W * H], uv: vec![0; W * H / 2] },
            now: 0,
            id: 0,
            bytes: 0,
            regions: 0,
            plain: 0,
            late: 0,
        }
    }

    /// `cur` is captured: a plain picture of it would be `plain` bytes, an atlas picture 0.3 a pixel.
    fn picture(&mut self, cur: Image, plain: usize) {
        self.now += 100_000;
        let step = self.c.plan(self.prev.as_ref().map(|p| p.view()), cur.view(), false, 40_000, self.now, false);
        let (data, atlas) = match step {
            Step::Still => return,
            Step::Wait => panic!("a wait with nothing in flight"),
            Step::Packet(data) => (data, None),
            Step::Encode(job) => {
                let atlas = job.atlas.map(|(w, h)| {
                    let (w, h) = (w as usize, h as usize);
                    let (mut y, mut uv) = (vec![0; w * h], vec![0; w * h / 2]);
                    assert!(pack(&self.c, &job, cur.view(), &mut y, w, &mut uv, w));
                    (y, uv, w)
                });
                let size = if atlas.is_some() { job.pixels as usize * 3 / 10 } else { plain };
                let key = job.key;
                self.late += (atlas.is_none() && !job.estimate && !key) as u32;
                let p = self.c.finish(job, &au(size), key).unwrap();
                if !p.region {
                    self.bytes += p.data.len() as u64;
                    self.plain += 1;
                    self.id += 1;
                    self.c.commit(self.id);
                    self.canvas = Image { y: cur.y.clone(), uv: cur.uv.clone() };
                    self.prev = Some(cur);
                    return;
                }
                (p.data, atlas)
            }
        };
        self.bytes += data.len() as u64;
        self.regions += 1;
        self.id += 1;
        apply(&mut self.canvas, &data, self.id, atlas.as_ref().map(|(y, uv, w)| (&y[..], &uv[..], *w)), &cur);
        assert!(self.canvas.y == cur.y && self.canvas.uv == cur.uv, "canvas differs after picture {}", self.id);
        self.c.commit(self.id);
        self.prev = Some(cur);
    }

    /// Packets since the last call: region updates and plain pictures, and their bytes.
    fn take(&mut self) -> (u32, u32, u64) {
        (std::mem::take(&mut self.regions), std::mem::take(&mut self.plain), std::mem::take(&mut self.bytes))
    }
}

#[test]
fn small_changes_on_a_quiet_screen_skip_the_full_size_encoder() {
    let mut sim = Sparse::new();
    sim.picture(typed(0), 100_000);
    // Plain pictures while they still sharpen the screen. The rate control first makes up for the
    // IDR with small ones: not quiet yet.
    let sizes = [1_800, 3_000, 35_000, 60_000, 20_000, 3_100, 3_000, 3_050, 2_950];
    for (t, size) in sizes.into_iter().enumerate() {
        sim.picture(typed(t + 1), size);
    }
    assert_eq!(sim.take().0, 0);
    for t in 10..50 {
        sim.picture(typed(t), 3_000);
    }
    let (regions, plain, bytes) = sim.take();
    assert!((regions, plain) == (40, 0) && bytes < 40 * 3_000 / 2, "{regions} regions, {plain} plain, {bytes} bytes");
    assert_eq!(sim.c.mode(), Mode::Plain);

    // The whole screen changes, then the first small ones sharpen it.
    let mut new = Image::new();
    new.noise(0, 0, W, H, 99);
    sim.picture(new, 400_000);
    sim.picture(typed(50), 400_000);
    for (t, size) in sizes.into_iter().enumerate() {
        sim.picture(typed(51 + t), size);
    }
    assert_eq!(sim.take().0, 0);
    sim.picture(typed(61), 3_000);
    assert_eq!(sim.take().0, 1);

    // Pictures that never get small (a high rate) count as sharp after a while.
    let mut new = Image::new();
    new.noise(0, 0, W, H, 98);
    sim.picture(new, 400_000);
    sim.picture(typed(0), 400_000);
    for t in 1..30 {
        sim.picture(typed(t), 30_000);
    }
    let (regions, plain, _) = sim.take();
    assert!(regions > 0 && plain >= QUIET_PICTURES, "{regions} regions, {plain} plain");
}

#[test]
fn a_larger_change_goes_quick_only_when_it_costs_no_more() {
    // Menus of 120,000 pixels, one after the other: 36 KB as an atlas picture, and about 73 KB again
    // sharp.
    for menu in [30_000, 150_000] {
        let mut sim = Sparse::new();
        sim.picture(typed(0), 100_000);
        sim.take();
        let (mut sent, mut alone, mut quick) = (0, 0, 0);
        for t in 1..200 {
            let mut image = typed(t);
            image.noise(900, 500, 300, 400, t as u32 / 5 + 1);
            let plain = if t % 5 == 0 { menu } else { 3_000 };
            sim.picture(image, plain);
            alone += plain as u64;
            let (regions, _, bytes) = sim.take();
            sent += bytes;
            if t % 5 == 0 {
                quick += regions;
                sent += regions as u64 * 120_000 * REFINE_COST_START / 65536;
                sim.c.quick.again += regions as u64 * 120_000;
                // What the plain picture of one costs isn't known before the first.
                assert!(t > 5 || regions == 0);
            }
            // An atlas picture that cost more than it was taken for is made up for after it.
            let owed = -sim.c.quick.credit.min(0) as u64;
            assert!(sent <= alone + owed.min(15_000), "menus of {menu} bytes: {sent} of {alone} after {t}, {owed} owed");
        }
        // The dearer ones only now and then, from what typing saved.
        assert!(if menu == 150_000 { quick >= 34 } else { quick < 12 }, "{quick} of 39 menus of {menu} bytes");
    }
}

#[test]
fn changes_that_never_pay_go_straight_to_the_encoder() {
    let mut sim = Sparse::new();
    for t in 0..15 {
        sim.picture(typed(t), if t == 0 { 100_000 } else { 3_000 });
    }
    assert!(sim.take().0 > 5);
    // Noise of 120,000 pixels, far cheaper as a plain picture: compared first twice at most, then
    // while it is encoded.
    let noisy = |t: usize| { let mut i = typed(15); i.noise(900, 500, 300, 400, t as u32); i };
    for t in 0..40 {
        sim.picture(noisy(t), 12_000);
    }
    assert_eq!((sim.late, sim.take().0), (QUICK_MISSES, 0));
    // Typing again: one plain picture, then region updates.
    for t in 16..26 {
        let mut image = noisy(39);
        image.noise(100 + t * 8, 100, 8, 16, t as u32);
        sim.picture(image, 3_000);
    }
    let (regions, plain, _) = sim.take();
    assert_eq!((regions, plain, sim.late), (9, 1, QUICK_MISSES));
}

/// Typing's last picture with a spinner of 48×48 turning in it.
fn spinner(t: usize) -> Image {
    let mut image = typed(15);
    image.noise(1200, 700, 48, 48, t as u32 + 1);
    image
}

#[test]
fn a_small_animation_on_a_quiet_screen_never_waits_for_whole_pictures() {
    let mut sim = Sparse::new();
    for t in 0..15 {
        sim.picture(typed(t), if t == 0 { 100_000 } else { 3_000 });
    }
    sim.take();
    // 90 pictures a second, 700 bytes each as region updates, fewer still as plain pictures.
    for t in 0..200 {
        sim.now -= 89_000;
        sim.picture(spinner(t), 400);
    }
    let (regions, plain, bytes) = sim.take();
    assert!(regions >= 198 && plain <= 2, "{regions} regions, {plain} plain");
    assert!(bytes * 8_000 / 2_200_000 < LIGHT_KBPS, "{bytes} bytes");
}

#[test]
fn a_small_animation_that_is_always_there_gets_region_updates() {
    // From the start, so plain pictures follow each other: cheap ones (0.3 Mbit/s), each late.
    let mut c = Chooser { target_fps: 120, ..Chooser::new() };
    let mut at = None;
    for i in 0..180 {
        let now = i * 11_111;
        c.tick(now, true);
        if c.mode == Mode::Regions {
            at = Some(now);
            break;
        }
        c.note_offered(1);
        c.estimated(700, false, true);
        c.count(400, false, now);
    }
    assert!(at.is_some_and(|t| t <= 1_000_000), "{at:?}");
}

#[test]
fn no_atlas_before_their_encoders_are_ready() {
    let mut sim = Sim::new();
    sim.c.atlases_ready(false);
    sim.run(12, typed, 300, 3_000);
    // Noise 300 pixels wide: no inline block, an atlas picture, cheaper than plain ones.
    let wide = |t: usize| { let mut i = Image::new(); i.noise(400, 200, 300, 120, t as u32); i };
    sim.run(90, wide, 100, 60_000);
    assert_eq!((sim.regions, sim.c.mode()), (0, Mode::Plain));
    sim.c.atlases_ready(true);
    sim.run(60, wide, 100, 60_000);
    assert!(sim.regions > 30 && sim.plain < 30, "{} regions, {} plain", sim.regions, sim.plain);
}

#[test]
fn small_pictures_for_want_of_bits_are_no_quiet_screen() {
    let mut c = RegionCoder::new(W as u16, H as u16, true);
    let (mut prev, mut id) = (typed(0), 1);
    let job = encode(c.plan(None, prev.view(), false, 2_000, 0, false));
    c.finish(job, &au(30_000), true).unwrap();
    c.commit(id);
    // 2 Mbit/s at 60 pictures a second: 4 KB each is all there is.
    for t in 1..6 {
        let cur = typed(t);
        let job = encode(c.plan(Some(prev.view()), cur.view(), false, 2_000, t as u64 * 16_667, false));
        assert!(job.video && job.atlas.is_none(), "picture {t}");
        c.finish(job, &au(4_000), false).unwrap();
        id += 1;
        c.commit(id);
        prev = cur;
    }
}

#[test]
fn far_cheaper_region_updates_are_not_checked_again() {
    // Plain pictures cost 16 Mbit/s; then a quarter as much changes, for 2.4 Mbit/s. What that would
    // cost plain pictures isn't known (a video at rest may cost them as much as a scroll did).
    let run = |bytes: u64| {
        let mut c = Chooser { mode: Mode::Regions, kbps: 16_000, ..Chooser::new() };
        c.plain = Some(Plain { rate: 16_000, then: 16_000, cost: c.atlas_cost, every: 1000 });
        for i in 0..1_000 {
            c.tick(i * 10_000, true);
            c.expected(5_000, false);
            c.count(bytes, false, i * 10_000);
        }
        c.switches
    };
    assert_eq!(run(3_000), 0);
    assert_eq!(run(6_000), 0);
    // Half as dear as plain pictures were: that is worth a look.
    assert!(run(13_000) > 0);
}

/// A 4:4:4 screen: a wallpaper whose colour changes with every pixel, and noise boxes in all three
/// samples.
struct Full(Image);

impl Full {
    fn new() -> Self {
        let uv = (0..W * H).flat_map(|i| [(i % W * 3 + i / W) as u8, (i % W + i / W * 5) as u8]).collect();
        Full(Image { uv, ..Image::new() })
    }

    fn noise(&mut self, x: usize, y: usize, w: usize, h: usize, seed: u32) {
        self.0.noise(x, y, w, h, seed);
        let mut s = !seed;
        for row in y..y + h {
            for v in &mut self.0.uv[2 * (row * W + x)..][..2 * w] {
                s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                *v = (s >> 24) as u8;
            }
        }
    }

    fn view(&self) -> BiPlanar<'_> {
        BiPlanar::new(&self.0.y, W, &self.0.uv, 2 * W, W as u16, H as u16, true).unwrap()
    }

    /// The pixels of `r` that differ from `other`'s.
    fn wrong(&self, other: &Full, r: Rect) -> usize {
        let row = |y: usize| (r.x as usize..(r.x + r.w) as usize).map(move |x| y * W + x);
        let differs = |i: &usize| self.0.y[*i] != other.0.y[*i] || self.0.uv[2 * i..2 * i + 2] != other.0.uv[2 * i..2 * i + 2];
        (r.y as usize..(r.y + r.h) as usize).flat_map(row).filter(differs).count()
    }
}

/// An NV12 picture: luma, chroma, width, height.
type Nv12 = (Vec<u8>, Vec<u8>, usize, usize);

/// What goes out for `step` and what it makes of the viewer's 4:4:4 canvas: every encoder is a
/// 4:2:0 one, lossless here. The route, and whether the atlases had full chroma.
fn deliver(c: &mut RegionCoder, step: Step, canvas: &mut Full, cur: &Full, id: &mut u32) -> Option<(Route, bool)> {
    const AU: &[u8] = &[0, 0, 0, 1, 38, 1, 2];
    let nv12 = |(w, h): (u16, u16), fill: &dyn Fn(regions::Planes) -> Option<()>| -> Nv12 {
        let (w, h) = (w as usize, h as usize);
        let (mut y, mut uv) = (vec![0; w * h], vec![0; w * h / 2]);
        fill(regions::Planes { y: &mut y, ys: w, uv: &mut uv, uvs: w }).unwrap();
        (y, uv, w, h)
    };
    let mut pictures = vec![];
    let packet = match step {
        Step::Still => return None,
        Step::Wait => unreachable!("nothing in flight"),
        Step::Packet(data) => Packet { data, key: false, region: true },
        Step::Encode(job) => {
            let atlases = [(job.atlas, false), (job.second.as_ref().map(|p| p.size), true)];
            for (size, second) in atlases.into_iter().filter_map(|(size, second)| Some((size?, second))) {
                pictures.push(nv12(size, &|out| regions::pack(&c.part(&job, second).unwrap(), cur.view(), out)));
            }
            if pictures.is_empty() {
                pictures.push(nv12((W as u16, H as u16), &|out| regions::halve(cur.view(), out)));
            }
            let (key, second) = (job.key, job.second.as_ref().map(|p| (AU, p.key)));
            c.finish_parts(job, AU, key, second).unwrap()
        }
    };
    *id += 1;
    let (plan, first) = if packet.region {
        let u = regions::Update::decode(&packet.data, (W as u32, H as u32), *id).unwrap();
        if u.plan.route == Route::Inline {
            let (mut y, (w, h)) = regions::unpack_inline(u.data, W as u16, H as u16, u.plan.packed_444).unwrap();
            let uv = y.split_off(w as usize * h as usize);
            pictures.push((y, uv, w as usize, h as usize));
        }
        let first = u.second.map_or(u.plan.copies.len(), |s| s.first_copies);
        (u.plan, first)
    } else {
        let copies = vec![regions::Move { src_x: 0, src_y: 0, dst: SCREEN }];
        (Plan { route: Route::Full, tier: None, moves: vec![], copies, near: false, packed_444: false }, 1)
    };
    let before = Full(Image { y: canvas.0.y.clone(), uv: canvas.0.uv.clone() });
    let each = |m: &regions::Move| {
        let (d, sx, sy) = (m.dst, m.src_x as usize, m.src_y as usize);
        (0..d.h as usize).flat_map(move |r| (0..d.w as usize).map(move |x| ((d.y as usize + r) * W + d.x as usize + x, sx + x, sy + r)))
    };
    for (to, x, y) in plan.moves.iter().flat_map(each) {
        let from = y * W + x;
        canvas.0.y[to] = before.0.y[from];
        canvas.0.uv[2 * to..2 * to + 2].copy_from_slice(&before.0.uv[2 * from..2 * from + 2]);
    }
    for (i, m) in plan.copies.iter().enumerate() {
        let (y, uv, w, h) = &pictures[(i >= first) as usize];
        for (to, sx, sy) in each(m) {
            canvas.0.y[to] = y[sy * w + sx];
            let c = if plan.packed_444 { [uv[sy * w + sx], y[(h / 2 + sy) * w + sx]] } else { [0, 1].map(|i| uv[sy / 2 * w + (sx & !1) + i]) };
            canvas.0.uv[2 * to..2 * to + 2].copy_from_slice(&c);
        }
    }
    c.commit(*id);
    Some((plan.route, plan.packed_444))
}

const SCREEN: Rect = Rect { x: 0, y: 0, w: W as u16, h: H as u16 };

/// Refines until nothing is blurred: how many packets that took, all with full chroma.
fn settle(c: &mut RegionCoder, canvas: &mut Full, cur: &Full, id: &mut u32, now: &mut u64) -> usize {
    let mut sent = 0;
    while let Some(due) = c.refine_due(*now) {
        *now += due;
        let step = c.refine(cur.view(), 80_000, *now, false);
        if let Some((route, full)) = deliver(c, step, canvas, cur, id) {
            assert!(full && matches!(route, Route::Atlas | Route::Inline), "{route:?}");
            sent += 1;
        }
        assert!(sent < 2000);
    }
    sent
}

#[test]
fn full_chroma_takes_the_same_way_and_ends_exact() {
    // Its whole pictures are 4:2:0 ones: refinement makes up for that. In between a window moves by
    // an odd number of pixels, with something changing in it.
    let frame = |t: usize| {
        let mut img = Full::new();
        img.noise(101 + 7 * t, 200 + 3 * t, 500, 400, 7);
        img.noise(121 + 7 * t, 220 + 3 * t, 160, 100, 100 + t as u32);
        img
    };
    let mut c = regions_coder().with_dual_atlas(true).with_chroma_444(true);
    let mut canvas = Full(Image { y: vec![0; W * H], uv: vec![0; 2 * W * H] });
    let (mut id, mut now) = (0, 0);
    let mut prev = frame(0);
    let step = c.plan(None, prev.view(), false, 80_000, now, false);
    assert_eq!(deliver(&mut c, step, &mut canvas, &prev, &mut id), Some((Route::Full, false)));
    assert!(canvas.0.y == prev.0.y && canvas.wrong(&prev, SCREEN) > W * H / 2);
    assert!(settle(&mut c, &mut canvas, &prev, &mut id, &mut now) > 0);
    assert_eq!(canvas.wrong(&prev, SCREEN), 0);
    for t in 1..30 {
        let cur = frame(t);
        now += 8_333;
        let step = c.plan(Some(prev.view()), cur.view(), false, 80_000, now, false);
        assert!(!matches!(&step, Step::Encode(job) if job.atlas.is_none()));
        assert_eq!(deliver(&mut c, step, &mut canvas, &cur, &mut id), Some((Route::Atlas, true)));
        // Lossless encoders here: full chroma is all there, at once.
        assert_eq!(canvas.wrong(&cur, SCREEN), 0);
        prev = cur;
    }
    // Too much for full chroma at once: without it, and then with it.
    let mut cur = frame(29);
    cur.noise(64, 64, 1200, 900, 9);
    now += 8_333;
    let step = c.plan(Some(prev.view()), cur.view(), false, 80_000, now, false);
    assert!(matches!(deliver(&mut c, step, &mut canvas, &cur, &mut id), Some((Route::Atlas | Route::Masked, false))));
    assert!(canvas.0.y == cur.0.y && canvas.wrong(&cur, SCREEN) > 900_000);
    // What went without full chroma gets it back with the rest, at REFINE_QP.
    c.sent();
    assert!(c.canvas.blurred >= 1200 * 900 / 64);
    let step = loop {
        now += c.refine_due(now).unwrap();
        match c.refine(cur.view(), 80_000, now, false) {
            Step::Still => continue,
            step => break step,
        }
    };
    let Step::Encode(job) = &step else { panic!("{step:?}") };
    assert_eq!(job.qp, REFINE_QP);
    assert_ne!(job.plan.as_ref().unwrap().header[17] & 16, 0);
    deliver(&mut c, step, &mut canvas, &cur, &mut id);
    settle(&mut c, &mut canvas, &cur, &mut id, &mut now);
    assert_eq!(canvas.wrong(&cur, SCREEN), 0);
}

#[test]
fn what_a_masked_picture_left_of_a_full_chroma_canvas_goes_straight_to_refine_qp() {
    // A masked picture has no full chroma either: its chroma comes back with the rest at REFINE_QP
    // (see RATE_CONTROLLED).
    let a = Full::new();
    let mut b = Full::new();
    b.noise(64, 64, 1200, 900, 9);
    let mut c = regions_coder().with_chroma_444(true);
    let mut canvas = Full(Image { y: vec![0; W * H], uv: vec![0; 2 * W * H] });
    let (mut id, mut now) = (0, 0);
    let step = c.plan(None, a.view(), false, 80_000, now, false);
    deliver(&mut c, step, &mut canvas, &a, &mut id);
    settle(&mut c, &mut canvas, &a, &mut id, &mut now);
    now += 1_000_000;
    let step = match c.plan(Some(a.view()), b.view(), false, 80_000, now, false) {
        Step::Encode(mut job) if job.atlas.is_some() => {
            c.unavailable(&mut job, now);
            Step::Encode(job)
        }
        step => step,
    };
    assert_eq!(deliver(&mut c, step, &mut canvas, &b, &mut id), Some((Route::Masked, false)));
    assert!(canvas.wrong(&b, SCREEN) > 900_000);
    c.sent();
    assert!(c.canvas.large());
    let step = loop {
        now += c.refine_due(now).unwrap();
        match c.refine(b.view(), 80_000, now, false) {
            Step::Still => continue,
            step => break step,
        }
    };
    let Step::Encode(job) = &step else { panic!("{step:?}") };
    assert_eq!(job.qp, REFINE_QP);
    deliver(&mut c, step, &mut canvas, &b, &mut id);
    settle(&mut c, &mut canvas, &b, &mut id, &mut now);
    assert_eq!(canvas.wrong(&b, SCREEN), 0);
}

#[test]
fn a_full_chroma_canvas_changed_all_over_does_not_hold_up_the_next_capture() {
    for mode in [Mode::Plain, Mode::Regions] {
        let mut c = regions_coder().with_chroma_444(true);
        let pictures: Vec<Full> = (0..3)
            .map(|seed| {
                let mut p = Full::new();
                p.noise(0, 0, W, H, seed + 1);
                p
            })
            .collect();
        let view = |i: usize| pictures[i].view();
        let job = encode(c.plan(None, view(0), false, 80_000, 0, false));
        c.finish(job, &[0, 0, 1], true).unwrap();
        c.commit(1);
        c.chooser.mode = mode;
        let first = encode(c.plan(Some(view(0)), view(1), false, 80_000, 8_333, false));
        assert!(first.atlas.is_none() && first.region());
        // Compared while the encoder has the one before.
        let plan = analyze(true, c.near(), view(1), view(2));
        let second = encode(c.decide_after(plan, view(2), 80_000, 16_666, Some(&first)));
        for (id, job) in [(2, first), (3, second)] {
            let packet = c.finish(job, &[0, 0, 0, 1, 2, 1, 0], false).unwrap();
            assert!(packet.region && regions::masked(&packet.data));
            let update = regions::Update::decode(&packet.data, (W as u32, H as u32), id).unwrap();
            assert_eq!(pixels(&update.plan), (W * H) as u64);
            c.commit(id);
        }
    }
}

#[test]
fn a_small_change_of_a_full_chroma_canvas_goes_with_full_chroma() {
    // As a whole picture it costs less at first, but all of it is sent again for the chroma.
    let a = Full::new();
    let mut b = Full::new();
    b.noise(320, 320, 256, 256, 1);
    for full in [false, true] {
        let mut c = RegionCoder::new(W as u16, H as u16, true).with_chroma_444(full);
        (c.ready, c.quick.whole, c.quick.per_pixel, c.canvas.cost) = (true, 5_000, Some(9_830), 39_321);
        let plan = analyze(true, true, a.view(), b.view()).unwrap();
        let cost = c.cost(&plan, None, 0).unwrap();
        assert_eq!(c.fits(&plan, None, cost).is_some(), full);
    }
}

#[test]
fn plain_pictures_leave_the_rest_of_a_full_chroma_canvas_alone() {
    let a = Full::new();
    let mut c = RegionCoder::new(W as u16, H as u16, true).with_chroma_444(true);
    assert_eq!(c.chooser.mode, Mode::Plain);
    let mut canvas = Full(Image { y: vec![0; W * H], uv: vec![0; 2 * W * H] });
    let (mut id, mut now) = (0, 0);
    let step = c.plan(None, a.view(), false, 80_000, now, false);
    deliver(&mut c, step, &mut canvas, &a, &mut id);
    settle(&mut c, &mut canvas, &a, &mut id, &mut now);
    assert_eq!(canvas.wrong(&a, SCREEN), 0);
    // A video: whole pictures, of which the viewer takes the video.
    let film = Rect { x: 320, y: 64, w: 1280, h: 704 };
    let mut prev = a;
    let mut whole = 0;
    for t in 0..20 {
        let mut cur = Full::new();
        cur.noise(film.x as usize, film.y as usize, film.w as usize, film.h as usize, 50 + t);
        now += 8_333;
        c.chooser.mode = Mode::Plain;
        assert_eq!(c.plan(Some(prev.view()), cur.view(), false, 80_000, now, true), Step::Wait);
        let step = c.plan(Some(prev.view()), cur.view(), false, 80_000, now, false);
        if let Step::Encode(job) = &step {
            assert!(job.atlas.is_some() || job.video && !job.estimate);
        }
        let (route, full) = deliver(&mut c, step, &mut canvas, &cur, &mut id).unwrap();
        whole += (route == Route::Masked) as u32;
        assert!(!full && canvas.wrong(&cur, SCREEN) == canvas.wrong(&cur, film));
        prev = cur;
    }
    assert!(whole >= 15, "{whole}");
    settle(&mut c, &mut canvas, &prev, &mut id, &mut now);
    assert_eq!(canvas.wrong(&prev, SCREEN), 0);
}

#[test]
fn short_scrolls_over_a_video_keep_region_updates() {
    // 300 ms of scrolling every 1.8 s, a video in a window all the time that costs no more as region
    // updates: region updates throughout. (One that costs more goes as whole pictures at rest.)
    for kbps in [80_000, 150_000] {
        let mut c = RegionCoder::new(3840, 2160, true);
        let (switches, _) = session(
            &mut c,
            kbps,
            30_000_000,
            |now| now % 1_800_000 < 300_000,
            |now| Some(if now % 1_800_000 < 300_000 { (80_000, 12_000) } else { (11_000, 12_000) }),
        );
        assert!(switches <= 2, "{kbps} kbit/s: {switches} switches");
    }
}

#[test]
fn a_drag_over_the_rate_does_not_go_back_and_forth() {
    // One long drag over a heavy page, its motion now fast, now slow, over a slow link.
    let mut c = RegionCoder::new(3840, 2160, true);
    let (switches, rate) = session_on(&mut c, 20_000, Some(20_000), 40_000_000, |_| true, |now| {
        Some(if now % 1_000_000 < 500_000 { (300_000, 25_000) } else { (40_000, 25_000) })
    });
    assert!(switches <= 12, "{switches} switches, {rate} kbit/s");
}
