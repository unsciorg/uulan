//! The in-session toolbar, menus, hotkeys and key combos, defined once for all viewers
//! (UI_SPEC.md). Windows (client/src/win) draws them with Win32, the Mac viewer with AppKit
//! (the Mac glue sends `to_json` of these to the Swift side), the web viewer with HTML (same JSON). Command ids are stable: Windows
//! uses them as menu ids, the Mac viewer as NSMenuItem tags and in its events.

use crate::config::{CodecPref, Quality, Resolution, Settings, VideoTransport, FPS_CHOICES};
use crate::keymap::{KeyMap, ModKey};
use crate::net::SessionInfo;
use crate::proto::{self, DisplayInfo, OS_MAC, OS_WINDOWS};
use crate::second_screen::{Side, TextSize};
use crate::session::{super_screens, SUPER_SCREENS};
use serde_json::{json, Value};

/// Which viewer draws the UI: labels and shortcut texts differ a little.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Viewer {
    Windows,
    Mac,
    /// In a browser. `mac`: with Apple's keys; `regions`: it can compose region updates,
    /// `regions_444`: with full chroma too.
    Web { mac: bool, regions: bool, regions_444: bool },
}

impl Viewer {
    /// Whose keys it has.
    fn os(self) -> u8 {
        match self {
            Viewer::Windows | Viewer::Web { mac: false, .. } => OS_WINDOWS,
            Viewer::Mac | Viewer::Web { mac: true, .. } => OS_MAC,
        }
    }

    fn composes_regions(self) -> bool {
        !matches!(self, Viewer::Web { regions: false, .. })
    }

    /// Region updates bring it full chroma whatever its decoder.
    fn composes_444(self) -> bool {
        !matches!(self, Viewer::Web { regions_444: false, .. })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cmd {
    /// Index into the host's display list.
    Display(usize),
    /// The one after the current, from the last to the first.
    NextDisplay,
    Resolution(Resolution),
    Fps(u16),
    Quality(Quality),
    Codec(CodecPref),
    VideoTransport(VideoTransport),
    Fullscreen,
    Game,
    Audio,
    Clipboard,
    CursorInVideo,
    /// Region updates on / off.
    Regions,
    /// 按键映射: this key of the viewer's keyboard is that one on the host.
    MapKey(ModKey, ModKey),
    /// 按键映射 back to the default.
    ResetKeys,
    Vsync,
    Stats,
    Toolbar,
    /// Index into `combos(host_os)`.
    Combo(usize),
    Refresh,
    Minimize,
    Disconnect,
    /// Privacy screen on the host (not remembered: off at every connect).
    Privacy,
    /// 熄屏: the host's displays go dark (not remembered either).
    DisplayOff,
    /// 超级屏: 熄屏 with a virtual monitor of a chosen size; index into session::SUPER_SCREENS.
    SuperScreen(usize),
    /// Pick a picture on the viewer to show on the host's privacy screen.
    PickPrivacyImage,
    /// Clear the viewer's privacy-screen picture (back to black).
    ClearPrivacyImage,
    /// Pick files / folders and send them to the host.
    SendFiles,
    /// Have the host send the files copied on it.
    PullFiles,
    /// Stop the file transfers under way, both directions.
    CancelFiles,
    /// Pick folders and send them to the host (Windows and browsers: their picker does files or
    /// folders).
    SendFolder,
    /// Browse the host's files and download what is picked.
    BrowseFiles,
    /// Toggle optional 4:4:4 chroma subsampling (requires reconnect).
    Chroma444,
    /// 副屏: which side of the main computer's display it is on.
    Place(Side),
    /// 副屏: whether the mouse and keyboard here work the main computer.
    ScreenInput,
    /// 副屏: how big things are on it (reconnects: another virtual display).
    TextSize(TextSize),
}

const ID_DISPLAY: u32 = 1000;
const ID_RES: u32 = 1100;
const ID_FPS: u32 = 1200;
const ID_QUALITY: u32 = 1300;
const ID_CODEC: u32 = 1400;
const ID_TRANSPORT: u32 = 1450;
const ID_SUPER_SCREEN: u32 = 1540;
const ID_KEY: u32 = 1550;
const ID_PLACE: u32 = 1560;
const ID_TEXT_SIZE: u32 = 1570;
const ID_COMBO: u32 = 1600;

impl Cmd {
    pub fn id(self) -> u32 {
        let pos = |list: &[_], x| list.iter().position(|y| *y == x).unwrap_or(0) as u32;
        match self {
            Cmd::Display(k) => ID_DISPLAY + k as u32,
            Cmd::Resolution(r) => ID_RES + Resolution::ALL.iter().position(|x| *x == r).unwrap_or(0) as u32,
            Cmd::Fps(f) => ID_FPS + pos(&FPS_CHOICES, f),
            Cmd::Quality(q) => ID_QUALITY + Quality::ALL.iter().position(|x| *x == q).unwrap_or(0) as u32,
            Cmd::Codec(c) => ID_CODEC + CodecPref::ALL.iter().position(|x| *x == c).unwrap_or(0) as u32,
            Cmd::VideoTransport(t) => ID_TRANSPORT + VideoTransport::ALL.iter().position(|x| *x == t).unwrap_or(0) as u32,
            Cmd::Fullscreen => 1500,
            Cmd::Game => 1501,
            Cmd::Audio => 1502,
            Cmd::Clipboard => 1503,
            Cmd::CursorInVideo => 1504,
            Cmd::Vsync => 1506,
            Cmd::Stats => 1507,
            Cmd::Toolbar => 1508,
            Cmd::Privacy => 1509,
            Cmd::SendFiles => 1510,
            Cmd::PullFiles => 1511,
            Cmd::CancelFiles => 1512,
            Cmd::SendFolder => 1513,
            Cmd::BrowseFiles => 1514,
            Cmd::Chroma444 => 1515,
            Cmd::DisplayOff => 1516,
            Cmd::SuperScreen(k) => ID_SUPER_SCREEN + k as u32,
            Cmd::PickPrivacyImage => 1517,
            Cmd::ClearPrivacyImage => 1518,
            Cmd::Regions => 1519,
            Cmd::ResetKeys => 1530,
            Cmd::NextDisplay => 1531,
            Cmd::MapKey(key, to) => ID_KEY + key as u32 * 3 + to as u32,
            Cmd::ScreenInput => 1520,
            Cmd::Place(s) => ID_PLACE + s.code() as u32,
            Cmd::TextSize(t) => ID_TEXT_SIZE + TextSize::ALL.iter().position(|x| *x == t).unwrap_or(0) as u32,
            Cmd::Combo(k) => ID_COMBO + k as u32,
            Cmd::Minimize => 1700,
            Cmd::Disconnect => 1701,
            Cmd::Refresh => 1702,
        }
    }

    pub fn from_id(id: u32) -> Option<Cmd> {
        let at = |base: u32, n: usize| (base..base + n as u32).contains(&id).then(|| (id - base) as usize);
        Some(match id {
            _ if at(ID_DISPLAY, 100).is_some() => Cmd::Display(at(ID_DISPLAY, 100)?),
            _ if at(ID_RES, Resolution::ALL.len()).is_some() => Cmd::Resolution(Resolution::ALL[at(ID_RES, Resolution::ALL.len())?]),
            _ if at(ID_FPS, FPS_CHOICES.len()).is_some() => Cmd::Fps(FPS_CHOICES[at(ID_FPS, FPS_CHOICES.len())?]),
            _ if at(ID_QUALITY, Quality::ALL.len()).is_some() => Cmd::Quality(Quality::ALL[at(ID_QUALITY, Quality::ALL.len())?]),
            _ if at(ID_CODEC, CodecPref::ALL.len()).is_some() => Cmd::Codec(CodecPref::ALL[at(ID_CODEC, CodecPref::ALL.len())?]),
            _ if at(ID_TRANSPORT, VideoTransport::ALL.len()).is_some() => {
                Cmd::VideoTransport(VideoTransport::ALL[at(ID_TRANSPORT, VideoTransport::ALL.len())?])
            }
            1500 => Cmd::Fullscreen,
            1501 => Cmd::Game,
            1502 => Cmd::Audio,
            1503 => Cmd::Clipboard,
            1504 => Cmd::CursorInVideo,
            1506 => Cmd::Vsync,
            1507 => Cmd::Stats,
            1508 => Cmd::Toolbar,
            1509 => Cmd::Privacy,
            1510 => Cmd::SendFiles,
            1511 => Cmd::PullFiles,
            1512 => Cmd::CancelFiles,
            1513 => Cmd::SendFolder,
            1514 => Cmd::BrowseFiles,
            1515 => Cmd::Chroma444,
            1516 => Cmd::DisplayOff,
            _ if at(ID_SUPER_SCREEN, SUPER_SCREENS.len()).is_some() => Cmd::SuperScreen(at(ID_SUPER_SCREEN, SUPER_SCREENS.len())?),
            1517 => Cmd::PickPrivacyImage,
            1518 => Cmd::ClearPrivacyImage,
            1519 => Cmd::Regions,
            1530 => Cmd::ResetKeys,
            1531 => Cmd::NextDisplay,
            _ if at(ID_KEY, 9).is_some() => Cmd::MapKey(ModKey::ALL[at(ID_KEY, 9)? / 3], ModKey::ALL[at(ID_KEY, 9)? % 3]),
            1520 => Cmd::ScreenInput,
            _ if at(ID_PLACE, 10).is_some() => Cmd::Place(Side::from_code(at(ID_PLACE, 10)? as u8)?),
            _ if at(ID_TEXT_SIZE, TextSize::ALL.len()).is_some() => Cmd::TextSize(TextSize::ALL[at(ID_TEXT_SIZE, TextSize::ALL.len())?]),
            _ if at(ID_COMBO, 100).is_some() => Cmd::Combo(at(ID_COMBO, 100)?),
            1700 => Cmd::Minimize,
            1701 => Cmd::Disconnect,
            1702 => Cmd::Refresh,
            _ => return None,
        })
    }

    /// The hotkey letter (with Ctrl+Alt+Shift / ⌃⌥⇧) that runs this command.
    pub fn hotkey(self) -> Option<char> {
        HOTKEYS.iter().find(|(_, a)| *a == Action::Cmd(self)).map(|(k, _)| *k)
    }
}

/// What a hotkey does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Cmd(Cmd),
    /// The full menu, under the 控制中心 button or the floating button.
    OpenMenu,
}

/// Ctrl+Alt+Shift (⌃⌥⇧) + letter. These stay on the viewer.
pub const HOTKEYS: [(char, Action); 8] = [
    ('F', Action::Cmd(Cmd::Fullscreen)),
    ('G', Action::Cmd(Cmd::Game)),
    ('O', Action::OpenMenu),
    ('D', Action::Cmd(Cmd::NextDisplay)),
    ('T', Action::Cmd(Cmd::Toolbar)),
    ('S', Action::Cmd(Cmd::Stats)),
    ('M', Action::Cmd(Cmd::Minimize)),
    ('Q', Action::Cmd(Cmd::Disconnect)),
];

pub fn hotkey(letter: char) -> Option<Action> {
    HOTKEYS.iter().find(|(k, _)| k.eq_ignore_ascii_case(&letter)).map(|(_, a)| *a)
}

fn hotkey_text(viewer: Viewer, k: char) -> String {
    if viewer.os() == OS_MAC {
        format!("⌃⌥⇧{k}")
    } else {
        format!("Ctrl+Alt+Shift+{k}")
    }
}

// ---- key combos ----

pub struct Combo {
    pub label: &'static str,
    /// As the host's system writes it (Windows-style names; Mac symbols for Mac hosts).
    pub keys: &'static str,
    /// PC Set-1 scancodes, pressed in order and released in reverse; Left Win is ⌘ on a Mac.
    pub scancodes: &'static [u16],
}

const WIN: u16 = 0xE05B;
const ALT: u16 = 0x38;
const CTRL: u16 = 0x1D;
const SHIFT: u16 = 0x2A;
const ESC: u16 = 0x01;
const TAB: u16 = 0x0F;
const SPACE: u16 = 0x39;

/// Combos a viewer can't type (the local system takes them) or that are hard to reach.
const MAC_COMBOS: &[Combo] = &[
    Combo { label: "强制退出应用", keys: "⌘⌥Esc", scancodes: &[WIN, ALT, ESC] },
    Combo { label: "Spotlight 搜索", keys: "⌘Space", scancodes: &[WIN, SPACE] },
    Combo { label: "切换应用", keys: "⌘Tab", scancodes: &[WIN, TAB] },
    Combo { label: "调度中心", keys: "⌃↑", scancodes: &[CTRL, 0xE048] },
    Combo { label: "截屏 / 录屏", keys: "⌘⇧5", scancodes: &[WIN, SHIFT, 0x06] },
    Combo { label: "切换输入法", keys: "⌃Space", scancodes: &[CTRL, SPACE] },
    Combo { label: "关闭窗口", keys: "⌘W", scancodes: &[WIN, 0x11] },
    Combo { label: "退出应用", keys: "⌘Q", scancodes: &[WIN, 0x10] },
    Combo { label: "锁定屏幕", keys: "⌃⌘Q", scancodes: &[CTRL, WIN, 0x10] },
];

/// No Ctrl+Alt+Del or Win+L: the secure desktop takes those, a host can't inject them.
const WINDOWS_COMBOS: &[Combo] = &[
    Combo { label: "开始菜单", keys: "Win", scancodes: &[WIN] },
    Combo { label: "切换窗口", keys: "Alt+Tab", scancodes: &[ALT, TAB] },
    Combo { label: "任务视图", keys: "Win+Tab", scancodes: &[WIN, TAB] },
    Combo { label: "显示桌面", keys: "Win+D", scancodes: &[WIN, 0x20] },
    Combo { label: "任务管理器", keys: "Ctrl+Shift+Esc", scancodes: &[CTRL, SHIFT, ESC] },
    Combo { label: "文件资源管理器", keys: "Win+E", scancodes: &[WIN, 0x12] },
    Combo { label: "运行", keys: "Win+R", scancodes: &[WIN, 0x13] },
    Combo { label: "截图", keys: "Win+Shift+S", scancodes: &[WIN, SHIFT, 0x1F] },
    Combo { label: "关闭窗口", keys: "Alt+F4", scancodes: &[ALT, 0x3E] },
    Combo { label: "切换输入法", keys: "Win+Space", scancodes: &[WIN, SPACE] },
];

pub fn combos(host_os: u8) -> &'static [Combo] {
    if host_os == OS_WINDOWS {
        WINDOWS_COMBOS
    } else {
        MAC_COMBOS
    }
}

/// How a Mac host's combo reads on a Windows viewer ("Cmd+Option+Esc").
fn mac_keys_for_windows(k: &str) -> String {
    let mut out = Vec::new();
    let mut rest = String::new();
    for ch in k.chars() {
        match ch {
            '⌘' => out.push("Cmd".to_string()),
            '⌥' => out.push("Option".to_string()),
            '⌃' => out.push("Ctrl".to_string()),
            '⇧' => out.push("Shift".to_string()),
            c => rest.push(c),
        }
    }
    out.push(rest);
    out.join("+")
}

// ---- state the menus are built from ----

/// What the viewer knows about the running stream.
#[derive(Clone, Debug, Default)]
pub struct Stream {
    pub host_name: String,
    pub host_os: u8,
    /// What the host can do (proto::CAP_*): features are offered by these, not by its OS.
    pub caps: u32,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub kbps: u32,
    pub hevc: bool,
    pub chroma_444: bool,
    pub video_tcp: bool,
    /// Region updates.
    pub regions: bool,
    pub display_id: u32,
    pub displays: Vec<DisplayInfo>,
    /// Hardware decoder (Windows only).
    pub decoder: Option<String>,
}

impl Stream {
    pub fn from_info(i: &SessionInfo, decoder: Option<String>) -> Stream {
        Stream {
            host_name: i.host_name.clone(),
            host_os: i.host_os,
            caps: i.caps,
            width: i.width,
            height: i.height,
            fps: i.fps,
            kbps: i.bitrate_kbps,
            hevc: i.hevc,
            chroma_444: i.chroma_444,
            video_tcp: i.video_tcp,
            regions: i.regions,
            display_id: i.display_id,
            displays: i.displays.clone(),
            decoder,
        }
    }
}

/// This viewer is the host's second screen (副屏).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AsScreen {
    /// Where the host has it; None: the host has no display of its own (or hasn't said yet).
    pub side: Option<Side>,
    /// The mouse and keyboard here work the host.
    pub input: bool,
}

pub struct State<'a> {
    pub viewer: Viewer,
    pub settings: &'a Settings,
    pub stream: Option<&'a Stream>,
    /// The window size picked the stream size (Windows: dragged), so no resolution is checked.
    pub resolution_overridden: bool,
    pub hevc_available: bool,
    pub hevc_444_available: bool,
    pub fullscreen: bool,
    pub game: bool,
    /// The host's privacy screen, as it last said (隐私屏 / 熄屏 ticked).
    pub privacy: crate::session::Privacy,
    /// Files are being sent or received (取消所有传输 can be used).
    pub transfers: bool,
    /// None: controlling the host.
    pub as_screen: Option<AsScreen>,
}

impl State<'_> {
    /// The host's keyboard is the other kind: 按键映射 applies.
    fn keys_differ(&self) -> bool {
        self.stream.is_some_and(|s| s.host_os != self.viewer.os())
    }

    /// The modifier keys as this host gets them.
    pub fn keys(&self) -> KeyMap {
        if self.keys_differ() {
            self.settings.keys()
        } else {
            KeyMap::DIRECT
        }
    }

    fn host_os(&self) -> u8 {
        self.stream.map_or(OS_MAC, |s| s.host_os)
    }

    /// The host has `cap` (before the stream is up: assumed, the menu is rebuilt once it is).
    fn can(&self, cap: u32) -> bool {
        self.stream.is_none_or(|s| s.caps & cap != 0)
    }

    /// The host sends region updates of a stream in this codec (assumed as in [`Self::can`]).
    fn sends_regions(&self, hevc: bool) -> bool {
        self.viewer.composes_regions() && self.stream.is_none_or(|s| proto::sends_regions(s.caps, hevc))
    }

    /// The codec with region updates or 4:4:4 on: HEVC unless H.264 was picked or is all there is.
    fn hevc(&self) -> bool {
        match self.settings.codec {
            CodecPref::Auto => self.hevc_available,
            c => c == CodecPref::Hevc,
        }
    }
}

// ---- menus ----

/// The icon in front of a menu entry: each viewer maps it to its own (Windows: a Segoe Fluent /
/// MDL2 glyph, Mac: an SF Symbol). Only the full menu's top level has icons.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Display,
    NextDisplay,
    Quality,
    Audio,
    Security,
    Devices,
    Tools,
    More,
    Fullscreen,
    ExitFullscreen,
    Minimize,
    /// Drawn in red.
    Disconnect,
    Place,
    Input,
    TextSize,
}

impl Icon {
    /// The name in `ui_json` (the Mac viewer maps it to an SF Symbol).
    pub fn name(self) -> &'static str {
        match self {
            Icon::Display => "display",
            Icon::NextDisplay => "next_display",
            Icon::Quality => "quality",
            Icon::Audio => "audio",
            Icon::Security => "security",
            Icon::Devices => "devices",
            Icon::Tools => "tools",
            Icon::More => "more",
            Icon::Fullscreen => "fullscreen",
            Icon::ExitFullscreen => "exit_fullscreen",
            Icon::Minimize => "minimize",
            Icon::Disconnect => "disconnect",
            Icon::Place => "place",
            Icon::Input => "input",
            Icon::TextSize => "text_size",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Entry {
    Item {
        label: String,
        /// None: an information line (shown greyed).
        cmd: Option<Cmd>,
        checked: bool,
        enabled: bool,
        /// Right-hand text: a hotkey or a combo's keys.
        keys: Option<String>,
        icon: Option<Icon>,
    },
    Sub {
        label: String,
        icon: Option<Icon>,
        items: Vec<Entry>,
    },
    /// The name of the group below it (can't be picked).
    Header(String),
    Separator,
}

impl Entry {
    fn cmd(label: impl Into<String>, cmd: Cmd, checked: bool) -> Entry {
        Entry::Item { label: label.into(), cmd: Some(cmd), checked, enabled: true, keys: None, icon: None }
    }

    fn info(label: impl Into<String>) -> Entry {
        Entry::Item { label: label.into(), cmd: None, checked: false, enabled: false, keys: None, icon: None }
    }

    fn sub(label: impl Into<String>, icon: Icon, items: Vec<Entry>) -> Entry {
        Entry::Sub { label: label.into(), icon: Some(icon), items }
    }

    fn header(label: &str) -> Entry {
        Entry::Header(label.into())
    }

    fn with_hotkey(self, viewer: Viewer) -> Entry {
        match self {
            Entry::Item { cmd: Some(c), label, checked, enabled, icon, .. } => Entry::Item {
                label,
                cmd: Some(c),
                checked,
                enabled,
                keys: c.hotkey().map(|k| hotkey_text(viewer, k)),
                icon,
            },
            e => e,
        }
    }

    fn with_icon(self, i: Icon) -> Entry {
        match self {
            Entry::Item { label, cmd, checked, enabled, keys, .. } => Entry::Item { label, cmd, checked, enabled, keys, icon: Some(i) },
            e => e,
        }
    }

    fn enabled_if(self, on: bool) -> Entry {
        match self {
            Entry::Item { label, cmd, checked, enabled, keys, icon } => Entry::Item { label, cmd, checked, enabled: enabled && on, keys, icon },
            e => e,
        }
    }

    fn disabled(self) -> Entry {
        self.enabled_if(false)
    }
}

/// The categories have the same content wherever they are opened: from their button in the title
/// bar or as a submenu of the full menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuKind {
    /// 控制中心: its button, the fullscreen floating button, hotkey O.
    Full,
    /// 画质: how the picture is compressed, its frame rate and codec.
    Quality,
    /// 安全: what the people at the host see.
    Security,
    /// 外设: keyboard and mouse.
    Devices,
    /// 工具: files and the clipboard.
    Tools,
    /// 位置 button (a second screen's).
    Place,
}

/// 显示屏: which one, a virtual one, and how large it is sent.
fn display_items(st: &State) -> Vec<Entry> {
    let mut out = Vec::new();
    if let Some(i) = st.stream.filter(|i| i.displays.len() > 1) {
        for (k, d) in i.displays.iter().enumerate() {
            let label = format!("{}  {}×{}{}", d.name, d.width, d.height, if d.main { "（主）" } else { "" });
            out.push(Entry::cmd(label, Cmd::Display(k), d.id == i.display_id));
        }
        out.push(Entry::Separator);
    }
    // A host that can make a virtual monitor. Unknown before the stream: not offered.
    if st.stream.is_some_and(|i| i.caps & proto::CAP_SUPER_SCREEN != 0) {
        let on = |size| st.privacy.dark() && st.privacy.screen == Some(size);
        let items = super_screens(st.host_os()).map(|(k, name, size)| Entry::cmd(name, Cmd::SuperScreen(k), on(size))).collect();
        out.push(Entry::Sub { label: "超级屏".into(), icon: None, items });
    }
    // For a host whose GPU can't keep up. Not an everyday choice.
    let items = Resolution::ALL
        .iter()
        .map(|r| {
            let label = if *r == Resolution::Native { "不限制（对方屏幕的原尺寸）" } else { r.label() };
            Entry::cmd(label, Cmd::Resolution(*r), !st.resolution_overridden && st.settings.max_resolution == *r)
        })
        .collect();
    out.push(Entry::Sub { label: "传输分辨率上限".into(), icon: None, items });
    out
}

/// "显示屏 1 (DELL U2723QE)", as on the display's tab.
fn display_label(st: &State) -> String {
    if let Some(tab) = display_tabs(st).into_iter().find(|t| t.current) {
        return tab.label;
    }
    "显示屏".into()
}

fn quality_items(st: &State) -> Vec<Entry> {
    let s = st.settings;
    // What each takes on the screen shown, at its full size.
    let native = st.stream.and_then(|i| i.displays.iter().find(|d| d.id == i.display_id)).map(|d| (d.width as u32, d.height as u32));
    let mut out: Vec<Entry> = Quality::ALL
        .iter()
        .map(|q| {
            let label = if *q == Quality::Custom {
                let place = if matches!(st.viewer, Viewer::Web { .. }) { "设置页" } else { "主窗口「设备」页" };
                format!("自定义（{} Mbit/s，在{place}修改）", s.custom_mbps)
            } else {
                s.quality_label(*q, native)
            };
            Entry::cmd(label, Cmd::Quality(*q), s.quality == *q)
        })
        .collect();
    out.push(Entry::Separator);
    out.extend(FPS_CHOICES.iter().rev().map(|f| Entry::cmd(format!("{f} 帧"), Cmd::Fps(*f), s.fps == *f)));
    out.push(Entry::Separator);
    let items = CodecPref::ALL
        .iter()
        .map(|c| {
            let e = Entry::cmd(c.label(), Cmd::Codec(*c), s.codec == *c);
            if *c == CodecPref::Hevc && !st.hevc_available {
                let note = match st.viewer {
                    Viewer::Windows => "（显卡不支持 HEVC 解码）",
                    Viewer::Mac => "（这台 Mac 不能硬件解码）",
                    Viewer::Web { .. } => "（这个浏览器不能解码 HEVC）",
                };
                Entry::cmd(format!("{}{note}", c.label()), Cmd::Codec(*c), s.codec == *c).disabled()
            } else {
                e
            }
        })
        .collect();
    out.push(Entry::Sub { label: "编码".into(), icon: None, items });
    if !matches!(st.viewer, Viewer::Web { .. }) {
        let transport_items = VideoTransport::ALL
            .iter()
            .map(|t| Entry::cmd(t.label(), Cmd::VideoTransport(*t), s.video_transport == *t))
            .collect();
        out.push(Entry::Sub { label: "视频传输".into(), icon: None, items: transport_items });
    }
    out.push(chroma_444_entry(st));
    out.push(regions_entry(st));
    out.push(Entry::Separator);
    out.push(Entry::cmd("刷新画面", Cmd::Refresh, false));
    out
}

/// Empty for a host that has none of it.
fn security_items(st: &State) -> Vec<Entry> {
    let mut out = Vec::new();
    if st.can(proto::CAP_PRIVACY_COVER) {
        out.push(Entry::cmd("隐私屏（对方显示器盖住）", Cmd::Privacy, st.privacy.cover()));
    }
    if st.can(proto::CAP_PRIVACY_DISPLAYS_OFF) {
        out.push(Entry::cmd("熄屏（对方显示器不出画面）", Cmd::DisplayOff, st.privacy.dark()));
    }
    if st.can(proto::CAP_PRIVACY_IMAGE) {
        let has = crate::config::has_privacy_image();
        out.push(Entry::Separator);
        out.push(Entry::Sub {
            label: "隐私屏图片".into(),
            icon: None,
            items: vec![
                Entry::cmd(if has { "更换图片…" } else { "选择图片…" }, Cmd::PickPrivacyImage, false),
                Entry::cmd("恢复黑屏", Cmd::ClearPrivacyImage, false).enabled_if(has),
            ],
        });
    }
    out
}

fn combo_items(st: &State) -> Vec<Entry> {
    let mac_host = st.host_os() == OS_MAC;
    combos(st.host_os())
        .iter()
        .enumerate()
        .map(|(k, c)| {
            let keys = if mac_host && st.viewer.os() == OS_WINDOWS { mac_keys_for_windows(c.keys) } else { c.keys.to_string() };
            Entry::Item { label: c.label.into(), cmd: Some(Cmd::Combo(k)), checked: false, enabled: true, keys: Some(keys), icon: None }
        })
        .collect()
}

/// 外设: what the keys and the mouse do on the host.
fn device_items(st: &State) -> Vec<Entry> {
    let v = st.viewer;
    let mut out = vec![
        Entry::header("键盘"),
        Entry::Sub { label: "发送组合键".into(), icon: None, items: combo_items(st) },
    ];
    if st.keys_differ() {
        // One line per key of this keyboard, saying what it is over there.
        let keys = st.settings.keys();
        for key in ModKey::ALL {
            let items = ModKey::ALL.iter().map(|to| Entry::cmd(to.name(st.host_os()), Cmd::MapKey(key, *to), keys.get(key) == *to)).collect();
            let label = format!("{} → {}", key.name(v.os()), keys.get(key).name(st.host_os()));
            out.push(Entry::Sub { label, icon: None, items });
        }
        out.push(Entry::cmd("还原默认按键", Cmd::ResetKeys, false).enabled_if(keys != KeyMap::default()));
    }
    out.extend([
        Entry::Separator,
        Entry::header("鼠标"),
        Entry::cmd("游戏模式（锁定鼠标）", Cmd::Game, st.game).with_hotkey(v),
        Entry::cmd("光标画进视频", Cmd::CursorInVideo, st.settings.cursor_in_video),
    ]);
    out
}

/// 工具: send files (the Mac panel picks files and folders alike), browse the other side's and
/// download some, take what is copied over there, stop what is under way; the clipboard.
fn tool_items(st: &State) -> Vec<Entry> {
    let mut out = vec![Entry::header("文件"), Entry::cmd("发送文件…", Cmd::SendFiles, false)];
    if st.viewer != Viewer::Mac {
        out.push(Entry::cmd("发送文件夹…", Cmd::SendFolder, false));
    }
    out.push(Entry::cmd("从对方下载…", Cmd::BrowseFiles, false));
    out.push(Entry::cmd("取消所有传输", Cmd::CancelFiles, false).enabled_if(st.transfers));
    out.push(Entry::Separator);
    out.push(Entry::header("剪贴板"));
    out.push(Entry::cmd("剪贴板同步", Cmd::Clipboard, st.settings.clipboard));
    if st.can(proto::CAP_FILE_PULL) {
        out.push(Entry::cmd("接收对方复制的文件", Cmd::PullFiles, false));
    }
    out
}

/// 更多: what the connection is like, and what is shown on top of the picture.
fn more_items(st: &State) -> Vec<Entry> {
    let (s, v) = (st.settings, st.viewer);
    let mut out = Vec::new();
    if let Some(i) = st.stream {
        let codec = codec_name(i.hevc, i.chroma_444, i.regions);
        out.push(Entry::info(format!(
            "{}  {}×{} @{}  {}  {:.0} Mbit/s  {}",
            i.host_name,
            i.width,
            i.height,
            i.fps,
            codec,
            i.kbps as f64 / 1000.0,
            if i.video_tcp { "TCP" } else { "UDP" }
        )));
        if let Some(d) = &i.decoder {
            out.push(Entry::info(format!("解码：{d}")));
        }
        out.push(Entry::Separator);
    }
    // (The panel would lie over a second screen's windows; what it says is above.)
    if st.as_screen.is_none() {
        out.push(Entry::cmd("显示统计", Cmd::Stats, s.show_stats).with_hotkey(v));
    }
    out.push(Entry::cmd("全屏时显示悬浮按钮", Cmd::Toolbar, s.show_toolbar).with_hotkey(v));
    if v == Viewer::Windows {
        out.push(Entry::cmd("垂直同步", Cmd::Vsync, s.vsync));
    }
    out
}

/// The stream's codec as menus and the status line show it.
pub fn codec_name(hevc: bool, chroma_444: bool, regions: bool) -> String {
    crate::net::stream_name(hevc, chroma_444, regions).replace("regions", "局部更新")
}

fn chroma_444_entry(st: &State) -> Entry {
    const NAME: &str = "4:4:4 清晰文字（办公/代码）";
    // Region updates come as 4:2:0 video whatever the canvas' chroma: any codec and decoder will do.
    let regions = st.sends_regions(st.hevc()) && st.viewer.composes_444();
    let why = match st.hevc() {
        _ if regions && st.settings.regions => None,
        false => Some("仅 H.265 支持 4:4:4"),
        true if st.hevc_444_available => None,
        true => Some("显卡不支持 4:4:4 硬件解码"),
    };
    match why {
        None => Entry::cmd(NAME, Cmd::Chroma444, st.settings.chroma_444),
        Some(why) => {
            let hint = if regions { "，开启局部更新后可用" } else { "" };
            Entry::cmd(format!("{NAME}（{why}{hint}）"), Cmd::Chroma444, false).disabled()
        }
    }
}

fn regions_entry(st: &State) -> Entry {
    const NAME: &str = "局部更新（4K 高帧率）";
    if st.sends_regions(st.hevc()) {
        return Entry::cmd(NAME, Cmd::Regions, st.settings.regions);
    }
    let why = if !st.viewer.composes_regions() {
        "这个浏览器的显卡接口不够用"
    } else if st.sends_regions(true) { "对方的版本只支持 H.265" } else { "需要新版 Mac 被控端" };
    Entry::cmd(format!("{NAME}（{why}）"), Cmd::Regions, false).disabled()
}

/// Where the second screen is (副屏).
fn place_items(a: AsScreen) -> Vec<Entry> {
    Side::ALL.map(|s| Entry::cmd(format!("在主屏幕的{}", s.label()), Cmd::Place(s), a.side == Some(s))).to_vec()
}

/// The full menu of a second screen: where it is, whether it can be worked from here, the picture,
/// and its end. What only makes sense when controlling the host (files, keys, the privacy screen,
/// sound) isn't there.
fn screen_menu(a: AsScreen, st: &State) -> Vec<Entry> {
    let mut out = Vec::new();
    if a.side.is_some() {
        out.push(Entry::sub("位置", Icon::Place, place_items(a)));
    }
    out.push(Entry::cmd("允许在这里操作", Cmd::ScreenInput, a.input).with_icon(Icon::Input));
    let sizes = TextSize::ALL.map(|t| Entry::cmd(t.label(), Cmd::TextSize(t), st.settings.second_screen_text == t)).to_vec();
    out.push(Entry::sub("文字大小", Icon::TextSize, sizes));
    out.push(Entry::Separator);
    out.push(Entry::sub("画质", Icon::Quality, quality_items(st)));
    out.push(Entry::sub("更多", Icon::More, more_items(st)));
    out.push(Entry::Separator);
    window_items(st, "结束副屏", &mut out);
    out
}

/// Whether a hotkey or a menu id means anything to a second screen (its menus don't have the rest).
pub fn for_screen(cmd: Cmd) -> bool {
    !matches!(
        cmd,
        Cmd::Display(_)
            | Cmd::NextDisplay
            | Cmd::MapKey(..)
            | Cmd::ResetKeys
            | Cmd::Stats
            | Cmd::Game
            | Cmd::Audio
            | Cmd::Clipboard
            | Cmd::CursorInVideo
            | Cmd::Combo(_)
            | Cmd::Privacy
            | Cmd::DisplayOff
            | Cmd::SuperScreen(_)
            | Cmd::PickPrivacyImage
            | Cmd::ClearPrivacyImage
            | Cmd::SendFiles
            | Cmd::SendFolder
            | Cmd::PullFiles
            | Cmd::BrowseFiles
            | Cmd::CancelFiles
    )
}

pub fn menu(kind: MenuKind, st: &State) -> Vec<Entry> {
    if let Some(a) = st.as_screen {
        return match kind {
            MenuKind::Full => screen_menu(a, st),
            MenuKind::Place => place_items(a),
            MenuKind::Quality => quality_items(st),
            MenuKind::Security | MenuKind::Devices | MenuKind::Tools => Vec::new(),
        };
    }
    match kind {
        MenuKind::Full => full_menu(st),
        MenuKind::Quality => quality_items(st),
        MenuKind::Security => security_items(st),
        MenuKind::Devices => device_items(st),
        MenuKind::Tools => tool_items(st),
        MenuKind::Place => Vec::new(),
    }
}

/// Last, like other remote desktops: leave fullscreen, put away, end.
fn window_items(st: &State, end: &'static str, out: &mut Vec<Entry>) {
    let (fs, fs_icon) = if st.fullscreen { ("退出全屏", Icon::ExitFullscreen) } else { ("全屏", Icon::Fullscreen) };
    out.push(Entry::cmd(fs, Cmd::Fullscreen, false).with_hotkey(st.viewer).with_icon(fs_icon));
    if !matches!(st.viewer, Viewer::Web { .. }) {
        out.push(Entry::cmd("最小化", Cmd::Minimize, false).with_icon(Icon::Minimize));
    }
    out.push(Entry::cmd(end, Cmd::Disconnect, false).with_icon(Icon::Disconnect));
}

/// 控制中心: short names, one icon per category, hotkeys only on what is a command, so that it
/// stays narrow and is read at a glance.
fn full_menu(st: &State) -> Vec<Entry> {
    let v = st.viewer;
    let mut out = vec![Entry::sub(display_label(st), Icon::Display, display_items(st))];
    if st.stream.is_some_and(|i| i.displays.len() > 1) {
        out.push(Entry::cmd("切换下一个屏幕", Cmd::NextDisplay, false).with_hotkey(v).with_icon(Icon::NextDisplay));
    }
    out.push(Entry::Separator);
    out.push(Entry::sub("画质", Icon::Quality, quality_items(st)));
    out.push(Entry::cmd("声音", Cmd::Audio, st.settings.audio).with_icon(Icon::Audio));
    let security = security_items(st);
    if !security.is_empty() {
        out.push(Entry::sub("安全", Icon::Security, security));
    }
    out.push(Entry::sub("外设", Icon::Devices, device_items(st)));
    out.push(Entry::sub("工具", Icon::Tools, tool_items(st)));
    out.push(Entry::sub("更多", Icon::More, more_items(st)));
    out.push(Entry::Separator);
    window_items(st, "断开连接", &mut out);
    out
}

// ---- toolbar ----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    /// The categories of the full menu one uses most, one click away in window mode.
    Quality,
    Security,
    Devices,
    Tools,
    Audio,
    Fullscreen,
    /// 控制中心: the full menu.
    Center,
    /// Opens the 位置 menu (a second screen's).
    Place,
}

impl Tool {
    /// The command a click runs; None for the menu buttons.
    pub fn cmd(self) -> Option<Cmd> {
        match self {
            Tool::Audio => Some(Cmd::Audio),
            Tool::Fullscreen => Some(Cmd::Fullscreen),
            _ => None,
        }
    }

    pub fn menu(self) -> Option<MenuKind> {
        match self {
            Tool::Quality => Some(MenuKind::Quality),
            Tool::Security => Some(MenuKind::Security),
            Tool::Devices => Some(MenuKind::Devices),
            Tool::Tools => Some(MenuKind::Tools),
            Tool::Center => Some(MenuKind::Full),
            Tool::Place => Some(MenuKind::Place),
            Tool::Audio | Tool::Fullscreen => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Tool::Quality => "quality",
            Tool::Security => "security",
            Tool::Devices => "devices",
            Tool::Tools => "tools",
            Tool::Audio => "audio",
            Tool::Fullscreen => "fullscreen",
            Tool::Center => "center",
            Tool::Place => "place",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ToolItem {
    pub tool: Tool,
    pub label: &'static str,
    /// Toggles: on.
    pub active: bool,
}

/// The title bar's toolbar (window mode), left to right. Fullscreen has only the floating button,
/// which opens the full menu.
pub fn toolbar(st: &State) -> Vec<ToolItem> {
    let t = |tool, label, active| ToolItem { tool, label, active };
    if let Some(a) = st.as_screen {
        let place = a.side.map(|_| t(Tool::Place, "位置", false));
        return place
            .into_iter()
            .chain([
                t(Tool::Quality, "画质", false),
                t(Tool::Fullscreen, if st.fullscreen { "退出全屏" } else { "全屏" }, st.fullscreen),
                t(Tool::Center, "控制中心", false),
            ])
            .collect();
    }
    let mut out = vec![t(Tool::Quality, "画质", false)];
    if !security_items(st).is_empty() {
        // Lit while the host's screens are covered or dark: easy to forget.
        out.push(t(Tool::Security, "安全", st.privacy.cover() || st.privacy.dark()));
    }
    out.extend([
        t(Tool::Devices, "外设", st.game),
        t(Tool::Tools, "工具", st.transfers),
        t(Tool::Audio, "声音", st.settings.audio),
        t(Tool::Fullscreen, if st.fullscreen { "退出全屏" } else { "全屏" }, st.fullscreen),
        t(Tool::Center, "控制中心", false),
    ]);
    out
}

// ---- display tabs ----

/// Quick display switch: one tab per display of the host, in the title bar (right after the
/// host name, the status text follows them). Fullscreen has them in the menu, under 显示屏.
/// Only when the host has more than one display.
#[derive(Clone, Debug, PartialEq)]
pub struct DisplayTab {
    /// "显示屏 1 (DELL U2723QE)"; just "显示屏 1" when the host gave no name.
    pub label: String,
    /// "显示屏 1": when the title bar is too narrow for the names.
    pub short: String,
    /// Tooltip: "DELL U2723QE  2560×1440（主）".
    pub tip: String,
    pub cmd: Cmd,
    pub current: bool,
}

/// Longest display name shown in a tab (characters); the tooltip has all of it.
const TAB_NAME_MAX: usize = 16;

pub fn display_tabs(st: &State) -> Vec<DisplayTab> {
    let Some(i) = st.stream.filter(|i| i.displays.len() > 1) else { return Vec::new() };
    i.displays
        .iter()
        .enumerate()
        .map(|(k, d)| {
            let short = format!("显示屏 {}", k + 1);
            let name = d.name.trim();
            let label = if name.is_empty() {
                short.clone()
            } else if name.chars().count() > TAB_NAME_MAX {
                format!("{short} ({}…)", name.chars().take(TAB_NAME_MAX - 1).collect::<String>().trim_end())
            } else {
                format!("{short} ({name})")
            };
            let tip = format!("{}  {}×{}{}", if name.is_empty() { &short } else { name }, d.width, d.height, if d.main { "（主）" } else { "" });
            DisplayTab { label, short, tip, cmd: Cmd::Display(k), current: d.id == i.display_id }
        })
        .collect()
}

/// 切换下一个屏幕: the index of the display after the current one (None: there is only one).
pub fn next_display(displays: &[DisplayInfo], current: u32) -> Option<usize> {
    let at = displays.iter().position(|d| d.id == current).unwrap_or(0);
    (displays.len() > 1).then(|| (at + 1) % displays.len())
}

// ---- applying commands ----

/// The settings part of a command. Returns Some(reconnect) when the command is a setting,
/// None for the others (fullscreen, game, combos, refresh, minimize, disconnect, displays).
pub fn apply(cmd: Cmd, s: &mut Settings, game: bool) -> Option<bool> {
    Some(match cmd {
        Cmd::Resolution(r) => {
            s.max_resolution = r;
            true
        }
        Cmd::Fps(f) => {
            s.fps = f;
            true
        }
        Cmd::Quality(q) => {
            s.quality = q;
            true
        }
        Cmd::Codec(c) => {
            s.codec = c;
            true
        }
        Cmd::VideoTransport(t) => {
            s.video_transport = t;
            true
        }
        Cmd::Audio => {
            s.audio = !s.audio;
            true
        }
        Cmd::Clipboard => {
            s.clipboard = !s.clipboard;
            true
        }
        Cmd::CursorInVideo => {
            s.cursor_in_video = !s.cursor_in_video;
            !game // game mode already has the host draw it
        }
        Cmd::Chroma444 => {
            s.chroma_444 = !s.chroma_444;
            true
        }
        Cmd::Regions => {
            s.regions = !s.regions;
            true
        }
        Cmd::MapKey(key, to) => {
            let mut keys = s.keys();
            keys.set(key, to);
            s.set_keys(keys);
            false
        }
        Cmd::ResetKeys => {
            s.set_keys(KeyMap::default());
            false
        }
        Cmd::Vsync => {
            s.vsync = !s.vsync;
            false
        }
        Cmd::Stats => {
            s.show_stats = !s.show_stats;
            false
        }
        Cmd::ScreenInput => {
            s.second_screen_input = !s.second_screen_input;
            false
        }
        Cmd::TextSize(t) => {
            s.second_screen_text = t;
            true
        }
        Cmd::Toolbar => {
            s.show_toolbar = !s.show_toolbar;
            false
        }
        _ => return None,
    })
}

// ---- JSON for the Mac and web viewers ----

pub fn entries_json(entries: &[Entry]) -> Value {
    Value::Array(
        entries
            .iter()
            .map(|e| match e {
                Entry::Item { label, cmd, checked, enabled, keys, icon } => json!({
                    "label": label, "id": cmd.map(|c| c.id()), "checked": checked, "enabled": enabled,
                    // The Mac draws a hotkey from its key equivalent: only where the menu shows one.
                    "keys": keys, "hotkey": keys.as_ref().and(*cmd).and_then(|c| c.hotkey()).map(|k| k.to_ascii_lowercase().to_string()),
                    "icon": icon.map(Icon::name),
                }),
                Entry::Sub { label, icon, items } => json!({ "label": label, "icon": icon.map(Icon::name), "items": entries_json(items) }),
                Entry::Header(label) => json!({ "label": label, "header": true }),
                Entry::Separator => json!({ "separator": true }),
            })
            .collect(),
    )
}

/// Combos for `host_os` exported as JSON for mobile viewers.
pub fn combos_json(host_os: u8) -> Value {
    Value::Array(
        combos(host_os)
            .iter()
            .enumerate()
            .map(|(index, c)| {
                json!({
                    "index": index,
                    "label": c.label,
                    "keys": c.keys,
                    "scancodes": c.scancodes,
                })
            })
            .collect(),
    )
}

/// Resolution limit, FPS, quality, codec and appearance metadata exported for mobile viewers.
pub fn stream_options_json() -> Value {
    use crate::config::{Appearance, CodecPref, Quality};
    json!({
        "resolutions": Resolution::ALL.iter().map(|r| {
            let (width, height) = r.request();
            json!({ "id": r.id(), "label": r.label(), "width": width, "height": height })
        }).collect::<Vec<_>>(),
        "fps_choices": FPS_CHOICES,
        "qualities": Quality::ALL.iter().map(|q| {
            json!({ "id": q.id(), "label": q.label() })
        }).collect::<Vec<_>>(),
        "codecs": CodecPref::ALL.iter().map(|c| {
            json!({ "id": c.id(), "label": c.label() })
        }).collect::<Vec<_>>(),
        "video_transports": VideoTransport::ALL.iter().map(|t| {
            json!({ "id": t.id(), "label": t.label() })
        }).collect::<Vec<_>>(),
        "appearances": Appearance::ALL.iter().map(|a| {
            json!({ "id": a.id(), "label": a.label() })
        }).collect::<Vec<_>>(),
    })
}

/// Everything the Mac and web viewers draw: menus, toolbar, combos (with scancodes), local settings.
pub fn ui_json(st: &State) -> Value {
    let tools = Value::Array(
        toolbar(st)
            .iter()
            .map(|t| json!({ "tool": t.tool.name(), "label": t.label, "active": t.active, "id": t.tool.cmd().map(|c| c.id()) }))
            .collect(),
    );
    let s = st.settings;
    json!({
        "menus": {
            "full": entries_json(&menu(MenuKind::Full, st)),
            "quality": entries_json(&menu(MenuKind::Quality, st)),
            "security": entries_json(&menu(MenuKind::Security, st)),
            "devices": entries_json(&menu(MenuKind::Devices, st)),
            "tools": entries_json(&menu(MenuKind::Tools, st)),
            "place": entries_json(&menu(MenuKind::Place, st)),
        },
        "toolbar": tools,
        "displays": display_tabs(st)
            .iter()
            .map(|t| json!({ "label": t.label, "short": t.short, "tip": t.tip, "id": t.cmd.id(), "current": t.current }))
            .collect::<Vec<_>>(),
        "combos": combos(st.host_os()).iter().map(|c| c.scancodes.to_vec()).collect::<Vec<_>>(),
        "show_stats": s.show_stats,
        "show_toolbar": s.show_toolbar,
        "edge_side": s.edge_side.id(),
        "edge_pos": s.edge_pos,
        "keys": key_indexes(&st.keys()),
    })
}

/// What Ctrl (⌃), Alt (⌥) and Win (⌘) are on the host, as indexes into these three.
pub fn key_indexes(keys: &KeyMap) -> [u8; 3] {
    ModKey::ALL.map(|k| keys.get(k) as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream(host_os: u8, displays: usize) -> Stream {
        Stream {
            host_name: "pc".into(),
            host_os,
            caps: proto::legacy_caps(host_os),
            width: 2560,
            height: 1440,
            fps: 120,
            kbps: 80_000,
            hevc: true,
            chroma_444: false,
            video_tcp: false,
            regions: false,
            display_id: 2,
            displays: (1..=displays as u32)
                .map(|id| DisplayInfo { id, width: 2560, height: 1440, main: id == 1, name: format!("D{id}") })
                .collect(),
            decoder: None,
        }
    }

    fn state<'a>(viewer: Viewer, s: &'a Settings, st: Option<&'a Stream>) -> State<'a> {
        State {
            viewer,
            settings: s,
            stream: st,
            resolution_overridden: false,
            hevc_available: true,
            hevc_444_available: true,
            fullscreen: false,
            game: false,
            privacy: Default::default(),
            transfers: false,
            as_screen: None,
        }
    }

    /// In Safari, say.
    const WEB: Viewer = Viewer::Web { mac: true, regions: true, regions_444: true };

    const KINDS: [MenuKind; 5] = [MenuKind::Full, MenuKind::Quality, MenuKind::Security, MenuKind::Devices, MenuKind::Tools];

    /// The submenu `label` of a menu.
    fn sub<'a>(m: &'a [Entry], label: &str) -> &'a [Entry] {
        m.iter()
            .find_map(|e| match e {
                Entry::Sub { label: l, items, .. } if l == label => Some(&items[..]),
                _ => None,
            })
            .unwrap_or_else(|| panic!("no {label} in {m:?}"))
    }

    /// Every line as one reads it: "# 键盘" for a header, "✓" in front when checked.
    fn lines(m: &[Entry]) -> Vec<String> {
        m.iter()
            .map(|e| match e {
                Entry::Item { label, checked, .. } => format!("{}{label}", if *checked { "✓" } else { "" }),
                Entry::Sub { label, .. } => format!("{label} ▸"),
                Entry::Header(label) => format!("# {label}"),
                Entry::Separator => "-".into(),
            })
            .collect()
    }

    fn ids(es: &[Entry], out: &mut Vec<u32>) {
        for e in es {
            match e {
                Entry::Item { cmd: Some(c), .. } => out.push(c.id()),
                Entry::Sub { items, .. } => ids(items, out),
                _ => {}
            }
        }
    }

    #[test]
    fn ids_round_trip() {
        let s = Settings::default();
        let st = stream(OS_WINDOWS, 3);
        let mut all = Vec::new();
        for k in KINDS {
            ids(&menu(k, &state(Viewer::Mac, &s, Some(&st))), &mut all);
            ids(&menu(k, &state(Viewer::Windows, &s, Some(&st))), &mut all);
        }
        assert!(all.len() > 40);
        all.sort();
        all.dedup();
        assert!([Cmd::MapKey(ModKey::Ctrl, ModKey::Ctrl), Cmd::MapKey(ModKey::Win, ModKey::Win), Cmd::ResetKeys, Cmd::NextDisplay]
            .iter()
            .all(|c| all.contains(&c.id())));
        for id in all {
            assert_eq!(Cmd::from_id(id).map(Cmd::id), Some(id), "id {id}");
        }
        assert_eq!(Cmd::from_id(999), None);
        assert_eq!(Cmd::from_id(1599), None);
    }

    /// A second screen's menus: only what means something to one, and every id of it is known.
    #[test]
    fn a_second_screen_has_its_own_menus() {
        let s = Settings::default();
        let mut st = stream(OS_MAC, 1);
        st.caps = u32::MAX;
        for viewer in [Viewer::Mac, Viewer::Windows] {
            for side in [Some(Side::Left), None] {
                let state = State { as_screen: Some(AsScreen { side, input: false }), ..state(viewer, &s, Some(&st)) };
                let mut all = Vec::new();
                for k in [MenuKind::Full, MenuKind::Quality, MenuKind::Security, MenuKind::Devices, MenuKind::Tools, MenuKind::Place] {
                    ids(&menu(k, &state), &mut all);
                }
                for id in &all {
                    let cmd = Cmd::from_id(*id).unwrap();
                    assert_eq!(cmd.id(), *id);
                    assert!(for_screen(cmd), "{cmd:?}");
                }
                let full = menu(MenuKind::Full, &state);
                assert_eq!(full.iter().any(|e| matches!(e, Entry::Sub { icon: Some(Icon::Place), .. })), side.is_some());
                assert!(all.contains(&Cmd::ScreenInput.id()) && all.contains(&Cmd::TextSize(TextSize::Small).id()));
                assert!(matches!(full.last(), Some(Entry::Item { label, cmd: Some(Cmd::Disconnect), .. }) if label == "结束副屏"));
                assert_eq!(toolbar(&state).iter().any(|t| t.tool == Tool::Place), side.is_some());
                assert!(toolbar(&state).iter().all(|t| !matches!(t.tool, Tool::Security | Tool::Devices | Tool::Tools | Tool::Audio)));
            }
        }
    }

    /// Features are offered by what the host says it can do, not by its OS.
    #[test]
    fn features_follow_the_caps() {
        let s = Settings::default();
        let has = |st: &Stream, cmd: Cmd| {
            let mut all = Vec::new();
            ids(&menu(MenuKind::Full, &state(Viewer::Mac, &s, Some(st))), &mut all);
            all.contains(&cmd.id())
        };
        let (mac, win) = (stream(OS_MAC, 1), stream(OS_WINDOWS, 1));
        assert!(has(&win, Cmd::SuperScreen(0)) && !has(&mac, Cmd::SuperScreen(0)));
        assert!(has(&mac, Cmd::Privacy) && has(&mac, Cmd::DisplayOff) && has(&mac, Cmd::PullFiles));
        // A Mac host that learns to make a virtual monitor gets 超级屏 with no viewer change.
        let mac_super = Stream { caps: mac.caps | proto::CAP_SUPER_SCREEN, ..mac.clone() };
        assert!(has(&mac_super, Cmd::SuperScreen(0)));
        // (A Mac's as HiDPI, too; Windows picks the scale itself.)
        assert!(has(&mac_super, Cmd::SuperScreen(4)) && !has(&win, Cmd::SuperScreen(4)) && has(&win, Cmd::SuperScreen(5)));
        // A host without a privacy screen (a future platform) gets none of it.
        let bare = Stream { caps: 0, ..win.clone() };
        assert!(!has(&bare, Cmd::Privacy) && !has(&bare, Cmd::DisplayOff) && !has(&bare, Cmd::SuperScreen(0)));
        assert!(!has(&bare, Cmd::PullFiles) && !has(&bare, Cmd::PickPrivacyImage));
    }

    /// The title bar's buttons open the full menu's categories, the same lines in the same order.
    #[test]
    fn buttons_open_the_same_categories() {
        let s = Settings::default();
        for host in [OS_MAC, OS_WINDOWS] {
            let st = stream(host, 2);
            for v in [Viewer::Mac, Viewer::Windows, WEB] {
                let st = state(v, &s, Some(&st));
                let full = menu(MenuKind::Full, &st);
                for t in toolbar(&st).iter().filter(|t| t.tool != Tool::Center) {
                    match t.tool.menu() {
                        Some(kind) => assert_eq!(menu(kind, &st), sub(&full, t.label)),
                        None => assert!(full.iter().any(|e| matches!(e, Entry::Item { cmd, .. } if *cmd == t.tool.cmd()))),
                    }
                }
                // Nothing is in two places.
                let mut all = Vec::new();
                ids(&full, &mut all);
                let n = all.len();
                all.sort();
                all.dedup();
                assert_eq!(all.len(), n);
            }
        }
    }

    #[test]
    fn combos_follow_the_host() {
        let s = Settings::default();
        let (mac, win) = (stream(OS_MAC, 1), stream(OS_WINDOWS, 1));
        let first = |v, st| match &sub(&menu(MenuKind::Devices, &state(v, &s, Some(st))), "发送组合键")[0] {
            Entry::Item { label, keys, .. } => (label.clone(), keys.clone().unwrap()),
            _ => panic!(),
        };
        assert_eq!(first(Viewer::Windows, &mac), ("强制退出应用".into(), "Cmd+Option+Esc".into()));
        assert_eq!(first(Viewer::Mac, &mac), ("强制退出应用".into(), "⌘⌥Esc".into()));
        assert_eq!(first(Viewer::Mac, &win), ("开始菜单".into(), "Win".into()));
    }

    #[test]
    fn key_mapping() {
        let mut s = Settings::default();
        let (mac, win) = (stream(OS_MAC, 1), stream(OS_WINDOWS, 1));
        let keyboard = |s: &Settings, v, st| {
            let m = lines(&menu(MenuKind::Devices, &state(v, s, Some(st))));
            m[..m.iter().position(|l| l == "-").unwrap()].to_vec()
        };
        // Between two of a kind there is nothing to map.
        assert_eq!(keyboard(&s, Viewer::Mac, &mac), ["# 键盘", "发送组合键 ▸"]);
        assert_eq!(state(Viewer::Mac, &s, Some(&mac)).keys(), KeyMap::DIRECT);
        // A browser has the keys of the computer it runs on.
        assert_eq!((state(WEB, &s, Some(&mac)).keys(), state(WEB, &s, Some(&win)).keys()), (KeyMap::DIRECT, KeyMap::default()));
        assert_eq!(
            keyboard(&s, Viewer::Windows, &mac),
            ["# 键盘", "发送组合键 ▸", "Ctrl → ⌘ Command ▸", "Alt → ⌥ Option ▸", "Win → ⌃ Control ▸", "还原默认按键"]
        );
        // Alt becomes ⌘: Ctrl, which was that, gets ⌥. (Applied at once, without a reconnect.)
        assert_eq!(apply(Cmd::MapKey(ModKey::Alt, ModKey::Win), &mut s, false), Some(false));
        assert_eq!(keyboard(&s, Viewer::Mac, &win)[2..5], ["⌃ Control → Alt ▸", "⌥ Option → Win ▸", "⌘ Command → Ctrl ▸"]);
        let j = ui_json(&state(Viewer::Mac, &s, Some(&win)));
        assert_eq!(j["keys"], json!([1, 2, 0]));
        let reset = |s: &Settings| {
            let m = menu(MenuKind::Devices, &state(Viewer::Mac, s, Some(&win)));
            m.iter().any(|e| matches!(e, Entry::Item { cmd: Some(Cmd::ResetKeys), enabled: true, .. }))
        };
        assert!(reset(&s) && !s.swap_ctrl_cmd);
        apply(Cmd::ResetKeys, &mut s, false);
        assert!(!reset(&s) && s.swap_ctrl_cmd && s.keys() == KeyMap::default());
    }

    #[test]
    fn full_menu_shape() {
        let s = Settings::default();
        let one = stream(OS_WINDOWS, 1);
        let m = menu(MenuKind::Full, &state(Viewer::Mac, &s, Some(&one)));
        assert_eq!(
            lines(&m),
            ["显示屏 ▸", "-", "画质 ▸", "✓声音", "安全 ▸", "外设 ▸", "工具 ▸", "更多 ▸", "-", "全屏", "最小化", "断开连接"]
        );
        // A browser's window is not a page's to put away.
        assert!(!lines(&menu(MenuKind::Full, &state(WEB, &s, Some(&one)))).contains(&"最小化".to_string()));
        // One display: only the virtual ones and the size limit; no 垂直同步 on the Mac.
        assert_eq!(lines(sub(&m, "显示屏")), ["超级屏 ▸", "传输分辨率上限 ▸"]);
        assert_eq!(lines(sub(&m, "更多"))[2..], ["✓显示统计", "✓全屏时显示悬浮按钮"]);
        assert!(m.iter().any(|e| matches!(e, Entry::Item { cmd: Some(Cmd::Fullscreen), keys: Some(k), .. } if k == "⌃⌥⇧F")));

        let two = stream(OS_MAC, 2);
        let mut fst = state(Viewer::Windows, &s, Some(&two));
        fst.fullscreen = true;
        let w = menu(MenuKind::Full, &fst);
        assert_eq!(lines(&w)[..3], ["显示屏 2 (D2) ▸", "切换下一个屏幕", "-"]);
        assert_eq!(lines(&w)[lines(&w).len() - 3..], ["退出全屏", "最小化", "断开连接"]);
        // (超级屏: Windows hosts only.)
        assert_eq!(lines(sub(&w, "显示屏 2 (D2)")), ["D1  2560×1440（主）", "✓D2  2560×1440", "-", "传输分辨率上限 ▸"]);
        // Hotkeys only on commands at the top level, and an icon on every entry there.
        let keys: Vec<_> = w.iter().filter_map(|e| match e {
            Entry::Item { keys: Some(k), .. } => Some(k.as_str()),
            _ => None,
        }).collect();
        assert_eq!(keys, ["Ctrl+Alt+Shift+D", "Ctrl+Alt+Shift+F"]);
        assert!(w.iter().all(|e| match e {
            Entry::Item { icon, .. } | Entry::Sub { icon, .. } => icon.is_some(),
            _ => true,
        }));
        // The qualities say what they take, the frame rates follow them.
        let q = lines(sub(&w, "画质"));
        assert_eq!(q[2], "✓超清（约 66 Mbit/s）");
        assert_eq!(q[5..12], ["-", "144 帧", "✓120 帧", "90 帧", "60 帧", "30 帧", "-"]);
        assert_eq!(q[12..], ["编码 ▸", "视频传输 ▸", "4:4:4 清晰文字（办公/代码）", "局部更新（4K 高帧率）（需要新版 Mac 被控端）", "-", "刷新画面"]);
        // The connection details are the first lines of 更多.
        let more = lines(sub(&w, "更多"));
        assert!(more[0].starts_with("pc  2560×1440 @120"));
        assert_eq!(more[2..], ["✓显示统计", "✓全屏时显示悬浮按钮", "垂直同步"]);
        // A host without a privacy screen: no empty category, neither here nor in the title bar.
        let bare = Stream { caps: 0, ..one.clone() };
        let bare = state(Viewer::Mac, &s, Some(&bare));
        assert!(!lines(&menu(MenuKind::Full, &bare)).contains(&"安全 ▸".to_string()));
        assert!(toolbar(&bare).iter().all(|t| t.tool != Tool::Security));
    }

    #[test]
    fn tools_menu() {
        let s = Settings::default();
        let st = stream(OS_WINDOWS, 1);
        let mut w = state(Viewer::Windows, &s, Some(&st));
        let names = ["# 文件", "发送文件…", "发送文件夹…", "从对方下载…", "取消所有传输", "-", "# 剪贴板", "✓剪贴板同步", "接收对方复制的文件"];
        assert_eq!(lines(&menu(MenuKind::Tools, &w)), names);
        let cancel = |st: &State| {
            menu(MenuKind::Tools, st).iter().any(|e| matches!(e, Entry::Item { cmd: Some(Cmd::CancelFiles), enabled: true, .. }))
        };
        assert!(!cancel(&w));
        w.transfers = true;
        assert!(cancel(&w));
        // The Mac's panel picks files and folders alike.
        let m = lines(&menu(MenuKind::Tools, &state(Viewer::Mac, &s, Some(&st))));
        assert!(!m.contains(&"发送文件夹…".to_string()) && m.len() == names.len() - 1);
    }

    #[test]
    fn next_display_goes_round() {
        let d = stream(OS_MAC, 3).displays;
        assert_eq!([1, 2, 3, 9].map(|id| next_display(&d, id)), [Some(1), Some(2), Some(0), Some(1)]);
        assert_eq!(next_display(&d[..1], 1), None);
        assert_eq!(hotkey('d'), Some(Action::Cmd(Cmd::NextDisplay)));
    }

    #[test]
    fn apply_says_when_to_reconnect() {
        let mut s = Settings { regions: false, ..Settings::default() };
        assert_eq!(apply(Cmd::Fps(60), &mut s, false), Some(true));
        assert_eq!(s.fps, 60);
        assert_eq!(apply(Cmd::Stats, &mut s, false), Some(false));
        assert_eq!(apply(Cmd::CursorInVideo, &mut s, true), Some(false));
        assert_eq!(apply(Cmd::CursorInVideo, &mut s, false), Some(true));
        assert_eq!(apply(Cmd::Chroma444, &mut s, false), Some(true));
        assert!(s.chroma_444);
        assert_eq!(apply(Cmd::Regions, &mut s, false), Some(true));
        assert!(s.chroma_444 && s.regions);
        assert_eq!(apply(Cmd::Chroma444, &mut s, true), Some(true));
        assert!(!s.chroma_444 && s.regions);
        assert_eq!(apply(Cmd::Chroma444, &mut s, false), Some(true));
        assert!(s.chroma_444 && s.regions);
        assert_eq!(apply(Cmd::Regions, &mut s, false), Some(true));
        assert!(s.chroma_444 && !s.regions);
        assert_eq!(apply(Cmd::Fullscreen, &mut s, false), None);
        assert_eq!(hotkey('o'), Some(Action::OpenMenu));
        assert_eq!(Cmd::Game.hotkey(), Some('G'));
    }

    #[test]
    fn toolbar_matches_spec() {
        let s = Settings::default();
        let mut st = state(Viewer::Mac, &s, None);
        let names: Vec<_> = toolbar(&st).iter().map(|t| t.label).collect();
        assert_eq!(names, ["画质", "安全", "外设", "工具", "声音", "全屏", "控制中心"]);
        st.fullscreen = true;
        assert_eq!(toolbar(&st)[5].label, "退出全屏");
        let j = ui_json(&st);
        let mut menus: Vec<_> = j["menus"].as_object().unwrap().keys().map(String::as_str).collect();
        menus.sort();
        assert_eq!(menus, ["devices", "full", "place", "quality", "security", "tools"]);
        assert_eq!(j["menus"]["tools"][0], json!({ "label": "文件", "header": true }));
        assert_eq!((&j["toolbar"][3]["tool"], &j["toolbar"][6]["tool"]), (&json!("tools"), &json!("center")));
        assert_eq!((&j["edge_side"], &j["keys"]), (&json!("top"), &json!([0, 1, 2])));
        assert_eq!(j["combos"].as_array().unwrap().len(), MAC_COMBOS.len());
        assert!(j["displays"].as_array().unwrap().is_empty());
    }

    #[test]
    fn display_tabs_only_with_several_displays() {
        let s = Settings::default();
        let one = stream(OS_WINDOWS, 1);
        assert!(display_tabs(&state(Viewer::Mac, &s, Some(&one))).is_empty());
        let mut two = stream(OS_WINDOWS, 2);
        two.displays[0].name = "DELL U2723QE".into();
        two.displays[1].name = "  ".into();
        let tabs = display_tabs(&state(Viewer::Mac, &s, Some(&two)));
        assert_eq!(tabs.len(), 2);
        assert_eq!(tabs[0].label, "显示屏 1 (DELL U2723QE)");
        assert_eq!(tabs[0].tip, "DELL U2723QE  2560×1440（主）");
        assert_eq!(tabs[1].label, "显示屏 2");
        assert_eq!((tabs[0].current, tabs[1].current), (false, true));
        assert_eq!(tabs[1].cmd, Cmd::Display(1));
        two.displays[0].name = "Built-in Retina Display".into();
        let tabs = display_tabs(&state(Viewer::Mac, &s, Some(&two)));
        assert_eq!(tabs[0].label, "显示屏 1 (Built-in Retina…)");
        let j = ui_json(&state(Viewer::Mac, &s, Some(&two)));
        assert_eq!(j["displays"][1]["id"], Cmd::Display(1).id());
        assert_eq!(j["displays"][1]["current"], true);
    }

    #[test]
    fn chroma_444_menu_and_stream_info() {
        let mut s = Settings::default();
        s.chroma_444 = true;
        let mut st_hevc = stream(OS_WINDOWS, 1);
        st_hevc.chroma_444 = true;
        let mut st_h264 = stream(OS_WINDOWS, 1);
        st_h264.hevc = false;
        st_h264.chroma_444 = true;

        // Enabled and checked when hevc_444_available is true.
        let q = menu(MenuKind::Quality, &state(Viewer::Windows, &s, Some(&st_hevc)));
        let item = q.iter().find(|e| matches!(e, Entry::Item { cmd: Some(Cmd::Chroma444), .. })).unwrap();
        assert!(matches!(item, Entry::Item { label, checked: true, enabled: true, .. } if label == "4:4:4 清晰文字（办公/代码）"));

        let full = menu(MenuKind::Full, &state(Viewer::Mac, &s, Some(&st_hevc)));
        let more = full.iter().find_map(|e| match e {
            Entry::Sub { label, items, .. } if label == "更多" => Some(items),
            _ => None,
        }).unwrap();
        assert!(matches!(&more[0], Entry::Item { cmd: None, label, .. } if label.contains("HEVC 4:4:4")));
        st_hevc.regions = true;
        let full_regions = menu(MenuKind::Full, &state(Viewer::Windows, &s, Some(&st_hevc)));
        assert!(full_regions.iter().any(|item| matches!(item, Entry::Sub { label, items, .. }
            if label == "更多" && matches!(&items[0], Entry::Item { label, .. } if label.contains("HEVC 4:4:4 局部更新")))));
        let full_h264 = menu(MenuKind::Full, &state(Viewer::Mac, &s, Some(&st_h264)));
        let more_h264 = full_h264.iter().find_map(|e| match e {
            Entry::Sub { label, items, .. } if label == "更多" => Some(items),
            _ => None,
        }).unwrap();
        assert!(matches!(&more_h264[0], Entry::Item { cmd: None, label, .. } if label.contains("H.264 4:4:4")));

        // Disabled with explanatory suffix when H.264 is selected.
        let mut h264_s = s.clone();
        h264_s.codec = CodecPref::H264;
        let q_h264 = menu(MenuKind::Quality, &state(Viewer::Windows, &h264_s, Some(&st_hevc)));
        let item_h264 = q_h264.iter().find(|e| matches!(e, Entry::Item { cmd: Some(Cmd::Chroma444), .. })).unwrap();
        assert!(matches!(
            item_h264,
            Entry::Item { label, checked: false, enabled: false, .. }
                if label == "4:4:4 清晰文字（办公/代码）（仅 H.265 支持 4:4:4）"
        ));

        // Region updates bring it in H.264 too, from a host that sends them of any codec.
        for (caps, regions, label, switch) in [
            (proto::CAP_HEVC_REGIONS | proto::CAP_REGIONS_ANY_CODEC, true, "4:4:4 清晰文字（办公/代码）", "局部更新（4K 高帧率）"),
            (proto::CAP_REGIONS_ANY_CODEC, false, "4:4:4 清晰文字（办公/代码）（仅 H.265 支持 4:4:4，开启局部更新后可用）", "局部更新（4K 高帧率）"),
            (proto::CAP_HEVC_REGIONS, true, "4:4:4 清晰文字（办公/代码）（仅 H.265 支持 4:4:4）", "局部更新（4K 高帧率）（对方的版本只支持 H.265）"),
        ] {
            let mut mac = stream(OS_MAC, 1);
            mac.caps = caps;
            let any = caps & proto::CAP_REGIONS_ANY_CODEC != 0;
            let on = any && regions;
            let h264_s = Settings { regions, ..h264_s.clone() };
            let q = menu(MenuKind::Quality, &state(Viewer::Windows, &h264_s, Some(&mac)));
            assert!(q.iter().any(|e| matches!(e, Entry::Item { label: l, checked, enabled, .. } if l == label && (*checked, *enabled) == (on, on))), "{q:?}");
            assert!(q.iter().any(|e| matches!(e, Entry::Item { label: l, checked, enabled, .. } if l == switch && (*checked, *enabled) == (on, any))), "{q:?}");
        }

        // Disabled with explanatory suffix when hevc_444_available is false.
        let mut dis = state(Viewer::Windows, &s, Some(&st_hevc));
        dis.hevc_444_available = false;
        let q_dis = menu(MenuKind::Quality, &dis);
        let item_dis = q_dis.iter().find(|e| matches!(e, Entry::Item { cmd: Some(Cmd::Chroma444), .. })).unwrap();
        assert!(matches!(
            item_dis,
            Entry::Item { label, checked: false, enabled: false, .. }
                if label == "4:4:4 清晰文字（办公/代码）（显卡不支持 4:4:4 硬件解码）"
        ));
        // Such a GPU can show it with region updates.
        let mut mac = stream(OS_MAC, 1);
        for (caps, regions, label) in [
            (proto::CAP_HEVC_REGIONS, true, "4:4:4 清晰文字（办公/代码）"),
            (proto::CAP_HEVC_REGIONS, false, "4:4:4 清晰文字（办公/代码）（显卡不支持 4:4:4 硬件解码，开启局部更新后可用）"),
            (0, true, "4:4:4 清晰文字（办公/代码）（显卡不支持 4:4:4 硬件解码）"),
        ] {
            mac.caps = caps;
            let s = Settings { regions, ..s.clone() };
            // Both viewers compose region updates (the Mac one since 2026-12-19).
            for v in [Viewer::Windows, Viewer::Mac] {
                let mut st = state(v, &s, Some(&mac));
                st.hevc_444_available = false;
                let q = menu(MenuKind::Quality, &st);
                let item = q.iter().find(|e| matches!(e, Entry::Item { cmd: Some(Cmd::Chroma444), .. })).unwrap();
                let usable = caps != 0 && regions;
                assert!(matches!(item, Entry::Item { label: l, checked, enabled, .. }
                    if l == label && *enabled == usable && *checked == usable), "{item:?}");
                let q = menu(MenuKind::Quality, &st);
                assert!(q.iter().any(|e| matches!(e, Entry::Item { cmd: Some(Cmd::Regions), enabled, .. } if *enabled == (caps != 0))));
            }
        }
        assert_eq!(Cmd::from_id(1515), Some(Cmd::Chroma444));
        assert_eq!(Cmd::Chroma444.id(), 1515);
    }

    #[test]
    fn mobile_metadata_exports() {
        let mac_combos = combos_json(OS_MAC);
        assert_eq!(mac_combos.as_array().unwrap().len(), MAC_COMBOS.len());
        assert_eq!(mac_combos[0]["label"], "强制退出应用");
        assert_eq!(mac_combos[0]["keys"], "⌘⌥Esc");

        let win_combos = combos_json(OS_WINDOWS);
        assert_eq!(win_combos.as_array().unwrap().len(), WINDOWS_COMBOS.len());
        assert_eq!(win_combos[0]["label"], "开始菜单");

        let opts = stream_options_json();
        assert_eq!(opts["resolutions"].as_array().unwrap().len(), Resolution::ALL.len());
        assert_eq!(opts["fps_choices"].as_array().unwrap().len(), FPS_CHOICES.len());
        assert_eq!(opts["qualities"].as_array().unwrap().len(), Quality::ALL.len());
        assert_eq!(opts["codecs"].as_array().unwrap().len(), CodecPref::ALL.len());
        assert_eq!(opts["appearances"].as_array().unwrap().len(), crate::config::Appearance::ALL.len());
    }
}
