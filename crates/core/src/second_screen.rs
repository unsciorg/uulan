//! 副屏: this device as one more monitor of another computer (the main computer). That computer
//! makes a virtual display for it next to its real ones and streams that one; its desktop is
//! extended, its own mouse and keyboard go on working it, and here is only the picture, unless
//! the person turns on input here.
//!
//! What both ends and every UI share: the sides, how big the monitor is, where it goes and what is
//! remembered of that, and the words that say which computer does what.

use crate::placement::Rect;
use crate::proto::OS_WINDOWS;
use crate::session::Screen;
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Where the second screen is, seen from the main display.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    #[default]
    Right,
    Left,
    Above,
    Below,
}

impl Side {
    pub const ALL: [Side; 4] = [Side::Left, Side::Right, Side::Above, Side::Below];

    /// On the wire (T_SECOND_SCREEN) and across the FFI. 0 is none.
    pub fn code(self) -> u8 {
        match self {
            Side::Right => 1,
            Side::Left => 2,
            Side::Above => 3,
            Side::Below => 4,
        }
    }

    pub fn from_code(c: u8) -> Option<Side> {
        Side::ALL.into_iter().find(|s| s.code() == c)
    }

    pub fn label(self) -> &'static str {
        match self {
            Side::Right => "右边",
            Side::Left => "左边",
            Side::Above => "上面",
            Side::Below => "下面",
        }
    }

    /// The edge of the second screen the pointer comes in by: the one towards the main display.
    pub fn enters(self) -> Side {
        match self {
            Side::Right => Side::Left,
            Side::Left => Side::Right,
            Side::Above => Side::Below,
            Side::Below => Side::Above,
        }
    }
}

/// How big things are on the second screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextSize {
    Large,
    #[default]
    Normal,
    Small,
}

impl TextSize {
    pub const ALL: [TextSize; 3] = [TextSize::Small, TextSize::Normal, TextSize::Large];

    pub fn label(self) -> &'static str {
        match self {
            TextSize::Large => "大",
            TextSize::Normal => "标准",
            TextSize::Small => "小",
        }
    }
}

/// A desktop lower than this has no room for its windows: a phone (about 390 points) gets this much,
/// with everything on it smaller.
const MIN_HEIGHT: f64 = 720.0;

/// The monitor to ask the main computer for, for a device whose screen is `screen` (pixels, scale
/// in percent). At the standard size things are as big as in the device's own system.
///
/// A Mac draws at 1x or 2x only: where the size wanted isn't the screen's own at 1x it gets a 2x
/// display, and the stream (at most the screen's pixels) is scaled down from that, as macOS does
/// for its own "looks like" sizes. Windows draws at the screen's pixels and picks its scaling by
/// what the monitor says it measures (the scale here).
pub fn monitor(screen: Screen, text: TextSize, host_os: u8) -> Screen {
    let (pw, ph) = (screen.0.max(1) as f64, screen.1.max(1) as f64);
    let scale = screen.2.clamp(100, 500) as f64 / 100.0;
    let own = pw.min(ph) / scale;
    let short = own.max(MIN_HEIGHT)
        * match text {
            TextSize::Large => 0.8,
            TextSize::Normal => 1.0,
            TextSize::Small => 1.25,
        };
    // The screen's pixels per point of the desktop on it.
    let density = pw.min(ph) / short;
    let size = |k: f64| {
        // Within what both kinds of virtual display take, the shape kept.
        let k = k.min(7680.0 / pw.max(ph)).min(4320.0 / pw.min(ph));
        let even = |v: f64| ((v * k / 2.0).round() * 2.0) as u16;
        (even(pw), even(ph))
    };
    if host_os == OS_WINDOWS {
        let (w, h) = size((1.0 / density).max(1.0));
        return (w, h, (density.max(1.0) * 100.0).round() as u16);
    }
    if density > 1.05 {
        let (w, h) = size(2.0 / density);
        (w, h, 200)
    } else {
        let (w, h) = size(1.0 / density);
        (w, h, 100)
    }
}

/// The second screen a computer has now, for that computer's own UI.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Shown {
    /// The device.
    pub name: String,
    /// None: the computer has no display of its own.
    pub side: Option<Side>,
    /// Its picture.
    pub width: u32,
    pub height: u32,
}

/// Who a computer's host is serving now, for its own UI.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Peer {
    /// "ip · size · display".
    pub text: String,
    /// It is this computer's second screen (副屏), not in control of it.
    pub second_screen: Option<Shown>,
}

/// The main computer's displays while it has a second screen, in its desktop's coordinates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Desk {
    pub main: Rect,
    /// Its other real ones.
    pub others: Vec<Rect>,
    pub screen: Rect,
}

/// How far `a` and `b` overlap in one direction (negative: how far apart).
fn overlap(a: (i32, i32), b: (i32, i32)) -> i32 {
    a.1.min(b.1) - a.0.max(b.0)
}

impl Desk {
    fn reals(&self) -> impl Iterator<Item = &Rect> {
        std::iter::once(&self.main).chain(&self.others)
    }

    /// Which side of the main display it is on: the one it is furthest past.
    pub fn side(&self) -> Side {
        let (m, s) = (&self.main, &self.screen);
        [
            (s.left - m.right, Side::Right),
            (m.left - s.right, Side::Left),
            (m.top - s.bottom, Side::Above),
            (s.top - m.bottom, Side::Below),
        ]
        .into_iter()
        .max_by_key(|(past, _)| *past)
        .map_or(Side::Right, |(_, side)| side)
    }

    /// Its top left corner on `side`: against that edge of the main display, where the pointer is
    /// looked for, slid along it if another display is in the way. With no room for that, past
    /// every real display there, against the outermost one and level with its middle.
    pub fn beside(&self, side: Side) -> (i32, i32) {
        self.against_main(side).unwrap_or_else(|| self.outermost(side))
    }

    /// The place on that edge of the main display closest to its middle which no other display
    /// covers, if enough of the edge leads there to be found with the pointer.
    fn against_main(&self, side: Side) -> Option<(i32, i32)> {
        let (m, w, h) = (&self.main, self.screen.width(), self.screen.height());
        let upright = matches!(side, Side::Right | Side::Left);
        let at = |along: i32| match side {
            Side::Right => (m.right, along),
            Side::Left => (m.left - w, along),
            Side::Above => (along, m.top - h),
            Side::Below => (along, m.bottom),
        };
        // Along the edge: the main display's, another's, how long the screen is.
        let span = |r: &Rect| if upright { (r.top, r.bottom) } else { (r.left, r.right) };
        let (edge, len) = (span(m), if upright { h } else { w });
        let middle = edge.0 + (edge.1 - edge.0 - len) / 2;
        let shared = |along: i32| overlap((along, along + len), edge);
        std::iter::once(middle)
            .chain(self.others.iter().flat_map(|r| [span(r).0 - len, span(r).1]))
            .filter(|&along| shared(along) * 2 >= len.min(edge.1 - edge.0) && self.fits(at(along)))
            .max_by_key(|&along| (shared(along), -(along - middle).abs()))
            .map(at)
    }

    fn outermost(&self, side: Side) -> (i32, i32) {
        let (w, h) = (self.screen.width(), self.screen.height());
        let edge = |r: &&Rect| match side {
            Side::Right => r.right,
            Side::Left => -r.left,
            Side::Above => -r.top,
            Side::Below => r.bottom,
        };
        // (Of two as far out, the main one.)
        let mut to = &self.main;
        for r in &self.others {
            if edge(&r) > edge(&to) {
                to = r;
            }
        }
        let (mid_x, mid_y) = (to.left + (to.width() - w) / 2, to.top + (to.height() - h) / 2);
        match side {
            Side::Right => (to.right, mid_y),
            Side::Left => (to.left - w, mid_y),
            Side::Above => (mid_x, to.top - h),
            Side::Below => (mid_x, to.bottom),
        }
    }

    fn at(&self, (x, y): (i32, i32)) -> Rect {
        Rect::new(x, y, x + self.screen.width(), y + self.screen.height())
    }

    /// Whether it can be there: against a real display along some of an edge, over none.
    pub fn fits(&self, at: (i32, i32)) -> bool {
        let s = self.at(at);
        let across = |r: &Rect| (overlap((s.left, s.right), (r.left, r.right)), overlap((s.top, s.bottom), (r.top, r.bottom)));
        self.reals().all(|r| {
            let (x, y) = across(r);
            x <= 0 || y <= 0
        }) && self.reals().any(|r| {
            let (x, y) = across(r);
            x == 0 && y > 0 || y == 0 && x > 0
        })
    }
}

/// Where a device's screen was last, on the main computer.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Place {
    /// The device (`device::id()`).
    id: String,
    name: String,
    side: Side,
    /// Its top left corner from the main display's, and its size then.
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

/// Where each device goes when it is this computer's second screen again: where it was, also when
/// the person dragged it there in the system's own display settings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Places(Vec<Place>);

/// How many devices are remembered.
const PLACES: usize = 32;

impl Places {
    pub fn load(path: &Path) -> Places {
        std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let tmp = path.with_extension("tmp");
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&tmp, serde_json::to_vec_pretty(self).unwrap_or_default())?;
        std::fs::rename(&tmp, path)
    }

    /// The top left corner for the device: the very place it had, else the same side, else the right.
    pub fn place(&self, id: &str, desk: &Desk) -> (i32, i32) {
        let Some(p) = self.0.iter().find(|p| p.id == id) else { return desk.beside(Side::Right) };
        let at = (desk.main.left + p.x, desk.main.top + p.y);
        if (p.w, p.h) == (desk.screen.width(), desk.screen.height()) && desk.fits(at) {
            return at;
        }
        desk.beside(p.side)
    }

    /// Remembers where the device's screen is now. False: as it was already.
    pub fn remember(&mut self, id: &str, name: &str, desk: &Desk) -> bool {
        let s = &desk.screen;
        let p = Place {
            id: id.into(),
            name: name.into(),
            side: desk.side(),
            x: s.left - desk.main.left,
            y: s.top - desk.main.top,
            w: s.width(),
            h: s.height(),
        };
        if self.0.first() == Some(&p) {
            return false;
        }
        self.0.retain(|q| q.id != id);
        self.0.insert(0, p);
        self.0.truncate(PLACES);
        true
    }
}

// ---- the words, the same on every device ----
//
// As few as will do: which computer it is and where the screen is are drawn, not told.

/// A name in a sentence that may have none.
pub fn device_name(name: &str) -> String {
    match name.trim() {
        "" => "另一台设备".into(),
        n => n.into(),
    }
}

/// On the main computer: what is its second screen.
pub fn shown_text(s: &Shown) -> String {
    format!("{} 正在当副屏", device_name(&s.name))
}

/// What a device can be for a computer: the person picks one on the device in their hand.
pub const CONTROL_LABEL: &str = "远程控制";
pub const SCREEN_LABEL: &str = "当副屏";

fn quoted(host: &str) -> String {
    if host.trim().is_empty() {
        "主电脑".into()
    } else {
        format!("「{}」", host.trim())
    }
}

/// For a few seconds once the picture is there, and when it was moved: at the edge of this screen
/// where the pointer comes in (`Side::enters`), with an arrow. `side` None: the main computer has no
/// display of its own, there is nowhere to come from.
pub fn enter(host: &str, side: Option<Side>) -> String {
    match side {
        Some(_) => "鼠标从这里进来".into(),
        None => format!("{}没接显示器，这是它唯一的屏幕", quoted(host)),
    }
}

/// Someone clicked or typed here while input here is off.
pub fn hands_off(host: &str) -> String {
    format!("请用{}的键盘鼠标", quoted(host))
}

/// Input here was turned on or off.
pub fn input_note(host: &str, on: bool) -> String {
    match on {
        true => "可以在这里操作了".into(),
        false => hands_off(host),
    }
}

/// The other computer's uulan is from before second screens.
pub fn host_too_old(host: &str) -> String {
    format!("{}上的 uulan 版本较旧，更新后才能接副屏", quoted(host))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::OS_MAC;

    fn desk(others: &[Rect], screen: Rect) -> Desk {
        Desk { main: Rect::new(0, 0, 2560, 1440), others: others.to_vec(), screen }
    }

    #[test]
    fn monitors_for_phones_tablets_and_computers() {
        use TextSize::*;
        // A phone's desktop is 720 points high, drawn at 2x on a Mac and at its own pixels, 164 %, on Windows.
        let phone = (2556, 1179, 300);
        assert_eq!(monitor(phone, Normal, OS_MAC), (3122, 1440, 200));
        assert_eq!(monitor(phone, Normal, OS_WINDOWS), (2556, 1180, 164));
        assert_eq!(monitor(phone, Large, OS_WINDOWS).2, 205);
        assert_eq!(monitor(phone, Small, OS_WINDOWS).2, 131);
        // Held upright.
        assert_eq!(monitor((1179, 2556, 300), Normal, OS_MAC), (1440, 3122, 200));
        // A tablet and a laptop: as in their own system.
        assert_eq!(monitor((2360, 1640, 200), Normal, OS_MAC), (2360, 1640, 200));
        assert_eq!(monitor((3024, 1964, 200), Normal, OS_WINDOWS), (3024, 1964, 200));
        assert_eq!(monitor((1920, 1080, 125), Normal, OS_MAC), (3072, 1728, 200));
        // An ordinary monitor: its own pixels at 1x, more of them for smaller text.
        assert_eq!(monitor((1920, 1080, 100), Normal, OS_MAC), (1920, 1080, 100));
        assert_eq!(monitor((1920, 1080, 100), Small, OS_MAC), (2400, 1350, 100));
        assert_eq!(monitor((1920, 1080, 100), Small, OS_WINDOWS), (2400, 1350, 100));
        assert_eq!(monitor((1920, 1080, 100), Large, OS_MAC), (3072, 1728, 200));
        // Never more than a virtual display takes, in shape.
        let (w, h, _) = monitor((5120, 2880, 150), Small, OS_MAC);
        assert!(w <= 7680 && h <= 4320 && (w as f64 / h as f64 - 16.0 / 9.0).abs() < 0.01, "{w}x{h}");
    }

    #[test]
    fn beside_the_real_displays() {
        let s = Rect::new(0, 0, 1180, 820);
        let one = desk(&[], s);
        assert_eq!(one.beside(Side::Right), (2560, 310));
        assert_eq!(one.beside(Side::Left), (-1180, 310));
        assert_eq!(one.beside(Side::Above), (690, -820));
        assert_eq!(one.beside(Side::Below), (690, 1440));
        // Another monitor on the right: past that one, level with it.
        let two = desk(&[Rect::new(2560, 200, 4480, 1280)], s);
        assert_eq!(two.beside(Side::Right), (4480, 330));
        assert_eq!(two.beside(Side::Left), (-1180, 310));
        // A wider monitor below: still against the main display, up from the middle where that one
        // is in the way.
        let below = Rect::new(-700, 1440, 3140, 3600);
        let stacked = desk(&[below], s);
        assert_eq!(stacked.beside(Side::Right), (2560, 310));
        assert_eq!(stacked.beside(Side::Below), (630, 3600), "all of that edge is taken");
        let tall = desk(&[below], Rect::new(0, 0, 2732, 2048));
        assert_eq!(tall.beside(Side::Right), (2560, -608));
        assert_eq!(tall.beside(Side::Left), (-2732, -608));
        assert_eq!(tall.beside(Side::Above), (-86, -2048));
        // Monitors that leave too little of the edge: past them.
        let narrow = desk(&[Rect::new(2560, 0, 4480, 1080)], s);
        assert_eq!(narrow.beside(Side::Right), (4480, 130));
        // Half of it is enough.
        let half = desk(&[Rect::new(2560, -400, 4480, 680)], s);
        assert_eq!(half.beside(Side::Right), (2560, 680));
        for d in [&one, &two, &stacked, &tall, &narrow, &half] {
            for side in Side::ALL {
                let at = d.beside(side);
                assert!(d.fits(at), "{side:?} {at:?}");
                assert_eq!(Desk { screen: d.at(at), ..d.clone() }.side(), side);
            }
        }
        assert!(!one.fits((2561, 0)), "apart from the desktop");
        assert!(!one.fits((2000, 0)), "over the main display");
        assert!(!one.fits((2560, 1440)), "corner to corner: the pointer can't get there");
    }

    #[test]
    fn each_device_goes_back_where_it_was() {
        let at = |x, y| Rect::new(x, y, x + 1180, y + 820);
        let mut p = Places::default();
        assert_eq!(p.place("ipad", &desk(&[], at(0, 0))), (2560, 310), "a new one: on the right");
        // Dragged somewhere in the system's settings.
        assert!(p.remember("ipad", "iPad", &desk(&[], at(-1180, 500))));
        assert!(!p.remember("ipad", "iPad", &desk(&[], at(-1180, 500))));
        assert_eq!(p.place("ipad", &desk(&[], at(0, 0))), (-1180, 500));
        assert_eq!(p.place("phone", &desk(&[], at(0, 0))), (2560, 310));
        // Turned upright, or a monitor in the way since: the same side.
        assert_eq!(p.place("ipad", &desk(&[], Rect::new(0, 0, 820, 1180))), (-820, 130));
        let left = Rect::new(-1920, 0, 0, 1080);
        assert_eq!(p.place("ipad", &desk(&[left], at(0, 0))), (-1920 - 1180, 130));
        // The desktop's origin isn't the main display's everywhere.
        let mut moved = desk(&[], at(0, 0));
        moved.main = Rect::new(100, 50, 2660, 1490);
        assert_eq!(p.place("ipad", &moved), (-1080, 550));

        let dir = std::env::temp_dir().join(format!("uulan-places-{}", std::process::id()));
        let file = dir.join("second-screens.json");
        assert_eq!(Places::load(&file), Places::default());
        p.save(&file).unwrap();
        assert_eq!(Places::load(&file), p);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn sides_on_the_wire() {
        for s in Side::ALL {
            assert_eq!(Side::from_code(s.code()), Some(s));
        }
        assert_eq!(Side::from_code(0), None);
        assert_eq!(Side::from_code(9), None);
    }

    #[test]
    fn words_name_the_computer_where_it_matters() {
        assert_eq!(hands_off("书房 PC"), "请用「书房 PC」的键盘鼠标");
        assert_eq!(hands_off(" "), "请用主电脑的键盘鼠标");
        assert!(!enter("书房 PC", Some(Side::Left)).contains("书房"), "the arrow is at the edge");
        assert!(enter("书房 PC", None).contains("「书房 PC」"));
        for s in Side::ALL {
            assert_eq!(s.enters().enters(), s);
        }
    }
}
