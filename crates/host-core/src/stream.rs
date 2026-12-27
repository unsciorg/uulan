//! Stream size, written once: what the session negotiated (`base`), shrunk to the viewer's
//! window and, on a congested link, by the resolution step, always keeping the display's
//! aspect ratio. The viewer letterboxes with the same math, so the picture lands 1:1.

use crate::adapt::{RateChange, CONGEST_SCALES};
use uulan_core::proto::{REASON_DECODE, REASON_ENCODE};

pub use uulan_core::config::H264_MAX_SIDE;

/// Stream size for a requested size: fits the display's aspect ratio, never upscales; 0x0 = native.
/// A display that has the requested shape but for the rounding (a second screen's 3414×1920 for
/// 2560×1440) fills it: a line of the viewer's screen would stay black otherwise.
pub fn fit(native: (u32, u32), req: (u32, u32)) -> (u32, u32) {
    let (pw, ph) = (native.0.max(2) as f64, native.1.max(2) as f64);
    let (w, h) = if req.0 > 0 && req.1 > 0 {
        let s = (req.0 as f64 / pw).min(req.1 as f64 / ph).min(1.0);
        let (w, h) = (pw * s, ph * s);
        if req.0 as f64 - w < 2.0 && req.1 as f64 - h < 2.0 {
            (req.0.min(native.0), req.1.min(native.1))
        } else {
            (w as u32, h as u32)
        }
    } else {
        (native.0, native.1)
    };
    (w.max(2) & !1, h.max(2) & !1)
}

/// The session size for a request: `fit`, limited for H.264 and for a CPU encoder.
pub fn base_size(native: (u32, u32), req: (u32, u32), hevc: bool, software: bool) -> (u32, u32) {
    let mut base = fit(native, req);
    if !hevc && base.0.max(base.1) > H264_MAX_SIDE {
        base = fit(native, (base.0.min(H264_MAX_SIDE), base.1.min(H264_MAX_SIDE)));
    }
    if software {
        base = fit(native, software_cap(base));
    }
    base
}

/// At most about 1920×1080 worth of pixels, same shape (for `fit`): what a CPU encoder keeps up with.
pub fn software_cap(size: (u32, u32)) -> (u32, u32) {
    let (area, max) = (size.0 as f64 * size.1 as f64, 1920.0 * 1080.0);
    if area <= max {
        return size;
    }
    let k = (max / area).sqrt();
    ((size.0 as f64 * k) as u32, (size.1 as f64 * k) as u32)
}

/// The stream size for the viewer's window and the resolution step.
pub fn window_size(base: (u32, u32), viewport: Option<(u32, u32)>, congest: usize) -> (u32, u32) {
    let size = viewport.filter(|v| v.0 > 0 && v.1 > 0).map_or(base, |v| fit(base, v));
    let (pw, ph) = (size.0.max(2) as f64, size.1.max(2) as f64);
    let s = CONGEST_SCALES[congest.min(CONGEST_SCALES.len() - 1)].max(640.0 / pw); // never below ~640 px wide
    let w = ((pw * s).floor() as u32) & !1;
    let h = ((w as f64 * ph / pw).floor() as u32) & !1;
    (w.min(base.0), h.min(base.1))
}

/// The controller's bitrate is for the full session size; a smaller stream needs less: by its
/// pixels down to 2560×1440, below that by the square root (smaller pictures get more bits per
/// pixel, so text stays crisp), at least half of what 2560×1440 gets. So a window of some size takes
/// the same whether the display behind it is 2K or 4K.
pub fn effective_kbps(kbps: u32, base: (u32, u32), cur: (u32, u32)) -> u32 {
    let area = |s: (u32, u32)| (s.0 as f64 * s.1 as f64).max(1.0);
    let (base, cur) = (area(base), area(cur));
    let knee = base.min(2560.0 * 1440.0);
    let ratio = (cur.min(knee) / knee).sqrt().max(0.5) * cur.clamp(knee, base) / base;
    ((kbps as f64 * ratio) as u32).max(2_000)
}

/// The kbps for a minimized viewer: the frame rate drops to HIDDEN_FPS and the bitrate with it.
pub fn hidden_kbps(kbps: u32, fps: u32) -> u32 {
    (kbps as u64 * uulan_core::proto::HIDDEN_FPS as u64 / fps.max(1) as u64).max(2_000) as u32
}

/// The rates while region updates are sent. Whole pictures turn the frame rate down when they are
/// too many for the encoder ([`REASON_ENCODE`]), and it comes back a step at a time, over a minute.
/// Region updates are a fraction of that work: they go at the rate from before, at once, and so
/// does what comes after a still screen, until it turns out to be whole pictures.
#[derive(Debug)]
pub struct RegionRates {
    /// What the frame rate would be but for whole pictures.
    fps: u32,
    /// Ticks in a row without a single whole picture: only then is too much for the encoder the doing
    /// of region updates. A few whole ones do it too, where each takes the encoder long (4K H.264:
    /// 18 ms on an M4).
    alone: u32,
    active: bool,
}

/// Fewer whole pictures in a tick (20 a second) are no load for the encoder.
const WHOLE_FEW: u32 = 10;

impl RegionRates {
    pub fn new(fps: u32) -> Self {
        RegionRates { fps, alone: 0, active: false }
    }

    /// After each 500 ms tick: of `encoded` pictures `whole` were whole ones (None: all, the stream
    /// has no region updates). Whether the encoder ran at another rate than `ctrl`'s on account
    /// of region updates, but had whole pictures: too many of them say nothing about `ctrl`'s rate.
    pub fn sent(&mut self, encoded: u32, whole: Option<u32>, ctrl_fps: u32) -> bool {
        let was = self.active && self.fps > ctrl_fps;
        self.active = whole.is_some_and(|n| n < WHOLE_FEW || n * 4 <= encoded);
        self.alone = if whole == Some(0) { self.alone + 1 } else { 0 };
        was && !self.active
    }

    /// Region updates were what went out in the last tick (few whole pictures among them).
    pub fn active(&self) -> bool {
        self.active
    }

    /// The controller changed the rates.
    pub fn changed(&mut self, c: &RateChange) {
        match c.reason {
            // Too much for the encoder even so (the cut is judged over two seconds): a step down,
            // to the controller's rate first.
            REASON_ENCODE if self.alone >= 4 => self.fps = if self.fps > c.old_fps { c.old_fps } else { c.new_fps },
            REASON_ENCODE => self.fps = self.fps.max(c.old_fps),
            REASON_DECODE => self.fps = c.new_fps,
            _ => {}
        }
    }

    /// The frame rate and bitrate (at the session's full size) now, for `ctrl`'s.
    pub fn now(&self, fps: u32, kbps: u32, net_cap_kbps: u32) -> (u32, u32) {
        if !self.active || self.fps <= fps {
            return (fps, kbps);
        }
        // The controller turned the bitrate down with the frame rate.
        let up = (kbps as u64 * self.fps as u64).div_ceil(fps.max(1) as u64);
        (self.fps, (up.min(net_cap_kbps as u64) as u32).max(kbps))
    }
}

/// The session's stream geometry and when it may change.
#[derive(Clone, Debug)]
pub struct Geometry {
    pub native: (u32, u32),
    pub base: (u32, u32),
    pub cur: (u32, u32),
    pub viewport: Option<(u32, u32)>,
    pub congest: usize,
    last_resize_us: u64,
}

impl Geometry {
    pub fn new(native: (u32, u32), base: (u32, u32), cur: (u32, u32), viewport: Option<(u32, u32)>) -> Self {
        Geometry { native, base, cur, viewport, congest: 0, last_resize_us: 0 }
    }

    /// The size the stream should change to now, if any. `Err(())`: a change is due but too
    /// soon after the last one (ask again later).
    pub fn wanted(&self, now_us: u64) -> Result<Option<(u32, u32)>, ()> {
        let want = window_size(self.base, self.viewport, self.congest);
        if want == self.cur {
            return Ok(None);
        }
        // Ignore tiny changes while the window is being dragged around (unless back to full size).
        // Both sides: a stream of another shape (sized for the display before 熄屏 moved the
        // session) must change even when it is as wide.
        let tiny = |w: u32, c: u32| w.abs_diff(c) < (c / 20).max(32);
        if want != self.base && tiny(want.0, self.cur.0) && tiny(want.1, self.cur.1) {
            return Ok(None);
        }
        if self.last_resize_us != 0 && now_us.saturating_sub(self.last_resize_us) < 1_000_000 {
            return Err(());
        }
        Ok(Some(want))
    }

    pub fn resized(&mut self, size: (u32, u32), now_us: u64) {
        self.cur = size;
        self.last_resize_us = now_us;
    }

    /// Stream pixels per display pixel: how big the pointer is drawn.
    pub fn cursor_scale(&self) -> f32 {
        self.cur.0 as f32 / self.native.0.max(1) as f32
    }
}

/// The pointer's pixels per display pixel for a viewer that wants it in full detail
/// (`CAP_SHARP_POINTER`): whatever the stream's size, so that a zoomed picture's stays the same.
pub fn sharp_pointer_scale(native_w: u32) -> f32 {
    (7680.0 / native_w.max(1) as f32).clamp(1.0, 4.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sharp_pointer() {
        // A Retina display's comes with four pixels a point, one without as well; not too large.
        assert_eq!([3840, 1920, 2560, 7680, 800, 0].map(sharp_pointer_scale), [2.0, 4.0, 3.0, 1.0, 4.0, 4.0]);
    }

    #[test]
    fn sizes() {
        assert_eq!(fit((2560, 1440), (0, 0)), (2560, 1440));
        assert_eq!(fit((2560, 1440), (1920, 1080)), (1920, 1080));
        assert_eq!(fit((2560, 1600), (1920, 1080)), (1728, 1080));
        assert_eq!(window_size((2560, 1440), Some((1280, 800)), 0), (1280, 720));
        assert_eq!(window_size((2560, 1440), None, 1), (1920, 1080));
        assert_eq!(window_size((2560, 1440), None, 2), (1280, 720));
        assert_eq!(window_size((1280, 720), None, 2), (640, 360));
        // A Mac's display for a second screen, at 150 % and a phone's: no black line at the edge.
        for (native, screen) in [((3414, 1920), (2560, 1440)), ((1440, 3130), (1206, 2622))] {
            assert_eq!(fit(native, screen), screen);
            assert_eq!(window_size(screen, Some(screen), 0), screen);
            // A Mac's session starts from all of the display (`uulan_hs_plan`).
            assert_eq!(window_size(native, Some(screen), 0), screen);
        }
        assert_eq!(window_size((3414, 1920), Some((2560, 1440)), 1), (1920, 1080));
        // A small window: still 640 wide.
        assert_eq!(window_size((2560, 1440), Some((320, 180)), 0), (640, 360));
        // Never larger than the display.
        assert_eq!(fit((2558, 1440), (2560, 1440)), (2558, 1440));
        assert_eq!(software_cap((1280, 800)), (1280, 800));
        assert_eq!(fit((3840, 2160), software_cap((3840, 2160))), (1920, 1080));
        assert_eq!(base_size((5120, 1440), (0, 0), false, false), (4096, 1152));
        assert_eq!(base_size((5120, 1440), (0, 0), true, false), (5120, 1440));
        let (w, h) = base_size((2560, 1600), (0, 0), true, true);
        assert!(w * h <= 1920 * 1080 && w.abs_diff(h * 16 / 10) <= 2, "{w}x{h}");
        assert_eq!(effective_kbps(100_000, (2560, 1440), (1280, 720)), 50_000);
        assert_eq!(hidden_kbps(60_000, 60), 10_000);
        // 超清 120 fps: a window of one size takes the same on a 2K and on a 4K display.
        let (qhd, uhd) = (((2560, 1440), 66_355), ((3840, 2160), 149_299));
        for (window, mbps) in [((2560, 1440), 66), ((1920, 1080), 49), ((1600, 900), 41), ((1280, 720), 33), ((640, 360), 33)] {
            for (base, kbps) in [qhd, uhd] {
                assert_eq!(effective_kbps(kbps, base, window) / 1000, mbps, "{window:?} of {base:?}");
            }
        }
        assert_eq!(effective_kbps(149_299, (3840, 2160), (3840, 2160)), 149_299);
        assert_eq!(effective_kbps(149_299, (3840, 2160), (3200, 1800)) / 1000, 103);
    }

    #[test]
    fn region_updates_keep_their_rate() {
        let cut = |old_fps, new_fps, reason| RateChange { old_fps, old_kbps: 0, new_fps, new_kbps: 0, net_cap_kbps: 0, reason, revision: 2 };
        let mut r = RegionRates::new(144);
        // Whole pictures: the controller's rates.
        assert!(!r.sent(60, Some(60), 144));
        r.changed(&cut(144, 100, REASON_ENCODE));
        assert_eq!(r.now(100, 69_444, 100_000), (100, 69_444));
        // Region updates go on at the rate from before, within what the network is good for.
        assert!(!r.sent(50, Some(6), 100));
        assert_eq!(r.now(100, 69_444, 100_000), (144, 100_000));
        assert_eq!(r.now(100, 50_000, 50_000), (144, 50_000));
        // Whole pictures again: what they did at that rate is not the controller's doing.
        assert!(r.sent(55, Some(50), 100));
        assert_eq!(r.now(100, 69_444, 100_000), (100, 69_444));
        assert!(!r.sent(50, Some(50), 100));
        // Few pictures, or none: the next change starts at the full rate.
        assert!(!r.sent(5, Some(5), 100));
        assert_eq!(r.now(100, 69_444, 100_000).0, 144);
        // Too fast for the viewer.
        r.changed(&cut(100, 90, REASON_DECODE));
        assert_eq!(r.now(90, 62_500, 100_000), (90, 62_500));
        // Region updates themselves too many for the encoder: back to the controller's rate first.
        let mut r = RegionRates::new(144);
        r.changed(&cut(144, 100, REASON_ENCODE));
        for _ in 0..4 {
            r.sent(70, Some(0), 100);
        }
        r.changed(&cut(100, 90, REASON_ENCODE));
        assert_eq!(r.now(90, 62_500, 100_000).0, 100);
        r.changed(&cut(90, 72, REASON_ENCODE));
        assert_eq!(r.now(72, 50_000, 100_000).0, 90);
        // A drag after a still screen starts with whole pictures, few but slow: not their doing.
        let mut r = RegionRates::new(144);
        for _ in 0..4 {
            r.sent(0, Some(0), 144);
        }
        r.sent(44, Some(8), 144);
        r.changed(&cut(144, 120, REASON_ENCODE));
        assert_eq!(r.now(120, 100_000, 120_000).0, 144);
        // A stream without them.
        r.sent(70, None, 72);
        assert_eq!(r.now(72, 50_000, 100_000).0, 72);
    }

    #[test]
    fn geometry_debounces() {
        let mut g = Geometry::new((2560, 1440), (2560, 1440), (2560, 1440), None);
        assert_eq!(g.wanted(0), Ok(None));
        g.viewport = Some((1280, 800));
        assert_eq!(g.wanted(0), Ok(Some((1280, 720))));
        g.resized((1280, 720), 5_000_000);
        g.viewport = Some((1300, 820)); // tiny
        assert_eq!(g.wanted(5_100_000), Ok(None));
        g.viewport = None; // back to full size: too soon, then due
        assert_eq!(g.wanted(5_500_000), Err(()));
        assert_eq!(g.wanted(6_000_000), Ok(Some((2560, 1440))));
    }

    #[test]
    fn geometry_fixes_a_stream_of_another_shape() {
        // 熄屏 moved the session to a 16:10 display while the stream was 1280x720 (16:9).
        let g = Geometry::new((1920, 1200), (1920, 1200), (1280, 720), Some((1280, 820)));
        assert_eq!(g.wanted(0), Ok(Some((1280, 800))));
    }
}
