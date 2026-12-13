//! Application state shared by the main window and the tray: settings, discovered devices,
//! the running viewer session and this computer's host.

use crate::update::InstallStage;
use crate::{HostBackend, Launch, Permission, PermissionWarning, Platform};
use futures::{channel::mpsc, StreamExt};
use gpui_kit::*;
use uulan_core::update::Update;
use uulan_core::config::{new_password, unix_now, Config, SavedHost};
use uulan_core::discovery::{self, Found};
use uulan_core::proto::DEFAULT_PORT;
use uulan_core::session::{SessionCtl, SessionEnd, SessionRequest};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Page {
    Devices,
    Host,
    Settings,
    About,
}

/// Something that happened off the main thread (or in the tray).
pub enum Msg {
    Found(Vec<Found>),
    Scanning(bool),
    Hevc(bool),
    /// The running session changed (connected / status line).
    Wake,
    SessionDone(SessionEnd),
    HostStatus(Option<String>),
    Tray(TrayCmd),
    /// Connect (Windows: `uulan <host>` started while the app was already running).
    Connect(SessionRequest),
    LogsExported(Result<std::path::PathBuf, String>),
    /// A check for a newer version finished (update.rs).
    UpdateChecked(Result<Option<Update>, String>),
    /// In-app installer progress or result (update.rs).
    UpdateInstall(InstallStage),
}

/// 检查更新：后台定时查（update::spawn），也能在「关于」里手动查。
#[derive(Clone, Default)]
pub struct UpdateState {
    pub checking: bool,
    /// A newer version, from the latest successful check (a failed check keeps it).
    pub found: Option<Update>,
    /// Why the latest check failed (shown in 关于 only: background failures stay quiet).
    pub error: Option<String>,
    /// When the latest check finished.
    pub checked_at: Option<std::time::Instant>,
    /// 「稍后」: the banner stays closed for this version until the app restarts.
    pub dismissed: Option<String>,
    /// 应用内下载、校验、启动安装器的当前阶段。
    pub install: InstallStage,
}

/// 关于 → 导出日志.
#[derive(Clone, Default)]
pub enum LogExport {
    #[default]
    Idle,
    Running,
    Done(std::path::PathBuf),
    Failed(String),
}

#[derive(Clone, Copy, Debug)]
pub enum TrayCmd {
    ShowWindow,
    /// Opens the window on 本机, where the host's warning is (AppState::host_warning).
    ShowHost,
    ToggleHost,
    CopyHostInfo,
    Disconnect,
    /// Opens the newer version's release page on GitHub.
    OpenUpdate,
    Quit,
}

pub struct Running {
    pub ctl: SessionCtl,
    pub addr: String,
    pub port: u16,
    pub password: String,
    pub remember: bool,
}

impl Running {
    pub fn connected(&self) -> bool {
        self.ctl.connected.load(Relaxed)
    }
}

pub struct Message {
    pub error: bool,
    pub text: String,
}

/// LAN discovery on a background thread, paused while a session runs.
struct Scanner {
    paused: Arc<AtomicBool>,
    kick: Arc<AtomicBool>,
    /// Recently used hosts, probed by unicast too: a broadcast reply can be dropped by a
    /// firewall (e.g. a network marked Public on Windows) while a direct request/reply passes.
    saved: Arc<Mutex<Vec<(String, u16)>>>,
}

impl Scanner {
    fn spawn(port: u16, tx: mpsc::UnboundedSender<Msg>) -> Scanner {
        let s = Scanner { paused: Arc::default(), kick: Arc::default(), saved: Arc::default() };
        let (paused, kick, saved) = (s.paused.clone(), s.kick.clone(), s.saved.clone());
        let _ = std::thread::Builder::new().name("discovery".into()).spawn(move || loop {
            if !paused.load(Relaxed) {
                let _ = tx.unbounded_send(Msg::Scanning(true));
                let mut f = discovery::discover(port, Duration::from_millis(800));
                let probes = saved.lock().unwrap().clone();
                for (addr, port) in probes {
                    if f.iter().any(|x| x.addr.to_string() == addr && x.port == port) {
                        continue;
                    }
                    if let Some(p) = discovery::probe(&addr, port, Duration::from_millis(450)) {
                        if !f.iter().any(|x| x.addr == p.addr && x.port == p.port) {
                            f.push(p);
                        }
                    }
                }
                discovery::finish(&mut f);
                if tx.unbounded_send(Msg::Found(f)).is_err() {
                    return;
                }
                let _ = tx.unbounded_send(Msg::Scanning(false));
            }
            for _ in 0..40 {
                if kick.swap(false, Relaxed) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        });
        s
    }
}

pub struct AppState {
    pub platform: Platform,
    pub cfg: Config,
    pub page: Page,
    pub found: Vec<Found>,
    pub scanning: bool,
    scanner: Scanner,
    pub hevc: Option<bool>,
    pub running: Option<Running>,
    pub message: Option<Message>,
    /// Display picked for the next connection (0 = the host's main display).
    pub display_id: u32,
    pub remember: bool,
    /// The host is listening.
    pub host_on: bool,
    /// Current viewer of this computer.
    pub host_peer: Option<String>,
    /// The host backend's Permission::warning, while that permission is missing (watched).
    perm_warning: Option<PermissionWarning>,
    pub host_error: Option<String>,
    /// Bumped when a session connects or ends, so windows can minimize / come back.
    pub session_epoch: u64,
    pub log_export: LogExport,
    pub update: UpdateState,
    /// 开机启动 as the system has it (None: not offered), being changed, and why that failed.
    pub autostart: Option<bool>,
    pub autostart_busy: bool,
    pub autostart_error: Option<String>,
    tx: mpsc::UnboundedSender<Msg>,
    _rx: Task<()>,
}

/// The warning of a missing permission that has one.
fn perm_warning(perms: &[Permission]) -> Option<PermissionWarning> {
    perms.iter().filter(|p| !p.granted).find_map(|p| p.warning)
}

/// A connection that would show this computer inside itself, endlessly: to its own address, or
/// back to the computer that is controlling it right now.
struct LoopCheck {
    peer: Option<std::net::Ipv4Addr>,
    peer_name: Option<String>,
    same_name: bool,
}

impl LoopCheck {
    /// Why not to connect to `addr` (resolving a name may take a moment: the session thread).
    fn refuse(&self, addr: &str, port: u16) -> Option<String> {
        use std::net::{IpAddr, ToSocketAddrs};
        let ips: Vec<std::net::Ipv4Addr> = (addr, port)
            .to_socket_addrs()
            .map(|a| {
                a.filter_map(|s| match s.ip() {
                    IpAddr::V4(v) => Some(v),
                    IpAddr::V6(_) => None,
                })
                .collect()
            })
            .unwrap_or_default();
        if let Some(ip) = ips.iter().find(|ip| discovery::is_this_computer(**ip)) {
            return Some(format!(
                "{ip} 是这台电脑自己的地址：连自己会让画面一层套一层地无限嵌套。请连接另一台电脑；\
                 如果是以前保存的设备，它的地址可能已经变了，请在上方列表里重新选它"
            ));
        }
        if self.same_name || self.peer.is_some_and(|p| ips.contains(&p)) {
            let who = self.peer_name.clone().map_or_else(|| self.peer.map(|p| p.to_string()).unwrap_or_default(), |n| format!("「{n}」"));
            return Some(format!(
                "{who}正在控制这台电脑，再从这里连回它，两边画面会互相套住、无限嵌套。请先在任意一边断开那次控制"
            ));
        }
        None
    }
}

/// "addr" or "addr:port" -> (addr, port).
pub fn parse_target(s: &str) -> Option<(String, u16)> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    if let Some((h, p)) = s.rsplit_once(':') {
        if !h.contains(':') {
            if let Ok(p) = p.parse::<u16>() {
                return Some((h.to_string(), p));
            }
        }
    }
    Some((s.to_string(), DEFAULT_PORT))
}

pub fn target_string(addr: &str, port: u16) -> String {
    if port == DEFAULT_PORT {
        addr.to_string()
    } else {
        format!("{addr}:{port}")
    }
}

impl AppState {
    /// Messages from other threads and the tray, handled on the main thread.
    fn message_pump(cx: &mut Context<Self>) -> (mpsc::UnboundedSender<Msg>, Task<()>) {
        let (tx, mut rx) = mpsc::unbounded::<Msg>();
        let task = cx.spawn(async move |this, cx| {
            while let Some(m) = rx.next().await {
                if this.update(cx, |s, cx| s.handle(m, cx)).is_err() {
                    break;
                }
            }
        });
        (tx, task)
    }

    pub fn new(platform: Platform, cx: &mut Context<Self>) -> Self {
        let (tx, rx_task) = Self::message_pump(cx);
        let cfg = Config::load();
        let scanner = Scanner::spawn(DEFAULT_PORT, tx.clone());
        *scanner.saved.lock().unwrap() = cfg.hosts.iter().map(|h| (h.addr.clone(), h.port)).collect();
        crate::update::spawn(crate::view::app_version(), tx.clone());
        let autostart = platform.host.as_ref().and_then(|h| h.autostart());
        AppState {
            platform,
            cfg,
            page: Page::Devices,
            found: Vec::new(),
            scanning: true,
            scanner,
            hevc: None,
            running: None,
            message: None,
            display_id: 0,
            remember: true,
            host_on: false,
            host_peer: None,
            perm_warning: None,
            host_error: None,
            session_epoch: 0,
            log_export: LogExport::Idle,
            update: UpdateState::default(),
            autostart,
            autostart_busy: false,
            autostart_error: None,
            tx,
            _rx: rx_task,
        }
    }

    /// For the UI preview: a state that never touches the network.
    pub fn new_offline(platform: Platform, cfg: Config, found: Vec<Found>, cx: &mut Context<Self>) -> Self {
        let (tx, rx_task) = Self::message_pump(cx);
        let scanner = Scanner { paused: Arc::new(AtomicBool::new(true)), kick: Arc::default(), saved: Arc::default() };
        AppState {
            platform,
            cfg,
            page: Page::Devices,
            found,
            scanning: false,
            scanner,
            hevc: Some(true),
            running: None,
            message: None,
            display_id: 0,
            remember: true,
            host_on: false,
            host_peer: None,
            perm_warning: None,
            host_error: None,
            session_epoch: 0,
            log_export: LogExport::Idle,
            update: UpdateState::default(),
            autostart: None,
            autostart_busy: false,
            autostart_error: None,
            tx,
            _rx: rx_task,
        }
    }

    pub fn sender(&self) -> mpsc::UnboundedSender<Msg> {
        self.tx.clone()
    }

    pub fn startup(&mut self, launch: Launch, cx: &mut Context<Self>) {
        let (probe, tx) = (self.platform.hevc_available.clone(), self.tx.clone());
        let _ = std::thread::Builder::new().name("hevc-probe".into()).spawn(move || {
            let _ = tx.unbounded_send(Msg::Hevc(probe()));
        });
        if self.cfg.host.enabled {
            self.host_start(cx);
        }
        self.watch_permissions(cx);
        if self.permission_needed() {
            self.page = Page::Host;
        }
        if let Some(req) = launch.connect {
            self.start_session(req, true, cx);
        }
    }

    fn handle(&mut self, m: Msg, cx: &mut Context<Self>) {
        match m {
            Msg::Found(f) => self.found = f,
            Msg::Scanning(b) => self.scanning = b,
            Msg::Hevc(b) => self.hevc = Some(b),
            Msg::Wake => {
                if self.running.as_ref().is_some_and(|r| r.connected()) {
                    self.session_epoch += 1;
                }
            }
            Msg::SessionDone(end) => self.finish(end),
            Msg::HostStatus(p) => self.host_peer = p,
            Msg::Tray(c) => self.tray(c, cx),
            Msg::Connect(req) if self.running.is_none() => self.start_session(req, true, cx),
            Msg::Connect(req) => self.set_message(true, format!("已经有一个会话在进行，没有连接 {}", req.addr)),
            Msg::UpdateChecked(r) => {
                let u = &mut self.update;
                u.checking = false;
                u.checked_at = Some(std::time::Instant::now());
                match r {
                    Ok(found) => {
                        let changed = found.as_ref().map(|x| &x.version) != u.found.as_ref().map(|x| &x.version);
                        u.found = found;
                        u.error = None;
                        if changed && !u.install.is_busy() {
                            u.install = InstallStage::Idle;
                        }
                    }
                    Err(e) => u.error = Some(e),
                }
            }
            Msg::UpdateInstall(stage) => {
                self.update.install = stage;
            }
            Msg::LogsExported(r) => {
                self.log_export = match r {
                    Ok(path) => {
                        cx.reveal_path(&path);
                        LogExport::Done(path)
                    }
                    Err(e) => LogExport::Failed(e),
                }
            }
        }
        cx.notify();
    }

    fn tray(&mut self, c: TrayCmd, cx: &mut Context<Self>) {
        match c {
            // Not inside this update: building the window reads AppState.
            TrayCmd::ShowWindow => {
                let state = cx.entity();
                cx.defer(move |cx| crate::view::open_main_window(&state, cx));
            }
            TrayCmd::ShowHost => {
                self.page = Page::Host;
                let state = cx.entity();
                cx.defer(move |cx| crate::view::open_main_window(&state, cx));
            }
            TrayCmd::ToggleHost => {
                let on = !self.host_on;
                self.set_host_enabled(on, cx);
            }
            TrayCmd::CopyHostInfo => cx.write_to_clipboard(ClipboardItem::new_string(self.host_info_text())),
            TrayCmd::Disconnect => {
                if let Some(r) = &self.running {
                    r.ctl.stop.store(true, Relaxed);
                }
                if self.host_peer.is_some() {
                    if let Some(h) = &self.platform.host {
                        h.disconnect();
                    }
                }
            }
            TrayCmd::OpenUpdate => {
                if self.update.found.as_ref().is_some_and(crate::update::can_auto_install) {
                    self.page = Page::About;
                    self.install_update(cx);
                    let state = cx.entity();
                    cx.defer(move |cx| crate::view::open_main_window(&state, cx));
                } else {
                    self.open_update(cx);
                }
            }
            TrayCmd::Quit => self.quit(cx),
        }
    }

    /// The newer version to offer: not one the user chose to skip.
    pub fn update_offer(&self) -> Option<&Update> {
        self.update.found.as_ref().filter(|u| u.version != self.cfg.ui.skipped_update)
    }

    /// The newer version for the banner on top of the window: offered and not closed (「稍后」).
    pub fn update_banner(&self) -> Option<&Update> {
        self.update_offer().filter(|u| self.update.dismissed.as_deref() != Some(u.version.as_str()))
    }

    /// 关于 → 检查更新.
    pub fn check_updates(&mut self) {
        if self.update.checking {
            return;
        }
        self.update.checking = true;
        let tx = self.tx.clone();
        let spawned = std::thread::Builder::new().name("update-check-now".into()).spawn(move || {
            let _ = tx.unbounded_send(Msg::UpdateChecked(crate::update::check_now(&crate::view::app_version())));
        });
        if let Err(e) = spawned {
            self.update.checking = false;
            self.update.error = Some(e.to_string());
        }
    }

    pub fn open_update(&self, cx: &mut Context<Self>) {
        if let Some(u) = &self.update.found {
            cx.open_url(&u.url);
        }
    }

    /// 应用内一键下载、SHA-256 校验并启动安装程序；若发布页无直链则回退到打开 GitHub 发布页。
    pub fn install_update(&mut self, cx: &mut Context<Self>) {
        if self.update.install.is_busy() {
            return;
        }
        let Some(u) = self.update.found.clone() else {
            return;
        };
        if !crate::update::can_auto_install(&u) {
            self.open_update(cx);
            return;
        }
        self.update.install = InstallStage::Downloading;
        let tx = self.tx.clone();
        let spawned = std::thread::Builder::new().name("update-install".into()).spawn(move || {
            let tx_stage = tx.clone();
            let res = crate::update::download_and_launch(&u, |stage| {
                let _ = tx_stage.unbounded_send(Msg::UpdateInstall(stage));
            });
            let final_stage = match res {
                Ok(msg) => InstallStage::Launched(msg),
                Err(e) => InstallStage::Error(e),
            };
            let _ = tx.unbounded_send(Msg::UpdateInstall(final_stage));
        });
        if let Err(e) = spawned {
            self.update.install = InstallStage::Error(format!("无法启动更新线程：{e}"));
        }
        cx.notify();
    }

    /// 「跳过这个版本」: no banner or tray item for it again (关于 still shows it).
    pub fn skip_update(&mut self, cx: &mut Context<Self>) {
        if let Some(u) = &self.update.found {
            self.cfg.ui.skipped_update = u.version.clone();
            self.cfg.save();
            cx.notify();
        }
    }

    /// 「稍后」: closes the banner until the app starts again.
    pub fn dismiss_update(&mut self, cx: &mut Context<Self>) {
        self.update.dismissed = self.update.found.as_ref().map(|u| u.version.clone());
        cx.notify();
    }

    pub fn quit(&mut self, cx: &mut Context<Self>) {
        if let Some(r) = &self.running {
            r.ctl.stop.store(true, Relaxed);
        }
        if self.host_on {
            if let Some(h) = &self.platform.host {
                h.stop();
            }
        }
        self.cfg.save();
        // After this update: quitting closes windows, whose callbacks read AppState.
        cx.defer(|cx| cx.quit());
    }

    pub fn save(&self) {
        self.cfg.save();
    }

    pub fn refresh(&mut self) {
        self.scanner.kick.store(true, Relaxed);
    }

    pub fn forget(&mut self, addr: &str, port: u16) {
        self.cfg.hosts.retain(|h| !(h.addr == addr && h.port == port));
        *self.scanner.saved.lock().unwrap() = self.cfg.hosts.iter().map(|h| (h.addr.clone(), h.port)).collect();
        self.cfg.save();
    }

    pub fn found_for(&self, addr: &str, port: u16) -> Option<&Found> {
        self.found.iter().find(|f| f.addr.to_string() == addr && f.port == port)
    }

    /// Native size of the display that would be streamed from `target`, if known.
    pub fn native_size(&self, target: Option<&(String, u16)>) -> Option<(u32, u32)> {
        let f = target.and_then(|(a, p)| self.found_for(a, *p))?;
        let d = f.displays.iter().find(|x| x.id == self.display_id).or_else(|| f.displays.iter().find(|x| x.main))?;
        Some((d.width as u32, d.height as u32))
    }

    pub fn set_message(&mut self, error: bool, text: impl Into<String>) {
        self.message = Some(Message { error, text: text.into() });
    }

    /// 导出日志: packs the logs into a zip on a background thread, then shows it in Explorer /
    /// Finder.
    pub fn export_logs(&mut self) {
        if matches!(self.log_export, LogExport::Running) {
            return;
        }
        self.log_export = LogExport::Running;
        let app = self.diagnostics_text();
        let (platform, tx) = (self.platform.clone(), self.tx.clone());
        let spawned = std::thread::Builder::new().name("export-logs".into()).spawn(move || {
            let r = crate::logs::export(&platform, &app).map_err(|e| format!("{e:#}"));
            let _ = tx.unbounded_send(Msg::LogsExported(r));
        });
        if let Err(e) = spawned {
            self.log_export = LogExport::Failed(e.to_string());
        }
    }

    /// The app's side of the report: host switch, the last message, viewer settings (no passwords).
    fn diagnostics_text(&self) -> String {
        let v = &self.cfg.settings;
        let mut s = format!(
            "允许被控：{}，端口 {}\n控制设置：{:?} {} fps {:?} {:?} 4:4:4={}\n",
            if self.host_on { "开" } else { "关" },
            self.cfg.host.port,
            v.resolution,
            v.fps,
            v.quality,
            v.codec,
            v.chroma_444
        );
        if let Some(e) = &self.host_error {
            s += &format!("被控端错误：{e}\n");
        }
        if let Some(p) = &self.host_peer {
            s += &format!("正在被控制：{p}\n");
        }
        if let Some(m) = &self.message {
            s += &format!("最近的提示：{}\n", m.text);
        }
        s
    }

    /// Connect button.
    pub fn connect(&mut self, target: &str, password: &str, cx: &mut Context<Self>) {
        if self.running.is_some() {
            return;
        }
        let Some((addr, port)) = parse_target(target) else {
            self.set_message(true, "请输入被控端的 IP 地址，或在上方选择设备");
            return;
        };
        if password.is_empty() {
            self.set_message(true, "请输入密码（被控端的「本机」页或菜单栏 / 托盘图标里可以看到）");
            return;
        }
        let native = self.native_size(Some(&(addr.clone(), port)));
        let req = SessionRequest {
            addr,
            port,
            password: password.to_string(),
            display_id: self.display_id,
            native,
            settings: self.cfg.settings.clone(),
            hevc_available: self.hevc.unwrap_or(true),
            size_override: None,
            bitrate_override: None,
            screen: None,
        };
        let remember = self.remember;
        self.start_session(req, remember, cx);
    }

    fn start_session(&mut self, req: SessionRequest, remember: bool, cx: &mut Context<Self>) {
        let tx = self.tx.clone();
        let wake = self.tx.clone();
        let ctl = SessionCtl {
            notify: Some(Arc::new(move || {
                let _ = wake.unbounded_send(Msg::Wake);
            })),
            ..Default::default()
        };
        let (c2, run) = (ctl.clone(), self.platform.run_session.clone());
        let (addr, port, password) = (req.addr.clone(), req.port, req.password.clone());
        let loopback = self.loop_check(&req.addr);
        let spawned = std::thread::Builder::new().name("session".into()).spawn(move || {
            let end = match loopback.refuse(&req.addr, req.port) {
                Some(why) => SessionEnd {
                    settings: req.settings.clone(),
                    display_id: req.display_id,
                    host_name: None,
                    displays: Vec::new(),
                    host_os: None,
                    error: Some(why),
                },
                None => run(req, c2),
            };
            let _ = tx.unbounded_send(Msg::SessionDone(end));
        });
        match spawned {
            Ok(_) => {
                self.cfg.save();
                self.scanner.paused.store(true, Relaxed);
                self.message = None;
                self.running = Some(Running { ctl, addr, port, password, remember });
            }
            Err(e) => self.set_message(true, format!("无法启动会话线程：{e}")),
        }
        cx.notify();
    }

    /// What tells a connection that would loop back: the computer controlling this one right now
    /// (its address, and its name when known) and whether `target` is known to be it by name.
    fn loop_check(&self, target: &str) -> LoopCheck {
        let peer = self.host_peer.as_deref().and_then(|p| p.split(" · ").next()).and_then(|s| s.trim().parse().ok());
        let name_of = |ip: std::net::Ipv4Addr| {
            self.found
                .iter()
                .find(|f| f.addr == ip)
                .map(|f| f.name.clone())
                .or_else(|| self.cfg.hosts.iter().find(|h| h.addr == ip.to_string()).map(|h| h.name.clone()))
                .filter(|n| !n.is_empty())
        };
        let peer_name = peer.and_then(name_of);
        // The same computer reached on another of its addresses (wired and Wi-Fi).
        let target_name = target
            .parse()
            .ok()
            .and_then(name_of)
            .or_else(|| self.cfg.hosts.iter().find(|h| h.addr == target).map(|h| h.name.clone()));
        let same_name = peer_name.is_some() && target_name == peer_name;
        LoopCheck { peer, peer_name, same_name }
    }

    pub fn stop_session(&mut self) {
        if let Some(r) = &self.running {
            r.ctl.stop.store(true, Relaxed);
        }
    }

    /// Notifies a running session (if any) that the saved privacy-screen picture changed.
    pub fn notify_privacy_image_changed(&self) {
        if let Some(r) = &self.running {
            r.ctl.privacy_image_rev.fetch_add(1, Relaxed);
            r.ctl.notify();
        }
    }

    fn finish(&mut self, end: SessionEnd) {
        let Some(r) = self.running.take() else { return };
        self.cfg.settings = end.settings;
        if let Some(name) = end.host_name {
            self.cfg.remember(SavedHost {
                addr: r.addr.clone(),
                port: r.port,
                name,
                password: if r.remember { r.password.clone() } else { String::new() },
                display_id: end.display_id,
                last_used: unix_now(),
                os: end.host_os,
            });
            self.display_id = end.display_id;
            *self.scanner.saved.lock().unwrap() = self.cfg.hosts.iter().map(|h| (h.addr.clone(), h.port)).collect();
        }
        self.cfg.save();
        self.message = Some(match end.error {
            Some(e) => Message { error: true, text: e },
            None => Message { error: false, text: "会话已结束".into() },
        });
        self.session_epoch += 1;
        self.scanner.paused.store(false, Relaxed);
        self.scanner.kick.store(true, Relaxed);
    }

    // ---- this computer as a host ----

    pub fn host_supported(&self) -> bool {
        self.platform.host.is_some()
    }

    fn host(&self) -> Option<Arc<dyn HostBackend>> {
        self.platform.host.clone()
    }

    /// Reads 开机启动 again (it can be changed in Task Manager or System Settings too).
    pub fn refresh_autostart(&mut self) {
        if !self.autostart_busy {
            self.autostart = self.host().and_then(|h| h.autostart());
        }
    }

    /// 开机启动 switched in 设置: may wait for a UAC prompt or System Settings.
    pub fn set_autostart(&mut self, on: bool, cx: &mut Context<Self>) {
        let Some(h) = self.host() else { return };
        self.autostart_busy = true;
        self.autostart_error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let r = cx
                .background_executor()
                .spawn(async move {
                    let r = h.set_autostart(on);
                    (r, h.autostart())
                })
                .await;
            let _ = this.update(cx, |s, cx| {
                s.autostart_busy = false;
                s.autostart = r.1;
                s.autostart_error = r.0.err();
                cx.notify();
            });
        })
        .detach();
    }

    /// 允许被控 is on but a system permission it needs (macOS: Screen Recording, Accessibility)
    /// is missing: other devices can connect but see nothing, or can't type and click. The app
    /// then opens its window on 本机, which asks for them (also when started in the menu bar).
    pub fn permission_needed(&self) -> bool {
        self.cfg.host.enabled && self.host().is_some_and(|h| h.permissions().iter().any(|p| p.required && !p.granted))
    }

    /// 允许被控 is on but the host lacks something that breaks everyday use (Permission::warning).
    pub fn host_warning(&self) -> Option<PermissionWarning> {
        self.perm_warning.filter(|_| self.host_on)
    }

    /// Reads the permissions' warning again (the UI preview, after changing its fake host).
    pub fn refresh_permissions(&mut self) {
        self.perm_warning = self.host().and_then(|h| perm_warning(&h.permissions()));
    }

    /// Redraws when a permission is granted or taken away (System Settings, the Windows service
    /// installed or stopped), so 本机, the sidebar and the status bar update without reopening.
    fn watch_permissions(&mut self, cx: &mut Context<Self>) {
        let Some(h) = self.host() else { return };
        let perms = h.permissions();
        if perms.is_empty() {
            return;
        }
        let snapshot = move |p: &[Permission]| (p.iter().map(|p| p.granted).collect::<Vec<_>>(), perm_warning(p));
        let mut last = snapshot(&perms);
        self.perm_warning = last.1;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let now = snapshot(&h.permissions());
                if now != last {
                    last = now;
                    let warning = last.1;
                    if this
                        .update(cx, |s, cx| {
                            s.perm_warning = warning;
                            cx.notify();
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            }
        })
        .detach();
    }

    /// macOS: quits and starts uulan again. Screen Recording only applies to a newly started
    /// process, so this is the last step after allowing it.
    #[cfg(target_os = "macos")]
    pub fn relaunch(&mut self, cx: &mut Context<Self>) {
        match crate::mac::spawn_relaunch() {
            Ok(()) => self.quit(cx),
            Err(e) => self.set_message(true, format!("无法重新打开 uulan：{e}")),
        }
    }

    fn host_start(&mut self, cx: &mut Context<Self>) {
        let Some(h) = self.host() else { return };
        if self.cfg.host.password.is_empty() {
            self.cfg.host.password = new_password();
        }
        let tx = self.tx.clone();
        match h.start(
            self.cfg.host.port,
            &self.cfg.host.password,
            Box::new(move |s| {
                let _ = tx.unbounded_send(Msg::HostStatus(s));
            }),
        ) {
            Ok(()) => {
                self.host_on = true;
                self.host_error = None;
            }
            Err(e) => {
                self.host_on = false;
                self.host_error = Some(format!("{e:#}"));
            }
        }
        cx.notify();
    }

    pub fn set_host_enabled(&mut self, on: bool, cx: &mut Context<Self>) {
        if on == self.host_on {
            return;
        }
        if on {
            self.host_start(cx);
            self.cfg.host.enabled = self.host_on;
            // Turned on from the menu bar while a permission is missing: show what to allow.
            if self.permission_needed() {
                self.page = Page::Host;
                let state = cx.entity();
                cx.defer(move |cx| crate::view::open_main_window(&state, cx));
            }
        } else {
            if let Some(h) = self.host() {
                h.stop();
            }
            self.host_on = false;
            self.host_peer = None;
            self.host_error = None;
            self.cfg.host.enabled = false;
        }
        self.cfg.save();
        cx.notify();
    }

    pub fn host_new_password(&mut self, cx: &mut Context<Self>) {
        self.host_set_password(&new_password(), cx);
    }

    /// A password the person chose (checked with `config::check_password`). The Windows system
    /// host takes it from the saved config.
    pub fn host_set_password(&mut self, pw: &str, cx: &mut Context<Self>) {
        self.cfg.host.password = pw.to_string();
        if let Some(h) = self.host() {
            h.set_password(pw);
        }
        self.cfg.save();
        cx.notify();
    }

    pub fn host_disconnect(&mut self) {
        if let Some(h) = self.host() {
            h.disconnect();
        }
    }

    /// This computer's addresses with their link kind.
    pub fn local_addresses(&self) -> Vec<(String, &'static str)> {
        discovery::local_links()
            .into_iter()
            .map(|(ip, kind)| (ip.to_string(), if kind == 1 { "有线" } else if kind == 2 { "Wi-Fi" } else { "" }))
            .collect()
    }

    pub fn host_info_text(&self) -> String {
        let addrs: Vec<String> = self.local_addresses().into_iter().map(|(a, _)| a).collect();
        let port = self.cfg.host.port;
        let addr = match addrs.first() {
            Some(a) if port == DEFAULT_PORT => a.clone(),
            Some(a) => format!("{a}:{port}"),
            None => "（无网络）".into(),
        };
        format!("uulan {}  地址 {}  密码 {}", self.platform.device_name, addr, self.cfg.host.password)
    }
}

#[cfg(test)]
mod tests {
    use super::LoopCheck;

    #[test]
    fn refuses_connections_that_loop_back() {
        let none = LoopCheck { peer: None, peer_name: None, same_name: false };
        assert!(none.refuse("127.0.0.1", 47800).unwrap().contains("自己的地址"));
        assert!(none.refuse("localhost", 47800).is_some());
        assert!(none.refuse("203.0.113.9", 47800).is_none());
        let controlled = LoopCheck { peer: Some("203.0.113.9".parse().unwrap()), peer_name: Some("MacMini".into()), same_name: false };
        assert!(controlled.refuse("203.0.113.9", 47800).unwrap().contains("「MacMini」正在控制这台电脑"));
        assert!(controlled.refuse("203.0.113.10", 47800).is_none());
        // The same computer on another of its addresses, known by name.
        let by_name = LoopCheck { same_name: true, ..controlled };
        assert!(by_name.refuse("203.0.113.10", 47800).is_some());
    }
}
