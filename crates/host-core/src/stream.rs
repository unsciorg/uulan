//! Stream size, written once: what the session negotiated (`base`), shrunk to the viewer's
//! window and, on a congested link, by the resolution step, always keeping the display's
//! aspect ratio. The viewer letterboxes with the same math, so the picture lands 1:1.

use crate::adapt::CONGEST_SCALES;

/// Hardware H.264 encoders and decoders stop at 4096 pixels a side (HEVC: 8192).
pub const H264_MAX_SIDE: u32 = 4096;

/// Stream size for a requested size: fits the display's aspect ratio, never upscales; 0x0 = native.
pub fn fit(native: (u32, u32), req: (u32, u32)) -> (u32, u32) {
    let (pw, ph) = (native.0.max(2) as f64, native.1.max(2) as f64);
    let (w, h) = if req.0 > 0 && req.1 > 0 {
        let s = (req.0 as f64 / pw).min(req.1 as f64 / ph).min(1.0);
        ((pw * s) as u32, (ph * s) as u32)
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
pub fn window_size(native: (u32, u32), base: (u32, u32), viewport: Option<(u32, u32)>, congest: usize) -> (u32, u32) {
    let (pw, ph) = (native.0.max(2) as f64, native.1.max(2) as f64);
    let mut s = base.0 as f64 / pw;
    if let Some((vw, vh)) = viewport.filter(|v| v.0 > 0 && v.1 > 0) {
        s = s.min(vw as f64 / pw).min(vh as f64 / ph);
    }
    s *= CONGEST_SCALES[congest.min(CONGEST_SCALES.len() - 1)];
    s = s.max(640.0 / pw); // never below ~640 px wide
    let w = ((pw * s).floor() as u32) & !1;
    let h = ((w as f64 * ph / pw).floor() as u32) & !1;
    (w.min(base.0), h.min(base.1))
}

/// The controller's bitrate is for the full session size; a smaller stream needs less
/// (sqrt: smaller pictures get more bits per pixel, so text stays crisp).
pub fn effective_kbps(kbps: u32, base: (u32, u32), cur: (u32, u32)) -> u32 {
    let ratio = (cur.0 as f64 * cur.1 as f64) / (base.0 as f64 * base.1 as f64).max(1.0);
    ((kbps as f64 * ratio.sqrt().clamp(0.5, 1.0)) as u32).max(2_000)
}

/// The kbps for a minimized viewer: the frame rate drops to HIDDEN_FPS and the bitrate with it.
pub fn hidden_kbps(kbps: u32, fps: u32) -> u32 {
    (kbps as u64 * uulan_core::proto::HIDDEN_FPS as u64 / fps.max(1) as u64).max(2_000) as u32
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
        let want = window_size(self.native, self.base, self.viewport, self.congest);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(fit((2560, 1440), (0, 0)), (2560, 1440));
        assert_eq!(fit((2560, 1440), (1920, 1080)), (1920, 1080));
        assert_eq!(fit((2560, 1600), (1920, 1080)), (1728, 1080));
        assert_eq!(window_size((2560, 1440), (2560, 1440), Some((1280, 800)), 0), (1280, 720));
        assert_eq!(window_size((2560, 1440), (2560, 1440), None, 1), (1920, 1080));
        assert_eq!(window_size((2560, 1440), (2560, 1440), None, 2), (1280, 720));
        assert_eq!(window_size((2560, 1440), (1280, 720), None, 2), (640, 360));
        assert_eq!(software_cap((1280, 800)), (1280, 800));
        assert_eq!(fit((3840, 2160), software_cap((3840, 2160))), (1920, 1080));
        assert_eq!(base_size((5120, 1440), (0, 0), false, false), (4096, 1152));
        assert_eq!(base_size((5120, 1440), (0, 0), true, false), (5120, 1440));
        let (w, h) = base_size((2560, 1600), (0, 0), true, true);
        assert!(w * h <= 1920 * 1080 && w.abs_diff(h * 16 / 10) <= 2, "{w}x{h}");
        assert_eq!(effective_kbps(100_000, (2560, 1440), (1280, 720)), 50_000);
        assert_eq!(hidden_kbps(60_000, 60), 10_000);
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
