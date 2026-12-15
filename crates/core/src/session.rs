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
    pub settings: Settings,
    pub hevc_available: bool,
    /// Command-line overrides; cleared as soon as the user picks a preset in the session menu.
    pub size_override: Option<(u16, u16)>,
    pub bitrate_override: Option<u32>,
    /// The screen the session window opens on (net::Params::screen), filled in by the platform.
    pub screen: Option<(u16, u16, u16)>,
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
    /// 超级屏: the size (width, height, scale %) asked for the virtual monitor a Windows host shows
    /// while its displays are dark. None (plain 熄屏): this viewer's screen.
    pub screen: Option<Screen>,
}

/// A virtual monitor: pixels, scale in percent.
pub type Screen = (u16, u16, u16);

/// The sizes 超级屏 offers. None: this viewer's screen, its pixels and its scale (a Retina Mac
/// gets a Windows desktop as sharp as its own).
pub const SUPER_SCREENS: [(&str, Option<Screen>); 5] = [
    ("和本机屏幕一样（分辨率、缩放都一致，最清晰）", None),
    ("2560 × 1440", Some((2560, 1440, 100))),
    ("3440 × 1440（21:9 超宽）", Some((3440, 1440, 100))),
    ("3840 × 2160（4K）", Some((3840, 2160, 100))),
    ("5120 × 1440（32:9 超宽）", Some((5120, 1440, 100))),
];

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
    pub fn super_screen(&mut self, screen: Option<Screen>) -> (u8, &'static str) {
        use crate::proto::*;
        if self.dark() && self.screen == screen {
            return self.toggle(PRIVACY_MODE_DISPLAYS_OFF);
        }
        self.asked = PRIVACY_MODE_DISPLAYS_OFF;
        self.fallback = false;
        self.screen = screen;
        (self.asked, "正在切换到超级屏（要几秒）…")
    }

    /// The mode to ask for again after an in-place reconnect (the host turns it off at every
    /// session end), if any.
    pub fn reapply(&self) -> Option<u8> {
        use crate::proto::*;
        match self.state {
            PRIVACY_ON => Some(PRIVACY_MODE_COVER),
            PRIVACY_DISPLAYS_OFF => Some(PRIVACY_MODE_DISPLAYS_OFF),
            _ => None,
        }
    }

    /// The host said `state`: what to tell the user (if anything), and a mode to send right away
    /// (a host too old for 熄屏 took it as off: ask for the black cover instead).
    pub fn on_state(&mut self, state: u8) -> (Option<&'static str>, Option<u8>) {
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
            PRIVACY_ON if asked == PRIVACY_MODE_DISPLAYS_OFF && self.screen.take().is_some() => {
                "对方电脑开不了超级屏（要装 uulan 系统服务），已改用隐私屏：对方的显示器盖住了"
            }
            PRIVACY_ON if asked == PRIVACY_MODE_DISPLAYS_OFF => {
                "对方电脑没法熄屏（Windows 要装 uulan 系统服务），已改用隐私屏：对方的显示器盖住了"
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
        (Some(note), None)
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
        }
    }

    pub fn params(&self, game_mode: bool) -> Params {
        let mut p = self.settings.to_params(&self.password, self.display_id, self.native, self.hevc_available);
        if let Some((w, h)) = self.size_override {
            p.width = w;
            p.height = h;
            if self.settings.codec == crate::config::CodecPref::Auto {
                p.hevc = self.hevc_available
                    && (self.settings.chroma_444 || self.settings.regions() || w as u64 * h as u64 > 2560 * 1600);
            }
            p.regions = self.settings.regions() && p.hevc;
            p.chroma_444 = self.settings.chroma_444 && p.hevc && !p.regions;
        }
        if let Some(b) = self.bitrate_override {
            p.bitrate_kbps = b;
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
}

impl SessionCtl {
    pub fn notify(&self) {
        if let Some(n) = &self.notify {
            n();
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
        let (note, resend) = p.on_state(PRIVACY_OFF);
        assert_eq!(note, None);
        assert_eq!(resend, Some(PRIVACY_MODE_COVER));
        assert!(p.on_state(PRIVACY_ON).0.unwrap().contains("不支持熄屏"));
        assert!(p.cover() && !p.dark());
        assert_eq!(p.reapply(), Some(PRIVACY_MODE_COVER));
        // A host that can't turn its displays off covers them instead.
        p = Privacy::default();
        p.toggle(PRIVACY_MODE_DISPLAYS_OFF);
        assert!(p.on_state(PRIVACY_ON).0.unwrap().contains("已改用隐私屏"));
        // From cover to dark, and the person at the host turning it off.
        assert_eq!(p.toggle(PRIVACY_MODE_DISPLAYS_OFF).0, PRIVACY_MODE_DISPLAYS_OFF);
        assert!(p.on_state(PRIVACY_DISPLAYS_OFF).0.unwrap().starts_with("已熄屏"));
        assert_eq!(p.reapply(), Some(PRIVACY_MODE_DISPLAYS_OFF));
        assert_eq!(p.toggle(PRIVACY_MODE_DISPLAYS_OFF).0, PRIVACY_MODE_OFF);
        p.toggle(PRIVACY_MODE_COVER);
        assert!(p.on_state(PRIVACY_OFF_AT_HOST).0.unwrap().contains("快捷键"));
        assert_eq!(p.reapply(), None);
        assert_eq!(p.toggle(PRIVACY_MODE_COVER).0, PRIVACY_MODE_COVER);
    }

    #[test]
    fn super_screen_is_dark_with_a_size() {
        use crate::proto::*;
        let (own, wide, uhd) = (SUPER_SCREENS[0].1, SUPER_SCREENS[2].1, SUPER_SCREENS[3].1);
        let mut p = Privacy::default();
        assert_eq!(p.super_screen(wide).0, PRIVACY_MODE_DISPLAYS_OFF);
        assert!(p.on_state(PRIVACY_DISPLAYS_OFF).0.unwrap().contains("超级屏已开启"));
        assert_eq!((p.reapply(), p.screen), (Some(PRIVACY_MODE_DISPLAYS_OFF), wide));
        // Another size while it is on; the same one again turns it off.
        assert_eq!(p.super_screen(own).0, PRIVACY_MODE_DISPLAYS_OFF);
        p.on_state(PRIVACY_DISPLAYS_OFF);
        assert_eq!(p.super_screen(uhd).0, PRIVACY_MODE_DISPLAYS_OFF);
        assert!(p.on_state(PRIVACY_DISPLAYS_OFF).0.unwrap().contains("超级屏已开启"));
        assert_eq!(p.super_screen(uhd).0, PRIVACY_MODE_OFF);
        assert!(p.on_state(PRIVACY_OFF).0.unwrap().contains("已恢复"));
        assert_eq!(p.screen, None);
        // 熄屏 picked while it is on ends it too; 熄屏 itself has no size.
        p.super_screen(wide);
        p.on_state(PRIVACY_DISPLAYS_OFF);
        assert_eq!(p.toggle(PRIVACY_MODE_DISPLAYS_OFF).0, PRIVACY_MODE_OFF);
        p.on_state(PRIVACY_OFF);
        // A host without a virtual monitor covers its displays instead.
        p.super_screen(wide);
        assert!(p.on_state(PRIVACY_ON).0.unwrap().contains("开不了超级屏"));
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
            chroma_444: false,
            cursor_in_video: false,
            audio: false,
            clipboard: false,
            display_id: 0,
            password: "123456".into(),
            swap_ctrl_cmd: false,
            viewport: None,
            screen: None,
            video_transport: crate::config::VideoTransport::Auto,
            regions: false,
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
