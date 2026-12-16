//! The host half of HEVC region updates (`uulan_core::regions`): for each capture, which route it
//! takes, which encoder gets it, when an encoder must start with an IDR, and the bit rate of an
//! atlas encoder. The platform keeps the captures and the hardware encoders and does as told:
//!
//! 1. [`RegionCoder::plan`] with the capture sent last and this one,
//! 2. for [`Step::Encode`]: close the encoders in `close`, open the atlas encoder if it has none
//!    of that size ([`RegionCoder::unavailable`] if that fails), [`RegionCoder::pack`] the atlas,
//!    encode, then [`RegionCoder::finish`] ([`RegionCoder::failed`] if encoding failed),
//! 3. send the packet and [`RegionCoder::commit`] its frame id: this capture is the next base.
//!
//! The full-size encoder is one long stream: plain frames (the viewer decodes them and replaces its
//! canvas) and masked ones (it pastes only the changed blocks). Each atlas size has its own
//! stream; at most [`MAX_ATLAS`] are open, least recently used closed first, as the viewer does.
//!
//! The full-size encoder's pictures may be finished later, the next capture planned meanwhile
//! (`busy`), as plain video keeps the encoder busy: a plain picture needs nothing from the one
//! before. Region updates do (the viewer's canvas at the picture sent last): with pictures in
//! flight the coder answers [`Step::Wait`], to finish them and plan again. A coder shared with the
//! encoder's output goes through [`RegionCoder::begin`], [`analyze`] and [`RegionCoder::decide`]
//! instead of `plan`, comparing the captures without holding it.
//!
//! Region updates must never cost more than plain video would. Some content defeats them (scrolling
//! text the block search can't follow, video, gradients: every changed block is sent as new, where
//! plain HEVC predicts it from the previous picture), so the coder measures what it sends and
//! switches to plain pictures ([`Mode::Plain`]) when they are cheaper; see [`Chooser`].
//!
//! A block is sent once, when it changes: in an atlas picture at a QP of 24 or more (and up to 40
//! while the link is short), in a masked picture at whatever the rate control gave it, or in a
//! whole picture (the IDR at the start: the stream's rate for a whole screen at once). Plain video
//! sharpens what stays the same with every picture after; here nothing sends it again, and icons
//! or text stay blurred. So the coder keeps what the viewer's canvas has (per 8 px block, the QP
//! it was sent at) and, once a blurred block has stopped changing, sends it again sharp:
//! [`RegionCoder::refine`], on the platform's timer ([`RegionCoder::refine_due`]).

use uulan_core::regions::{self, Nv12, Plan, Rect, Route};

/// Atlas encoders open at once (the viewer keeps as many decoders).
pub const MAX_ATLAS: usize = 3;
/// An atlas size whose encoder couldn't be opened isn't tried again for this long.
const RETRY_US: u64 = 5_000_000;
/// The least an atlas encoder gets (kbit/s): a few glyphs at a time still need a sharp picture.
const ATLAS_MIN_KBPS: u32 = 4_000;
/// Atlas pictures are encoded at a fixed QP, not by the encoder's rate control: their blocks are
/// sent once and never refined, so they must come out sharp however few of them change (a rate
/// spread over 120 small pictures a second leaves each too few bits). This QP at best, raised
/// while the packets run over the stream's rate.
pub const ATLAS_QP_MIN: u8 = 24;
pub const ATLAS_QP_MAX: u8 = 40;
/// How often the atlas QP is reconsidered.
const QP_WINDOW_US: u64 = 250_000;
/// The rate of a mode is measured over this long (from the first picture counted).
const WINDOW_US: u64 = 500_000;
/// A window with fewer pictures (the screen mostly still) decides nothing.
const WINDOW_MIN_FRAMES: u32 = 8;
/// Region updates below this rate (kbit/s) aren't checked against plain video: the most they could
/// lose is less than a check costs (its first plain picture refers to an old one).
const COMPARE_MIN_KBPS: u64 = 1_000;
/// A mode that just lost isn't tried again for this long, doubled each time it loses again (up to
/// the most); a measured plain rate is believed as long.
const BACKOFF_MIN_US: u64 = 4_000_000;
const BACKOFF_MAX_US: u64 = 64_000_000;
/// No switch sooner than this after another (unless the switch lost: back at once).
const SETTLE_US: u64 = 2_000_000;
/// What region updates saved against plain pictures counts for this long at most (at the plain
/// rate): a burst (a window that opens) is paid from it.
const CREDIT_US: u64 = 1_000_000;
/// Atlas bytes per changed pixel (× 65536) before any atlas was measured.
const ATLAS_COST_START: u64 = 13_000;
/// A block sent above this QP is sent again at it once it stops changing ([`RegionCoder::refine`]).
pub const REFINE_QP: u8 = 14;
/// What a block the full-size encoder's rate control sent (a masked or a whole picture) counts as.
const RATE_CONTROLLED: u8 = 51;
/// How long a blurred block must stay the same before it is sent again.
const REFINE_AFTER_US: u64 = 200_000;
/// Refinement takes at most this share of the stream's rate (percent), a picture at a time with
/// at most [`REFINE_MAX_BLOCKS`] blocks (an atlas of 768×512 at most) and a twentieth of a second
/// of the share (a capture after it waits that long at most), and waits as long as the share needs
/// to carry it before the next.
const REFINE_SHARE: u64 = 25;
const REFINE_MAX_BLOCKS: usize = 4096;
/// Refinement's bytes per pixel (× 65536) before any was measured.
const REFINE_COST_START: u64 = 40_000;

/// What the coder sends while the screen changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Region updates (moves, inline blocks, atlas pictures).
    Regions = 0,
    /// Whole captures with the full-size encoder, as plain video.
    Plain = 1,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    /// The screen didn't change: nothing to send, the base stays.
    Still,
    /// A complete packet (moves only, or a few blocks inline): no encoder.
    Packet(Vec<u8>),
    Encode(Job),
    /// Finish the full-size encoder's pictures in flight first, then plan this capture again.
    Wait,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Job {
    /// The atlas size, or None for the full-size encoder (the whole capture).
    pub atlas: Option<(u16, u16)>,
    pub kbps: u32,
    /// Start this picture with an IDR.
    pub key: bool,
    /// An atlas picture's fixed QP (0: the encoder's rate control, at `kbps`).
    pub qp: u8,
    /// Atlas encoders to close first.
    pub close: Vec<(u16, u16)>,
    /// The stream's rate (the full-size encoder's).
    stream_kbps: u32,
    /// None: a plain full picture (no region header).
    plan: Option<PlanBytes>,
    /// An atlas picture's changed pixels (what its bytes are learned per).
    pixels: u64,
    /// Once the picture is with the encoder, [`analyze`] the capture against the one before and
    /// give the coder the result ([`RegionCoder::estimate`]): what region updates would send.
    pub estimate: bool,
    /// Blocks sent again sharp ([`RegionCoder::refine`]), not a capture.
    refine: bool,
}

/// What to send for a finished picture.
#[derive(Debug, PartialEq, Eq)]
pub struct Packet {
    pub data: Vec<u8>,
    /// A plain full IDR: a video keyframe (the viewer may start there).
    pub key: bool,
    /// A region packet (VIDEO_F_REGION), not a plain access unit.
    pub region: bool,
}

#[derive(Debug, PartialEq, Eq)]
struct PlanBytes {
    header: Vec<u8>,
}

struct Track {
    size: (u16, u16),
    /// Its tier (1..=7, see `Plan::tier`).
    tier: u8,
    key: bool,
}

pub struct RegionCoder {
    w: u16,
    h: u16,
    tiered: bool,
    /// The frame id the viewer's canvas is at (None: send a full IDR).
    base: Option<u32>,
    full_key: bool,
    /// Least recently used first.
    tracks: Vec<Track>,
    retry: Vec<((u16, u16), u64)>,
    /// The atlas QP, and the bytes sent since the window started (when).
    qp: u8,
    sent: Option<(u64, u64)>,
    stats: RouteStats,
    chooser: Chooser,
    canvas: Canvas,
    /// The latest time planned at (µs).
    clock: u64,
}

/// What the viewer's canvas has, per 8 px block: how sharp, and since when.
struct Canvas {
    cols: usize,
    /// The QP the block was sent at (0: inline, or a picture of plain video: as sharp as plain
    /// video gets it).
    qp: Vec<u8>,
    /// When it last changed (ms, wrapping).
    changed: Vec<u32>,
    /// Blocks above [`REFINE_QP`].
    blurred: usize,
    /// No refinement before this (µs): the share of the rate the last one took.
    next: u64,
    /// The soonest a blurred block may be due (µs; maybe sooner than one is).
    due: u64,
    /// Refinement's bytes per pixel (× 65536).
    cost: u64,
}

/// Packets and bytes per route (`Route as usize`) since the last `take_stats`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RouteStats {
    pub packets: [u32; 6],
    pub bytes: [u64; 6],
    /// Of those, refinement's ([`RegionCoder::refine`]): packets and bytes.
    pub refined: (u32, u64),
}

impl RouteStats {
    fn add(&mut self, route: u8, bytes: usize) {
        let r = (route as usize).min(5);
        self.packets[r] += 1;
        self.bytes[r] += bytes as u64;
    }

    /// For the log: `full 3/1.2MB masked 0 atlas 110/4.0MB moves 2 inline 5/12KB still 0`.
    pub fn summary(&self) -> String {
        const NAMES: [&str; 6] = ["full", "still", "moves", "atlas", "masked", "inline"];
        let mut out = Vec::new();
        for (i, name) in NAMES.iter().enumerate() {
            let (n, b) = (self.packets[i], self.bytes[i]);
            out.push(match b {
                0 => format!("{name} {n}"),
                b if b >= 1 << 20 => format!("{name} {n}/{:.1}MB", b as f64 / (1 << 20) as f64),
                b => format!("{name} {n}/{}KB", b.div_ceil(1024)),
            });
        }
        let (n, b) = self.refined;
        out.push(format!("refined {n}/{}KB", b.div_ceil(1024)));
        out.join(" ")
    }
}

impl RegionCoder {
    pub fn new(w: u16, h: u16, tiered: bool) -> Self {
        RegionCoder {
            w,
            h,
            tiered,
            base: None,
            full_key: true,
            tracks: Vec::new(),
            retry: Vec::new(),
            qp: ATLAS_QP_MIN,
            sent: None,
            stats: RouteStats::default(),
            chooser: Chooser::new(),
            canvas: Canvas::new(w, h),
            clock: 0,
        }
    }

    pub fn size(&self) -> (u16, u16) {
        (self.w, self.h)
    }

    /// `prev`: the capture sent last (None after a keyframe request or a failure: a full IDR);
    /// `busy`: pictures of the full-size encoder are in flight.
    pub fn plan(&mut self, prev: Option<Nv12>, cur: Nv12, force_key: bool, kbps: u32, now_us: u64, busy: bool) -> Step {
        let Some(step) = self.begin(prev.is_some(), force_key, kbps, now_us, busy) else {
            let plan = analyze(self.tiered, prev.unwrap(), cur);
            return self.decide(plan, cur, kbps, now_us);
        };
        if let (Step::Encode(Job { estimate: true, .. }), Some(prev)) = (&step, prev) {
            self.estimate(analyze(self.tiered, prev, cur), cur);
        }
        step
    }

    /// [`plan`](Self::plan) in steps, for a coder behind a lock that the full-size encoder's
    /// output needs too: the step if it is known without comparing the captures (plain pictures
    /// are encoded first and compared while the encoder works: see [`Job::estimate`]). None:
    /// [`analyze`] them, a millisecond or two at 4K, without the lock, then [`decide`](Self::decide).
    pub fn begin(&mut self, has_prev: bool, force_key: bool, kbps: u32, now_us: u64, busy: bool) -> Option<Step> {
        self.clock = now_us;
        if force_key {
            self.full_key = true;
        }
        self.steer(kbps, now_us);
        self.chooser.tick(now_us);
        if self.base.is_none() || !has_prev || self.full_key {
            return Some(Step::Encode(self.full(kbps)));
        }
        match self.chooser.mode {
            Mode::Plain => Some(Step::Encode(Job { estimate: true, ..self.full(kbps) })),
            Mode::Regions if busy => Some(Step::Wait),
            Mode::Regions => None,
        }
    }

    /// For a plain picture ([`Job::estimate`]): the capture compared with the one before.
    pub fn estimate(&mut self, plan: Option<Plan>, cur: Nv12) {
        if self.chooser.mode != Mode::Plain {
            return;
        }
        let (bytes, whole) = match plan {
            Some(plan) => self.shadow(&plan, cur, self.base.unwrap_or(0)),
            None => (0, true),
        };
        self.chooser.estimated(bytes, whole);
    }

    /// The step for `cur`, with [`analyze`]'s result. Pictures in flight may have landed since
    /// [`begin`](Self::begin) (plain pictures only: region updates wait for them): a failure
    /// among them makes this a full IDR.
    pub fn decide(&mut self, plan: Option<Plan>, cur: Nv12, kbps: u32, now_us: u64) -> Step {
        let (Some(base), false, Some(plan)) = (self.base, self.full_key, plan) else {
            return Step::Encode(self.full(kbps));
        };
        if plan.route == Route::Still {
            self.stats.add(Route::Still as u8, 0);
            return Step::Still;
        }
        match plan.route {
            Route::Full => return Step::Encode(self.full(kbps)),
            Route::Moves => {
                let bytes = plan.header(base, self.w, self.h);
                self.stats.add(Route::Moves as u8, bytes.len());
                self.count(bytes.len(), false);
                self.canvas.mark(&bytes, self.w, self.h, 0, now_us);
                return Step::Packet(bytes);
            }
            _ => {}
        }
        if let Some(bytes) = regions::inline(&plan, cur, base) {
            self.stats.add(bytes[16], bytes.len());
            self.count(bytes.len(), false);
            self.canvas.mark(&bytes, self.w, self.h, 0, now_us);
            return Step::Packet(bytes);
        }
        self.job(plan, base, kbps, now_us, false)
    }

    /// An atlas picture for `plan` (or, if that size can't be opened now, a masked one; none for
    /// a refinement).
    fn job(&mut self, mut plan: Plan, base: u32, kbps: u32, now_us: u64, refine: bool) -> Step {
        self.retry.retain(|&(_, until)| until > now_us);
        if plan.route == Route::Atlas {
            self.reuse(&mut plan);
        }
        let header = plan.header(base, self.w, self.h);
        let atlas = if plan.route == Route::Atlas { plan.dimensions(self.w, self.h) } else { None };
        let mut job = Job {
            atlas: None,
            kbps,
            key: self.full_key,
            qp: 0,
            close: Vec::new(),
            stream_kbps: kbps,
            plan: Some(PlanBytes { header }),
            pixels: 0,
            estimate: false,
            refine,
        };
        match atlas {
            Some(size) if !self.retry.iter().any(|&(s, _)| s == size) => {
                job.atlas = Some(size);
                job.kbps = atlas_kbps(kbps, size, (self.w, self.h));
                job.qp = if refine { REFINE_QP } else { self.qp };
                job.pixels = pixels(&plan);
                job.key = match self.tracks.iter().position(|t| t.size == size) {
                    Some(i) => {
                        let t = self.tracks.remove(i);
                        let key = t.key;
                        self.tracks.push(t);
                        key
                    }
                    None => {
                        while self.tracks.len() >= MAX_ATLAS {
                            job.close.push(self.tracks.remove(0).size);
                        }
                        self.tracks.push(Track { size, tier: plan.tier.unwrap_or(0), key: true });
                        true
                    }
                };
            }
            _ if refine => return Step::Still,
            _ => masked(&mut job),
        }
        Step::Encode(job)
    }

    /// Sends again, sharp, blocks the viewer got blurred that have stopped changing (see the
    /// module's docs), from `cur`: the capture sent last. A few go inline, more in an atlas
    /// picture at [`REFINE_QP`] (a masked one would be no sharper: they wait instead). `busy`, the
    /// result and the steps after it are as [`plan`](Self::plan)'s; the platform asks again after
    /// [`refine_due`](Self::refine_due).
    pub fn refine(&mut self, cur: Nv12, kbps: u32, now_us: u64, busy: bool) -> Step {
        self.clock = now_us;
        let (Some(base), false) = (self.base, self.full_key) else { return Step::Still };
        if !self.tiered || self.canvas.blurred == 0 || now_us < self.canvas.next.max(self.canvas.due) {
            return Step::Still;
        }
        if busy {
            return Step::Wait;
        }
        // A picture carries a twentieth of a second of the share.
        let budget = kbps as u64 * REFINE_SHARE / 16;
        let most = (budget * 1024 / self.canvas.cost.max(1)).clamp(64, REFINE_MAX_BLOCKS as u64) as usize;
        let blocks = self.canvas.settled(most, self.w, self.h, now_us);
        if blocks.is_empty() {
            return Step::Still;
        }
        let plan = regions::refinement(&blocks, self.w, self.h);
        if plan.route == Route::Atlas {
            if let Some(bytes) = regions::inline(&plan, cur, base) {
                self.stats.add(Route::Inline as u8, bytes.len());
                self.stats.refined.0 += 1;
                self.stats.refined.1 += bytes.len() as u64;
                self.count(bytes.len(), false);
                self.canvas.mark(&bytes, self.w, self.h, 0, now_us);
                self.canvas.spent(bytes.len() as u64, kbps, now_us);
                return Step::Packet(bytes);
            }
            let guess = pixels(&plan) * self.canvas.cost / 65536;
            if let step @ Step::Encode(_) = self.job(plan, base, kbps, now_us, true) {
                self.canvas.spent(guess, kbps, now_us);
                return step;
            }
        }
        // Its atlas encoder can't be opened now (or they fit none): later.
        self.canvas.next = now_us + REFINE_AFTER_US;
        Step::Still
    }

    /// When to call [`refine`](Self::refine) next (µs from now), while blocks are blurred.
    pub fn refine_due(&self, now_us: u64) -> Option<u64> {
        (self.tiered && self.canvas.blurred > 0 && self.base.is_some() && !self.full_key)
            .then(|| self.canvas.next.max(self.canvas.due).saturating_sub(now_us).max(1_000))
    }

    /// No encoder of the size needed, but one of the next size up: the picture goes there (its
    /// blocks stay where they are: every tier is at least as wide and as tall as the ones below).
    /// Opening one would cost an IDR and close another, which the next pictures may need again.
    fn reuse(&mut self, plan: &mut Plan) {
        let Some(need) = plan.tier.filter(|&t| t > 0) else { return };
        if !self.tracks.iter().any(|t| t.tier == need) && self.tracks.iter().any(|t| t.tier == need + 1) {
            plan.tier = Some(need + 1);
        }
    }

    fn full(&mut self, kbps: u32) -> Job {
        // The viewer's canvas is replaced: the next region packet is against this picture. An IDR
        // that was due is this one (due again if it fails: the pictures after it are P pictures).
        Job {
            atlas: None,
            kbps,
            key: std::mem::take(&mut self.full_key),
            qp: 0,
            close: Vec::new(),
            stream_kbps: kbps,
            plan: None,
            pixels: 0,
            estimate: false,
            refine: false,
        }
    }

    /// What region updates would send for `plan` (sent as a plain picture instead): bytes, and
    /// whether a whole capture is part of it (the route sends one, as the plain picture does).
    fn shadow(&self, plan: &Plan, cur: Nv12, base: u32) -> (u64, bool) {
        let header = 18 + 12 * (plan.moves.len() + plan.copies.len()) as u64;
        match plan.route {
            Route::Still => (0, false),
            Route::Moves => (header, false),
            Route::Atlas | Route::Masked => match regions::inline(plan, cur, base) {
                Some(bytes) => (bytes.len() as u64, false),
                None if plan.route == Route::Atlas => (header + pixels(plan) * self.chooser.atlas_cost / 65536, false),
                None => (header, true),
            },
            _ => (0, true),
        }
    }

    /// The atlas QP for the next window: up while the packets ran over the stream's rate, back
    /// down (to `ATLAS_QP_MIN`) once they're well under it.
    fn steer(&mut self, kbps: u32, now_us: u64) {
        let Some((start, bytes)) = self.sent else {
            self.sent = Some((now_us, 0));
            return;
        };
        let dt = now_us.saturating_sub(start);
        if dt < QP_WINDOW_US {
            return;
        }
        let rate = bytes * 8_000 / dt; // kbit/s
        if rate > kbps as u64 {
            self.qp = (self.qp + 2).min(ATLAS_QP_MAX);
        } else if rate < kbps as u64 * 6 / 10 {
            self.qp = self.qp.saturating_sub(1).max(ATLAS_QP_MIN);
        }
        self.sent = Some((now_us, 0));
    }

    /// A packet of `bytes` went out; `idr`: a full IDR (a keyframe request: either mode sends it).
    fn count(&mut self, bytes: usize, idr: bool) {
        if let Some((_, n)) = &mut self.sent {
            *n += bytes as u64;
        }
        self.chooser.count(bytes as u64, idr);
    }

    /// The atlas QP now (for the log).
    pub fn qp(&self) -> u8 {
        self.qp
    }

    /// What the coder sends while the screen changes.
    pub fn mode(&self) -> Mode {
        self.chooser.mode
    }

    /// For the log: the mode, the switches since the last call and the rates measured.
    pub fn choice(&mut self) -> String {
        self.chooser.summary()
    }

    /// Copies the changed blocks of `cur` into the atlas planes (`Job::atlas` sized).
    pub fn pack(&self, job: &Job, cur: Nv12, y: &mut [u8], ys: usize, uv: &mut [u8], uvs: usize) -> bool {
        let (Some(plan), Some(_)) = (&job.plan, job.atlas) else { return false };
        let Some(plan) = self.atlas_plan(&plan.header) else { return false };
        regions::pack(&plan, cur, y, ys, uv, uvs).is_some()
    }

    fn atlas_plan(&self, header: &[u8]) -> Option<Plan> {
        let base = u32::from_le_bytes(header.get(4..8)?.try_into().ok()?);
        regions::Update::atlas_header(header, self.w, self.h, base)
    }

    /// The atlas encoder for `job` couldn't be opened (or packed): the picture goes to the
    /// full-size encoder as a masked one, and that size isn't tried again for a while.
    pub fn unavailable(&mut self, job: &mut Job, now_us: u64) {
        let Some(size) = job.atlas.take() else { return };
        self.tracks.retain(|t| t.size != size);
        self.retry.push((size, now_us + RETRY_US));
        masked(job);
        job.key = std::mem::take(&mut self.full_key);
        job.kbps = job.stream_kbps;
        job.qp = 0;
    }

    /// The encoder failed on `job`: it starts over with an IDR (the platform reopens it).
    pub fn failed(&mut self, job: &Job) {
        match job.atlas {
            Some(size) => self.tracks.retain(|t| t.size != size),
            None => self.full_key = true,
        }
    }

    /// The packet for `job` from its encoder's access unit. None if an IDR was due and this
    /// isn't one.
    pub fn finish(&mut self, job: Job, au: &[u8], key: bool) -> Option<Packet> {
        if job.key && !key {
            self.failed(&job);
            return None;
        }
        match job.atlas {
            Some(size) => {
                if let Some(t) = self.tracks.iter_mut().find(|t| t.size == size) {
                    t.key = false;
                }
                if job.refine {
                    self.canvas.learn(au.len() as u64, job.pixels);
                    self.canvas.spent(au.len() as u64, job.stream_kbps, self.clock);
                } else {
                    self.chooser.learn(au.len() as u64, job.pixels);
                }
            }
            None if key => {
                self.full_key = false;
                // The viewer starts its atlas decoders over after a full IDR.
                if job.plan.is_none() {
                    for t in &mut self.tracks {
                        t.key = true;
                    }
                }
            }
            None => {}
        }
        self.count(au.len() + job.plan.as_ref().map_or(0, |p| p.header.len()), key && job.atlas.is_none());
        match job.plan {
            None => {
                self.stats.add(Route::Full as u8, au.len());
                // Plain video's pictures: as sharp as plain video gets (the next ones sharpen what
                // stays). An IDR, or a whole picture among region updates: the rate spent once.
                if job.estimate && !key {
                    self.canvas.clear();
                } else {
                    self.canvas.blur(self.clock);
                }
                Some(Packet { data: au.to_vec(), key, region: false })
            }
            Some(PlanBytes { mut header }) => {
                if key {
                    header[17] |= 1;
                }
                header.extend_from_slice(au);
                self.stats.add(header[16], header.len());
                if job.refine {
                    self.stats.refined.0 += 1;
                    self.stats.refined.1 += header.len() as u64;
                }
                // A refinement that went masked is no sharper than what the viewer has.
                match (job.atlas, job.refine) {
                    (Some(_), _) => self.canvas.mark(&header, self.w, self.h, job.qp, self.clock),
                    (None, false) => self.canvas.mark(&header, self.w, self.h, RATE_CONTROLLED, self.clock),
                    (None, true) => {}
                }
                Some(Packet { data: header, key: false, region: true })
            }
        }
    }

    pub fn take_stats(&mut self) -> RouteStats {
        std::mem::take(&mut self.stats)
    }

    /// The packet just sent has frame id `id`: its capture is the next base.
    pub fn commit(&mut self, id: u32) {
        self.base = Some(id);
    }

    /// The viewer lost the canvas (a keyframe request): start over with a full IDR.
    pub fn reset(&mut self) {
        self.base = None;
        self.full_key = true;
    }
}

impl Canvas {
    fn new(w: u16, h: u16) -> Self {
        let (cols, rows) = ((w as usize).div_ceil(8), (h as usize).div_ceil(8));
        Canvas {
            cols,
            qp: vec![0; cols * rows],
            changed: vec![0; cols * rows],
            blurred: 0,
            next: 0,
            due: u64::MAX,
            cost: REFINE_COST_START,
        }
    }

    /// A picture of plain video replaced it.
    fn clear(&mut self) {
        self.qp.fill(0);
        self.blurred = 0;
        self.due = u64::MAX;
    }

    /// A whole picture sent once replaced it.
    fn blur(&mut self, now_us: u64) {
        self.qp.fill(RATE_CONTROLLED);
        self.changed.fill((now_us / 1000) as u32);
        self.blurred = self.qp.len();
        self.due = self.due.min(now_us + REFINE_AFTER_US);
    }

    fn set(&mut self, i: usize, qp: u8, now_us: u64) {
        match (self.qp[i] > REFINE_QP, qp > REFINE_QP) {
            (false, true) => {
                self.blurred += 1;
                self.due = self.due.min(now_us + REFINE_AFTER_US);
            }
            (true, false) => self.blurred -= 1,
            _ => {}
        }
        self.qp[i] = qp;
        self.changed[i] = (now_us / 1000) as u32;
    }

    /// The viewer pasted `packet` (a region packet as sent, on a `w`×`h` canvas): its copies are
    /// as sharp as `qp` now, its moves as the blocks they came from.
    fn mark(&mut self, packet: &[u8], w: u16, h: u16, qp: u8, now_us: u64) {
        let Some(base) = packet.get(4..8) else { return };
        let base = u32::from_le_bytes(base.try_into().unwrap());
        let Some(update) = regions::Update::decode(packet, (w as u32, h as u32), base.wrapping_add(1)) else { return };
        // Moves read the canvas as it was before the packet.
        let mut moved = Vec::new();
        for m in &update.plan.moves {
            let (dx, dy) = (m.src_x as i64 - m.dst.x as i64, m.src_y as i64 - m.dst.y as i64);
            for (i, r) in blocks(self.cols, m.dst) {
                let (x, y) = (r.x as i64 + dx, r.y as i64 + dy);
                let mut worst = 0;
                for by in y / 8..=(y + r.h as i64 - 1) / 8 {
                    for bx in x / 8..=(x + r.w as i64 - 1) / 8 {
                        worst = worst.max(self.qp[by as usize * self.cols + bx as usize]);
                    }
                }
                moved.push((i, worst));
            }
        }
        for (i, q) in moved {
            self.set(i, q, now_us);
        }
        for c in &update.plan.copies {
            for (i, _) in blocks(self.cols, c.dst) {
                self.set(i, qp, now_us);
            }
        }
    }

    /// Up to `most` blurred blocks unchanged for [`REFINE_AFTER_US`], in raster order (on a
    /// `w`×`h` canvas); and when to look again.
    fn settled(&mut self, most: usize, w: u16, h: u16, now_us: u64) -> Vec<Rect> {
        let now = (now_us / 1000) as u32;
        let after = (REFINE_AFTER_US / 1000) as u32;
        let mut out = Vec::new();
        let mut soonest = u32::MAX; // ms
        for (i, (&qp, &changed)) in self.qp.iter().zip(&self.changed).enumerate() {
            if qp <= REFINE_QP {
                continue;
            }
            let age = now.wrapping_sub(changed);
            if age < after {
                soonest = soonest.min(after - age);
            } else if out.len() == most {
                soonest = 0;
            } else {
                let (x, y) = (i % self.cols * 8, i / self.cols * 8);
                out.push(Rect { x: x as u16, y: y as u16, w: (w as usize - x).min(8) as u16, h: (h as usize - y).min(8) as u16 });
            }
        }
        // The ones taken are due again if their picture doesn't make it.
        self.due = match soonest {
            u32::MAX if out.is_empty() => u64::MAX,
            u32::MAX => now_us + REFINE_AFTER_US,
            ms => now_us + ms as u64 * 1000,
        };
        out
    }

    /// A refinement of `bytes` went out: the next waits as long as the share of `kbps` needs to
    /// carry it.
    fn spent(&mut self, bytes: u64, kbps: u32, now_us: u64) {
        self.next = now_us + bytes * 800_000 / (kbps.max(1) as u64 * REFINE_SHARE);
    }

    fn learn(&mut self, bytes: u64, pixels: u64) {
        if pixels >= 4096 {
            self.cost = (self.cost * 3 + bytes * 65536 / pixels) / 4;
        }
    }
}

/// The 8 px blocks of `r` (on the grid): index in a canvas `cols` blocks wide, and the block.
fn blocks(cols: usize, r: Rect) -> impl Iterator<Item = (usize, Rect)> {
    let (x0, x1) = (r.x as usize / 8, (r.x as usize + r.w as usize).div_ceil(8));
    let (y0, y1) = (r.y as usize / 8, (r.y as usize + r.h as usize).div_ceil(8));
    let (right, bottom) = (r.x as usize + r.w as usize, r.y as usize + r.h as usize);
    (y0..y1).flat_map(move |by| {
        (x0..x1).map(move |bx| {
            let (x, y) = (bx * 8, by * 8);
            (by * cols + bx, Rect { x: x as u16, y: y as u16, w: (right - x).min(8) as u16, h: (bottom - y).min(8) as u16 })
        })
    })
}

/// A full-size picture of which the viewer pastes only the listed blocks: the copies' sources are
/// their destinations.
fn masked(job: &mut Job) {
    let Some(plan) = &mut job.plan else { return };
    let h = &mut plan.header;
    h[16] = Route::Masked as u8;
    h[17] = 0;
    let moves = u16::from_le_bytes([h[12], h[13]]) as usize;
    for at in (18 + 12 * moves..h.len()).step_by(12) {
        h.copy_within(at + 4..at + 8, at);
    }
    job.atlas = None;
}

/// The changes from `prev` to `cur` (`tiered`: as [`RegionCoder::new`]'s).
pub fn analyze(tiered: bool, prev: Nv12, cur: Nv12) -> Option<Plan> {
    if tiered { regions::analyze_tiered(prev, cur) } else { regions::analyze(prev, cur) }
}

/// The pixels an atlas picture carries (its copies).
fn pixels(plan: &Plan) -> u64 {
    plan.copies.iter().map(|c| c.dst.w as u64 * c.dst.h as u64).sum()
}

/// Region updates or plain pictures, whichever costs less now. The mode in use is measured over
/// windows of [`WINDOW_US`]; the other one is known from when it was last used, or estimated.
/// It starts with plain pictures: region updates are used once they are shown to cost less.
///
/// - Plain pictures are still analysed (a millisecond or two at 4K, while the encoder works on
///   them: plain video's frame rate): what region updates would have sent for them is estimated (moves and inline blocks exactly, atlas pictures at the
///   bytes per pixel the atlas encoders have been producing), corrected by how the estimate
///   compared with the rate measured the last time region updates were tried. Region updates are
///   tried when the estimate is lower; the first window decides: cheaper, they stay; otherwise
///   back to plain pictures, and the next try waits twice as long (four times if the two cost
///   about the same: trying again gains little), unless the estimate is less than half the plain
///   rate. The correction fades while it keeps region updates from another try.
/// - Region updates over [`COMPARE_MIN_KBPS`] switch to plain pictures when the plain rate measured
///   last is lower (5% leeway), or check it again when the content changed (their own rate halved
///   or doubled since it was measured). A check is judged by its first window like a try (and
///   waited for the same way); it costs a plain picture referring to an old one, worth it only
///   when the answer may have changed, so none while the content stays the same.
/// - A try or a check ends as soon as its window has sent more than the other mode would have in
///   a whole window, and so does region updates' turn once they have sent more than plain
///   pictures would: a few pictures, not half a second. What they saved before in their turn
///   counts (up to [`CREDIT_US`] of it): a burst of a few pictures doesn't end it, only for plain
///   pictures to cost more again right after.
///
/// The first plain picture after region updates refers to an old picture of the full-size encoder
/// and an IDR is sent in either mode: neither is measured.
struct Chooser {
    mode: Mode,
    win: Option<Window>,
    /// Don't measure the next picture.
    skip: bool,
    /// The rate (kbit/s) since the last switch, the windows averaged.
    rate: Option<u64>,
    /// After a switch: the rate of the mode left, the first window is judged by it.
    left: Option<u64>,
    /// After a switch to region updates: the estimate (uncorrected) it was made on.
    trial: Option<u64>,
    /// The plain rate measured last, and the region updates' rate (or estimate) it was measured
    /// against.
    plain: Option<(u64, u64)>,
    /// Per mode: no switch to it before (unless it clearly wins), and how long the next wait is.
    next: [u64; 2],
    backoff: [u64; 2],
    last_switch: Option<u64>,
    /// What region updates saved in this turn (kbit/s × µs; less than 0: cost more).
    credit: i64,
    /// Region updates' measured rate over the estimate made from plain pictures (‰, at least 1000:
    /// they send more pictures a second than plain video does).
    k: u64,
    /// Atlas bytes per changed pixel (× 65536).
    atlas_cost: u64,
    switches: u32,
}

#[derive(Clone, Copy)]
struct Window {
    start: u64,
    bytes: u64,
    frames: u32,
    /// Plain pictures compared with the one before (while encoding: not quite the ones counted
    /// in `frames`), what region updates would have sent for them, and how many of those send a
    /// whole capture too (as much as an average plain picture).
    estimated: u32,
    shadow: u64,
    whole: u32,
}

impl Window {
    fn at(start: u64) -> Self {
        Window { start, bytes: 0, frames: 0, estimated: 0, shadow: 0, whole: 0 }
    }

    /// What region updates would have sent (bytes) for the pictures counted.
    fn guess(&self) -> Option<u64> {
        if self.estimated == 0 || self.frames == 0 {
            return None;
        }
        let shadow = self.shadow + self.whole as u64 * self.bytes / self.frames as u64;
        Some(shadow * self.frames as u64 / self.estimated as u64)
    }
}

impl Chooser {
    fn new() -> Self {
        Chooser {
            mode: Mode::Plain,
            win: None,
            skip: false,
            rate: None,
            left: None,
            trial: None,
            plain: None,
            next: [0; 2],
            backoff: [BACKOFF_MIN_US; 2],
            last_switch: None,
            credit: 0,
            k: 1000,
            atlas_cost: ATLAS_COST_START,
            switches: 0,
        }
    }

    fn count(&mut self, bytes: u64, idr: bool) {
        if std::mem::take(&mut self.skip) || idr {
            // The window starts again at the next picture.
            self.win = None;
            return;
        }
        if let Some(w) = &mut self.win {
            w.bytes += bytes;
            w.frames += 1;
        }
    }

    fn estimated(&mut self, bytes: u64, whole: bool) {
        if let Some(w) = &mut self.win {
            w.estimated += 1;
            w.shadow += bytes;
            w.whole += whole as u32;
        }
    }

    fn learn(&mut self, bytes: u64, pixels: u64) {
        if pixels > 0 {
            let cost = (bytes * 65536 / pixels).min(4 << 16);
            self.atlas_cost = (self.atlas_cost * 7 + cost) / 8;
        }
    }

    /// The rate (kbit/s) the mode in use is held to now: the other one's after a switch, else for
    /// region updates the plain rate measured last.
    fn bar(&self) -> Option<u64> {
        match (self.mode, self.left) {
            (_, Some(left)) => Some(left),
            (Mode::Regions, None) => self.plain.map(|(p, _)| p),
            (Mode::Plain, None) => None,
        }
    }

    /// Before each picture: closes the window once it is long enough (or already over the bar),
    /// and decides.
    fn tick(&mut self, now: u64) {
        let Some(w) = self.win else {
            self.win = Some(Window::at(now));
            return;
        };
        let dt = now.saturating_sub(w.start);
        // More than the bar allows for a whole window (5% leeway): no need to wait for the rest.
        let credit = if self.mode == Mode::Regions { self.credit.max(0) as u64 } else { 0 };
        let over = w.frames >= WINDOW_MIN_FRAMES / 2
            && self.bar().is_some_and(|bar| w.bytes * 8_000 * 20 > bar.saturating_mul(WINDOW_US * 21) + credit * 20);
        if dt < WINDOW_US && !over {
            return;
        }
        self.win = Some(Window::at(now));
        if w.frames < WINDOW_MIN_FRAMES && !over {
            return;
        }
        let r = w.bytes * 8_000 / dt.max(1);
        let rate = if over { r } else { self.rate.map_or(r, |old| (old + r) / 2) };
        self.rate = Some(rate);
        if let (Mode::Regions, Some(plain)) = (self.mode, self.bar()) {
            let saved = (plain * dt) as i64 - (w.bytes * 8_000) as i64;
            self.credit = (self.credit + saved).min((plain * CREDIT_US) as i64);
        }
        let settled = self.last_switch.is_none_or(|t| now >= t + SETTLE_US);
        match self.mode {
            Mode::Regions => {
                if let Some(plain) = self.left.take() {
                    if let Some(guess) = self.trial.take() {
                        // Ended early: what it sent counts as the whole window's, the rest is
                        // unknown.
                        let rate = if over { w.bytes * 8_000 / dt.max(WINDOW_US) } else { rate };
                        self.k = (rate * 1000 / guess.max(1)).clamp(1000, 8000);
                    }
                    // What the content costs either way now.
                    self.plain = Some((plain, rate));
                    let close = close(rate, plain);
                    if rate > plain {
                        return self.judge(Mode::Plain, Mode::Regions, close, now);
                    }
                    self.judge(Mode::Regions, Mode::Plain, close, now);
                    return;
                }
                if rate < COMPARE_MIN_KBPS {
                    return;
                }
                let waited = settled && now >= self.next[Mode::Plain as usize];
                let go = match self.plain {
                    // More than plain pictures, what they saved before used up: clearly more, at
                    // once; a little, not right after a switch.
                    Some((plain, _)) if rate * 20 > plain * 21 => self.credit < 0 && (rate * 2 > plain * 3 || waited),
                    Some((_, then)) => waited && (rate * 2 < then || rate > then * 2),
                    None => waited,
                };
                if go {
                    self.switch(Mode::Plain, Some(rate), None, now);
                }
            }
            Mode::Plain => {
                if let Some(regions) = self.left.take() {
                    self.plain = Some((rate, regions));
                    let close = close(rate, regions);
                    if rate >= regions {
                        return self.judge(Mode::Regions, Mode::Plain, close, now);
                    }
                    self.judge(Mode::Plain, Mode::Regions, close, now);
                    return;
                }
                let Some(shadow) = w.guess() else {
                    self.plain = Some((rate, self.plain.map_or(rate, |(_, then)| then)));
                    return;
                };
                let raw = shadow * 8_000 / dt.max(1);
                // The correction comes from a single window, perhaps a burst, and only another try
                // can put it right: most of it is forgotten with each wait, or there would be none.
                let regions = Mode::Regions as usize;
                if self.k > 1000 && now >= self.next[regions] && raw * self.k / 1000 * 20 >= rate * 19 {
                    self.k = 1000 + (self.k - 1000) / 4;
                    self.next[regions] = now + BACKOFF_MIN_US;
                }
                let guess = raw * self.k / 1000;
                self.plain = Some((rate, guess));
                let clear = guess * 2 < rate;
                if guess * 20 < rate * 19 && settled && (clear || now >= self.next[Mode::Regions as usize]) {
                    self.switch(Mode::Regions, Some(rate), Some(raw), now);
                }
            }
        }
    }

    /// A switch was judged: `winner` is used, `loser` waits longer than last time before it's tried
    /// (a plain rate measured is believed as long); much longer if they cost about the same (`close`):
    /// trying again would gain little.
    fn judge(&mut self, winner: Mode, loser: Mode, close: bool, now: u64) {
        let l = loser as usize;
        self.next[l] = now + self.backoff[l];
        self.backoff[l] = (self.backoff[l] * if close { 4 } else { 2 }).min(BACKOFF_MAX_US);
        self.backoff[winner as usize] = BACKOFF_MIN_US;
        if self.mode != winner {
            self.switch(winner, None, None, now);
        }
    }

    fn switch(&mut self, to: Mode, left: Option<u64>, trial: Option<u64>, now: u64) {
        self.mode = to;
        self.left = left;
        self.trial = trial;
        self.rate = None;
        self.credit = 0;
        self.win = Some(Window::at(now));
        self.skip = to == Mode::Plain;
        self.last_switch = Some(now);
        self.switches += 1;
    }

    /// `mode plain (2 switches) plain 21.5 Mbit/s est ×1.8`
    fn summary(&mut self) -> String {
        let mode = match self.mode {
            Mode::Regions => "regions",
            Mode::Plain => "plain",
        };
        let mut out = format!("mode {mode} ({} switches)", std::mem::take(&mut self.switches));
        if let Some((p, _)) = self.plain {
            out += &format!(" plain {:.1} Mbit/s", p as f64 / 1000.0);
        }
        if let Some(r) = self.rate {
            out += &format!(" now {:.1} Mbit/s", r as f64 / 1000.0);
        }
        out + &format!(" est ×{:.1} atlas {:.3} B/px", self.k as f64 / 1000.0, self.atlas_cost as f64 / 65536.0)
    }
}

/// Two rates within 10% of each other.
fn close(a: u64, b: u64) -> bool {
    a.max(b) * 10 <= a.min(b) * 11
}

/// An atlas encoder's share: twice its area's share of the stream (its pictures are new blocks,
/// little to predict from), at least `ATLAS_MIN_KBPS`, at most the stream's.
fn atlas_kbps(kbps: u32, (aw, ah): (u16, u16), (w, h): (u16, u16)) -> u32 {
    let share = kbps as u64 * aw as u64 * ah as u64 * 2 / (w as u64 * h as u64).max(1);
    (share as u32).max(ATLAS_MIN_KBPS).min(kbps)
}

#[cfg(test)]
mod tests;
