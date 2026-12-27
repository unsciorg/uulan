//! What the launcher (or the command line) hands to a viewer session, and what it gets back.

use crate::config::Settings;
use crate::net::Params;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::{Arc, Mutex};

#[derive(Clone)]
pub struct SessionRequest {
    pub addr: String,
    pub port: u16,
    pub password: String,
    /// 0 = the host's main display.
    pub display_id: u32,
    /// Native pixel size of the chosen display if known (discovery), for the bitrate estimate.
    pub native: Option<(u32, u32)>,
    /// The host's OS_MAC / OS_WINDOWS if known (discovery): region updates only come from a Mac.
    pub host_os: Option<u8>,
    pub settings: Settings,
    pub hevc_available: bool,
    /// Command-line overrides; cleared as soon as the user picks a preset in the session menu.
    pub size_override: Option<(u16, u16)>,
    pub bitrate_override: Option<u32>,
    /// The screen the session window opens on (net::Params::screen), filled in by the platform.
    pub screen: Option<(u16, u16, u16)>,
    /// Be the host's second screen (`second_screen`), under this device's name, instead of
    /// controlling it.
    pub second_screen: Option<String>,
}

/// T_SECURE_DESKTOP: what the viewer shows while the host can't capture its lock screen.
pub const SECURE_DESKTOP_NOTICE: &str =
    "对方电脑锁屏了或弹出了 UAC 授权窗口，要在对方电脑上安装 uulan 系统服务才能看到和操作";

/// T_INPUT_BLOCKED: what the viewer shows while the host's input can't reach `app`.
pub fn input_blocked_notice(app: &str) -> String {
    format!(
        "对方电脑前台是以管理员身份运行的「{app}」，Windows 拦下了远程的鼠标键盘；\
         要在对方电脑上安装 uulan 系统服务（或以管理员身份运行 uulan）才能操作它"
    )
}

/// HelloAck status 3 from a host too old to say why (newer hosts send the reason after the status).
pub const OLD_HOST_START_FAILED: &str = "被控端没能开始抓屏和编码。它的 uulan 版本较旧，没有说明原因；\
     常见原因：Mac 没给 uulan「屏幕录制」权限，或显示器在睡眠；Windows 电脑没有可用的显卡硬件编码器（没装显卡驱动、虚拟机）。\
     把被控端更新到最新版，就能在这里看到具体原因";

/// A refused HelloAck in words: the host's own reason when it sent one (after the status byte),
/// else what the status means.
pub fn hello_refused(status: u8, reason: &[u8]) -> String {
    let reason = String::from_utf8_lossy(reason).trim().to_string();
    if !reason.is_empty() {
        return reason;
    }
    match status {
        1 => "密码不对：请输入对方 uulan「本机」页（或菜单栏 / 托盘图标）里显示的密码".into(),
        2 => "两边的 uulan 版本不一致，连不上：请把两台设备上的 uulan 都更新到最新版".into(),
        4 => SECURE_DESKTOP_NOTICE.into(),
        _ => OLD_HOST_START_FAILED.into(),
    }
}

/// The TCP connect to `addr` failed.
pub fn connect_failed(addr: std::net::SocketAddr, e: &std::io::Error) -> String {
    use std::io::ErrorKind::*;
    // macOS / iOS: without the 本地网络 (Local Network) permission, connecting to a LAN address
    // fails as if the host were unreachable.
    let local_network = if cfg!(any(target_os = "macos", target_os = "ios")) {
        "；这台设备是苹果系统的话，还要在 系统设置 › 隐私与安全性 › 本地网络 里允许 uulan"
    } else {
        ""
    };
    match e.kind() {
        TimedOut => format!(
            "连接 {addr} 超时：对方电脑没开机、不在同一个局域网，或被防火墙挡住了\
             （Windows 第一次打开 uulan 时，防火墙弹窗要允许它访问「专用网络」）"
        ),
        ConnectionRefused => format!(
            "{addr} 拒绝了连接：那台电脑开着，但没有运行 uulan 或没打开「允许被控」，或者端口不是 {}",
            addr.port()
        ),
        HostUnreachable | NetworkUnreachable => {
            format!("连不上 {addr}：网络不通。确认两台设备在同一个局域网、地址没写错{local_network}")
        }
        PermissionDenied => format!("连不上 {addr}：系统不允许 uulan 访问这个网络{local_network}"),
        AddrNotAvailable => format!("{addr} 不是能连接的地址，请检查 IP"),
        _ => format!("无法连接 {addr}：{e}"),
    }
}

/// The host's name or address didn't resolve to an IPv4 address.
pub fn host_not_found(host: &str) -> String {
    format!("找不到「{host}」：地址写错了，或这个名字在局域网里解析不出来，试试直接填对方的 IPv4 地址")
}

/// The control connection broke mid-session (without a T_BYE / T_HOST_ERROR first).
pub fn connection_broke(e: &std::io::Error) -> String {
    use std::io::ErrorKind::*;
    match e.kind() {
        UnexpectedEof => "被控端关闭了连接（对方退出了 uulan、关掉了「允许被控」，或那台电脑睡眠 / 关机了）".into(),
        ConnectionReset | ConnectionAborted => "连接被重置：对方的 uulan 退出了，或网络中断了".into(),
        TimedOut | HostUnreachable | NetworkUnreachable => "和被控端失去联系：网络断了，或对方电脑睡眠 / 断网了".into(),
        _ => format!("和被控端的连接断了：{e}"),
    }
}

/// Why the host closed the session (T_BYE).
pub fn bye_message(code: u8) -> &'static str {
    match code {
        crate::proto::BYE_REPLACED => "另一台设备连接了被控端，本会话已被顶替",
        crate::proto::BYE_CLOSED_ON_HOST => "被控端那边断开了连接",
        _ => "被控端结束了会话",
    }
}

/// The viewer's side of the host's privacy screen (T_PRIVACY): what it asked for and what the host
/// last said, and what to tell the user about each answer. Shared by every viewer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Privacy {
    /// The mode last asked for (PRIVACY_MODE_*).
    pub asked: u8,
    /// The host's last state (PRIVACY_*).
    pub state: u8,
    /// Falling back from 熄屏 to 隐私屏 for an older host (so the note lands on PRIVACY_ON and
    /// isn't overwritten 2 ms later).
    fallback: bool,
    /// 超级屏: the size (width, height, scale %) asked for the virtual monitor the host's windows
    /// gather on while its displays are dark (OWN_SCREEN: this viewer's). None: plain 熄屏.
    pub screen: Option<Screen>,
}

/// A virtual monitor: pixels, scale in percent.
pub type Screen = (u16, u16, u16);

/// The sizes 超级屏 offers (`super_screens`: those for a host). The first: this viewer's screen, its
/// pixels and, on a Mac host, its scale. The big ones twice, the same pixels both times:
/// at 100 % (the most room for windows) and as HiDPI (200 %: text twice the size). 1440 lines of
/// 2560 or 3440 would leave a HiDPI desktop too small to be of use.
pub const SUPER_SCREENS: [(&str, Screen); 7] = [
    ("和本机屏幕一样（最清晰）", crate::proto::OWN_SCREEN),
    ("2560 × 1440", (2560, 1440, 100)),
    ("3440 × 1440（21:9 超宽）", (3440, 1440, 100)),
    ("3840 × 2160（4K）", (3840, 2160, 100)),
    ("3840 × 2160（4K）HiDPI", (3840, 2160, 200)),
    ("5120 × 1440（32:9 超宽）", (5120, 1440, 100)),
    ("5120 × 1440（32:9 超宽）HiDPI", (5120, 1440, 200)),
];

/// Those of SUPER_SCREENS a host with this OS is offered, with their index there. Windows picks the
/// scale itself (and keeps what its user changes it to), so there is no HiDPI one to choose.
pub fn super_screens(host_os: u8) -> impl Iterator<Item = (usize, &'static str, Screen)> {
    let windows = host_os == crate::proto::OS_WINDOWS;
    SUPER_SCREENS.iter().enumerate().map(|(k, (name, size))| (k, *name, *size)).filter(move |(_, _, size)| !windows || size.2 <= 100)
}

impl Privacy {
    /// The black cover is on (隐私屏 ticked).
    pub fn cover(&self) -> bool {
        self.state == crate::proto::PRIVACY_ON
    }

    /// The displays are dark (熄屏 ticked).
    pub fn dark(&self) -> bool {
        self.state == crate::proto::PRIVACY_DISPLAYS_OFF
    }

    /// Records a mode sent directly (e.g. from mobile-ffi) so the next answer is matched to it.
    pub fn ask(&mut self, mode: u8) {
        self.asked = mode;
        self.fallback = false;
        self.screen = None;
    }

    /// The menu item for `mode` (PRIVACY_MODE_COVER / _DISPLAYS_OFF) was picked: the mode to send
    /// (off when that one is on, else that one), and what to show until the host answers.
    pub fn toggle(&mut self, mode: u8) -> (u8, &'static str) {
        use crate::proto::*;
        let on = if mode == PRIVACY_MODE_DISPLAYS_OFF { self.dark() } else { self.cover() };
        self.asked = if on { PRIVACY_MODE_OFF } else { mode };
        self.fallback = false;
        self.screen = None;
        let note = match self.asked {
            PRIVACY_MODE_OFF if mode == PRIVACY_MODE_DISPLAYS_OFF => "正在恢复对方的显示器…",
            PRIVACY_MODE_OFF => "正在关闭隐私屏…",
            PRIVACY_MODE_DISPLAYS_OFF => "正在关闭对方的显示器（熄屏要几秒）…",
            _ => "正在开启隐私屏…",
        };
        (self.asked, note)
    }

    /// 超级屏 at `screen` was picked: the host's windows gather on one virtual monitor of that size
    /// (熄屏 with a size), also when its displays are dark already. Picking the one that is on
    /// ends it. The mode to send (with `self.screen`), and what to show until the host answers.
    pub fn super_screen(&mut self, screen: Screen) -> (u8, &'static str) {
        use crate::proto::*;
        if self.dark() && self.screen == Some(screen) {
            return self.toggle(PRIVACY_MODE_DISPLAYS_OFF);
        }
        self.asked = PRIVACY_MODE_DISPLAYS_OFF;
        self.fallback = false;
        self.screen = Some(screen);
        (self.asked, "正在切换到超级屏（要几秒）…")
    }

    /// The mode to ask for again after an in-place reconnect, if any. (A host that leaves it on
    /// meanwhile, `net::Params::resume_privacy`, changes nothing then.)
    pub fn reapply(&self) -> Option<u8> {
        use crate::proto::*;
        match self.state {
            PRIVACY_ON => Some(PRIVACY_MODE_COVER),
            PRIVACY_DISPLAYS_OFF => Some(PRIVACY_MODE_DISPLAYS_OFF),
            _ => None,
        }
    }

    /// The host said `state`: what to tell the user (if anything), and a mode to send right away
    /// (a host too old for 熄屏 took it as off: ask for the black cover instead). `why`: the host's
    /// reason for the cover instead of dark displays (empty from hosts before 2026-12-20).
    pub fn on_state(&mut self, state: u8, why: &str) -> (Option<String>, Option<u8>) {
        use crate::proto::*;
        let was = std::mem::replace(&mut self.state, state);
        let asked = std::mem::replace(&mut self.asked, PRIVACY_MODE_OFF);
        let fallback = std::mem::take(&mut self.fallback);
        let note = match state {
            PRIVACY_OFF if asked == PRIVACY_MODE_DISPLAYS_OFF => {
                self.asked = PRIVACY_MODE_COVER;
                self.fallback = true;
                return (None, Some(PRIVACY_MODE_COVER));
            }
            PRIVACY_ON if fallback => {
                "对方的 uulan 版本较旧，不支持熄屏，已改用隐私屏：对方的显示器盖住了"
            }
            PRIVACY_ON if asked == PRIVACY_MODE_DISPLAYS_OFF => {
                let what = if self.screen.take().is_some() { "开不了超级屏" } else { "没法熄屏" };
                let why = if why.is_empty() { "Windows 要装 uulan 系统服务和虚拟显示器驱动" } else { why };
                return (Some(format!("对方电脑{what}（{why}），已改用隐私屏：对方的显示器盖住了")), None);
            }
            PRIVACY_ON if was != PRIVACY_ON => "隐私屏已开启：对方的显示器盖住了，看不到这边的操作",
            PRIVACY_DISPLAYS_OFF if asked == PRIVACY_MODE_DISPLAYS_OFF && self.screen.is_some() => {
                "超级屏已开启：对方的窗口都集中到这一块屏幕上，对方的显示器不出画面"
            }
            PRIVACY_DISPLAYS_OFF if was != PRIVACY_DISPLAYS_OFF => "已熄屏：对方的显示器不出画面了，操作照常",
            PRIVACY_OFF if was == PRIVACY_DISPLAYS_OFF => "已恢复对方的显示器",
            PRIVACY_OFF if was == PRIVACY_ON => "隐私屏已关闭",
            PRIVACY_UNSUPPORTED => "对方的系统不支持隐私屏",
            PRIVACY_OFF_AT_HOST if was == PRIVACY_DISPLAYS_OFF => "对方电脑前的人按快捷键恢复了显示器（熄屏已关闭）",
            PRIVACY_OFF_AT_HOST => "对方电脑前的人按快捷键关掉了隐私屏",
            _ => return (None, None),
        };
        (Some(note.into()), None)
    }
}

impl SessionRequest {
    /// Asks the host for its display sizes if the launcher didn't know them, so that
    /// "native"/4K picks the right codec and bitrate.
    pub fn resolve_native(&mut self) {
        if self.native.is_some() {
            return;
        }
        if let Some(f) = crate::discovery::probe(&self.addr, self.port, std::time::Duration::from_millis(500)) {
            let d = f.displays.iter().find(|d| d.id == self.display_id).or_else(|| f.displays.iter().find(|d| d.main));
            self.native = d.map(|d| (d.width as u32, d.height as u32));
            self.host_os = Some(f.os);
        }
    }

    /// Region updates asked for, of a host that sends them.
    pub fn regions(&self) -> bool {
        self.settings.for_host(self.host_os).composes_regions()
    }

    /// A second screen: the monitor this device asks for, streamed whole and with the pointer in it
    /// (the main computer's mouse moves it), and nothing that isn't a screen's: no sound (it goes on
    /// where it was), no clipboard.
    fn second_screen_params(&self, name: &str) -> Params {
        let mut s = self.settings.for_host(self.host_os);
        s.max_resolution = crate::config::Resolution::Native;
        (s.audio, s.clipboard, s.cursor_in_video) = (false, false, true);
        let own = self.screen.unwrap_or((1920, 1080, 100));
        let monitor = crate::second_screen::monitor(own, s.second_screen_text, self.host_os.unwrap_or(crate::proto::OS_MAC));
        // The monitor may have more pixels than this screen (`second_screen::monitor`): no more
        // than the screen's are sent.
        let mut p = s.to_params(&self.password, 0, Some((own.0 as u32, own.1 as u32)), self.hevc_available);
        if s.codec == crate::config::CodecPref::Auto {
            p.hevc |= self.hevc_available && monitor.0.max(monitor.1) as u32 > crate::config::H264_MAX_SIDE;
        }
        p.screen = Some(monitor);
        p.viewport = Some((own.0, own.1));
        p.second_screen = Some(crate::net::ScreenDevice { name: name.to_string(), id: crate::device::id().to_string() });
        p
    }

    pub fn params(&self, game_mode: bool) -> Params {
        if let Some(name) = &self.second_screen {
            return self.second_screen_params(name);
        }
        let s = self.settings.for_host(self.host_os);
        let mut p = s.to_params(&self.password, self.display_id, self.native, self.hevc_available);
        if let Some((w, h)) = self.size_override {
            p.width = w;
            p.height = h;
            p.hevc = s.use_hevc((w as u32, h as u32), self.hevc_available);
            p.chroma_444 = s.chroma_444_with(p.hevc);
        }
        if let Some(b) = self.bitrate_override {
            p.bitrate_kbps = b;
        }
        // The host may make a virtual display of this screen's size (熄屏, 超级屏, no monitor of its
        // own): "automatic" is the codec that carries it.
        if s.codec == crate::config::CodecPref::Auto && self.size_override.is_none() {
            let side = self.screen.map_or(0, |(w, h, _)| w.max(h) as u32);
            p.hevc |= self.hevc_available && side > crate::config::H264_MAX_SIDE;
        }
        p.screen = self.screen;
        // Game mode moves the Mac pointer relatively; without a local cursor the user
        // would not see it, so draw it into the video.
        p.cursor_in_video |= game_mode;
        p
    }
}

pub struct SessionEnd {
    /// Settings as changed from the in-session menu (to be saved).
    pub settings: Settings,
    pub display_id: u32,
    /// Host name reported by the host, if we got that far.
    pub host_name: Option<String>,
    /// The host's device id (HelloAck; "" from a host older than it), if we got that far.
    pub host_id: Option<String>,
    /// Display list reported by the host.
    pub displays: Vec<crate::proto::DisplayInfo>,
    /// OS_MAC / OS_WINDOWS reported by the host.
    pub host_os: Option<u8>,
    pub error: Option<String>,
}

/// Shared between a running session and the launcher.
#[derive(Clone, Default)]
pub struct SessionCtl {
    /// Set by the launcher to end the session.
    pub stop: Arc<AtomicBool>,
    /// Set by the session once the first connection succeeded.
    pub connected: Arc<AtomicBool>,
    /// Host OS reported by HelloAck (OS_MAC / OS_WINDOWS), once connected.
    pub host_os: Arc<Mutex<Option<u8>>>,
    /// Bumped when the viewer's privacy-screen image changes while a session is running.
    pub privacy_image_rev: Arc<AtomicU64>,
    /// One-line live status for the launcher (non-Windows viewer).
    pub status: Arc<Mutex<String>>,
    /// Wakes the launcher's UI.
    pub notify: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Called when a session writes settings mid-session (`before`, `after`) so the launcher keeps
    /// its in-memory config and that session's diff baseline in sync.
    pub settings_saved: Option<Arc<dyn Fn(&Settings, &Settings) + Send + Sync>>,
    /// Called when another of the host's displays was picked and is shown (its id): the next
    /// session with this host starts on it.
    pub display_picked: Option<Arc<dyn Fn(u32) + Send + Sync>>,
}

impl SessionCtl {
    pub fn notify(&self) {
        if let Some(n) = &self.notify {
            n();
        }
    }

    pub fn notify_settings_saved(&self, before: &Settings, after: &Settings) {
        if let Some(f) = &self.settings_saved {
            f(before, after);
        }
    }

    pub fn notify_display_picked(&self, id: u32) {
        if let Some(f) = &self.display_picked {
            f(id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Error, ErrorKind};

    #[test]
    fn refused_hello_uses_the_hosts_reason() {
        assert_eq!(hello_refused(3, "对方电脑没有可用的硬件视频编码器".as_bytes()), "对方电脑没有可用的硬件视频编码器");
        // Older hosts send the status alone.
        assert!(hello_refused(1, b"").starts_with("密码不对"));
        assert!(hello_refused(2, b"  ").contains("版本不一致"));
        assert_eq!(hello_refused(4, b""), SECURE_DESKTOP_NOTICE);
        assert_eq!(hello_refused(3, b""), OLD_HOST_START_FAILED);
        assert_eq!(hello_refused(9, b""), OLD_HOST_START_FAILED);
    }

    #[test]
    fn privacy_answers() {
        use crate::proto::*;
        let mut p = Privacy::default();
        assert_eq!(p.toggle(PRIVACY_MODE_DISPLAYS_OFF).0, PRIVACY_MODE_DISPLAYS_OFF);
        // A host too old for 熄屏 takes it as off: ask for the cover instead, and explain once
        // the cover comes up (so the fallback note isn't overwritten 2 ms later).
        let (note, resend) = p.on_state(PRIVACY_OFF, "");
        assert_eq!(note, None);
        assert_eq!(resend, Some(PRIVACY_MODE_COVER));
        assert!(p.on_state(PRIVACY_ON, "").0.unwrap().contains("不支持熄屏"));
        assert!(p.cover() && !p.dark());
        assert_eq!(p.reapply(), Some(PRIVACY_MODE_COVER));
        // A host that can't turn its displays off covers them instead.
        p = Privacy::default();
        p.toggle(PRIVACY_MODE_DISPLAYS_OFF);
        assert!(p.on_state(PRIVACY_ON, "").0.unwrap().contains("没法熄屏（Windows 要装"));
        // It says why, unless it is an older one.
        p = Privacy::default();
        p.toggle(PRIVACY_MODE_DISPLAYS_OFF);
        let note = p.on_state(PRIVACY_ON, "虚拟显示器驱动没有装上").0.unwrap();
        assert_eq!(note, "对方电脑没法熄屏（虚拟显示器驱动没有装上），已改用隐私屏：对方的显示器盖住了");
        // From cover to dark, and the person at the host turning it off.
        assert_eq!(p.toggle(PRIVACY_MODE_DISPLAYS_OFF).0, PRIVACY_MODE_DISPLAYS_OFF);
        assert!(p.on_state(PRIVACY_DISPLAYS_OFF, "").0.unwrap().starts_with("已熄屏"));
        assert_eq!(p.reapply(), Some(PRIVACY_MODE_DISPLAYS_OFF));
        assert_eq!(p.toggle(PRIVACY_MODE_DISPLAYS_OFF).0, PRIVACY_MODE_OFF);
        p.toggle(PRIVACY_MODE_COVER);
        assert!(p.on_state(PRIVACY_OFF_AT_HOST, "").0.unwrap().contains("快捷键"));
        assert_eq!(p.reapply(), None);
        assert_eq!(p.toggle(PRIVACY_MODE_COVER).0, PRIVACY_MODE_COVER);
    }

    #[test]
    fn automatic_codec_carries_this_screens_size() {
        let hevc = |native, screen, available| {
            let req = SessionRequest {
                addr: String::new(),
                port: 0,
                password: String::new(),
                display_id: 0,
                native: Some(native),
                hevc_available: available,
                settings: Default::default(),
                size_override: None,
                bitrate_override: None,
                host_os: Some(crate::proto::OS_WINDOWS),
                screen,
                second_screen: None,
            };
            req.params(false).hevc
        };
        // A 2K host: H.264, unless a virtual monitor of this screen's size would not fit it.
        let qhd = (2560, 1440);
        assert!(!hevc(qhd, Some((3840, 2160, 150)), true));
        assert!(hevc(qhd, Some((4608, 2592, 200)), true));
        assert!(!hevc(qhd, Some((4608, 2592, 200)), false));
        assert!(hevc((3840, 2160), None, true));
    }

    #[test]
    fn a_second_screen_asks_for_a_screen_only() {
        let mut req = SessionRequest {
            addr: String::new(),
            port: 0,
            password: "pw".into(),
            display_id: 5,
            native: Some((3840, 2160)),
            hevc_available: true,
            settings: Settings { max_resolution: crate::config::Resolution::R1080, ..Default::default() },
            size_override: None,
            bitrate_override: None,
            host_os: Some(crate::proto::OS_MAC),
            screen: Some((2360, 1640, 200)),
            second_screen: Some("iPad".into()),
        };
        let p = req.params(true);
        assert_eq!((p.width, p.height, p.display_id), (0, 0, 0), "the whole of its own display");
        assert_eq!(p.screen, Some((2360, 1640, 200)));
        assert!(p.cursor_in_video && !p.audio && !p.clipboard);
        assert_eq!(p.second_screen.map(|d| d.name).as_deref(), Some("iPad"));
        assert_eq!(p.bitrate_kbps, Settings::default().bitrate_kbps((2360, 1640)));
        // It controls it otherwise, as ever.
        req.second_screen = None;
        let p = req.params(false);
        assert_eq!((p.display_id, p.second_screen), (5, None));
        assert!(p.audio && p.clipboard);
    }

    #[test]
    fn hidpi_super_screens_are_for_mac_hosts() {
        use crate::proto::*;
        assert_eq!(super_screens(OS_MAC).count(), SUPER_SCREENS.len());
        let windows: Vec<_> = super_screens(OS_WINDOWS).collect();
        assert_eq!(windows.iter().map(|s| s.0).collect::<Vec<_>>(), [0, 1, 2, 3, 5]);
        assert!(windows.iter().all(|s| !s.1.contains("HiDPI") && SUPER_SCREENS[s.0] == (s.1, s.2)));
    }

    #[test]
    fn super_screen_is_dark_with_a_size() {
        use crate::proto::*;
        let (own, wide, uhd, uhd_2x) = (SUPER_SCREENS[0].1, SUPER_SCREENS[2].1, SUPER_SCREENS[3].1, SUPER_SCREENS[4].1);
        let mut p = Privacy::default();
        assert_eq!(p.super_screen(wide).0, PRIVACY_MODE_DISPLAYS_OFF);
        assert!(p.on_state(PRIVACY_DISPLAYS_OFF, "").0.unwrap().contains("超级屏已开启"));
        assert_eq!((p.reapply(), p.screen), (Some(PRIVACY_MODE_DISPLAYS_OFF), Some(wide)));
        // Another size while it is on; the same one again turns it off.
        assert_eq!(p.super_screen(own).0, PRIVACY_MODE_DISPLAYS_OFF);
        assert!(p.on_state(PRIVACY_DISPLAYS_OFF, "").0.unwrap().contains("超级屏已开启"));
        // (The same pixels as HiDPI are another size, too.)
        for size in [uhd, uhd_2x] {
            assert_eq!(p.super_screen(size).0, PRIVACY_MODE_DISPLAYS_OFF);
            assert!(p.on_state(PRIVACY_DISPLAYS_OFF, "").0.unwrap().contains("超级屏已开启"));
            assert_eq!(p.screen, Some(size));
        }
        assert_eq!(p.super_screen(uhd_2x).0, PRIVACY_MODE_OFF);
        assert!(p.on_state(PRIVACY_OFF, "").0.unwrap().contains("已恢复"));
        assert_eq!(p.screen, None);
        // From 熄屏 to 超级屏 this viewer's size: not the same (a Mac's 熄屏 leaves the windows).
        p.toggle(PRIVACY_MODE_DISPLAYS_OFF);
        p.on_state(PRIVACY_DISPLAYS_OFF, "");
        assert_eq!(p.super_screen(own).0, PRIVACY_MODE_DISPLAYS_OFF);
        p.on_state(PRIVACY_DISPLAYS_OFF, "");
        // 熄屏 picked while it is on ends it too; 熄屏 itself has no size.
        p.super_screen(wide);
        p.on_state(PRIVACY_DISPLAYS_OFF, "");
        assert_eq!(p.toggle(PRIVACY_MODE_DISPLAYS_OFF).0, PRIVACY_MODE_OFF);
        p.on_state(PRIVACY_OFF, "");
        // A host without a virtual monitor covers its displays instead.
        p.super_screen(wide);
        assert!(p.on_state(PRIVACY_ON, "").0.unwrap().contains("开不了超级屏"));
        assert_eq!((p.reapply(), p.screen), (Some(PRIVACY_MODE_COVER), None));
    }

    #[test]
    fn network_errors_in_words() {
        let addr: std::net::SocketAddr = "192.168.0.202:47800".parse().unwrap();
        let t = connect_failed(addr, &Error::from(ErrorKind::ConnectionRefused));
        assert!(t.contains("192.168.0.202:47800") && t.contains("允许被控"), "{t}");
        let t = connect_failed(addr, &Error::from(ErrorKind::TimedOut));
        assert!(t.contains("超时") && t.contains("防火墙"), "{t}");
        let t = connect_failed(addr, &Error::from(ErrorKind::HostUnreachable));
        assert!(t.contains("网络不通"), "{t}");
        assert!(connection_broke(&Error::from(ErrorKind::UnexpectedEof)).contains("关闭了连接"));
        assert!(connection_broke(&Error::from(ErrorKind::ConnectionReset)).contains("重置"));
        assert!(host_not_found("studio-mac.local").contains("「studio-mac.local」"));
    }

    /// A host on 127.0.0.1 that answers Hello with `ack`; what does connect() say?
    fn refused_by(ack: Vec<u8>) -> String {
        use crate::net::{connect, read_msg, write_msg, Params};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let host = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let (ty, _) = read_msg(&mut s).unwrap();
            assert_eq!(ty, crate::proto::T_HELLO);
            write_msg(&mut s, crate::proto::T_HELLO_ACK, &ack).unwrap();
        });
        let p = Params {
            width: 1920,
            height: 1080,
            fps: 60,
            bitrate_kbps: 20_000,
            hevc: false,
            prefer_hevc: false,
            chroma_444: false,
            cursor_in_video: false,
            audio: false,
            clipboard: false,
            display_id: 0,
            password: "123456".into(),
            keys: crate::keymap::KeyMap::DIRECT,
            viewport: None,
            screen: None,
            video_transport: crate::config::VideoTransport::Auto,
            regions: false,
            sharp_pointer: false,
            resume_privacy: false,
            second_screen: None,
        };
        let e = connect("127.0.0.1", port, &p).err().expect("connect should fail");
        host.join().unwrap();
        format!("{e:#}")
    }

    #[test]
    fn viewer_shows_the_hosts_reason() {
        let mut ack = vec![3u8];
        ack.extend_from_slice("对方电脑没有可用的硬件视频编码器".as_bytes());
        assert_eq!(refused_by(ack), "对方电脑没有可用的硬件视频编码器");
        // An older host: the status alone.
        assert_eq!(refused_by(vec![3]), OLD_HOST_START_FAILED);
        assert!(refused_by(vec![1]).starts_with("密码不对"));
    }
}
