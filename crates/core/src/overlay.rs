//! What lies on the picture in fullscreen (UI_SPEC.md, 全屏): where the floating button sits, and
//! the lines of the statistics panel. The Mac viewer does the same in ViewerChrome.swift.

use crate::config::EdgeSide;

/// The floating button (logical px): the button itself, the room around it (its shadow; the gap
/// to the screen's edge when it is out), and how much of it shows once it has slid behind the edge.
pub const FAB_BODY: f32 = 36.0;
pub const FAB_MARGIN: f32 = 8.0;
pub const FAB_LIP: f32 = 11.0;
/// Button and room around it: what `fab` places.
pub const FAB_SIZE: f32 = FAB_BODY + 2.0 * FAB_MARGIN;
const TUCKED: f32 = (FAB_MARGIN + FAB_LIP) / FAB_SIZE;

/// The floating button (with the room around it) on a screen: the part of it that shows, and where that part is in the
/// button (what is past the edge is cut off, or it would show on a monitor next to this one).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fab {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub cut_x: i32,
    pub cut_y: i32,
}

/// A `size`×`size` button centered at `pos` (0–1) along `side` of a `screen`. `out`: 1 all of it
/// shows, right at the edge (a pointer pushed against the edge is on it); 0 only its lip does.
pub fn fab(side: EdgeSide, pos: f32, size: i32, out: f32, screen: (i32, i32)) -> Fab {
    let (sw, sh) = screen;
    let along = |len: i32| ((pos.clamp(0.0, 1.0) * len as f32) as i32 - size / 2).clamp(0, (len - size).max(0));
    let hidden = (size as f32 * (1.0 - TUCKED) * (1.0 - out.clamp(0.0, 1.0))).round() as i32;
    let (x, y) = match side {
        EdgeSide::Top => (along(sw), -hidden),
        EdgeSide::Bottom => (along(sw), sh - size + hidden),
        EdgeSide::Left => (-hidden, along(sh)),
        EdgeSide::Right => (sw - size + hidden, along(sh)),
    };
    let (left, top) = (x.max(0), y.max(0));
    Fab { x: left, y: top, w: (x + size).min(sw) - left, h: (y + size).min(sh) - top, cut_x: left - x, cut_y: top - y }
}

/// Let go with its center at `center`: the edge it goes to (the nearest), and where along it.
pub fn dock(center: (i32, i32), screen: (i32, i32)) -> (EdgeSide, f32) {
    let ((x, y), (w, h)) = (center, (screen.0.max(1), screen.1.max(1)));
    let edges = [(EdgeSide::Top, y), (EdgeSide::Left, x), (EdgeSide::Right, w - x), (EdgeSide::Bottom, h - y)];
    let side = edges.into_iter().min_by_key(|e| e.1).map_or(EdgeSide::Top, |e| e.0);
    let pos = match side {
        EdgeSide::Top | EdgeSide::Bottom => x as f32 / w as f32,
        EdgeSide::Left | EdgeSide::Right => y as f32 / h as f32,
    };
    (side, pos.clamp(0.0, 1.0))
}

/// The last second of a session, for the statistics panel.
#[derive(Clone, Debug, Default)]
pub struct StatsView {
    pub elapsed_s: u64,
    pub width: u32,
    pub height: u32,
    /// session_ui::codec_name.
    pub codec: String,
    pub fps: u64,
    /// What the host aims at, when it is not the rate asked for (it came down for the network).
    pub target_fps: Option<u32>,
    pub mbps: f64,
    /// From the host's screen to this one; None: not measured.
    pub latency_ms: Option<f64>,
    pub rtt_ms: f64,
    /// Percent of the packets that had to be sent again.
    pub loss: f64,
}

impl StatsView {
    /// Name and value of each line.
    pub fn rows(&self) -> Vec<(&'static str, String)> {
        let short = |v: f64| if v < 10.0 { format!("{v:.1}") } else { format!("{v:.0}") };
        let (h, m, s) = (self.elapsed_s / 3600, self.elapsed_s / 60 % 60, self.elapsed_s % 60);
        let mut rows = vec![
            ("时长", format!("{h:02}:{m:02}:{s:02}")),
            ("画面", format!("{}×{}", self.width, self.height)),
            ("编码", self.codec.clone()),
            ("帧率", match self.target_fps {
                Some(t) => format!("{}/{t} fps", self.fps),
                None => format!("{} fps", self.fps),
            }),
            ("码率", format!("{} Mbit/s", short(self.mbps))),
        ];
        if let Some(ms) = self.latency_ms {
            rows.push(("延迟", format!("{ms:.0} ms")));
        }
        rows.push(("网络", format!("{} ms", short(self.rtt_ms))));
        rows.push(("丢包", format!("{:.1}%", self.loss)));
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_button_slides_behind_its_edge() {
        let s = (1000, 600);
        assert_eq!(fab(EdgeSide::Top, 0.5, 40, 1.0, s), Fab { x: 480, y: 0, w: 40, h: 40, cut_x: 0, cut_y: 0 });
        assert_eq!(fab(EdgeSide::Top, 0.5, 40, 0.0, s), Fab { x: 480, y: 0, w: 40, h: 15, cut_x: 0, cut_y: 25 });
        assert_eq!(fab(EdgeSide::Left, 0.5, 40, 0.0, s), Fab { x: 0, y: 280, w: 15, h: 40, cut_x: 25, cut_y: 0 });
        // Nothing of it past the right and bottom edges, either.
        assert_eq!(fab(EdgeSide::Right, 1.0, 40, 0.0, s), Fab { x: 985, y: 560, w: 15, h: 40, cut_x: 0, cut_y: 0 });
        assert_eq!(fab(EdgeSide::Bottom, 0.0, 40, 1.0, s), Fab { x: 0, y: 560, w: 40, h: 40, cut_x: 0, cut_y: 0 });
        assert_eq!(fab(EdgeSide::Bottom, 0.0, 40, 0.5, s).h, 27);
    }

    #[test]
    fn dropped_buttons_go_to_the_nearest_edge() {
        let s = (1000, 600);
        assert_eq!(dock((500, 80), s), (EdgeSide::Top, 0.5));
        assert_eq!(dock((60, 300), s), (EdgeSide::Left, 0.5));
        assert_eq!(dock((980, 150), s), (EdgeSide::Right, 0.25));
        assert_eq!(dock((250, 590), s), (EdgeSide::Bottom, 0.25));
        assert_eq!(dock((-20, 300), s), (EdgeSide::Left, 0.5));
    }

    #[test]
    fn stats_lines() {
        let mut v = StatsView {
            elapsed_s: 3725,
            width: 2560,
            height: 1440,
            codec: "HEVC 局部更新".into(),
            fps: 118,
            target_fps: None,
            mbps: 8.24,
            latency_ms: Some(11.4),
            rtt_ms: 0.62,
            loss: 0.04,
        };
        let text = |v: &StatsView| v.rows().iter().map(|(k, x)| format!("{k} {x}")).collect::<Vec<_>>();
        assert_eq!(
            text(&v),
            ["时长 01:02:05", "画面 2560×1440", "编码 HEVC 局部更新", "帧率 118 fps", "码率 8.2 Mbit/s", "延迟 11 ms", "网络 0.6 ms", "丢包 0.0%"]
        );
        (v.target_fps, v.latency_ms) = (Some(60), None);
        assert_eq!(text(&v)[3..6], ["帧率 118/60 fps", "码率 8.2 Mbit/s", "网络 0.6 ms"]);
    }
}
