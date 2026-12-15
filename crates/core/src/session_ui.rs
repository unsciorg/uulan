//! The in-session toolbar, menus, hotkeys and key combos, defined once for both viewers
//! (UI_SPEC.md). Windows (client/src/win) draws them with Win32, the Mac viewer with AppKit
//! (the Mac glue sends `to_json` of these to the Swift side). Command ids are stable: Windows
//! uses them as menu ids, the Mac viewer as NSMenuItem tags and in its events.

use crate::config::{CodecPref, Quality, Resolution, Settings, VideoTransport, FPS_CHOICES};
use crate::net::SessionInfo;
use crate::proto::{self, DisplayInfo, OS_MAC, OS_WINDOWS};
use crate::session::SUPER_SCREENS;
use serde_json::{json, Value};

/// Which viewer draws the UI: labels and shortcut texts differ a little.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Viewer {
    Windows,
    Mac,
}

impl Viewer {
    fn os(self) -> u8 {
        match self {
            Viewer::Windows => OS_WINDOWS,
            Viewer::Mac => OS_MAC,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cmd {
    /// Index into the host's display list.
    Display(usize),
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
    /// HEVC region updates on / off.
    Regions,
    SwapCtrlCmd,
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
    /// Pick folders and send them to the host (Windows: its picker does files or folders).
    SendFolder,
    /// Browse the host's files and download what is picked.
    BrowseFiles,
    /// Toggle optional 4:4:4 chroma subsampling (requires reconnect).
    Chroma444,
}

const ID_DISPLAY: u32 = 1000;
const ID_RES: u32 = 1100;
const ID_FPS: u32 = 1200;
const ID_QUALITY: u32 = 1300;
const ID_CODEC: u32 = 1400;
const ID_TRANSPORT: u32 = 1450;
const ID_SUPER_SCREEN: u32 = 1540;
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
            Cmd::SwapCtrlCmd => 1505,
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
            1505 => Cmd::SwapCtrlCmd,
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
    /// The full menu, under the 更多 button or the edge tab.
    OpenMenu,
}

/// Ctrl+Alt+Shift (⌃⌥⇧) + letter. These stay on the viewer.
pub const HOTKEYS: [(char, Action); 7] = [
    ('F', Action::Cmd(Cmd::Fullscreen)),
    ('G', Action::Cmd(Cmd::Game)),
    ('O', Action::OpenMenu),
    ('T', Action::Cmd(Cmd::Toolbar)),
    ('S', Action::Cmd(Cmd::Stats)),
    ('M', Action::Cmd(Cmd::Minimize)),
    ('Q', Action::Cmd(Cmd::Disconnect)),
];

pub fn hotkey(letter: char) -> Option<Action> {
    HOTKEYS.iter().find(|(k, _)| k.eq_ignore_ascii_case(&letter)).map(|(_, a)| *a)
}

fn hotkey_text(viewer: Viewer, k: char) -> String {
    match viewer {
        Viewer::Windows => format!("Ctrl+Alt+Shift+{k}"),
        Viewer::Mac => format!("⌃⌥⇧{k}"),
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
    /// HEVC region updates.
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
}

impl State<'_> {
    /// Ctrl⇄Command only means something between a Mac and a Windows machine.
    fn swap_applies(&self) -> bool {
        self.stream.is_some_and(|s| s.host_os != self.viewer.os())
    }

    fn swap_label(&self) -> &'static str {
        match self.viewer {
            Viewer::Windows => "Ctrl 与 Command 互换",
            Viewer::Mac => "⌘ 与 Control 互换",
        }
    }

    fn host_os(&self) -> u8 {
        self.stream.map_or(OS_MAC, |s| s.host_os)
    }

    /// The host has `cap` (before the stream is up: assumed, the menu is rebuilt once it is).
    fn can(&self, cap: u32) -> bool {
        self.stream.is_none_or(|s| s.caps & cap != 0)
    }
}

// ---- menus ----

/// The icon in front of a menu entry: each viewer maps it to its own (Windows: a Segoe Fluent /
/// MDL2 glyph, Mac: an SF Symbol). Only the full menu's top level has icons.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Display,
    Resolution,
    Fps,
    Quality,
    Codec,
    Audio,
    Clipboard,
    Privacy,
    DisplayOff,
    PrivacyImage,
    Game,
    Files,
    Keys,
    More,
    Fullscreen,
    ExitFullscreen,
    Minimize,
    Disconnect,
}

impl Icon {
    /// The name in `ui_json` (the Mac viewer maps it to an SF Symbol).
    pub fn name(self) -> &'static str {
        match self {
            Icon::Display => "display",
            Icon::Resolution => "resolution",
            Icon::Fps => "fps",
            Icon::Quality => "quality",
            Icon::Codec => "codec",
            Icon::Audio => "audio",
            Icon::Clipboard => "clipboard",
            Icon::Privacy => "privacy",
            Icon::DisplayOff => "display_off",
            Icon::PrivacyImage => "privacy_image",
            Icon::Game => "game",
            Icon::Files => "files",
            Icon::Keys => "keys",
            Icon::More => "more",
            Icon::Fullscreen => "fullscreen",
            Icon::ExitFullscreen => "exit_fullscreen",
            Icon::Minimize => "minimize",
            Icon::Disconnect => "disconnect",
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

    fn disabled(self) -> Entry {
        match self {
            Entry::Item { label, cmd, checked, keys, icon, .. } => Entry::Item { label, cmd, checked, enabled: false, keys, icon },
            e => e,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuKind {
    /// 更多 / the fullscreen floating button / hotkey O.
    Full,
    /// 画质 button.
    Quality,
    /// 按键 button.
    Keys,
    /// 文件 button.
    Files,
}

fn stream_items(st: &State, out: &mut Vec<Entry>) {
    let s = st.settings;
    if let Some(i) = st.stream {
        if i.displays.len() > 1 {
            let items = i
                .displays
                .iter()
                .enumerate()
                .map(|(k, d)| {
                    let label = format!("{}  {}×{}{}", d.name, d.width, d.height, if d.main { "（主）" } else { "" });
                    Entry::cmd(label, Cmd::Display(k), d.id == i.display_id)
                })
                .collect();
            out.push(Entry::sub("显示器", Icon::Display, items));
        }
    }
    let items = Resolution::ALL
        .iter()
        .map(|r| Entry::cmd(r.label(), Cmd::Resolution(*r), !st.resolution_overridden && s.resolution == *r))
        .collect();
    out.push(Entry::sub("分辨率", Icon::Resolution, items));
    let items = FPS_CHOICES.iter().map(|f| Entry::cmd(format!("{f} fps"), Cmd::Fps(*f), s.fps == *f)).collect();
    out.push(Entry::sub("帧率", Icon::Fps, items));
    let items = Quality::ALL
        .iter()
        .map(|q| {
            let label = if *q == Quality::Custom {
                format!("自定义（{} Mbit/s，在主窗口「设备」页修改）", s.custom_mbps)
            } else {
                q.label().to_string()
            };
            Entry::cmd(label, Cmd::Quality(*q), s.quality == *q)
        })
        .collect();
    out.push(Entry::sub("画质", Icon::Quality, items));
    let items = CodecPref::ALL
        .iter()
        .map(|c| {
            let e = Entry::cmd(c.label(), Cmd::Codec(*c), s.codec == *c);
            if *c == CodecPref::Hevc && !st.hevc_available {
                let note = match st.viewer {
                    Viewer::Windows => "（显卡不支持 HEVC 解码）",
                    Viewer::Mac => "（这台 Mac 不能硬件解码）",
                };
                Entry::cmd(format!("{}{note}", c.label()), Cmd::Codec(*c), s.codec == *c).disabled()
            } else {
                e
            }
        })
        .collect();
    out.push(Entry::sub("编码", Icon::Codec, items));
    let items = VideoTransport::ALL
        .iter()
        .map(|t| Entry::cmd(t.label(), Cmd::VideoTransport(*t), s.video_transport == *t))
        .collect();
    out.push(Entry::sub("视频传输", Icon::Codec, items));
}

fn combo_items(st: &State, out: &mut Vec<Entry>) {
    let mac_host = st.host_os() == OS_MAC;
    for (k, c) in combos(st.host_os()).iter().enumerate() {
        let keys = if mac_host && st.viewer == Viewer::Windows { mac_keys_for_windows(c.keys) } else { c.keys.to_string() };
        out.push(Entry::Item { label: c.label.into(), cmd: Some(Cmd::Combo(k)), checked: false, enabled: true, keys: Some(keys), icon: None });
    }
}

/// 文件: send (the Mac panel picks files and folders alike), browse the other side's files and
/// download some, take what is copied over there, stop what is under way.
fn file_items(st: &State) -> Vec<Entry> {
    let mut out = vec![Entry::cmd("发送文件…", Cmd::SendFiles, false)];
    if st.viewer == Viewer::Windows {
        out.push(Entry::cmd("发送文件夹…", Cmd::SendFolder, false));
    }
    out.push(Entry::cmd("从对方下载…", Cmd::BrowseFiles, false));
    if st.can(proto::CAP_FILE_PULL) {
        out.push(Entry::cmd("接收对方复制的文件", Cmd::PullFiles, false));
    }
    out.push(Entry::Separator);
    let cancel = Entry::cmd("取消所有传输", Cmd::CancelFiles, false);
    out.push(if st.transfers { cancel } else { cancel.disabled() });
    out
}

fn chroma_444_entry(st: &State) -> Entry {
    if !st.hevc_444_available {
        Entry::cmd("4:4:4 清晰文字（办公/代码）（显卡不支持 4:4:4 硬件解码）", Cmd::Chroma444, false).disabled()
    } else if st.settings.codec == CodecPref::H264 {
        Entry::cmd("4:4:4 清晰文字（办公/代码）（仅 H.265 支持 4:4:4）", Cmd::Chroma444, false).disabled()
    } else {
        Entry::cmd("4:4:4 清晰文字（办公/代码）", Cmd::Chroma444, st.settings.chroma_444)
    }
}

fn regions_entry(st: &State) -> Entry {
    const NAME: &str = "HEVC 局部更新（实验性，4K 高帧率）";
    if !st.can(proto::CAP_HEVC_REGIONS) {
        Entry::cmd(&format!("{NAME}（需要新版 Mac 被控端）"), Cmd::Regions, false).disabled()
    } else if st.settings.codec == CodecPref::H264 {
        Entry::cmd(&format!("{NAME}（仅 H.265）"), Cmd::Regions, false).disabled()
    } else {
        Entry::cmd(NAME, Cmd::Regions, st.settings.hevc_regions)
    }
}

pub fn menu(kind: MenuKind, st: &State) -> Vec<Entry> {
    let s = st.settings;
    let v = st.viewer;
    let mut out = Vec::new();
    match kind {
        MenuKind::Quality => {
            stream_items(st, &mut out);
            out.push(Entry::Separator);
            out.push(chroma_444_entry(st));
            if v == Viewer::Windows {
                out.push(regions_entry(st));
            }
            out.push(Entry::cmd("光标画进视频", Cmd::CursorInVideo, s.cursor_in_video));
            if v == Viewer::Windows {
                out.push(Entry::cmd("垂直同步", Cmd::Vsync, s.vsync));
            }
            out.push(Entry::cmd("刷新画面", Cmd::Refresh, false));
        }
        MenuKind::Files => out = file_items(st),
        MenuKind::Keys => {
            combo_items(st, &mut out);
            if st.swap_applies() {
                out.push(Entry::Separator);
                out.push(Entry::cmd(st.swap_label(), Cmd::SwapCtrlCmd, s.swap_ctrl_cmd));
            }
        }
        MenuKind::Full => {
            // Short names, hotkey text only for 全屏 (the rest are in 更多 or in the spec), so the
            // menu stays narrow; the connection details are in 更多.
            stream_items(st, &mut out);
            out.push(Entry::Separator);
            out.push(Entry::cmd("声音", Cmd::Audio, s.audio).with_icon(Icon::Audio));
            out.push(Entry::cmd("剪贴板同步", Cmd::Clipboard, s.clipboard).with_icon(Icon::Clipboard));
            if st.can(proto::CAP_PRIVACY_COVER) {
                out.push(Entry::cmd("隐私屏", Cmd::Privacy, st.privacy.cover()).with_icon(Icon::Privacy));
            }
            if st.can(proto::CAP_PRIVACY_DISPLAYS_OFF) {
                out.push(Entry::cmd("熄屏", Cmd::DisplayOff, st.privacy.dark()).with_icon(Icon::DisplayOff));
            }
            // A host that can make a virtual monitor the viewer's size (a Mac's 熄屏 only blacks
            // out the displays it has). Unknown before the stream: not offered.
            if st.stream.is_some_and(|i| i.caps & proto::CAP_SUPER_SCREEN != 0) {
                let items = SUPER_SCREENS
                    .iter()
                    .enumerate()
                    .map(|(k, (name, size))| Entry::cmd(*name, Cmd::SuperScreen(k), st.privacy.dark() && st.privacy.screen == *size))
                    .collect();
                out.push(Entry::sub("超级屏", Icon::Resolution, items));
            }
            let has_img = crate::config::has_privacy_image();
            let mut img_items = vec![Entry::cmd(
                if has_img { "更换图片…" } else { "选择图片…" },
                Cmd::PickPrivacyImage,
                false,
            )];
            img_items.push(Entry::Item {
                label: "恢复黑屏".into(),
                cmd: Some(Cmd::ClearPrivacyImage),
                checked: false,
                enabled: has_img,
                keys: None,
                icon: None,
            });
            if st.can(proto::CAP_PRIVACY_IMAGE) {
                out.push(Entry::sub("隐私屏图片", Icon::PrivacyImage, img_items));
            }
            out.push(Entry::cmd("游戏模式", Cmd::Game, st.game).with_icon(Icon::Game));
            out.push(Entry::Separator);
            out.push(Entry::sub("文件", Icon::Files, file_items(st)));
            let mut combos = Vec::new();
            combo_items(st, &mut combos);
            out.push(Entry::sub("组合键", Icon::Keys, combos));
            let mut more = Vec::new();
            if let Some(i) = st.stream {
                let codec = match (i.hevc, i.chroma_444) {
                    _ if i.regions => "HEVC 局部更新",
                    (true, true) => "HEVC 4:4:4",
                    (true, false) => "HEVC",
                    (false, true) => "H.264 4:4:4",
                    (false, false) => "H.264",
                };
                more.push(Entry::info(format!(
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
                    more.push(Entry::info(format!("解码：{d}")));
                }
                more.push(Entry::Separator);
            }
            more.push(Entry::cmd("显示统计", Cmd::Stats, s.show_stats).with_hotkey(v));
            more.push(Entry::cmd("全屏时显示悬浮按钮", Cmd::Toolbar, s.show_toolbar).with_hotkey(v));
            more.push(chroma_444_entry(st));
            more.push(Entry::cmd("光标画进视频", Cmd::CursorInVideo, s.cursor_in_video));
            if st.swap_applies() {
                more.push(Entry::cmd(st.swap_label(), Cmd::SwapCtrlCmd, s.swap_ctrl_cmd));
            }
            if v == Viewer::Windows {
                more.push(Entry::cmd("垂直同步", Cmd::Vsync, s.vsync));
            }
            more.push(Entry::cmd("刷新画面", Cmd::Refresh, false));
            out.push(Entry::sub("更多", Icon::More, more));
            out.push(Entry::Separator);
            // Last, like other remote desktops: leave fullscreen, put away, end.
            let (fs, fs_icon) =
                if st.fullscreen { ("退出全屏", Icon::ExitFullscreen) } else { ("全屏", Icon::Fullscreen) };
            out.push(Entry::cmd(fs, Cmd::Fullscreen, false).with_hotkey(v).with_icon(fs_icon));
            out.push(Entry::cmd("最小化", Cmd::Minimize, false).with_icon(Icon::Minimize));
            out.push(Entry::cmd("断开连接", Cmd::Disconnect, false).with_icon(Icon::Disconnect));
        }
    }
    out
}

// ---- toolbar ----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    /// Opens the 画质 menu.
    Quality,
    /// Opens the 按键 menu.
    Keys,
    /// Opens the 文件 menu (game mode is in the full menu and on hotkey G).
    Files,
    Audio,
    Stats,
    Fullscreen,
    /// Opens the full menu.
    More,
}

impl Tool {
    /// The command a click runs; None for the menu buttons.
    pub fn cmd(self) -> Option<Cmd> {
        match self {
            Tool::Audio => Some(Cmd::Audio),
            Tool::Stats => Some(Cmd::Stats),
            Tool::Fullscreen => Some(Cmd::Fullscreen),
            Tool::Quality | Tool::Keys | Tool::Files | Tool::More => None,
        }
    }

    pub fn menu(self) -> Option<MenuKind> {
        match self {
            Tool::Quality => Some(MenuKind::Quality),
            Tool::Keys => Some(MenuKind::Keys),
            Tool::Files => Some(MenuKind::Files),
            Tool::More => Some(MenuKind::Full),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Tool::Quality => "quality",
            Tool::Keys => "keys",
            Tool::Files => "files",
            Tool::Audio => "audio",
            Tool::Stats => "stats",
            Tool::Fullscreen => "fullscreen",
            Tool::More => "more",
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
    let s = st.settings;
    let t = |tool, label, active| ToolItem { tool, label, active };
    vec![
        t(Tool::Quality, "画质", false),
        t(Tool::Keys, "按键", false),
        t(Tool::Files, "文件", false),
        t(Tool::Audio, "声音", s.audio),
        t(Tool::Stats, "统计", s.show_stats),
        t(Tool::Fullscreen, if st.fullscreen { "退出全屏" } else { "全屏" }, st.fullscreen),
        t(Tool::More, "更多", false),
    ]
}

// ---- display tabs ----

/// Quick display switch: one tab per display of the host, in the title bar (right after the
/// host name, the status text follows them) and at the start of the fullscreen edge panel.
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

// ---- applying commands ----

/// The settings part of a command. Returns Some(reconnect) when the command is a setting,
/// None for the others (fullscreen, game, combos, refresh, minimize, disconnect, display).
pub fn apply(cmd: Cmd, s: &mut Settings, game: bool) -> Option<bool> {
    Some(match cmd {
        Cmd::Resolution(r) => {
            s.resolution = r;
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
            if s.chroma_444 {
                s.hevc_regions = false;
            }
            true
        }
        Cmd::Regions => {
            s.hevc_regions = !s.hevc_regions;
            if s.hevc_regions {
                s.chroma_444 = false;
            }
            true
        }
        Cmd::SwapCtrlCmd => {
            s.swap_ctrl_cmd = !s.swap_ctrl_cmd;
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
        Cmd::Toolbar => {
            s.show_toolbar = !s.show_toolbar;
            false
        }
        _ => return None,
    })
}

// ---- JSON for the Mac viewer ----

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

/// Resolution, FPS, quality, codec and appearance metadata exported for mobile viewers.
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

/// Everything the Mac viewer draws: menus, toolbar, combos (with scancodes), local settings.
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
            "keys": entries_json(&menu(MenuKind::Keys, st)),
            "files": entries_json(&menu(MenuKind::Files, st)),
        },
        "toolbar": tools,
        "displays": display_tabs(st)
            .iter()
            .map(|t| json!({ "label": t.label, "short": t.short, "tip": t.tip, "id": t.cmd.id(), "current": t.current }))
            .collect::<Vec<_>>(),
        "combos": combos(st.host_os()).iter().map(|c| c.scancodes.to_vec()).collect::<Vec<_>>(),
        "show_stats": s.show_stats,
        "show_toolbar": s.show_toolbar,
        "edge_pos": s.edge_pos,
        "swap_ctrl_cmd": s.swap_ctrl_cmd && st.swap_applies(),
    })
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
        }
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
        for k in [MenuKind::Full, MenuKind::Quality, MenuKind::Keys, MenuKind::Files] {
            ids(&menu(k, &state(Viewer::Mac, &s, Some(&st))), &mut all);
            ids(&menu(k, &state(Viewer::Windows, &s, Some(&st))), &mut all);
        }
        assert!(all.len() > 40);
        for id in all {
            assert_eq!(Cmd::from_id(id).map(Cmd::id), Some(id), "id {id}");
        }
        assert_eq!(Cmd::from_id(999), None);
        assert_eq!(Cmd::from_id(1599), None);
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
        // A host without a privacy screen (a future platform) gets none of it.
        let bare = Stream { caps: 0, ..win.clone() };
        assert!(!has(&bare, Cmd::Privacy) && !has(&bare, Cmd::DisplayOff) && !has(&bare, Cmd::SuperScreen(0)));
        assert!(!has(&bare, Cmd::PullFiles) && !has(&bare, Cmd::PickPrivacyImage));
    }

    #[test]
    fn combos_follow_the_host() {
        let s = Settings::default();
        let (mac, win) = (stream(OS_MAC, 1), stream(OS_WINDOWS, 1));
        let keys = |v, st| menu(MenuKind::Keys, &state(v, &s, Some(st)));
        let first = |es: Vec<Entry>| match &es[0] {
            Entry::Item { label, keys, .. } => (label.clone(), keys.clone().unwrap()),
            _ => panic!(),
        };
        assert_eq!(first(keys(Viewer::Windows, &mac)), ("强制退出应用".into(), "Cmd+Option+Esc".into()));
        assert_eq!(first(keys(Viewer::Mac, &mac)), ("强制退出应用".into(), "⌘⌥Esc".into()));
        assert_eq!(first(keys(Viewer::Mac, &win)), ("开始菜单".into(), "Win".into()));
        // Mac -> Mac: nothing to swap.
        assert!(!keys(Viewer::Mac, &mac).iter().any(|e| matches!(e, Entry::Item { cmd: Some(Cmd::SwapCtrlCmd), .. })));
        assert!(keys(Viewer::Windows, &mac).iter().any(|e| matches!(e, Entry::Item { cmd: Some(Cmd::SwapCtrlCmd), .. })));
    }

    #[test]
    fn full_menu_shape() {
        let s = Settings::default();
        let st = stream(OS_WINDOWS, 1);
        let m = menu(MenuKind::Full, &state(Viewer::Mac, &s, Some(&st)));
        fn labels<'a>(m: &'a [Entry], out: &mut Vec<&'a str>) {
            for e in m {
                match e {
                    Entry::Item { label, .. } => out.push(label),
                    Entry::Sub { label, items, .. } => {
                        out.push(label);
                        labels(items, out);
                    }
                    Entry::Separator => {}
                }
            }
        }
        let mut all = Vec::new();
        labels(&m, &mut all);
        assert!(all.contains(&"超级屏") && all.contains(&"3840 × 2160（4K）"));
        // One display: no 显示器 submenu; no 垂直同步 on the Mac.
        assert!(!all.contains(&"显示器"));
        assert!(!all.contains(&"垂直同步"));
        assert!(all.contains(&"⌘ 与 Control 互换"));
        let fs = m.iter().find(|e| matches!(e, Entry::Item { cmd: Some(Cmd::Fullscreen), .. })).unwrap();
        assert!(matches!(fs, Entry::Item { keys: Some(k), label, .. } if k == "⌃⌥⇧F" && label == "全屏"));
        let two = stream(OS_MAC, 2);
        let mut fst = state(Viewer::Windows, &s, Some(&two));
        fst.fullscreen = true;
        let w = menu(MenuKind::Full, &fst);
        assert!(matches!(&w[0], Entry::Sub { label, items, icon: Some(Icon::Display) } if label == "显示器" && items.len() == 2));
        assert!(!w.iter().any(|e| matches!(e, Entry::Sub { label, .. } if label == "超级屏")), "Windows hosts only");
        // It ends with 退出全屏, 最小化, 断开连接.
        let tail: Vec<_> = w[w.len() - 3..]
            .iter()
            .map(|e| match e {
                Entry::Item { label, .. } => label.as_str(),
                _ => "",
            })
            .collect();
        assert_eq!(tail, ["退出全屏", "最小化", "断开连接"]);
        // Hotkey text only on 全屏 at the top level, and an icon on every top-level entry.
        let top_keys: Vec<_> = w.iter().filter_map(|e| match e {
            Entry::Item { keys: Some(k), label, .. } => Some((label.as_str(), k.as_str())),
            _ => None,
        }).collect();
        assert_eq!(top_keys, [("退出全屏", "Ctrl+Alt+Shift+F")]);
        assert!(w.iter().all(|e| match e {
            Entry::Item { icon, .. } | Entry::Sub { icon, .. } => icon.is_some(),
            Entry::Separator => true,
        }));
        // The connection details are the first lines of 更多.
        let more = w.iter().find_map(|e| match e {
            Entry::Sub { label, items, .. } if label == "更多" => Some(items),
            _ => None,
        }).unwrap();
        assert!(matches!(&more[0], Entry::Item { cmd: None, label, .. } if label.starts_with("pc  2560×1440 @120")));
    }

    #[test]
    fn file_menu() {
        let s = Settings::default();
        let st = stream(OS_WINDOWS, 1);
        let files = |st: &State| -> Vec<(String, bool)> {
            let m = menu(MenuKind::Full, st);
            let items = m
                .iter()
                .find_map(|e| match e {
                    Entry::Sub { label, items, .. } if label == "文件" => Some(items.clone()),
                    _ => None,
                })
                .unwrap();
            items
                .into_iter()
                .filter_map(|e| match e {
                    Entry::Item { label, enabled, .. } => Some((label, enabled)),
                    _ => None,
                })
                .collect()
        };
        let mut w = state(Viewer::Windows, &s, Some(&st));
        let names: Vec<_> = files(&w).into_iter().map(|(l, _)| l).collect();
        assert_eq!(names, ["发送文件…", "发送文件夹…", "从对方下载…", "接收对方复制的文件", "取消所有传输"]);
        assert_eq!(files(&w)[4].1, false);
        w.transfers = true;
        assert_eq!(files(&w)[4].1, true);
        let m = state(Viewer::Mac, &s, Some(&st));
        let names: Vec<_> = files(&m).into_iter().map(|(l, _)| l).collect();
        assert_eq!(names, ["发送文件…", "从对方下载…", "接收对方复制的文件", "取消所有传输"]);
        assert_eq!(Cmd::from_id(Cmd::BrowseFiles.id()), Some(Cmd::BrowseFiles));
    }

    #[test]
    fn apply_says_when_to_reconnect() {
        let mut s = Settings::default();
        assert_eq!(apply(Cmd::Fps(60), &mut s, false), Some(true));
        assert_eq!(s.fps, 60);
        assert_eq!(apply(Cmd::Stats, &mut s, false), Some(false));
        assert_eq!(apply(Cmd::CursorInVideo, &mut s, true), Some(false));
        assert_eq!(apply(Cmd::CursorInVideo, &mut s, false), Some(true));
        assert_eq!(apply(Cmd::Chroma444, &mut s, false), Some(true));
        assert!(s.chroma_444);
        assert_eq!(apply(Cmd::Chroma444, &mut s, true), Some(true));
        assert!(!s.chroma_444);
        assert_eq!(apply(Cmd::Fullscreen, &mut s, false), None);
        assert_eq!(hotkey('o'), Some(Action::OpenMenu));
        assert_eq!(Cmd::Game.hotkey(), Some('G'));
    }

    #[test]
    fn toolbar_matches_spec() {
        let s = Settings::default();
        let mut st = state(Viewer::Mac, &s, None);
        let names: Vec<_> = toolbar(&st).iter().map(|t| t.label).collect();
        assert_eq!(names, ["画质", "按键", "文件", "声音", "统计", "全屏", "更多"]);
        let files = toolbar(&st)[2];
        assert_eq!((files.tool.menu(), files.tool.cmd()), (Some(MenuKind::Files), None));
        assert_eq!(entries_json(&menu(MenuKind::Files, &st)), entries_json(&file_items(&st)));
        st.fullscreen = true;
        let names: Vec<_> = toolbar(&st).iter().map(|t| t.label).collect();
        assert_eq!(names[5], "退出全屏");
        let j = ui_json(&st);
        assert!(j.get("panel").is_none());
        assert_eq!(j["menus"]["files"].as_array().unwrap().len(), file_items(&st).len());
        assert_eq!(j["toolbar"][2]["tool"], "files");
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

        // Enabled and checked in both Quality and Full->More when hevc_444_available is true.
        let q = menu(MenuKind::Quality, &state(Viewer::Windows, &s, Some(&st_hevc)));
        let item = q.iter().find(|e| matches!(e, Entry::Item { cmd: Some(Cmd::Chroma444), .. })).unwrap();
        assert!(matches!(item, Entry::Item { label, checked: true, enabled: true, .. } if label == "4:4:4 清晰文字（办公/代码）"));

        let full = menu(MenuKind::Full, &state(Viewer::Mac, &s, Some(&st_hevc)));
        let more = full.iter().find_map(|e| match e {
            Entry::Sub { label, items, .. } if label == "更多" => Some(items),
            _ => None,
        }).unwrap();
        assert!(matches!(&more[0], Entry::Item { cmd: None, label, .. } if label.contains("HEVC 4:4:4")));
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
