//! When the platform's encoder thread does what: when the next capture starts planning while a
//! picture is being encoded ([`Pacer`]), when refinement runs ([`Refiner`]), and whether the viewer
//! is dragging or scrolling ([`Motion`]). The platform keeps the captures and the encoders, and asks.

use std::sync::Mutex;

/// What to do with the next capture while a picture is being encoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Admission {
    /// Plan it now.
    Now,
    /// Plan it in this many µs: the picture in flight is about to leave the hardware then.
    After(u64),
    /// Wait for the picture in flight: the encoder really is behind.
    OnCompletion,
}

/// Pictures up to this size tell the fixed cost of one.
const SMALL_PIXELS: u64 = 512 * 384;

/// The hardware encoder's sustainable pixel rate across whole, single-atlas and dual-atlas
/// pictures, learned from how long they take, and when to start planning the next capture while one
/// is being encoded: so that it is submitted as the one in flight leaves the hardware, which stays
/// busy without a queue building inside the encoder. All times on one monotonic clock (µs).
#[derive(Clone, Debug)]
pub struct Pacer {
    last_done: u64,
    /// Fixed cost of a picture (µs).
    base_us: u64,
    /// Picoseconds per pixel (µs per megapixel).
    ps_per_px: u64,
    /// Headroom (‰), raised while pictures wait in the encoder's queue.
    headroom: u64,
    /// Comparing a capture and packing what changed (µs).
    preparation: u64,
    samples: u32,
    has_pixel_sample: bool,
    region_samples: u32,
    overload_streak: u32,
    drain_one: bool,
}

impl Default for Pacer {
    fn default() -> Self {
        Self {
            last_done: 0,
            base_us: 750,
            ps_per_px: 1_250,
            headroom: 1_050,
            preparation: 1_000,
            samples: 0,
            has_pixel_sample: false,
            region_samples: 0,
            overload_streak: 0,
            drain_one: false,
        }
    }
}

impl Pacer {
    /// A picture's time at `fps` (µs). A very high rate asks how fast it can go: not every picture
    /// late on that account.
    pub fn budget(fps: u32) -> u64 {
        (1_000_000 / u64::from(fps.max(1))).max(4_000)
    }

    /// What the encoder is estimated to sustain, in megapixels a second.
    pub fn mpps(&self) -> u32 {
        let ps = (self.ps_per_px * self.headroom / 1_000).max(1);
        (1_000_000 / ps) as u32
    }

    /// How long `pixels` in `pictures` take the hardware (µs).
    pub fn predict(&self, pixels: u64, pictures: u32) -> u64 {
        let raw = self.base_us * u64::from(pictures.max(1)) + pixels * self.ps_per_px / 1_000_000;
        (raw * self.headroom / 1_000).max(300)
    }

    /// The pictures in flight are gone (the encoders start over): what the hardware can do is not.
    pub fn reset_pipeline(&mut self) {
        self.last_done = 0;
        self.headroom = 1_050;
        self.overload_streak = 0;
        self.drain_one = false;
    }

    /// A picture came out of the encoder: `pixels` in `pictures`, prepared in `prepare_us`, submitted
    /// at `submit_us`, done at `done_us`; `region`: compared and packed (`prepare_us` is that).
    /// Returns how long the hardware took (µs), without the time it waited behind an earlier one.
    #[allow(clippy::too_many_arguments)]
    pub fn observe(&mut self, pixels: u64, pictures: u32, prepare_us: u64, submit_us: u64, done_us: u64, key: bool, region: bool, fps: u32) -> u64 {
        if self.last_done > 0 && submit_us > self.last_done + 250_000 {
            self.reset_pipeline();
        }
        // With two pictures in the encoder the overlap is time in its queue, not at work.
        let begin = submit_us.max(self.last_done);
        self.last_done = self.last_done.max(done_us);
        self.drain_one = false;
        let busy = done_us.saturating_sub(begin);
        if key || pixels == 0 || busy == 0 || busy >= 100_000 || done_us < submit_us || done_us - submit_us >= 120_000 {
            return busy;
        }
        let pics = u64::from(pictures.max(1));
        if pixels <= SMALL_PIXELS && pictures == 1 {
            let estimate = pixels * self.ps_per_px / 1_000_000;
            let base = if busy > estimate { busy - estimate } else { busy / 2 };
            let base = base.clamp(200, 2_500);
            self.base_us = if self.samples == 0 { base } else { (self.base_us * 7 + base) / 8 };
        }
        let overhead = self.base_us * pics;
        if pixels >= SMALL_PIXELS || busy > overhead + 400 {
            let net = if busy > overhead { busy - overhead } else { busy / 2 };
            let seen = (net * 1_000_000 / pixels).clamp(250, 20_000);
            if !self.has_pixel_sample {
                self.ps_per_px = seen;
                self.has_pixel_sample = true;
            } else if seen > self.ps_per_px {
                // Slower (or harder pictures): follow fast, before a queue builds.
                self.ps_per_px = (self.ps_per_px * 2 + seen) / 3;
            } else {
                self.ps_per_px = (self.ps_per_px * 7 + seen) / 8;
            }
        }
        if region && prepare_us < 50_000 {
            self.preparation = if self.region_samples == 0 { prepare_us } else { (self.preparation * 4 + prepare_us) / 5 };
            self.region_samples += 1;
        }
        self.samples += 1;

        let queued = begin - submit_us;
        let budget = Self::budget(fps);
        let congested = queued > (busy / 2).max(1_800) || (queued > 800 && done_us - submit_us > (budget * 3 / 2).max(busy + 2_500));
        if congested {
            self.headroom = (self.headroom + 60).min(1_450);
            self.overload_streak += 1;
            if self.overload_streak >= 4 {
                self.drain_one = true;
                self.overload_streak = 0;
            }
        } else {
            self.overload_streak = self.overload_streak.saturating_sub(1);
            if queued < 900 {
                self.headroom = self.headroom.saturating_sub(10).max(1_020);
            }
        }
        busy
    }

    /// When to start planning the next capture while a picture of `pixels` in `pictures`, submitted
    /// at `submit_us`, is being encoded; `next_region`: the next is likely a region update (it takes
    /// [`observe`](Self::observe)'s preparation); `backlog_us`: what waits to be sent, in time.
    #[allow(clippy::too_many_arguments)]
    pub fn admission(&self, pixels: u64, pictures: u32, submit_us: u64, next_region: bool, now_us: u64, fps: u32, backlog_us: u64) -> Admission {
        let budget = Self::budget(fps);
        if backlog_us >= budget {
            return Admission::OnCompletion;
        }
        let expected = self.predict(pixels, pictures);
        let stall = (budget * 2).max(if self.samples > 0 { expected * 2 + 4_000 } else { budget * 2 });
        if now_us >= submit_us + stall || self.drain_one {
            return Admission::OnCompletion;
        }
        if self.samples == 0 {
            return Admission::Now;
        }
        let lead = if next_region { self.preparation + 700 } else { 1_800 };
        let lead = if backlog_us >= budget / 2 {
            let half = (budget - budget / 2).max(1);
            lead * budget.saturating_sub(backlog_us) / half
        } else {
            lead
        };
        let done = submit_us.max(self.last_done) + expected;
        match done.checked_sub(lead).filter(|&due| due > 0) {
            Some(due) if due > now_us + 200 => Admission::After(due - now_us),
            _ => Admission::Now,
        }
    }
}

/// Captures further apart than this don't flow: none is expected.
const FLOW_US: u64 = 50_000;
/// Refinement gives way to captures for this long at most...
const REFINE_LATE_US: u64 = 100_000;
/// ... and for this long when it is what a large motion left: that is what the eye sees then (faint
/// lines all over), not a small animation's next step, and it is over in a few pictures.
const REFINE_LATE_ROUGH_US: u64 = 25_000;

/// When refinement ([`RegionCoder::refine`](super::RegionCoder::refine)) runs: when the coder
/// says ([`RegionCoder::refine_due`](super::RegionCoder::refine_due)), then out of the way of the
/// captures (and of a drag or a scroll, [`Motion`]).
#[derive(Clone, Debug)]
pub struct Refiner {
    /// When the refinement became due (0: none waiting).
    at: u64,
    /// What it refines is what a large motion left ([`RegionCoder::refine_rough`](super::RegionCoder::refine_rough)).
    rough: bool,
    last_arrival: u64,
    /// Between captures while they flow (0: they don't).
    period: u64,
    /// A refinement, from its start to its encoder's output (µs).
    cost: u64,
}

impl Default for Refiner {
    fn default() -> Self {
        Self { at: 0, rough: false, last_arrival: 0, period: 0, cost: 5_000 }
    }
}

/// What [`Refiner::poll`] says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refine {
    /// Refine now.
    Now,
    /// Ask again within this many µs.
    Within(u64),
    /// Nothing is blurred.
    Idle,
}

impl Refiner {
    /// A capture came.
    pub fn arrived(&mut self, now_us: u64) {
        let gap = now_us.wrapping_sub(self.last_arrival);
        self.period = if gap >= FLOW_US {
            0
        } else if self.period == 0 {
            gap
        } else {
            (self.period * 7 + gap) / 8
        };
        self.last_arrival = now_us;
    }

    /// A refinement took this long, from its start to its encoder's output.
    pub fn took(&mut self, us: u64) {
        self.cost = (self.cost * 3 + us.min(20_000)) / 4;
    }

    /// The pictures in flight are gone: what was due is asked for again.
    pub fn reset(&mut self) {
        self.at = 0;
    }

    /// How long a due refinement should wait so as not to be in a capture's way (µs; 0: now): one is
    /// waiting (`pending`), or expected before the refinement would be done. `gate`: until when a
    /// drag or a scroll keeps it out ([`Motion::until`]).
    fn wait(&self, now_us: u64, gate: u64, pending: bool) -> u64 {
        if gate > now_us {
            return gate - now_us;
        }
        if pending {
            return 1_000;
        }
        let late = if self.rough { REFINE_LATE_ROUGH_US } else { REFINE_LATE_US };
        if self.period == 0 || now_us >= self.at + late {
            return 0;
        }
        // Half a period late: they have stopped.
        let next = self.last_arrival + self.period;
        let stopped = next + self.period / 2;
        if now_us + self.cost <= next || now_us >= stopped {
            0
        } else {
            stopped - now_us
        }
    }

    /// Whether to refine now, with the encoders idle; `backlogged`: the link is behind. `due`: the
    /// coder's [`refine_due`](super::RegionCoder::refine_due) and
    /// [`refine_rough`](super::RegionCoder::refine_rough), asked once a refinement is done.
    pub fn poll(&mut self, now_us: u64, gate: u64, pending: bool, backlogged: bool, due: impl FnOnce() -> Option<(u64, bool)>) -> Refine {
        let reached = self.at != 0 && now_us >= self.at;
        let wait = if reached { self.wait(now_us, gate, pending) } else { 0 };
        if reached && !backlogged && wait == 0 {
            self.at = 0;
            return Refine::Now;
        }
        if self.at == 0 {
            if let Some((us, rough)) = due().filter(|&(us, _)| us > 0) {
                self.at = now_us + us;
                self.rough = rough;
            }
        }
        match self.at {
            0 => Refine::Idle,
            at if at > now_us => Refine::Within((at - now_us).min(1_000_000)),
            _ => Refine::Within(wait.max(1_000)),
        }
    }
}

/// How long after the viewer last dragged or scrolled refinement keeps out of the way, including
/// the short gaps between wheel notches.
const MOTION_US: u64 = 120_000;

/// Whether the viewer is dragging or scrolling, from its input (host-core hands every event to the
/// platform through it), for refinement to keep out of the way: what it would sharpen is about to
/// move again. A drag is over when its button is let go.
#[derive(Debug, Default)]
pub struct Motion {
    state: Mutex<Moving>,
}

#[derive(Debug, Default)]
struct Moving {
    until: u64,
    /// The buttons held.
    held: Vec<u8>,
    /// The pointer moved since a button went down.
    dragged: bool,
    /// Where the pointer is (stream pixels; unknown after relative moves).
    at: Option<(u16, u16)>,
}

impl Motion {
    /// Until when refinement keeps out of the way (µs, `uulan_core::net::now_us`).
    pub fn until(&self) -> u64 {
        self.state.lock().unwrap().until
    }

    /// The viewer moved something: refinement keeps out of the way for a while.
    fn note(m: &mut Moving, now_us: u64) {
        m.until = now_us + MOTION_US;
    }

    pub fn moved(&self, x: u16, y: u16, now_us: u64) {
        let mut m = self.state.lock().unwrap();
        if !m.held.is_empty() && m.at != Some((x, y)) {
            Self::note(&mut m, now_us);
            m.dragged = true;
        }
        m.at = Some((x, y));
    }

    pub fn moved_by(&self, dx: i16, dy: i16, now_us: u64) {
        let mut m = self.state.lock().unwrap();
        if !m.held.is_empty() && (dx != 0 || dy != 0) {
            Self::note(&mut m, now_us);
            m.dragged = true;
        }
        m.at = None;
    }

    /// `at`: where it was pressed (None: where the pointer is).
    pub fn button(&self, button: u8, down: bool, at: Option<(u16, u16)>, now_us: u64) {
        let mut m = self.state.lock().unwrap();
        let held = m.held.contains(&button);
        if down == held {
            return;
        }
        if down {
            m.held.push(button);
            m.dragged = false;
        } else {
            m.held.retain(|&b| b != button);
            // What the drag left blurred needn't wait any longer.
            if m.dragged && m.held.is_empty() {
                m.until = m.until.min(now_us);
            }
        }
        if at.is_some() {
            m.at = at;
        }
    }

    pub fn scrolled(&self, dx: i16, dy: i16, now_us: u64) {
        if dx != 0 || dy != 0 {
            Self::note(&mut self.state.lock().unwrap(), now_us);
        }
    }

    pub fn released(&self) {
        let mut m = self.state.lock().unwrap();
        m.held.clear();
        m.dragged = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pacer_feeds_the_encoder_just_in_time() {
        let mut pacer = Pacer::default();
        let medium = 1024 * 768;
        let small = 256 * 192;
        let large = 2048 * 1536;
        let observe = |p: &mut Pacer, px: u64, start: u64, end: u64, key: bool| p.observe(px, 1, 1_000, start, end, key, true, 144);
        let admit = |p: &Pacer, px: u64, pictures: u32, submit: u64, age: u64, backlog: u64| {
            p.admission(px, pictures, submit, true, submit + age, 144, backlog)
        };

        // An IDR to begin with doesn't hold up the first picture after it.
        assert_eq!(observe(&mut pacer, medium, 0, 20_000, true), 20_000);
        assert_eq!(admit(&pacer, medium, 1, 20_000, 0, 0), Admission::Now);

        // 4 ms for 1024×768: about 240 megapixels a second.
        for t in (20_000..36_000).step_by(4_000) {
            assert_eq!(observe(&mut pacer, medium, t, t + 4_000, false), 4_000);
        }
        assert!((210..=270).contains(&pacer.mpps()), "{}", pacer.mpps());
        let Admission::After(wait) = admit(&pacer, medium, 1, 36_000, 0, 0) else { panic!("planned too early") };
        assert!((2_100..=2_600).contains(&wait), "{wait}");
        assert_eq!(admit(&pacer, medium, 1, 36_000, 2_350, 0), Admission::Now);
        assert_eq!(admit(&pacer, medium, 1, 36_000, 14_000, 0), Admission::OnCompletion);
        assert_eq!(admit(&pacer, medium, 1, 36_000, 0, 7_000), Admission::OnCompletion);

        // Another atlas size keeps what was learned: a tiny one goes at once, a large or a second
        // one takes longer from its first picture on.
        assert_eq!(admit(&pacer, small, 1, 36_000, 0, 0), Admission::Now);
        let Admission::After(wait) = admit(&pacer, large, 1, 36_000, 0, 0) else { panic!("a large atlas planned too early") };
        assert!(wait > 10_000, "{wait}");
        assert!(pacer.predict(medium, 2) > pacer.predict(medium, 1));

        // Four pictures waiting long behind each other raise the headroom and drain one (not six),
        // then the pacing goes on by itself.
        let before = pacer.predict(medium, 1);
        let mut at = 36_000;
        for _ in 0..4 {
            let done = at + 4_500;
            assert_eq!(observe(&mut pacer, medium, at - 3_000, done, false), 4_500);
            at = done;
        }
        assert!(pacer.predict(medium, 1) > before);
        assert_eq!(admit(&pacer, medium, 1, at, 0, 0), Admission::OnCompletion);
        observe(&mut pacer, medium, at, at + 4_000, false);
        assert!(matches!(admit(&pacer, medium, 1, at + 4_000, 0, 0), Admission::After(_)));

        // A pause forgets the pictures in flight, not what the encoder can do.
        observe(&mut pacer, small, 500_000, 501_000, false);
        assert_eq!(admit(&pacer, small, 1, 501_000, 0, 0), Admission::Now);
        assert!((200..=270).contains(&pacer.mpps()), "{}", pacer.mpps());
    }

    /// `due` for [`Refiner::poll`]: always due in `us`.
    fn due(us: u64, rough: bool) -> impl FnOnce() -> Option<(u64, bool)> {
        move || Some((us, rough))
    }

    #[test]
    fn refinement_waits_for_the_coder_then_runs() {
        let mut r = Refiner::default();
        assert_eq!(r.poll(1_000_000, 0, false, false, || None), Refine::Idle);
        assert_eq!(r.poll(1_000_000, 0, false, false, due(200_000, false)), Refine::Within(200_000));
        // Asked once: what the coder says later doesn't move it.
        assert_eq!(r.poll(1_100_000, 0, false, false, due(500_000, false)), Refine::Within(100_000));
        assert_eq!(r.poll(1_200_000, 0, false, false, || None), Refine::Now);
        assert_eq!(r.poll(1_200_000, 0, false, false, || None), Refine::Idle);
        // Long waits are asked again within a second.
        assert_eq!(r.poll(2_000_000, 0, false, false, due(5_000_000, false)), Refine::Within(1_000_000));
    }

    #[test]
    fn refinement_keeps_out_of_the_way() {
        let mut r = Refiner::default();
        assert_eq!(r.poll(1_000_000, 0, false, false, due(1_000, false)), Refine::Within(1_000));
        let now = 1_001_000;
        // A drag or a scroll.
        assert_eq!(r.poll(now, now + 50_000, false, false, || None), Refine::Within(50_000));
        // A capture waiting, or the link behind.
        assert_eq!(r.poll(now, 0, true, false, || None), Refine::Within(1_000));
        assert_eq!(r.poll(now, 0, false, true, || None), Refine::Within(1_000));
        assert_eq!(r.poll(now, 0, false, false, || None), Refine::Now);
    }

    #[test]
    fn refinement_gives_way_to_flowing_captures_for_a_while() {
        // Captures every 7 ms, the last at 0.993 s; a refinement takes 5 ms.
        let flowing = |rough| {
            let mut r = Refiner::default();
            for t in (902_000..=993_000).step_by(7_000) {
                r.arrived(t);
            }
            r.poll(990_000, 0, false, false, due(1_000, rough));
            r
        };
        let mut r = flowing(false);
        // Not done before the next one (at 1 s): wait until that is half a period late.
        assert_eq!(r.poll(997_000, 0, false, false, || None), Refine::Within(6_500));
        assert_eq!(r.poll(1_003_500, 0, false, false, || None), Refine::Now);
        // Done before it: now.
        assert_eq!(flowing(false).poll(994_000, 0, false, false, || None), Refine::Now);
        // Not for longer than 100 ms...
        let mut r = flowing(false);
        for t in (1_000_000..1_090_000).step_by(7_000) {
            r.arrived(t);
            assert_ne!(r.poll(t + 4_000, 0, false, false, || None), Refine::Now, "{t}");
        }
        r.arrived(1_091_000);
        assert_eq!(r.poll(1_095_000, 0, false, false, || None), Refine::Now);
        // ... 25 ms after a large motion.
        for (rough, now) in [(false, false), (true, true)] {
            let mut r = flowing(rough);
            for t in [1_000_000, 1_007_000, 1_014_000] {
                r.arrived(t);
            }
            assert_eq!(r.poll(1_017_000, 0, false, false, || None) == Refine::Now, now);
        }
        // Captures 50 ms apart don't flow.
        let mut r = Refiner::default();
        r.arrived(900_000);
        r.arrived(950_000);
        r.poll(950_000, 0, false, false, due(1_000, false));
        assert_eq!(r.poll(952_000, 0, false, false, || None), Refine::Now);
    }

    #[test]
    fn a_drag_or_a_scroll_holds_refinement_back() {
        let m = Motion::default();
        // Moving the pointer is not dragging.
        m.moved(10, 10, 1_000);
        assert_eq!(m.until(), 0);
        m.button(0, true, Some((10, 10)), 2_000);
        m.moved(10, 10, 3_000);
        assert_eq!(m.until(), 0);
        m.moved(12, 10, 4_000);
        assert_eq!(m.until(), 4_000 + MOTION_US);
        // Over when the button is let go.
        m.button(0, false, None, 10_000);
        assert_eq!(m.until(), 10_000);
        // A click that didn't drag leaves it.
        m.scrolled(0, -120, 20_000);
        m.button(0, true, None, 21_000);
        m.button(0, false, None, 22_000);
        assert_eq!(m.until(), 20_000 + MOTION_US);
        // Relative moves with a button held drag too.
        m.button(1, true, None, 30_000);
        m.moved_by(0, 0, 31_000);
        assert_eq!(m.until(), 20_000 + MOTION_US);
        m.moved_by(3, 0, 32_000);
        assert_eq!(m.until(), 32_000 + MOTION_US);
        m.released();
        m.moved(50, 50, 40_000);
        assert_eq!(m.until(), 32_000 + MOTION_US);
    }
}
