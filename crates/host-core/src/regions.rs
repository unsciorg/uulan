//! The host half of region updates (`uulan_core::regions`): for each capture, which route it
//! takes, which encoder gets it, when an encoder must start with an IDR, and the bit rate of an
//! atlas encoder. The platform keeps the captures and the hardware encoders and does as told:
//!
//! 1. [`RegionCoder::plan`] with the capture sent last and this one,
//! 2. for [`Step::Encode`]: close the encoders in `close`, open the atlas encoder if it has none
//!    of that size ([`RegionCoder::unavailable`] if that fails), [`RegionCoder::part`] the atlas,
//!    encode, then [`RegionCoder::finish`] ([`RegionCoder::failed`] if encoding failed),
//! 3. send the packet and [`RegionCoder::commit`] its frame id: this capture is the next base.
//!
//! The full-size encoder is one long stream: plain frames (the viewer decodes them and replaces its
//! canvas) and masked ones (it pastes only the changed blocks). Each atlas size has its own
//! stream; at most [`MAX_ATLAS`] are open, least recently used closed first, as the viewer does.
//!
//! 4:4:4 ([`RegionCoder::with_chroma_444`]) takes the same encoders and the same way through them: only
//! [`regions::pack`] and [`regions::halve`] read the pixels. Two things follow from its whole pictures
//! being 4:2:0: they are always compared first and go masked, so that what stands still on the viewer's
//! canvas keeps its full chroma, and what they do replace is blurred, to be refined like the rest.
//!
//! The platform may keep two jobs in flight. After a region job, compare against its capture
//! and use [`RegionCoder::decide_after`] with that job. Only the second header uses a provisional
//! base. Publish in submission order, including ready moves/inline packets, and discard the tail on
//! failure. A plain picture may reset all atlas references, so wait for it before planning a
//! dependent update. Refinement always reads the committed canvas.
//!
//! Region updates should cost about what plain video would, or less. Some content defeats them
//! (scrolling text the block search can't follow, video, gradients: every changed block is sent as
//! new, where plain video predicts it from the previous picture), so the coder measures what it
//! sends and switches to plain pictures ([`Mode::Plain`]) where they cost more; see [`Chooser`].
//! What they send is never made blurrier to cost less ([`ATLAS_QP`]).
//!
//! A whole 4K picture takes the encoder over 10 ms however little of it changed, a region update a
//! few. So among plain pictures too, a change on a quiet screen (a key typed, a button under the
//! mouse, a menu) goes as a region update when that costs about the same as the whole picture: see
//! [`Quick`].
//!
//! A block is sent once, when it changes: in an atlas picture at [`ATLAS_QP`], in a masked picture
//! at whatever the rate control gave it, or in a whole picture (the IDR at the start: the stream's rate for a whole screen at once). Plain video
//! sharpens what stays the same with every picture after; here nothing sends it again, and icons
//! or text stay blurred. So the coder keeps what the viewer's canvas has (per 8 px block, the QP
//! it was sent at) and, once a blurred block has stopped changing, sends it again sharp:
//! [`RegionCoder::refine`], when [`pace::Refiner`] says ([`RegionCoder::refine_due`]). A little at a
//! time while the screen changes elsewhere; all of it at once when a scroll or a drag stops.
//! A move can carry the previous picture's compression error or a different dithering pattern
//! ([`regions::analyze_near`]).

use uulan_core::regions::{self, BiPlanar, Move, Plan, Rect, Route};

/// Atlas encoders open at once (the viewer keeps as many decoders).
pub const MAX_ATLAS: usize = 3;
/// An atlas size whose encoder couldn't be opened isn't tried again for this long.
const RETRY_US: u64 = 5_000_000;
/// The least an atlas encoder gets (kbit/s): a few glyphs at a time still need a sharp picture.
const ATLAS_MIN_KBPS: u32 = 4_000;
/// Atlas pictures are encoded at a fixed QP, not by the encoder's rate control: their blocks are
/// sent only once until refinement, so they must come out sharp however few of them change (a rate
/// spread over 120 small pictures a second leaves each too few bits). Always this one: region
/// updates are kept to what plain pictures cost by the choice between the two ([`Chooser`]), not
/// by a higher QP. Raised to 30–40 to cost less, each piece of an atlas came out a level or more
/// off on its own wherever the screen is dark and smooth, and what keeps changing (a translucent
/// window over a video) is never sent again sharper: a mosaic of squares (2026-12-18).
///
/// QPs here are on HEVC's scale. An encoder of another codec takes the one that looks the same
/// (VTSession.encode for H.264), so nothing else here has to know the codec.
pub const ATLAS_QP: u8 = 24;
/// What region updates may cost against plain pictures (‰): they bring every picture several ms
/// sooner and keep up with the frame rate.
const ALLOWANCE: u64 = 1_250;
/// What goes on elsewhere while blocks are sent again is measured over windows this long ([`Rate`]).
const RATE_WINDOW_US: u64 = 250_000;
/// The rate of a mode is measured over this long (from the first picture counted).
const WINDOW_US: u64 = 500_000;
/// A window with fewer pictures (the screen mostly still) decides nothing.
const WINDOW_MIN_FRAMES: u32 = 8;
/// Region updates below this rate (kbit/s) aren't checked against plain video: the most they could
/// lose is less than a check costs (its first plain picture refers to an old one).
const COMPARE_MIN_KBPS: u64 = 1_000;
/// Plain pictures are measured again only where they matter: while region updates take this part of
/// the session's rate.
const COMPARE_SHARE: u64 = 8;
/// A mode that just lost isn't tried again for this long (region updates, plain pictures), doubled
/// each time it loses again up to so many times that; a measured plain rate is believed as long.
/// Plain pictures wait longer: trying them takes half a second, in which every picture is late.
/// Region updates in a drag are a choice of their own: what lost at rest says nothing about them.
const BACKOFF_US: [u64; 3] = [4_000_000, 16_000_000, 4_000_000];
const BACKOFF_MOST: u64 = 16;
/// Plain pictures aren't measured for this long after an IDR or region updates: they make up for
/// what those left blurred or behind, all over the screen.
const CATCH_UP_US: u64 = 250_000;
/// Pictures further apart than this on average are few.
const SPARSE_US: u64 = 50_000;
/// So many windows of few plain pictures are skipped at most while they sharpen the screen.
const SHARPEN_WINDOWS: u8 = 2;
/// A 4K session's rate isn't turned down below this with its frame rate.
const TURNED_DOWN_KBPS: u64 = 8_000;
/// No switch sooner than this after another (unless the switch lost: back at once).
const SETTLE_US: u64 = 2_000_000;
/// Region updates have an account at the rate they may cost. What they saved counts for this long at
/// most: a burst (a window that opens) is paid from it. Overdrawn by the window the plain rate was
/// measured over ([`WINDOW_US`] at least) they are left for plain pictures.
const CREDIT_US: u64 = 1_000_000;
/// That rate (kbit/s) at least: after typing, the first moving window needn't overdraw it at once.
const ACCOUNT_MIN_KBPS: u64 = 2_000;
/// And this part of the session's rate while something is dragged or scrolled: whole pictures that
/// can't keep up with it cost little, but that is no measure of what it may take.
const MOTION_SHARE: u64 = 3;
/// A drag or scroll goes on for this long after the last input: until the next notch of the wheel.
const MOTION_US: u64 = 1_000_000;
/// Input for less than this is a single notch: over before a switch to region updates would help.
const NOTCH_US: u64 = 150_000;
/// Atlas bytes per changed pixel (× 65536) before any atlas was measured: what
/// half of real sessions stay below. Too high a guess, and region updates are never tried where
/// plain pictures are cheap; too low a one is put right by the first few pictures.
const ATLAS_COST_START: u64 = 4_700;
/// The same where a single picture must not cost more than a plain one ([`Quick`]): nearly all
/// sessions stay below.
const ATLAS_COST_CAREFUL: u64 = 13_000;
/// What that start counts for (pixels), and the pictures the measured cost is averaged over.
const LEARN_START: f64 = 100_000.0;
const LEARN_PICTURES: f64 = 32.0;
/// Restore the one-code variations in shaded backgrounds. At QP 14 the encoder
/// can still flatten them differently on opposite sides of an atlas seam.
pub const REFINE_QP: u8 = 4;
/// What a block the full-size encoder's rate control sent (a masked or a whole picture) counts as:
/// about as sharp as an atlas's ([`ATLAS_QP`]). Either goes on to [`REFINE_QP`] once it stands still.
const RATE_CONTROLLED: u8 = ATLAS_QP;
/// How long a blurred block must stay the same before it is sent again.
const REFINE_AFTER_US: u64 = 200_000;
/// Refinement takes at most this share of the stream's rate (percent), a picture at a time with
/// at most [`REFINE_MAX_BLOCKS`] blocks (an atlas of 768×512 at most) and a twentieth of a second
/// of the share (a capture after it waits that long at most), and waits as long as the share needs
/// to carry it before the next.
const REFINE_SHARE: u64 = 25;
const REFINE_MAX_BLOCKS: usize = 4096;
/// With full chroma an atlas of that size takes no more.
const REFINE_MAX_BLOCKS_444: usize = 3072;
/// Small refinements go no more often than this: while the screen changes, some block stops
/// changing with nearly every capture, and each picture is in the next capture's way. (Not when
/// more are due at once: flat blocks cost little.)
const REFINE_EVERY_US: u64 = 100_000;
/// A large part of the screen left blurred (more than this part of it: something was scrolled or
/// dragged) is sent again once each block of it has stood still this long, one picture after the
/// other at up to this share of the rate (percent): the eye is on it now that it stands still, and
/// what each step of the motion left shows as faint lines. Not between two notches of a wheel,
/// though: the next would blur it again (each block waits, and the platform holds refinement back
/// while the remote input scrolls). While a large change goes on elsewhere (a window scrolling, a
/// notification sliding in), what stands still is sent again the same way, with what that leaves
/// of the rate ([`Canvas::share`]). The pictures are no larger than usual: in the encoder the
/// motion's go through, the next of those would find nothing like it to predict from.
const REFINE_LARGE: usize = 64;
const REFINE_SOON_US: u64 = 150_000;
/// The same after a drag or a scroll by the remote input: the platform holds refinement back until
/// the input is done (a button let go, a while after the last notch), so this is only for the
/// screen to catch up.
const REFINE_SOON_INPUT_US: u64 = 50_000;
const REFINE_SOON_SHARE: u64 = 75;
/// After this many inexact moves without settling (10 s at 144 fps),
/// require an exact match for one capture to bound cumulative drift.
const DRIFT_MOST: u32 = 1440;
/// Refinement's bytes per pixel (× 65536) before any was measured.
const REFINE_COST_START: u64 = 40_000;

/// A plain picture this small (a 4K one: 16 KB) may have sharpened nothing more: pixels per byte.
const QUIET_PIXELS: u64 = 512;
/// So many of them in a row, alike (no more than half as large again as the smallest), and the
/// screen is sharp: one isn't enough, the rate control makes up for a whole screen with a few small
/// pictures before the ones that sharpen it.
const QUIET_RUN: u32 = 4;
/// Plain pictures of small changes after which the screen counts as sharp, however large they still
/// are (it takes about 15, at 8 Mbit/s as at 80).
const QUIET_PICTURES: u32 = 24;
/// A change over more than this part of the screen isn't a small one.
const QUIET_AREA: u64 = 16;
/// How many of the pixels quick updates send are sent again sharp is learned from this many on (all
/// of them before that).
const QUICK_LEARN_PIXELS: u64 = 1 << 18;
/// After so many captures in a row that cost more as a region update, the next go straight to the
/// encoder and are compared meanwhile, until one would have cost no more.
const QUICK_MISSES: u32 = 2;
/// After so many captures in a row no further apart than this, something moves: that is for
/// [`Chooser`], the full-size encoder spends less on each picture then. Unless the region updates
/// take less than [`LIGHT_KBPS`]: too little to wait for whole pictures, however fast it moves (a
/// spinner, a blinking cursor).
const QUICK_MOVING: u32 = 6;
const LIGHT_KBPS: u64 = ACCOUNT_MIN_KBPS;
const QUICK_APART_US: u64 = 25_000;
/// What quick updates saved and may spend again is kept up to this much of the stream (µs).
const QUICK_CREDIT_US: u64 = 25_000;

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
    /// Submit this job (or enqueue it directly when [`Job::ready`]).
    Encode(Job),
    /// Finish the full-size encoder's pictures in flight first, then plan this capture again.
    Wait,
}

#[derive(Debug, PartialEq, Eq)]
pub struct ExtraAtlas {
    pub size: (u16, u16),
    pub kbps: u32,
    pub key: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Job {
    /// A second independent track in this same frame. Both results commit together.
    pub second: Option<ExtraAtlas>,
    /// The atlas size, or None for the full-size encoder (the whole capture).
    pub atlas: Option<(u16, u16)>,
    pub kbps: u32,
    /// Start this picture with an IDR.
    pub key: bool,
    /// An atlas picture's fixed QP (0: the encoder's rate control, at `kbps`).
    pub qp: u8,
    /// Atlas sizes the viewer lets go of (it keeps a few decoders): their encoders may be closed, or
    /// kept for later (the next picture of one is an IDR).
    pub close: Vec<(u16, u16)>,
    /// The stream's rate (the full-size encoder's).
    stream_kbps: u32,
    /// None: a plain full picture (no region header).
    plan: Option<PlanBytes>,
    /// An atlas picture's changed pixels (what its bytes are learned per), or a plain picture's
    /// that was compared first ([`Quick`]).
    pixels: u64,
    /// A picture of plain video: the ones after it sharpen what it left blurred.
    pub video: bool,
    /// Once the picture is with the encoder, [`analyze`] the capture against the one before and
    /// give the coder the result ([`RegionCoder::estimate`]): what region updates would send.
    pub estimate: bool,
    /// Time of this capture's plan, independent of later submissions.
    planned_us: u64,
    /// Blocks sent again sharp ([`RegionCoder::refine`]), not a capture.
    refine: bool,
}

impl Job {
    fn new(kbps: u32, key: bool, planned_us: u64, plan: Option<PlanBytes>) -> Self {
        Self {
            atlas: None,
            second: None,
            kbps,
            key,
            qp: 0,
            close: Vec::new(),
            stream_kbps: kbps,
            plan,
            pixels: 0,
            video: false,
            estimate: false,
            planned_us,
            refine: false,
        }
    }

    /// Only region pictures preserve the viewer's atlas references on an unexpected IDR.
    pub fn region(&self) -> bool {
        self.plan.is_some()
    }

    /// A move/inline packet queued behind a picture. No hardware submission is needed.
    pub fn ready(&self) -> bool {
        self.plan.as_ref().is_some_and(|p| p.header[16] == Route::Moves as u8 || p.header[16] == Route::Inline as u8)
    }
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
    // Local to this job: a second plan can be in flight before this one commits.
    near: bool,
}

struct SentRegion {
    packet: Vec<u8>,
    qp: u8,
    near: bool,
    now_us: u64,
    /// Blocks sent again: what changed is how sharp they are, not since when they stand still.
    again: bool,
}

struct Track {
    size: (u16, u16),
    /// Its tier (1..=7, see `Plan::tier`).
    tier: u8,
    key: bool,
    /// Where the picture before put what ([`regions::stick`]).
    last: Vec<Move>,
}

pub struct RegionCoder {
    w: u16,
    h: u16,
    tiered: bool,
    dual: bool,
    chroma_444: bool,
    /// The frame id the viewer's canvas is at (None: send a full IDR).
    base: Option<u32>,
    full_key: bool,
    /// Least recently used first.
    tracks: Vec<Track>,
    retry: Vec<((u16, u16), u64)>,
    stats: RouteStats,
    chooser: Chooser,
    canvas: Canvas,
    /// The region packet sent last, its blocks' QP and when, until `canvas` knows ([`Self::sent`]).
    unmarked: Option<SentRegion>,
    quick: Quick,
    /// Atlas encoders can be had at once ([`Self::atlases_ready`]).
    ready: bool,
    /// The remote input was dragging or scrolling something at the last capture.
    input: bool,
}

/// Region updates among plain pictures ([`Mode::Plain`]), for small changes on a quiet screen.
///
/// The screen is quiet once the plain pictures are down to what one costs with hardly a change:
/// the ones before still sharpened what had changed (nothing else would do it). Then a capture is
/// compared before it is encoded (not while it is: a millisecond or two later, if it goes as a
/// plain picture after all) and goes as a region update if that (and sending it again sharp) costs
/// no more than a plain picture would, by what the last ones cost; what is saved may make up for a
/// later one. Where that keeps failing ([`QUICK_MISSES`]) the comparison gets out of the way again.
/// Region updates that take less than [`LIGHT_KBPS`] go whatever a plain picture costs.
struct Quick {
    quiet: bool,
    /// The change looked at last was large ([`QUIET_AREA`]).
    large: bool,
    /// Small plain pictures alike in a row, the smallest and the largest (bytes), and how many it
    /// takes ([`QUIET_RUN`]; one, after a change that wasn't large on a quiet screen).
    run: (u32, u64, u64),
    need: u32,
    /// Plain pictures since a large change, and the smallest.
    tries: u32,
    least: u64,
    /// When the last plain picture was finished.
    last: u64,
    /// When the last capture came, and how many in a row came soon after the one before.
    capture: u64,
    moving: u32,
    /// What a plain picture costs with hardly a change (bytes), and each changed pixel of one that
    /// was compared first (× 65536; None: none was yet, nothing more is expected).
    whole: u64,
    per_pixel: Option<u64>,
    /// Captures in a row a region update would have cost more for.
    misses: u32,
    /// The plain picture begun last has none before it in flight; its changed pixels, if it was
    /// compared while it was encoded.
    alone: bool,
    seen: u64,
    /// Pixels sent in atlas pictures and, once they stopped changing, again sharp (what keeps
    /// changing isn't).
    pixels: u64,
    again: u64,
    /// Bytes saved (less than 0: an atlas picture cost more than it was taken for).
    credit: i64,
    /// Bytes left of [`LIGHT_KBPS`] now, and whether the change looked at last took no more.
    free: u64,
    light: bool,
}

/// Bytes sent lately: in the window since `start` (µs, [`RATE_WINDOW_US`] long at most) and the one
/// before it.
#[derive(Default)]
struct Rate {
    start: u64,
    bytes: u64,
    before: u64,
}

impl Rate {
    fn add(&mut self, bytes: u64, now_us: u64) {
        self.roll(now_us);
        self.bytes += bytes;
    }

    fn roll(&mut self, now_us: u64) {
        let dt = now_us.saturating_sub(self.start);
        if dt >= RATE_WINDOW_US {
            self.before = if dt < 2 * RATE_WINDOW_US { self.bytes } else { 0 };
            (self.start, self.bytes) = (now_us, 0);
        }
    }

    /// kbit/s over the two windows (none after them).
    fn kbps(&self, now_us: u64) -> u64 {
        let dt = now_us.saturating_sub(self.start);
        match dt < RATE_WINDOW_US {
            true => (self.before + self.bytes) * 8_000 / (dt + RATE_WINDOW_US),
            false if dt < 2 * RATE_WINDOW_US => self.bytes * 8_000 / dt,
            false => 0,
        }
    }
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
    /// Refinement's bytes per pixel (× 65536): what sending a block again costs.
    cost: u64,
    /// The last change of a large part of it (µs), and whether the last refinement was of what that
    /// left blurred ([`REFINE_LARGE`]).
    moved: u64,
    soon: bool,
    /// The large change was a drag or a scroll by the remote input ([`REFINE_SOON_INPUT_US`]).
    input: bool,
    /// What all but refinement sent lately: what goes on elsewhere while it is sent again.
    others: Rate,
    /// The last refinement took as many blocks as a picture may: the next needn't wait
    /// [`REFINE_EVERY_US`], however few bytes it took.
    more: bool,
    /// Captures that moved something inexactly since the last repair.
    drift: u32,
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
            dual: false,
            chroma_444: false,
            base: None,
            full_key: true,
            tracks: Vec::new(),
            retry: Vec::new(),
            stats: RouteStats::default(),
            chooser: Chooser::new(),
            canvas: Canvas::new(w, h),
            unmarked: None,
            quick: Quick::new(),
            ready: true,
            input: false,
        }
    }

    /// Enabled only when both peers negotiated UHR3.
    pub fn with_dual_atlas(mut self, enabled: bool) -> Self {
        self.dual = self.tiered && enabled;
        self
    }

    /// The captures are 4:4:4 and so is the viewer's canvas (CAP_444).
    pub fn with_chroma_444(mut self, enabled: bool) -> Self {
        self.chroma_444 = self.tiered && enabled;
        self
    }

    /// Updates the session's target frame rate so the mode chooser can trigger region updates
    /// when full-size encoding falls short of it on localized changes.
    pub fn set_target_fps(&mut self, fps: u32) {
        self.chooser.target_fps = fps;
    }

    /// Whether atlas encoders can be had at once. Until then changes go as plain pictures (or
    /// without an encoder): opening the first one takes a few hundred milliseconds. True unless
    /// told otherwise.
    pub fn atlases_ready(&mut self, ready: bool) {
        self.ready = ready;
    }

    pub fn size(&self) -> (u16, u16) {
        (self.w, self.h)
    }

    /// `prev`: the capture sent last (None after a keyframe request or a failure: a full IDR);
    /// `busy`: pictures of the full-size encoder are in flight.
    pub fn plan(&mut self, prev: Option<BiPlanar>, cur: BiPlanar, force_key: bool, kbps: u32, now_us: u64, busy: bool) -> Step {
        let Some(step) = self.begin(prev.is_some(), force_key, kbps, now_us, busy) else {
            let plan = analyze(self.tiered, self.near(), prev.unwrap(), cur);
            return self.decide(plan, cur, kbps, now_us);
        };
        if let (Step::Encode(Job { estimate: true, .. }), Some(prev)) = (&step, prev) {
            self.estimate(analyze(self.tiered, true, prev, cur), cur, now_us);
        }
        step
    }

    /// Whether [`analyze`] may take what moved for the same but for dithering.
    pub fn near(&self) -> bool {
        self.canvas.drift < DRIFT_MOST
    }

    /// [`plan`](Self::plan) in steps, for a coder behind a lock that the full-size encoder's
    /// output needs too: the step if it is known without comparing the captures (plain pictures
    /// are encoded first and compared while the encoder works: see [`Job::estimate`]; on a quiet
    /// screen the other way around: see [`Quick`]). None:
    /// [`analyze`] them, a millisecond or two at 4K, without the lock, then [`decide`](Self::decide).
    pub fn begin(&mut self, has_prev: bool, force_key: bool, kbps: u32, now_us: u64, busy: bool) -> Option<Step> {
        self.begin_paced(has_prev, force_key, kbps, self.chooser.target_fps, 1, false, now_us, busy)
    }

    /// [`begin`](Self::begin) with the stream's `target_fps` and how many captures arrived from the
    /// display since the previous planned step (`offered` > 1 when the encoder or its ASIC pacer
    /// coalesced intermediate captures).
    pub fn begin_paced(
        &mut self,
        has_prev: bool,
        force_key: bool,
        kbps: u32,
        target_fps: u32,
        offered: u32,
        interacting: bool,
        now_us: u64,
        busy: bool,
    ) -> Option<Step> {
        self.sent();
        if force_key {
            self.full_key = true;
        }
        if target_fps > 0 {
            self.chooser.target_fps = target_fps;
        }
        self.chooser.kbps = kbps as u64;
        self.chooser.interact(interacting && self.chooser.target_fps > 60, now_us);
        self.input = interacting;
        self.chooser.sharpened(self.quick.quiet);
        self.chooser.tick(now_us, self.ready);
        self.quick.captured(now_us);
        if self.base.is_none() || !has_prev || self.full_key {
            if offered > 0 {
                self.chooser.note_offered(offered);
            }
            return Some(Step::Encode(self.full(kbps, now_us)));
        }
        if self.chooser.mode == Mode::Regions {
            // Plain pictures after them sharpen first.
            self.quick.unsettle();
        }
        // Region packets, and the masked pictures 4:4:4 has for plain ones, need the canvas before.
        let compare = self.chooser.mode == Mode::Regions || self.chroma_444;
        if compare && busy {
            return Some(Step::Wait);
        }
        if offered > 0 {
            self.chooser.note_offered(offered);
        }
        if compare || self.tiered && self.quick.ready() && !busy {
            return None;
        }
        (self.quick.alone, self.quick.seen) = (!busy, 0);
        Some(Step::Encode(Job { estimate: true, video: true, ..self.full(kbps, now_us) }))
    }

    /// For a plain picture ([`Job::estimate`]): the capture compared with the one before.
    pub fn estimate(&mut self, plan: Option<Plan>, cur: BiPlanar, now_us: u64) {
        if self.chooser.mode != Mode::Plain {
            return;
        }
        self.compared(plan.as_ref(), cur, now_us);
    }

    fn compared(&mut self, plan: Option<&Plan>, cur: BiPlanar, now_us: u64) {
        self.guess(plan, cur, self.base.unwrap_or(0));
        self.seen(plan);
        let Some(plan) = plan.filter(|p| p.route != Route::Still) else { return };
        if self.quick.quiet {
            let base = self.base.unwrap_or(0);
            let packet = match plan.route {
                Route::Full => None,
                Route::Moves => Some(plan.header(base, self.w, self.h).len()),
                _ => regions::inline(plan, cur, base).map(|b| b.len()),
            };
            let cost = self.cost(plan, packet, now_us);
            let fits = cost.is_some_and(|c| self.quick.spend(c) | self.fits(plan, packet, c).is_some());
            self.quick.light &= cost.is_some();
            self.quick.misses = if fits { 0 } else { self.quick.misses.saturating_add(1) };
            if self.quick.alone {
                self.quick.seen = pixels(plan);
            }
        }
    }

    /// What region updates would send for the change a plain picture carries: counted for
    /// [`Chooser`].
    fn guess(&mut self, plan: Option<&Plan>, cur: BiPlanar, base: u32) {
        let canvas_px = self.w as u64 * self.h as u64;
        let (bytes, whole, region_px) = plan.map_or((0, true, canvas_px), |p| self.shadow(p, cur, base));
        // A local change: region updates encode half the canvas at most (nothing for moves and
        // inline blocks), so the encoder manages many more of them.
        let local = self.tiered && !whole && region_px * 2 <= canvas_px;
        self.chooser.estimated(bytes, whole, local);
    }

    /// The change a plain picture carries.
    fn seen(&mut self, plan: Option<&Plan>) {
        let large = plan.is_none_or(|p| {
            p.route == Route::Full || (moved(p) + pixels(p)) * QUIET_AREA > self.w as u64 * self.h as u64
        });
        self.quick.large = large;
        if large {
            self.quick.unsettle();
        }
    }

    /// The step for a capture compared with the last committed picture.
    pub fn decide(&mut self, plan: Option<Plan>, cur: BiPlanar, kbps: u32, now_us: u64) -> Step {
        self.decide_after(plan, cur, kbps, now_us, None)
    }

    /// At most one older region picture may be pending. Its source is the comparison input.
    /// Predict its id only for the header, never advance the committed canvas here.
    pub fn decide_after(&mut self, plan: Option<Plan>, cur: BiPlanar, kbps: u32, now_us: u64, prior: Option<&Job>) -> Step {
        let video = self.chooser.mode == Mode::Plain;
        let (Some(base), false, Some(plan)) = (self.base, self.full_key, plan) else {
            return Step::Encode(Job { video, ..self.full(kbps, now_us) });
        };
        if prior.is_some_and(|p| !p.region()) {
            return Step::Wait;
        }
        let base = base.wrapping_add(prior.is_some() as u32);
        let packet = match plan.route {
            Route::Still => {
                self.stats.add(Route::Still as u8, 0);
                self.chooser.note_still();
                return Step::Still;
            }
            Route::Full => None,
            Route::Moves => Some(plan.header(base, self.w, self.h)),
            _ => regions::inline(&plan, cur, base),
        };
        if self.canvas.blurred == 0 || !self.near() {
            self.canvas.drift = 0;
        }
        self.canvas.drift += plan.near as u32;
        if plan.route == Route::Full || (moved(&plan) + pixels(&plan)) * REFINE_LARGE as u64 > self.w as u64 * self.h as u64 {
            (self.canvas.moved, self.canvas.input) = (now_us, self.input);
        }
        // (A 4:4:4 packet is as sharp as it gets: no whole picture is worth more. And 4:4:4 compares
        // first even while quick updates have no chance.)
        if video && !(self.chroma_444 && packet.is_some()) {
            let quick = self.quick.ready() || !self.chroma_444;
            if !quick || !self.worth(&plan, packet.as_ref().map(Vec::len), kbps, now_us) {
                if quick {
                    self.guess(Some(&plan), cur, base);
                    self.seen(Some(&plan));
                    self.quick.quiet = false;
                    self.quick.misses += 1;
                } else {
                    self.compared(Some(&plan), cur, now_us);
                }
                return Step::Encode(Job { video, pixels: pixels(&plan), ..self.whole(&plan, base, kbps, now_us) });
            }
        }
        if let Some(bytes) = packet {
            if prior.is_some() {
                // Ready before its base: queue it in the same FIFO, without calling the encoder.
                return Step::Encode(Job::new(kbps, false, now_us, Some(PlanBytes { header: bytes, near: plan.near })));
            }
            self.packet(&bytes, plan.near, now_us);
            return Step::Packet(bytes);
        }
        if plan.route == Route::Full {
            return Step::Encode(self.whole(&plan, base, kbps, now_us));
        }
        let mut step = self.job(plan, base, kbps, now_us, false);
        if let (Some(p), Step::Encode(j)) = (prior, &mut step) {
            // The preceding IDR starts this stream. A failed IDR also discards this P picture.
            let started = |size| !j.close.contains(&size)
                && ((p.atlas == Some(size) && p.key) || p.second.as_ref().is_some_and(|a| a.size == size && a.key));
            if j.atlas.is_some_and(started) { j.key = false; }
            if let Some(extra) = &mut j.second {
                if started(extra.size) { extra.key = false; }
            }
        }
        step
    }

    /// A moves or inline packet goes out.
    fn packet(&mut self, data: &[u8], near: bool, now_us: u64) {
        self.stats.add(data[16], data.len());
        self.count_update(data.len(), data.len(), 0, now_us);
        self.unmarked = Some(SentRegion { packet: data.to_vec(), qp: 0, near, now_us, again: false });
    }

    /// Advance LRU in the same order as the viewer, independent of callback order.
    fn touch(&mut self, size: (u16, u16), tier: u8, close: &mut Vec<(u16, u16)>) -> bool {
        if let Some(i) = self.tracks.iter().position(|t| t.size == size) {
            let t = self.tracks.remove(i);
            let key = t.key;
            self.tracks.push(t);
            key
        } else {
            if self.tracks.len() >= MAX_ATLAS {
                close.push(self.tracks.remove(0).size);
            }
            self.tracks.push(Track { size, tier, key: true, last: Vec::new() });
            true
        }
    }

    /// What `plan` costs as a region update (`packet` bytes without an encoder, or else an atlas
    /// picture). None: it can't be one.
    fn cost(&self, plan: &Plan, packet: Option<usize>, now_us: u64) -> Option<u64> {
        let (q, changed) = (&self.quick, pixels(plan));
        Some(match packet {
            Some(bytes) => bytes as u64,
            None => {
                let size = plan.dimensions(self.w, self.h).filter(|_| plan.route == Route::Atlas && self.ready)?;
                if self.retry.iter().any(|&(s, until)| s == size && until > now_us) {
                    return None;
                }
                let header = 18 + 12 * (plan.moves.len() + plan.copies.len()) as u64;
                let all = q.pixels + QUICK_LEARN_PIXELS;
                let again = self.canvas.cost * (q.again + QUICK_LEARN_PIXELS).min(all) / all;
                header + changed * (self.chooser.careful() + again) / 65536
            }
        })
    }

    /// What a plain picture of `plan` would cost. None: less than `cost`, that of a region update.
    fn fits(&self, plan: &Plan, packet: Option<usize>, cost: u64) -> Option<u64> {
        let q = &self.quick;
        // (Of a 4:4:4 canvas a plain picture leaves all it changes to be sent again sharp.)
        let again = if self.chroma_444 { self.canvas.cost } else { 0 };
        let plain = q.whole + (q.per_pixel.unwrap_or(0) + again) * pixels(plan) / 65536;
        // What is owed is paid back by packets that cost less: those of a known size always may.
        // An atlas picture's is a guess: the next ones wait until the last ones' are made up for.
        let spare = if packet.is_some() { q.credit.max(0) } else { q.credit };
        (cost as i64 <= plain as i64 + spare).then_some(plain)
    }

    /// Among plain pictures: whether `plan` goes as a region update, for no more than a plain
    /// picture costs ([`fits`](Self::fits)) or so little that it doesn't matter. If so, it is taken
    /// to be sent.
    fn worth(&mut self, plan: &Plan, packet: Option<usize>, kbps: u32, now_us: u64) -> bool {
        let cost = self.cost(plan, packet, now_us);
        let light = cost.is_some_and(|c| self.quick.spend(c));
        self.quick.light = light;
        let Some(cost) = cost else { return false };
        let plain = self.fits(plan, packet, cost);
        if !light && plain.is_none() {
            return false;
        }
        let q = &mut self.quick;
        q.misses = 0;
        if let Some(plain) = plain {
            // Saved for sure: what a plain picture costs whatever changed. The rest only pays what is
            // owed.
            let most = (kbps as u64 * QUICK_CREDIT_US / 8_000) as i64;
            let (sure, likely) = (q.whole.saturating_sub(cost) as i64, plain.saturating_sub(cost) as i64);
            let over = if light { 0 } else { cost.saturating_sub(plain) as i64 };
            q.credit = (q.credit + sure).max((q.credit + likely).min(0)).min(most) - over;
        }
        if packet.is_none() {
            q.pixels += pixels(plan);
            if q.pixels > 16 * QUICK_LEARN_PIXELS {
                (q.pixels, q.again) = (q.pixels / 2, q.again / 2);
            }
        }
        true
    }

    /// An atlas picture for `plan` (or, if that size can't be opened now, a masked one; none for
    /// a refinement: `refine`, at [`REFINE_QP`]).
    fn job(&mut self, mut plan: Plan, base: u32, kbps: u32, now_us: u64, refine: bool) -> Step {
        self.retry.retain(|&(_, until)| until > now_us);
        if self.dual && !refine {
            if let Some([mut a, mut b]) = regions::paired_atlases(&plan, self.w, self.h) {
                let first = a.dimensions(self.w, self.h).unwrap();
                let second = b.dimensions(self.w, self.h).unwrap();
                if !self.retry.iter().any(|&(s, _)| s == first || s == second) {
                    let (la, lb) = (self.before(first), self.before(second));
                    regions::stick(&mut [&mut a, &mut b], &[&la, &lb], self.w, self.h);
                    let header = a.paired_header(&b, base, self.w, self.h);
                    let mut job = Job::new(kbps, false, now_us, Some(PlanBytes { header, near: plan.near }));
                    let canvas = (self.w, self.h);
                    job.atlas = Some(first);
                    job.kbps = atlas_kbps(kbps, first, canvas);
                    job.qp = ATLAS_QP;
                    job.pixels = pixels(&plan);
                    job.key = self.touch(first, a.tier.unwrap(), &mut job.close);
                    job.second = Some(ExtraAtlas {
                        size: second,
                        kbps: atlas_kbps(kbps, second, canvas),
                        key: self.touch(second, b.tier.unwrap(), &mut job.close),
                    });
                    self.placed(first, &a.copies);
                    self.placed(second, &b.copies);
                    return Step::Encode(job);
                }
            }
        }
        if plan.route == Route::Atlas {
            self.reuse(&mut plan);
        }
        let atlas = if plan.route == Route::Atlas { plan.dimensions(self.w, self.h) } else { None };
        let atlas = atlas.filter(|&size| !self.retry.iter().any(|&(s, _)| s == size));
        if let Some(size) = atlas {
            let last = self.before(size);
            regions::stick(&mut [&mut plan], &[&last], self.w, self.h);
        }
        let header = plan.header(base, self.w, self.h);
        let mut job = Job::new(kbps, self.full_key, now_us, Some(PlanBytes { header, near: plan.near }));
        job.refine = refine;
        match atlas {
            Some(size) => {
                job.atlas = Some(size);
                job.kbps = atlas_kbps(kbps, size, (self.w, self.h));
                job.qp = if refine { REFINE_QP } else { ATLAS_QP };
                job.pixels = pixels(&plan);
                job.key = self.touch(size, plan.tier.unwrap_or(0), &mut job.close);
                self.placed(size, &plan.copies);
            }
            None if refine => return Step::Still,
            _ => masked(&mut job),
        }
        Step::Encode(job)
    }

    /// Sends again, sharp, blocks the viewer got blurred that have stopped changing (see the
    /// module's docs), from `cur`: the capture sent last. A few go inline, more in an atlas
    /// picture at [`REFINE_QP`] (a masked one would be no sharper: they wait instead). `busy`, the
    /// result and the steps after it are as [`plan`](Self::plan)'s; the platform asks again after
    /// [`refine_due`](Self::refine_due).
    pub fn refine(&mut self, cur: BiPlanar, kbps: u32, now_us: u64, busy: bool) -> Step {
        self.sent();
        let (Some(base), false) = (self.base, self.full_key) else { return Step::Still };
        if !self.tiered || self.canvas.blurred == 0 || now_us < self.canvas.next.max(self.canvas.due) {
            return Step::Still;
        }
        if busy {
            if self.chooser.mode == Mode::Regions {
                return Step::Wait;
            }
            // The plain picture in flight replaces the canvas.
            self.canvas.next = now_us + REFINE_AFTER_US;
            return Step::Still;
        }
        self.canvas.look();
        let cost = self.canvas.cost;
        let most = if self.chroma_444 { REFINE_MAX_BLOCKS_444 } else { REFINE_MAX_BLOCKS };
        let most = (refine_budget(kbps) * 1024 / cost.max(1)).clamp(64, most as u64) as usize;
        let most = most.min(regions::refinement_blocks(self.w, self.h, self.chroma_444).max(1));
        let blocks = self.canvas.settled(most, self.w, self.h, now_us);
        if blocks.is_empty() {
            return Step::Still;
        }
        self.canvas.more = blocks.len() >= most;
        let plan = regions::refinement(&blocks, self.w, self.h, self.chroma_444);
        if plan.route == Route::Atlas {
            if let Some(bytes) = regions::inline(&plan, cur, base) {
                self.stats.add(Route::Inline as u8, bytes.len());
                self.stats.refined.0 += 1;
                self.stats.refined.1 += bytes.len() as u64;
                self.unmarked = Some(SentRegion { packet: bytes.clone(), qp: 0, near: false, now_us, again: true });
                self.canvas.spent(bytes.len() as u64, kbps, now_us);
                self.count_refined(bytes.len());
                return Step::Packet(bytes);
            }
            let guess = pixels(&plan) * cost / 65536;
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
    pub fn refine_due(&mut self, now_us: u64) -> Option<u64> {
        self.sent();
        (self.tiered && self.canvas.blurred > 0 && self.base.is_some() && !self.full_key)
            .then(|| self.canvas.next.max(self.canvas.due).saturating_sub(now_us).max(1_000))
    }

    /// Whether a large part is blurred (what a motion left: faint lines all over the screen, or a
    /// whole picture): refinement gives way to captures less long ([`pace::Refiner`]).
    pub fn refine_rough(&self) -> bool {
        self.canvas.large()
    }

    /// Where the last picture of the atlas size `size` put what (none if the next starts over).
    fn before(&mut self, size: (u16, u16)) -> Vec<Move> {
        self.tracks.iter_mut().find(|t| t.size == size && !t.key).map_or_else(Vec::new, |t| std::mem::take(&mut t.last))
    }

    /// The next picture of the atlas size `size` puts `copies` where they are (a new encoder of
    /// that size starts with an IDR: nothing to remember).
    fn placed(&mut self, size: (u16, u16), copies: &[Move]) {
        if let Some(t) = self.tracks.iter_mut().find(|t| t.size == size) {
            t.last = copies.to_vec();
        }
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

    fn full(&mut self, kbps: u32, now_us: u64) -> Job {
        // The viewer's canvas is replaced: the next region packet is against this picture. An IDR
        // that was due is this one (due again if it fails: the pictures after it are P pictures).
        Job::new(kbps, std::mem::take(&mut self.full_key), now_us, None)
    }

    /// A plain picture for the change `plan`: of a 4:4:4 canvas it replaces only that (all of it at
    /// most: the next capture can be compared while this one is encoded).
    fn whole(&mut self, plan: &Plan, base: u32, kbps: u32, now_us: u64) -> Job {
        let mut job = self.full(kbps, now_us);
        if self.chroma_444 {
            let header = match plan.route {
                Route::Full => Plan::all(self.w, self.h).header(base, self.w, self.h),
                _ => plan.header(base, self.w, self.h),
            };
            job.plan = Some(PlanBytes { header, near: plan.near });
            masked(&mut job);
        }
        job
    }

    /// What region updates would send for `plan` (sent as a plain picture instead): bytes,
    /// whether a whole capture is part of it, and the encoded ASIC picture area in pixels.
    fn shadow(&self, plan: &Plan, cur: BiPlanar, base: u32) -> (u64, bool, u64) {
        let canvas_px = self.w as u64 * self.h as u64;
        let header = 18 + 12 * (plan.moves.len() + plan.copies.len()) as u64;
        match plan.route {
            Route::Still => (0, false, 0),
            Route::Moves => (header, false, 0),
            Route::Atlas | Route::Masked => match regions::inline(plan, cur, base) {
                Some(bytes) => (bytes.len() as u64, false, 0),
                None if plan.route == Route::Atlas => {
                    let area = plan.dimensions(self.w, self.h).map_or(canvas_px, |(w, h)| w as u64 * h as u64);
                    (header + pixels(plan) * self.chooser.atlas_cost / 65536, false, area)
                }
                None if self.dual => {
                    // Even when no single tier fits, the two tracks may avoid a full picture.
                    let Some([a, b]) = regions::paired_atlases(plan, self.w, self.h) else { return (header, true, canvas_px) };
                    let area = [(&a), (&b)]
                        .into_iter()
                        .map(|p| p.dimensions(self.w, self.h).map_or(canvas_px, |(w, h)| w as u64 * h as u64))
                        .sum();
                    let paired = 26 + 12 * (a.moves.len() + a.copies.len() + b.copies.len()) as u64;
                    (paired + pixels(plan) * self.chooser.atlas_cost / 65536, false, area)
                }
                None => (header, true, canvas_px),
            },
            _ => (0, true, canvas_px),
        }
    }

    /// A region update of `bytes` went out, estimated at `expected`, `area` pixels encoded. One among
    /// plain pictures counts for either mode: region updates would have sent it too.
    fn count_update(&mut self, bytes: usize, expected: usize, area: u64, now_us: u64) {
        self.canvas.others.add(bytes as u64, now_us);
        self.chooser.count(bytes as u64, false, now_us);
        match self.chooser.mode {
            Mode::Plain => self.chooser.estimated(bytes as u64, false, true),
            Mode::Regions => self.chooser.expected(expected as u64, area * 2 > self.w as u64 * self.h as u64),
        }
    }

    /// Blocks sent again sharp: region updates' cost too, but no capture. Not what goes soon after
    /// a large motion: its own share of the rate limits it (leaving what goes on elsewhere its own),
    /// and it is no reason for whole pictures once the screen moves again (scrolling with short stops
    /// would go back and forth between the two).
    fn count_refined(&mut self, bytes: usize) {
        if self.canvas.soon {
            return;
        }
        if let Some(w) = &mut self.chooser.win {
            w.bytes += bytes as u64;
            if self.chooser.mode == Mode::Plain {
                w.shadow += bytes as u64;
            }
        }
    }

    /// A packet of `bytes` went out; `idr`: a full IDR (a keyframe request: either mode sends it).
    fn count(&mut self, bytes: usize, idr: bool, now_us: u64) {
        self.canvas.others.add(bytes as u64, now_us);
        self.chooser.count(bytes as u64, idr, now_us);
    }

    /// What the coder sends while the screen changes.
    pub fn mode(&self) -> Mode {
        self.chooser.mode
    }

    /// For the log: the mode, the switches since the last call and the rates measured.
    pub fn choice(&mut self) -> String {
        self.chooser.summary()
    }

    /// What to [`regions::pack`] into the atlas (the `second`) of `job`, sized as the job says.
    pub fn part(&self, job: &Job, second: bool) -> Option<Plan> {
        let (Some(plan), Some(_)) = (&job.plan, job.atlas) else { return None };
        let base = u32::from_le_bytes(plan.header[4..8].try_into().unwrap());
        regions::Update::atlas_part(&plan.header, self.w, self.h, base, second)
    }

    /// The atlas encoder for `job` couldn't be opened (or packed): the picture goes to the
    /// full-size encoder as a masked one, and that size isn't tried again for a while.
    pub fn unavailable(&mut self, job: &mut Job, now_us: u64) {
        let Some(size) = job.atlas.take() else { return };
        self.tracks.retain(|t| t.size != size);
        self.retry.push((size, now_us + RETRY_US));
        if let Some(extra) = job.second.take() {
            self.tracks.retain(|t| t.size != extra.size);
            self.retry.push((extra.size, now_us + RETRY_US));
            let h = &mut job.plan.as_mut().unwrap().header;
            h[..4].copy_from_slice(b"UHR2");
            h.drain(18..26);
        }
        masked(job);
        job.key = std::mem::take(&mut self.full_key);
        job.kbps = job.stream_kbps;
        job.qp = 0;
    }

    /// The encoder failed on `job`: it starts over with an IDR (the platform reopens it).
    pub fn failed(&mut self, job: &Job) {
        if let Some(extra) = &job.second {
            self.tracks.retain(|t| t.size != extra.size);
        }
        match job.atlas {
            Some(size) => self.tracks.retain(|t| t.size != size),
            None => self.full_key = true,
        }
    }

    /// Complete a job in order. Ready packets take an empty access unit. None on a
    /// missing IDR or a stale provisional base: abort dependent jobs and reset the stream.
    pub fn finish(&mut self, job: Job, au: &[u8], key: bool) -> Option<Packet> {
        self.finish_parts(job, au, key, None)
    }

    /// No state advances until all requested access units and both random access flags are valid.
    pub fn finish_parts(&mut self, job: Job, au: &[u8], key: bool, second: Option<(&[u8], bool)>) -> Option<Packet> {
        self.sent();
        let second_bytes = match (&job.second, second) {
            (None, None) => &[][..],
            (Some(extra), Some((bytes, intra))) if (!extra.key || intra) && regions::has_nal_header(bytes)
                && regions::has_nal_header(au) && au.len() <= u32::MAX as usize => bytes,
            _ => { self.failed(&job); return None; }
        };
        let payload = au.len() + second_bytes.len();
        // A dependent result must never be published before its base or after a reset.
        if let Some(p) = &job.plan {
            let base = u32::from_le_bytes(p.header[4..8].try_into().unwrap());
            if self.base != Some(base) {
                self.failed(&job);
                return None;
            }
        }
        if job.ready() {
            let PlanBytes { header: data, near } = job.plan.unwrap();
            self.packet(&data, near, job.planned_us);
            return Some(Packet { data, key: false, region: true });
        }
        if job.key && !key {
            self.failed(&job);
            return None;
        }
        let any_atlas_key = job.atlas.is_some() && (key || second.is_some_and(|(_, intra)| intra));
        match job.atlas {
            Some(size) => {
                for t in &mut self.tracks {
                    if t.size == size || job.second.as_ref().is_some_and(|a| t.size == a.size) { t.key = false; }
                }
                if job.refine {
                    if self.chooser.mode == Mode::Plain {
                        self.quick.again += job.pixels;
                    }
                    self.canvas.learn(au.len() as u64, job.pixels);
                    self.canvas.spent(au.len() as u64, job.stream_kbps, job.planned_us);
                } else {
                    if self.chooser.mode == Mode::Plain {
                        self.quick.credit -= (payload as i64 - (job.pixels * self.chooser.careful() / 65536) as i64).max(0);
                    }
                    self.chooser.learn(payload as u64, job.pixels, any_atlas_key);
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
        let header_len = job.plan.as_ref().map_or(0, |p| p.header.len());
        let total = payload + header_len;
        if job.refine {
            self.count_refined(total);
        } else if job.plan.is_none() || job.video || key && job.atlas.is_none() {
            self.count(total, key, job.planned_us);
        } else {
            let expected = match job.atlas {
                Some(_) => header_len + (job.pixels * self.chooser.atlas_cost / 65536) as usize,
                None => total,
            };
            let area = |s: (u16, u16)| s.0 as u64 * s.1 as u64;
            let encoded = match job.atlas {
                Some(size) => area(size) + job.second.as_ref().map_or(0, |a| area(a.size)),
                None => self.w as u64 * self.h as u64,
            };
            self.count_update(total, expected, encoded, job.planned_us);
        }
        match &job.plan {
            None => {
                self.stats.add(Route::Full as u8, au.len());
                // Plain video's pictures: as sharp as plain video gets (the next ones sharpen what
                // stays). An IDR, or a whole picture among region updates: the rate spent once.
                if job.video && !key && !self.chroma_444 {
                    self.canvas.clear();
                } else {
                    self.canvas.blur(job.planned_us);
                }
                self.settle(&job, au.len() as u64, key);
                Some(Packet { data: au.to_vec(), key, region: false })
            }
            Some(PlanBytes { header, near }) => {
                let mut header = header.clone();
                if key {
                    header[17] |= 1;
                }
                if let Some((_, intra)) = second {
                    header[20] |= intra as u8;
                    header[22..26].copy_from_slice(&(au.len() as u32).to_le_bytes());
                }
                header.reserve(payload);
                header.extend_from_slice(au);
                header.extend_from_slice(second_bytes);
                self.stats.add(header[16], header.len());
                if job.refine {
                    self.stats.refined.0 += 1;
                    self.stats.refined.1 += header.len() as u64;
                }
                if job.video {
                    self.settle(&job, au.len() as u64, key);
                }
                // A refinement that went masked is no sharper than what the viewer has.
                let qp = if job.atlas.is_some() { job.qp } else { RATE_CONTROLLED };
                if job.atlas.is_some() || !job.refine {
                    let again = job.refine;
                    self.unmarked = Some(SentRegion { packet: header.clone(), qp, near: *near, now_us: job.planned_us, again });
                }
                Some(Packet { data: header, key: false, region: true })
            }
        }
    }

    /// A whole picture of `bytes` was sent: whether the screen is quiet now ([`Quick`]).
    fn settle(&mut self, job: &Job, bytes: u64, key: bool) {
        let q = &mut self.quick;
        let since = job.planned_us.saturating_sub(std::mem::replace(&mut q.last, job.planned_us));
        if !job.video || key {
            q.unsettle();
            return;
        }
        let pixels = if job.estimate && q.quiet { std::mem::take(&mut q.seen) } else { job.pixels };
        if pixels >= 4096 {
            let cost = bytes.saturating_sub(q.whole) * 65536 / pixels;
            q.per_pixel = Some(q.per_pixel.map_or(cost, |old| (old * 3 + cost) / 4));
        }
        // Small, and not for want of bits: less than half of what the rate had for it.
        let small = bytes <= self.w as u64 * self.h as u64 / QUIET_PIXELS && bytes * 16_000 <= job.kbps as u64 * since;
        let (n, low, high) = q.run;
        q.run = match (small, low.min(bytes), high.max(bytes)) {
            (false, ..) => (0, 0, 0),
            (true, low, high) if n > 0 && high * 2 <= low * 3 => (n + 1, low, high),
            _ => (1, bytes, bytes),
        };
        q.least = if q.tries == 0 { bytes } else { q.least.min(bytes) };
        q.tries += 1;
        let sharp = q.run.0 >= q.need;
        q.quiet = !q.large && (sharp || q.tries >= QUIET_PICTURES);
        if q.quiet {
            q.whole = match (sharp, q.whole) {
                (true, _) => q.run.1,
                (false, 0) => q.least,
                (false, whole) => whole.min(bytes),
            };
            q.need = 1;
        }
    }

    pub fn take_stats(&mut self) -> RouteStats {
        std::mem::take(&mut self.stats)
    }

    /// After a region packet was handed over: notes what it did to the viewer's canvas (up to half
    /// a millisecond the packet needn't wait for; done with the next picture otherwise).
    pub fn sent(&mut self) {
        if let Some(sent) = self.unmarked.take() {
            self.canvas.mark(sent, self.w, self.h);
        }
    }

    /// The packet just sent has frame id `id`: its capture is the next base.
    pub fn commit(&mut self, id: u32) {
        self.base = Some(id);
    }

    /// The viewer lost the canvas (a keyframe request): start over with a full IDR.
    pub fn reset(&mut self) {
        self.base = None;
        self.full_key = true;
        self.tracks.clear();
        self.unmarked = None;
        self.canvas.clear();
    }
}

impl Quick {
    /// A capture came.
    fn captured(&mut self, now: u64) {
        let apart = now.saturating_sub(std::mem::replace(&mut self.capture, now));
        self.moving = if apart <= QUICK_APART_US { self.moving.saturating_add(1) } else { 0 };
        let most = QUICK_APART_US * LIGHT_KBPS / 8_000;
        self.free = (self.free + apart.min(QUICK_APART_US) * LIGHT_KBPS / 8_000).min(most);
    }

    /// The change looked at would take `cost` bytes as a region update: whether that is too little to
    /// matter.
    fn spend(&mut self, cost: u64) -> bool {
        self.light = cost <= self.free;
        self.free = self.free.saturating_sub(cost);
        self.light
    }

    /// Whether the next capture is compared first.
    fn ready(&self) -> bool {
        self.quiet && self.misses < QUICK_MISSES && (self.light || self.moving < QUICK_MOVING)
    }

    fn new() -> Self {
        Quick {
            capture: 0,
            moving: 0,
            quiet: false,
            large: true,
            run: (0, 0, 0),
            need: QUIET_RUN,
            tries: 0,
            least: 0,
            last: 0,
            whole: 0,
            per_pixel: None,
            misses: 0,
            alone: false,
            seen: 0,
            pixels: 0,
            again: 0,
            credit: 0,
            free: 0,
            light: false,
        }
    }

    /// A lot changed: plain pictures until it is sharp.
    fn unsettle(&mut self) {
        self.quiet = false;
        self.run = (0, 0, 0);
        self.need = QUIET_RUN;
        self.tries = 0;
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
            moved: 0,
            soon: false,
            input: false,
            others: Rate::default(),
            more: false,
            drift: 0,
        }
    }

    /// A picture of plain video replaced it.
    fn clear(&mut self) {
        self.qp.fill(0);
        self.blurred = 0;
        self.soon = false;
        self.due = u64::MAX;
        self.drift = 0;
    }

    /// A whole picture sent once replaced it.
    fn blur(&mut self, now_us: u64) {
        self.drift = 0;
        self.qp.fill(RATE_CONTROLLED);
        self.changed.fill((now_us / 1000) as u32);
        self.blurred = self.qp.len();
        (self.moved, self.input) = (now_us, false);
        self.due = self.due.min(now_us + self.soon_us());
    }

    fn set(&mut self, i: usize, qp: u8, now_us: u64) {
        match (self.qp[i] > REFINE_QP, qp > REFINE_QP) {
            (false, true) => {
                self.blurred += 1;
                self.due = self.due.min(now_us + self.soon_us());
            }
            (true, false) => {
                self.blurred -= 1;
                self.soon &= self.blurred > 0;
            }
            _ => {}
        }
        self.qp[i] = qp;
        self.changed[i] = (now_us / 1000) as u32;
    }

    /// The viewer pasted this packet. Even one inexact move can leave a visible
    /// step on a smooth gradient. Exact moves inherit only their source quality.
    /// Of a 4:4:4 canvas, what a picture without full chroma replaced gets it back at [`REFINE_QP`],
    /// with the rest.
    fn mark(&mut self, sent: SentRegion, w: u16, h: u16) {
        let SentRegion { packet, qp, near, now_us, again } = sent;
        let Some(base) = packet.get(4..8) else { return };
        let base = u32::from_le_bytes(base.try_into().unwrap());
        let Some(update) = regions::Update::decode(&packet, (w as u32, h as u32), base.wrapping_add(1)) else { return };
        // Moves read the canvas as it was before the packet.
        let mut moved = Vec::new();
        for m in &update.plan.moves {
            let (dx, dy) = (m.src_x as i64 - m.dst.x as i64, m.src_y as i64 - m.dst.y as i64);
            for (i, r) in blocks(self.cols, m.dst) {
                let (x, y) = (r.x as i64 + dx, r.y as i64 + dy);
                let mut worst = if near { REFINE_QP + 1 } else { 0 };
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
                let changed = self.changed[i];
                self.set(i, qp, now_us);
                if again {
                    self.changed[i] = changed;
                }
            }
        }
    }

    /// Whether a large part is blurred: from then on until all of it is sharp, each block of it is
    /// sent again soon after it stands still, whatever goes on elsewhere.
    fn look(&mut self) {
        if !self.soon && self.large() {
            self.soon = true;
        }
    }

    /// Whether a large change goes on ([`soon_us`](Self::soon_us) since the last).
    fn moving(&self, now_us: u64) -> bool {
        now_us < self.moved + self.soon_us()
    }

    /// Refinement may take what a screen that stands still leaves of the rate ([`REFINE_SOON_SHARE`]).
    fn quiet(&self, now_us: u64) -> bool {
        self.soon && !self.moving(now_us)
    }

    /// The share of `kbps` (percent) a refinement may take: while a large change goes on elsewhere,
    /// what it leaves of the rate, keeping twice what it took lately for itself (it comes in
    /// bursts), but [`REFINE_SHARE`] at least.
    fn share(&self, kbps: u32, now_us: u64) -> u64 {
        match (self.soon, self.moving(now_us)) {
            (false, _) => REFINE_SHARE,
            (true, false) => REFINE_SOON_SHARE,
            (true, true) => {
                let others = self.others.kbps(now_us) * 100 / kbps.max(1) as u64;
                100u64.saturating_sub(others * 2).clamp(REFINE_SHARE, REFINE_SOON_SHARE)
            }
        }
    }

    /// How long after the last large change what it left blurred is due.
    fn soon_us(&self) -> u64 {
        if self.input { REFINE_SOON_INPUT_US } else { REFINE_SOON_US }
    }

    /// Whether a large part is blurred.
    fn large(&self) -> bool {
        self.blurred * REFINE_LARGE > self.qp.len()
    }

    /// Up to `most` blocks above [`REFINE_QP`] and unchanged for [`REFINE_AFTER_US`] (or
    /// [`soon_us`](Self::soon_us)), in raster order (on a `w`×`h` canvas); and when to look again.
    fn settled(&mut self, most: usize, w: u16, h: u16, now_us: u64) -> Vec<Rect> {
        let now = (now_us / 1000) as u32;
        let wait = if self.soon { self.soon_us() } else { REFINE_AFTER_US };
        let after = (wait / 1000) as u32;
        let mut out = Vec::new();
        let mut soonest = u32::MAX; // ms
        for i in 0..self.qp.len() {
            if self.qp[i] <= REFINE_QP {
                continue;
            }
            let age = now.wrapping_sub(self.changed[i]);
            if age < after {
                soonest = soonest.min(after - age);
            } else if out.len() == most {
                soonest = 0;
            } else {
                out.push(i);
            }
        }
        // The ones taken are due again if their picture doesn't make it.
        self.due = match soonest {
            u32::MAX if out.is_empty() => u64::MAX,
            u32::MAX => now_us + wait,
            ms => now_us + ms as u64 * 1000,
        };
        if !self.soon && self.large() {
            self.due = self.due.min(self.moved + self.soon_us());
        }
        let (cols, w, h) = (self.cols, w as usize, h as usize);
        out.into_iter()
            .map(|i| {
                let (x, y) = (i % cols * 8, i / cols * 8);
                Rect { x: x as u16, y: y as u16, w: (w - x).min(8) as u16, h: (h - y).min(8) as u16 }
            })
            .collect()
    }

    /// A refinement of `bytes` went out: the next waits as long as the share of `kbps` needs to
    /// carry it.
    fn spent(&mut self, bytes: u64, kbps: u32, now_us: u64) {
        let share = bytes * 800_000 / (kbps.max(1) as u64 * self.share(kbps, now_us));
        let small = bytes * 2 < refine_budget(kbps) && !self.more && !self.quiet(now_us);
        self.next = now_us + if small { share.max(REFINE_EVERY_US) } else { share };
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

/// What a refinement picture carries at most (bytes): a twentieth of a second of the share.
fn refine_budget(kbps: u32) -> u64 {
    kbps as u64 * REFINE_SHARE / 16
}

/// The changes from `prev` to `cur` (`tiered`: as [`RegionCoder::new`]'s; `near`:
/// [`RegionCoder::near`]).
pub fn analyze(tiered: bool, near: bool, prev: BiPlanar, cur: BiPlanar) -> Option<Plan> {
    match (tiered, near) {
        (true, true) => regions::analyze_near(prev, cur),
        (true, false) => regions::analyze_tiered(prev, cur),
        _ => regions::analyze(prev, cur),
    }
}

/// The pixels a plan moves.
fn moved(plan: &Plan) -> u64 {
    plan.moves.iter().map(|m| m.dst.w as u64 * m.dst.h as u64).sum()
}

/// The pixels an atlas picture carries (its copies).
fn pixels(plan: &Plan) -> u64 {
    plan.copies.iter().map(|c| c.dst.w as u64 * c.dst.h as u64).sum()
}

/// What plain pictures cost (kbit/s) when that was measured last, and what was estimated for region
/// updates of the same pictures (nothing sent again sharp), each changed pixel at `cost`: as that
/// changes, so does the plain rate, as long as the content is much the same ([`Plain::holds`]).
/// Region updates send `every` pictures (‰) for each of them, where the full-size encoder can't keep
/// up with a local change.
#[derive(Clone, Copy)]
struct Plain {
    rate: u64,
    then: u64,
    cost: u64,
    every: u64,
}

impl Plain {
    /// What would have been estimated with each changed pixel at `cost`: the estimate starts from a
    /// guess and gets better as atlas pictures are encoded, with the same on the screen.
    fn then(&self, cost: u64) -> u64 {
        self.then * cost / self.cost.max(1)
    }

    /// Whether this is still a measurement of what is on the screen, where region updates would send
    /// `sharp` (kbit/s) with each changed pixel at `cost`: not where far more or far less changes.
    /// That may well cost plain pictures as much as then (a scroll, then a video at rest).
    fn holds(&self, sharp: u64, cost: u64) -> bool {
        let then = self.then(cost) * self.every / 1000;
        sharp * 2 >= then && sharp <= then * 2
    }
}

/// Plain pictures or region updates. Region updates where they cost less, and for local changes (a
/// window dragged, a video in a window) also where they cost about the same: each is with the viewer
/// sooner than a whole picture, and they keep up with the frame rate where whole pictures don't
/// (tried sooner then).
///
/// In a drag or a scroll what they cost decides nothing, only how many pictures each brings. Whole
/// pictures fall behind there (a 4K one takes the encoder over 10 ms) and cost as much: their rate
/// control takes seconds to follow a large motion. A fast 4K 4:4:4 scroll at a session rate of 80
/// Mbit/s: region updates 93–140 Mbit/s at 103–133 fps (every capture); whole pictures 260–350 Mbit/s
/// in their first second, 105–157 on average, at 88–94 fps. Nor is the session's rate what the link
/// carries (what the viewer asked for, turned down with the frame rate where whole pictures are slow), and
/// over a slow link whole pictures do worse still: what they overshoot waits to be sent (100 Mbit/s:
/// region updates 83–103 fps, 34–40 ms; whole pictures 44–88 fps, 24–45 ms; 4:2:0 105–132 fps and
/// 16 ms against 72 and 33). Region updates keep to the link by themselves: the encoder holds the next capture until
/// what waits has gone. So in a drag they give way only where they are no faster (most of them
/// encode more than half the screen) or bring fewer than half as many pictures as whole pictures did
/// (a link far too slow for them).
struct Chooser {
    mode: Mode,
    win: Option<Window>,
    /// Don't measure the next picture, nor those before this: the full-size encoder catches up with
    /// the whole screen first.
    skip: bool,
    catching_up: u64,
    /// Target frame rate of the session (0 = unspecified), and its rate (kbit/s): plain pictures cost
    /// no more on average, whatever a window measured.
    target_fps: u32,
    kbps: u64,
    /// Something is dragged or scrolled, or was less than [`MOTION_US`] ago.
    interacting: bool,
    /// The first and the last input of it.
    motion: Option<(u64, u64)>,
    /// What region updates may cost (kbit/s) as of the last window.
    bar: Option<u64>,
    /// Plain pictures sharpen no more than what changes ([`Quick`]).
    sharp: bool,
    /// Windows of few plain pictures skipped until then.
    skipped: u8,
    /// The rate (kbit/s) since the last switch, the windows averaged.
    rate: Option<u64>,
    /// After a switch, until it is judged: the rate of the mode left.
    left: Option<u64>,
    /// How long that was measured: bursts cost it that long.
    span: u64,
    /// The plain rate measured last.
    plain: Option<Plain>,
    /// Per [`choice`](Self::choice): no switch to it before (unless it clearly wins), and how long the
    /// next wait is.
    next: [u64; 3],
    backoff: [u64; 3],
    last_switch: Option<u64>,
    /// What region updates saved in this turn (kbit/s × µs; less than 0: cost more).
    credit: i64,
    /// What region updates cost over the estimate for the same pictures (‰, >= 1000): what was sent
    /// again sharp. At rest, and in a drag.
    k: [u64; 2],
    /// Atlas bytes per changed pixel (× 65536).
    atlas_cost: u64,
    /// The bytes and pixels it comes from, the last [`LEARN_PICTURES`] or so.
    learned: (f64, f64),
    /// Pixels of those that were only guessed ([`LEARN_START`]).
    guessed: f64,
    /// What region updates were estimated at (kbit/s) in their last window since the last input:
    /// what changes at rest (a video in a window).
    still_sharp: u64,
    switches: u32,
}

#[derive(Clone, Copy)]
struct Window {
    start: u64,
    last_us: u64,
    bytes: u64,
    frames: u32,
    offered: u32,
    still: u32,
    /// Plain pictures compared with the one before (while encoding: not quite the ones counted
    /// in `frames`), what region updates would have sent for them (or, of region updates, what
    /// they were estimated at), and how many of those send a whole capture too (as much as an
    /// average plain picture).
    estimated: u32,
    shadow: u64,
    whole: u32,
    local: u32,
    /// Region updates, and those of them that encode more than half the screen: no faster than a
    /// whole picture.
    updates: u32,
    wide: u32,
}

impl Window {
    fn at(start: u64) -> Self {
        Window { start, last_us: start, bytes: 0, frames: 0, offered: 0, still: 0, estimated: 0, shadow: 0, whole: 0, local: 0, updates: 0, wide: 0 }
    }

    /// What region updates would have sent (bytes) for the pictures counted.
    fn guess(&self) -> Option<u64> {
        if self.estimated == 0 || self.frames == 0 {
            return None;
        }
        let shadow = self.shadow + self.whole as u64 * self.bytes / self.frames as u64;
        Some(shadow * self.frames as u64 / self.estimated as u64)
    }

    /// Pictures region updates would send where plain ones got `frames` out: every capture, up to
    /// the target rate.
    fn demanded(&self, dt: u64, target_fps: u32) -> u64 {
        let target = match target_fps {
            0 => u64::MAX,
            fps => (fps as u64 * dt).div_ceil(1_000_000).max(1),
        };
        (self.offered as u64).min(target).max((self.frames + self.still) as u64)
    }

    /// Shortfall (‰, 0..1000) below demanded frame rate `min(target_fps, offered_fps)`.
    /// Slow content (`offered == achieved < target_fps`) has 0 shortfall.
    fn fps_gap_permil(&self, dt: u64, target_fps: u32) -> u64 {
        if target_fps == 0 || dt < 40_000 || self.frames == 0 {
            return 0;
        }
        let demanded = self.demanded(dt, target_fps);
        let missing = demanded - (self.frames + self.still) as u64;
        // One may still be in the encoder.
        if missing < 2 { 0 } else { missing * 1000 / demanded }
    }
}

impl Chooser {
    fn new() -> Self {
        Chooser {
            mode: Mode::Plain,
            win: None,
            skip: false,
            catching_up: 0,
            target_fps: 0,
            interacting: false,
            motion: None,
            kbps: u64::MAX,
            bar: None,
            sharp: true,
            skipped: 0,
            rate: None,
            left: None,
            span: WINDOW_US,
            plain: None,
            next: [0; 3],
            backoff: BACKOFF_US,
            last_switch: None,
            credit: 0,
            k: [1000; 2],
            atlas_cost: ATLAS_COST_START,
            learned: (ATLAS_COST_START as f64 * LEARN_START / 65536.0, LEARN_START),
            guessed: LEARN_START,
            still_sharp: 0,
            switches: 0,
        }
    }

    /// The remote input is `moving` something. When that starts or is over, what was sent until then
    /// isn't held to what may be spent from then on. Nothing is sent again sharp in a drag (`k`), and
    /// the plain rate being measured is another.
    fn interact(&mut self, moving: bool, now: u64) {
        let last = self.motion.filter(|m| now < m.1 + MOTION_US);
        if moving {
            self.motion = Some((last.map_or(now, |m| m.0), now));
            self.still_sharp = 0;
        }
        let interacting = moving || last.is_some();
        if interacting == self.interacting {
            return;
        }
        if interacting {
            if self.mode == Mode::Plain && self.left.is_some() {
                // Region updates had overdrawn their account, and that won't be judged any more.
                self.put_off(Mode::Regions, false, now);
            }
            (self.k[1], self.left) = (1000, None);
        }
        self.interacting = interacting;
        if self.mode == Mode::Regions {
            (self.win, self.rate, self.credit) = (None, None, 0);
            // At rest at once at what plain pictures would cost for what still changes: from the
            // drag's larger allowance and an empty account, every short scroll would begin with
            // whole pictures.
            if let (false, Some(plain)) = (interacting, self.plain_for(Some(self.still_sharp))) {
                let plain = plain.max(self.least() * 1000 / ALLOWANCE);
                self.bar = Some(plain * ALLOWANCE / 1000);
            }
        }
    }

    /// Region updates are worth a switch for what is dragged or scrolled now.
    fn dragged(&self) -> bool {
        self.interacting && self.motion.is_some_and(|(first, last)| last - first >= NOTCH_US)
    }

    /// The place of `mode` in `next`: region updates at rest, plain pictures, region updates in a drag.
    fn choice(mode: Mode, drag: bool) -> usize {
        if mode == Mode::Regions && drag { 2 } else { mode as usize }
    }

    /// The session's rate (kbit/s), also before it is known.
    fn session(&self) -> u64 {
        self.kbps.min(u32::MAX as u64)
    }

    /// What region updates may cost at least (kbit/s).
    fn least(&self) -> u64 {
        let motion = if self.interacting { self.session() / MOTION_SHARE } else { 0 };
        motion.max(ACCOUNT_MIN_KBPS)
    }

    fn note_offered(&mut self, frames: u32) {
        if let Some(w) = &mut self.win {
            w.offered = w.offered.saturating_add(frames);
        }
    }

    fn note_still(&mut self) {
        if let Some(w) = &mut self.win {
            w.still = w.still.saturating_add(1);
        }
    }

    fn count(&mut self, bytes: u64, idr: bool, now: u64) {
        if idr {
            self.catching_up = now + CATCH_UP_US;
        }
        if std::mem::take(&mut self.skip) || now < self.catching_up {
            // The window starts again at the next picture.
            self.win = None;
            return;
        }
        if let Some(w) = &mut self.win {
            w.bytes += bytes;
            w.frames += 1;
            if now > w.last_us {
                w.last_us = now;
            }
        }
    }

    /// A region update was estimated at `bytes`; `wide`: it encoded more than half the screen.
    fn expected(&mut self, bytes: u64, wide: bool) {
        if let Some(w) = &mut self.win {
            w.shadow += bytes;
            w.updates += 1;
            w.wide += wide as u32;
        }
    }

    fn estimated(&mut self, bytes: u64, whole: bool, local: bool) {
        if let Some(w) = &mut self.win {
            w.estimated += 1;
            w.local += local as u32;
            w.shadow += bytes;
            w.whole += whole as u32;
        }
    }

    fn learn(&mut self, bytes: u64, pixels: u64, intra: bool) {
        if pixels > 0 {
            let sharp = bytes as f64;
            let cost = (sharp * 65536.0 / pixels as f64) as u64;
            // Don't let a one-time intra keyframe inflate the steady P-frame cost guess upward.
            if !intra || cost < self.atlas_cost {
                let keep = 1.0 - 1.0 / LEARN_PICTURES;
                self.learned = (self.learned.0 * keep + sharp, self.learned.1 * keep + pixels as f64);
                self.guessed *= keep;
                self.atlas_cost = ((self.learned.0 * 65536.0 / self.learned.1) as u64).min(4 << 16);
            }
        }
    }

    /// `atlas_cost` with what was only guessed taken for [`ATLAS_COST_CAREFUL`].
    fn careful(&self) -> u64 {
        self.atlas_cost + ((ATLAS_COST_CAREFUL - ATLAS_COST_START) as f64 * self.guessed / self.learned.1) as u64
    }

    /// What region updates may cost (kbit/s) in this window of them: what plain pictures would by the
    /// last measurement, for as much more or less as changes now, and [`ALLOWANCE`].
    fn allowed(&self, w: &Window, dt: u64) -> Option<u64> {
        let sharp = (w.shadow >= 4096).then(|| w.shadow * 8_000 / dt.max(1));
        Some((self.plain_for(sharp)? * ALLOWANCE / 1000).max(self.least()))
    }

    /// What plain pictures would cost (kbit/s) by the last measurement where region updates are
    /// estimated at `sharp` (kbit/s; None: as then). Where that no longer [holds](Plain::holds): as
    /// measured, until it is measured again.
    fn plain_for(&self, sharp: Option<u64>) -> Option<u64> {
        let last = self.plain?;
        // Cheaper only as less changes, not as it turns out to cost less than it was taken for.
        let then = last.then.min(last.then(self.atlas_cost));
        let plain = match sharp {
            Some(now) if then > 0 && last.holds(now, self.atlas_cost) => {
                (last.rate * now / then).clamp(last.rate / 4, last.rate * 3 / 2)
            }
            _ => last.rate,
        };
        Some(plain.min(self.kbps))
    }

    /// What region updates may cost (kbit/s), and what is left in their account by now.
    fn account(&self, now: u64) -> Option<(u64, i64)> {
        let w = self.win.filter(|_| self.mode == Mode::Regions)?;
        let dt = now.saturating_sub(w.start);
        let bar = self.allowed(&w, dt)?;
        let saved = (bar * dt) as i64 - (w.bytes * 8_000) as i64;
        Some((bar, (self.credit + saved).min((bar * CREDIT_US) as i64)))
    }

    /// Plain pictures cost `rate`; region updates of the same would have cost `raw` (None: as last
    /// time), in `every` (‰) as many of them.
    fn measured(&mut self, rate: u64, raw: Option<u64>, every: u64) {
        let cost = self.atlas_cost;
        let then = raw.unwrap_or_else(|| self.plain.map_or(0, |p| p.then(cost)));
        self.plain = Some(Plain { rate, then, cost, every });
    }

    /// Whether the screen is sharp: plain pictures are measured from there.
    fn sharpened(&mut self, sharp: bool) {
        if sharp && !self.sharp && self.mode == Mode::Plain {
            (self.win, self.rate) = (None, None);
        }
        self.sharp = sharp;
    }

    /// Before each picture: closes the window once it is long enough (or region updates' account is
    /// overdrawn, or plain pictures fall well short of the frame rate), and decides. `ready`: region
    /// updates can be tried (their encoders are there).
    fn tick(&mut self, now: u64, ready: bool) {
        let Some(w) = self.win else {
            self.win = Some(Window::at(now));
            return;
        };
        let dt = now.saturating_sub(w.start);
        let sharpening = self.mode == Mode::Plain && !self.sharp && w.frames as u64 * SPARSE_US < dt;
        // Region updates' account is overdrawn. Not in a drag: there they give way only where they are
        // no faster (most encode more than half the screen) or bring fewer than half as many pictures as
        // whole pictures did ([`Plain::every`]: a link far too slow for them).
        let (bar, credit) = self.account(now).unzip();
        let credit = credit.unwrap_or(0);
        let fewer = || {
            let demanded = w.demanded(dt, self.target_fps);
            let got = (w.frames + w.still) as u64;
            dt >= WINDOW_US / 2
                && demanded >= WINDOW_MIN_FRAMES as u64
                && self.plain.is_some_and(|p| got * p.every * 2 < demanded * 1000)
        };
        let over = w.frames >= WINDOW_MIN_FRAMES / 2
            && self.mode == Mode::Regions
            && match self.interacting {
                true => w.wide * 4 > w.updates * 3 || fewer(),
                false => bar.is_some_and(|bar| credit < -((bar * self.span) as i64)),
            };
        // Region updates among plain pictures.
        let drag = self.dragged();

        let gap = if self.mode == Mode::Plain { w.fps_gap_permil(dt, self.target_fps) } else { 0 };
        let local_updates = w.estimated >= 4 && w.local * 4 >= w.estimated * 3;
        let fps_need = if local_updates && gap >= 80 { gap } else { 0 };
        let gap_window = WINDOW_US.saturating_sub(fps_need * 1_200).max(80_000);
        // After region updates, as long as ever: they were measured long enough to be sure of.
        let gap_ready = fps_need > 0 && self.left.is_none() && dt >= gap_window && w.offered >= WINDOW_MIN_FRAMES && w.frames >= 4;

        // After region updates many pictures say enough: while they are measured, each is late.
        let enough = match self.mode == Mode::Plain && self.left.is_some() && w.frames >= 2 * WINDOW_MIN_FRAMES {
            true => WINDOW_US / 2,
            false => WINDOW_US,
        };
        // A whole-picture encoder can already have throttled the capture rate.
        // Meeting that lower rate doesn't make it fast enough for a drag.
        let interactive_ready = drag && self.mode == Mode::Plain && self.left.is_none()
            && local_updates && dt >= 150_000 && w.frames >= WINDOW_MIN_FRAMES;
        if dt < enough && !over && !gap_ready && !interactive_ready {
            return;
        }
        if w.frames < WINDOW_MIN_FRAMES && !over && !gap_ready {
            // Keep accumulating intermittent desktop updates (e.g. 10-15 fps scrolling/typing)
            // instead of wiping the window every 500 ms; reset only once the screen goes idle.
            if w.frames == 0 || now.saturating_sub(w.last_us) > WINDOW_US || dt >= WINDOW_US * 4 {
                self.win = Some(Window::at(now));
            }
            return;
        }
        self.win = Some(Window::at(now));
        let r = w.bytes * 8_000 / dt.max(1);
        let rate = self.rate.map_or(r, |old| (old + r) / 2);
        self.rate = Some(rate);
        let settled = self.last_switch.is_none_or(|t| now >= t + SETTLE_US);
        match self.mode {
            Mode::Regions => {
                (self.credit, self.bar) = (credit, bar);
                self.still_sharp = w.shadow * 8_000 / dt.max(1);
                if w.shadow >= 4096 {
                    let k = (w.bytes * 1000 / w.shadow).clamp(1000, 8000);
                    let old = &mut self.k[self.interacting as usize];
                    *old = if self.left.is_some() { k } else { (*old * 3 + k) / 4 };
                }
                if over {
                    // Not again in this drag before their wait: they were no faster.
                    if self.interacting {
                        self.put_off(Mode::Regions, false, now);
                    }
                    // Plain pictures may cost more by now, too.
                    return self.switch(Mode::Plain, Some(rate), now);
                }
                if let Some(plain) = self.left {
                    if bar.is_some_and(|bar| rate <= bar) || credit >= 0 {
                        self.left = None;
                        self.judge(Mode::Regions, Mode::Plain, close(rate, plain), now);
                    }
                    return;
                }
                // What plain pictures cost may be out of date: the content is another.
                let sharp = w.shadow * 8_000 / dt.max(1);
                let stale = self.plain.is_none_or(|p| !p.holds(sharp, self.atlas_cost));
                let matters = rate >= COMPARE_MIN_KBPS.max(self.kbps.min(1 << 32) / COMPARE_SHARE);
                // Nor need it be known any better while they cost less than half of what they may: that
                // would take a third of a second of whole pictures, each late.
                let stale = stale && !bar.is_some_and(|bar| rate * 2 <= bar);
                // Far more than as many plain pictures were ever seen to cost here: that can't wait.
                let dear = self.plain.is_some_and(|p| rate * 2 > p.rate * p.every / 1000 * 3);
                // Avoid a half-second full-screen probe in the middle of a gesture.
                // An actual budget overrun still switches above.
                if !self.interacting && matters && settled && (dear || stale && now >= self.next[Mode::Plain as usize]) {
                    self.switch(Mode::Plain, Some(rate), now);
                }
            }
            Mode::Plain => {
                // Few pictures while they sharpen the whole screen: they cost more than they soon will.
                if sharpening && self.skipped < SHARPEN_WINDOWS {
                    self.skipped += 1;
                    self.rate = None;
                    return;
                }
                if self.sharp {
                    self.skipped = 0;
                }
                self.span = dt.max(WINDOW_US);
                // Where the encoder can't keep up, the session's rate is soon turned down with the frame
                // rate (`adapt`), and about as far again below what the encoder manages before it
                // settles (120 fps: 100 where it manages 108, 60 to 72 where it manages 84): plain
                // pictures would cost no more than that.
                let manages = 1000 - fps_need;
                let managed = (self.session() * manages * manages / 1_000_000).max(TURNED_DOWN_KBPS);
                let rate = rate.min(self.kbps).min(managed);
                // Region updates send every capture: `every` (‰) as many pictures.
                let every = w.demanded(dt, self.target_fps) * 1000 / (w.frames + w.still).max(1) as u64;
                let more = if fps_need > 0 { every.clamp(1000, 2000) } else { 1000 };
                let least = self.least() * 1000 / ALLOWANCE;
                // In a drag they are tried whatever they cost: whole pictures fall behind there and
                // cost a lot, too.
                let trial = drag && local_updates;
                // Whether region updates that would have cost `raw` (`k` times that, with what they send
                // again) stay within what they may where plain pictures cost `rate`, with some room;
                // or are tried even so: they cost less as they are, or in a drag.
                let fit = |raw: u64, k: u64, rate: u64| {
                    let guess = raw * k / 1000;
                    let cheaper = guess * 20 < rate * 19;
                    // Mostly the whole screen: no faster, only cheaper.
                    if !local_updates && !cheaper {
                        return false;
                    }
                    let all = guess * every / 1000;
                    all * 100 <= rate.max(least) * ALLOWANCE / 1000 * 85 || cheaper || trial
                };
                let raw = w.guess().map(|bytes| bytes * 8_000 / dt.max(1));
                let k = self.k[drag as usize];
                if let Some(regions) = self.left.take() {
                    // One window is a small sample: with the one before, if that isn't out of date.
                    let rate = match self.plain {
                        Some(p) if p.rate < rate * 2 && rate < p.rate * 2 => (p.rate + rate) / 2,
                        _ => rate,
                    };
                    // What region updates would have cost for the same pictures, not for what they
                    // sent before.
                    self.measured(rate, raw, more);
                    // (Region updates that overran the session in this drag wait.)
                    let wait = self.interacting && now < self.next[Self::choice(Mode::Regions, true)];
                    if raw.is_some_and(|raw| fit(raw, k, rate)) && !wait {
                        return self.start(rate, now);
                    }
                    if wait {
                        return;
                    }
                    let regions = raw.map_or(regions, |raw| raw * k / 1000);
                    let close = close(rate, regions);
                    return match raw.is_none() && rate >= regions {
                        true => self.judge(Mode::Regions, Mode::Plain, close, now),
                        false => self.judge(Mode::Plain, Mode::Regions, close, now),
                    };
                }
                let Some(raw) = raw else {
                    self.measured(rate, None, more);
                    return;
                };
                self.measured(rate, Some(raw), more);
                let (mut k, choice) = (k, Self::choice(Mode::Regions, drag));
                if k > 1000 && now >= self.next[choice] && !fit(raw, k, rate) {
                    k = 1000 + (k - 1000) / 4;
                    self.k[drag as usize] = k;
                    if !fit(raw, k, rate) {
                        self.next[choice] = now + BACKOFF_US[choice];
                    }
                }
                if !fit(raw, k, rate) {
                    return;
                }
                let settle = SETTLE_US * 100 / (100 + fps_need * 3);
                // (A drag begun since then is another matter.)
                let new = |t: u64| drag && self.motion.is_some_and(|(first, _)| first > t);
                let settled = self.last_switch.is_none_or(|t| now >= t + settle || new(t));
                let clear = raw * k / 1000 * 2 < rate;
                // However little plain pictures cost, each of something that keeps moving is late.
                let matters = rate >= COMPARE_MIN_KBPS || local_updates && w.frames as u64 * SPARSE_US >= dt;
                if ready && matters && settled && (clear || now >= self.next[choice]) {
                    self.start(rate, now);
                }
            }
        }
    }

    /// A switch was judged: `winner` is used, `loser` waits longer than last time before it's tried
    /// (a plain rate measured is believed as long); much longer if they cost about the same (`close`):
    /// trying again would gain little.
    fn judge(&mut self, winner: Mode, loser: Mode, close: bool, now: u64) {
        self.put_off(loser, close, now);
        let w = Self::choice(winner, self.interacting);
        self.backoff[w] = BACKOFF_US[w];
        if self.mode != winner {
            self.switch(winner, None, now);
        }
    }

    fn put_off(&mut self, loser: Mode, close: bool, now: u64) {
        let l = Self::choice(loser, self.interacting);
        self.next[l] = now + self.backoff[l];
        self.backoff[l] = (self.backoff[l] * if close { 4 } else { 2 }).min(BACKOFF_US[l] * BACKOFF_MOST);
    }

    /// Region updates are tried against plain pictures of `rate`.
    fn start(&mut self, rate: u64, now: u64) {
        self.bar = Some((rate * ALLOWANCE / 1000).max(self.least()));
        self.switch(Mode::Regions, Some(rate), now);
    }

    fn switch(&mut self, to: Mode, left: Option<u64>, now: u64) {
        self.mode = to;
        self.left = left;
        self.rate = None;
        self.credit = 0;
        self.win = Some(Window::at(now));
        self.skip = to == Mode::Plain;
        self.catching_up = if to == Mode::Plain { now + CATCH_UP_US } else { 0 };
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
        if let Some(p) = self.plain {
            out += &format!(" plain {:.1} Mbit/s", p.rate as f64 / 1000.0);
        }
        if let Some(r) = self.rate {
            out += &format!(" now {:.1} Mbit/s", r as f64 / 1000.0);
        }
        out + &format!(" est ×{:.1} atlas {:.3} B/px", self.k[0] as f64 / 1000.0, self.atlas_cost as f64 / 65536.0)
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

pub mod pace;

#[cfg(test)]
mod tests;
