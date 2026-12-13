//! uulan for macOS: the shared GPUI main window on top of the Swift host and viewer
//! (../host, linked as the static library UulanMac by build.rs; C interface in its FFI.swift).

#[cfg(test)]
mod viewer_files_test;

use uulan_core::config::{Config, Settings};
use uulan_core::files::{self, ClipFiles, ClipShelf, Dir, EventFn, FileEvent, FileLink, PasteStart, Purpose, Transfers};
use uulan_core::placement::{self, Monitor, Rect, WindowPlace};
use uulan_core::proto;
use uulan_core::session::{SessionCtl, SessionEnd, SessionRequest};
use uulan_core::session_ui::{self, Cmd, Viewer};
use uulan_ui::{HostBackend, Permission, Platform};
use serde_json::{json, Value};
use std::ffi::{c_char, c_void, CStr, CString};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

type EventCb = extern "C" fn(*mut c_void, *const c_char);

extern "C" {
    fn ls_init(selftest: bool);
    fn ls_selftest(seconds: i32) -> i32;
    fn ls_free(p: *mut c_char);
    fn ls_computer_name() -> *mut c_char;
    fn ls_interface_kinds() -> *mut c_char;
    fn ls_hevc_decode_supported() -> bool;
    fn ls_hevc_444_supported() -> bool;
    fn ls_monitors_json() -> *mut c_char;
    fn ls_permissions() -> u32;
    fn ls_autostart() -> i32;
    fn ls_set_autostart(on: bool) -> *mut c_char;
    fn ls_open_permission_settings(kind: i32);
    fn ls_host_start(port: u16, password: *const c_char, cb: EventCb, ctx: *mut c_void) -> *mut c_char;
    fn ls_host_stop();
    fn ls_host_disconnect();
    fn ls_host_set_password(password: *const c_char);
    fn ls_viewer_open(json: *const c_char, cb: EventCb, ctx: *mut c_void) -> u64;
    fn ls_viewer_close(id: u64);
    fn ls_viewer_command(id: u64, cmd: *const c_char);
    fn ls_viewer_set_ui(id: u64, ui_json: *const c_char);
    fn ls_viewer_reconnect(id: u64, params_json: *const c_char);
    fn ls_viewer_toast(id: u64, text: *const c_char);
    fn ls_viewer_transfers(id: u64, rows_json: *const c_char);
    fn ls_viewer_send_combo(id: u64, scancodes_json: *const c_char);
    fn ls_viewer_offer_files(id: u64, clip_json: *const c_char);
    fn ls_viewer_withdraw_files(id: u64);
    fn ls_host_paste_files(paths_json: *const c_char);
}

/// Takes ownership of a string returned by the Swift side.
fn take(p: *mut c_char) -> Option<String> {
    if p.is_null() {
        return None;
    }
    let s = unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned();
    unsafe { ls_free(p) };
    Some(s)
}

fn cstr(s: &str) -> CString {
    CString::new(s.replace('\0', "")).unwrap_or_default()
}

/// Once, before the UI starts.
pub fn init(selftest: bool) {
    unsafe { ls_init(selftest) };
    uulan_core::set_log_hook(|s| eprintln!("{s}"));
    // Staged for copy-paste by sessions that did not end cleanly.
    files::clean_stage(&files::stage_root(&std::env::temp_dir()));
    let kinds = take(unsafe { ls_interface_kinds() }).unwrap_or_default();
    uulan_core::discovery::set_interface_kinds(
        kinds
            .lines()
            .filter_map(|l| l.split_once('='))
            .filter_map(|(n, k)| Some((n.to_string(), k.parse().ok()?)))
            .collect(),
    );
}

/// `uulan --selftest`: this Mac's host and viewer against each other over 127.0.0.1
/// (host/Sources/UulanMac/SelfTest.swift). The process exit code: 0 passed, 1 failed, 2 couldn't run.
pub fn selftest(seconds: u32) -> i32 {
    unsafe { ls_selftest(seconds.min(600) as i32) }
}

pub fn hevc_available() -> bool {
    unsafe { ls_hevc_decode_supported() }
}

pub fn hevc_444_available() -> bool {
    unsafe { ls_hevc_444_supported() }
}

pub fn platform() -> Platform {
    Platform {
        device_name: take(unsafe { ls_computer_name() }).unwrap_or_else(|| "Mac".into()),
        os: proto::OS_MAC,
        hevc_available: Arc::new(hevc_available),
        run_session: Arc::new(run_session),
        host: Some(Arc::new(MacHost)),
        session_command: Some(Arc::new(dispatch_app_command)),
        diagnostics: Arc::new(diagnostics),
    }
}

/// For 关于 → 导出日志: ~/Library/Logs/uulan (host.log has the viewer's and the host's output)
/// and what this Mac is; the zip goes into Downloads, where received files go too (no new
/// folder permission prompt, unlike the Desktop).
fn diagnostics() -> uulan_ui::Diagnostics {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let run = |cmd: &str, args: &[&str]| {
        std::process::Command::new(cmd)
            .args(args)
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default()
    };
    let mem: u64 = run("/usr/sbin/sysctl", &["-n", "hw.memsize"]).parse().unwrap_or(0);
    let system = format!(
        "macOS {} ({})\n机型 {}\n芯片 {}\n内存 {} GB\n",
        run("/usr/bin/sw_vers", &["-productVersion"]),
        run("/usr/bin/sw_vers", &["-buildVersion"]),
        run("/usr/sbin/sysctl", &["-n", "hw.model"]),
        run("/usr/sbin/sysctl", &["-n", "machdep.cpu.brand_string"]),
        mem >> 30,
    );
    uulan_ui::Diagnostics {
        log_dirs: vec![("", home.join("Library/Logs/uulan"))],
        system,
        save_dir: Some(home.join("Downloads")),
    }
}

// ---- host ----

struct MacHost;

/// Where host status events go; replaced on every start.
static HOST_STATUS: Mutex<Option<Box<dyn Fn(Option<String>) + Send + Sync>>> = Mutex::new(None);

/// The current viewer's file connection to this Mac: (session token, link).
static HOST_FILES: Mutex<Option<(u32, FileLink)>> = Mutex::new(None);

/// Files copied on this Mac, for the viewer to paste (Swift announces them, see below).
static HOST_SHELF: std::sync::LazyLock<Arc<ClipShelf>> = std::sync::LazyLock::new(|| Arc::new(ClipShelf::default()));

/// Swift (host session, off the main thread): files were copied on this Mac. Keeps them for the
/// viewer and returns the Clipboard message to announce them (free with uulan_free_bytes, from
/// uulan_mobile).
#[no_mangle]
pub unsafe extern "C" fn uulan_host_offer_files(paths_json: *const c_char, len: *mut usize) -> *mut u8 {
    let v: Value = serde_json::from_slice(CStr::from_ptr(paths_json).to_bytes()).unwrap_or(Value::Null);
    let paths: Vec<PathBuf> = v.as_array().map(|a| a.iter().filter_map(|p| p.as_str()).map(PathBuf::from).collect()).unwrap_or_default();
    let clip = if paths.is_empty() {
        ClipFiles::empty()
    } else {
        let c = HOST_SHELF.offer(paths);
        eprintln!("copied here: {} ({:?} files, {:?} bytes), clip {}", c.label(), c.files, c.total, c.id);
        c
    };
    let b = clip.encode().into_boxed_slice();
    *len = b.len();
    Box::into_raw(b) as *mut u8
}

/// Swift (host session, off the main thread): a picture was copied on this Mac (`png`: PNG
/// bytes). Keeps it for the viewer and returns the Clipboard message that announces it (free with
/// uulan_free_bytes); null when it is too big to sync.
#[no_mangle]
pub unsafe extern "C" fn uulan_host_offer_image(png: *const u8, png_len: usize, len: *mut usize) -> *mut u8 {
    if png.is_null() || png_len == 0 {
        return std::ptr::null_mut();
    }
    let Some(clip) = HOST_SHELF.offer_image(std::slice::from_raw_parts(png, png_len)) else {
        return std::ptr::null_mut();
    };
    eprintln!("copied here: a picture ({png_len} bytes), clip {}", clip.id);
    let b = clip.encode().into_boxed_slice();
    *len = b.len();
    Box::into_raw(b) as *mut u8
}

#[no_mangle]
pub unsafe extern "C" fn uulan_host_clear_files() {
    HOST_SHELF.clear();
}

fn host_file_link(token: u32) -> Option<FileLink> {
    HOST_FILES.lock().unwrap().as_ref().filter(|(t, l)| *t == token && !l.is_closed()).map(|(_, l)| l.clone())
}

fn accept_host_file_conn(fd: i32, token: u32) -> bool {
    use std::os::fd::FromRawFd;
    if fd < 0 {
        return false;
    }
    // Swift handed the socket over: it is ours to close from here on.
    let stream = unsafe { std::net::TcpStream::from_raw_fd(fd) };
    // Test hook: UULAN_HOST_FILES_DIR=path receives there, without showing Finder.
    let test_dir = std::env::var_os("UULAN_HOST_FILES_DIR").map(PathBuf::from);
    let quiet = test_dir.is_some();
    let ev: EventFn = Arc::new(move |e: FileEvent| {
        if let Some(line) = e.log_line() {
            eprintln!("{line}");
        }
        match e {
            FileEvent::Done { dir: Dir::Recv, purpose: Purpose::Save, items, .. } if !quiet => {
                if let Some(p) = items.first() {
                    reveal(p);
                }
            }
            // Files the viewer pasted (legacy fallback): onto the pasteboard, then ⌘V where the focus is.
            FileEvent::Paste(items) => {
                let j = cstr(&json!(items.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>()).to_string());
                unsafe { ls_host_paste_files(j.as_ptr()) };
            }
            _ => {}
        }
    });
    let dest: files::DestFn = Arc::new(move |p| match (&test_dir, p) {
        (Some(d), Purpose::Save) => d.clone(),
        _ => files::default_dest(p),
    });
    match FileLink::accept(stream, dest, ev) {
        Ok(link) => {
            link.set_shelf(HOST_SHELF.clone());
            link.set_browse(mac_browse());
            if let Some((_, old)) = HOST_FILES.lock().unwrap().replace((token, link)) {
                old.close();
            }
            true
        }
        Err(e) => {
            eprintln!("files: {e:#}");
            false
        }
    }
}

fn end_host_file_session(token: u32) {
    let mut g = HOST_FILES.lock().unwrap();
    if g.as_ref().is_some_and(|(t, _)| *t == token) {
        if let Some((_, l)) = g.take() {
            l.close();
        }
    }
    HOST_SHELF.clear();
}

#[no_mangle]
pub unsafe extern "C" fn uulan_host_file_accept(fd: i32, token: u32) -> bool {
    accept_host_file_conn(fd, token)
}

#[no_mangle]
pub unsafe extern "C" fn uulan_host_session_end(token: u32) {
    end_host_file_session(token);
}

#[no_mangle]
pub unsafe extern "C" fn uulan_host_files_list(token: u32, clip: u32) -> *mut c_char {
    cstr(&uulan_mobile::list_clip_json(host_file_link(token), clip)).into_raw()
}

#[no_mangle]
pub unsafe extern "C" fn uulan_host_files_fetch(token: u32, clip: u32) -> *mut c_char {
    cstr(&uulan_mobile::fetch_clip_json(host_file_link(token), clip, "the viewer")).into_raw()
}

#[no_mangle]
pub unsafe extern "C" fn uulan_host_files_cancel_recv(token: u32) -> bool {
    host_file_link(token).is_some_and(|l| l.cancel(Dir::Recv))
}

#[no_mangle]
pub unsafe extern "C" fn uulan_host_notice(token: u32, text: *const c_char) {
    if text.is_null() {
        return;
    }
    let s = CStr::from_ptr(text).to_string_lossy();
    if let Some(l) = host_file_link(token) {
        l.notice(&s);
    }
}

/// What the viewer may browse on this Mac: home, Desktop, Documents, Downloads, then the volumes
/// (the startup disk first).
fn mac_browse() -> Arc<files::Browse> {
    use files::EntryKind;
    Arc::new(files::Browse::plain(|| {
        let mut out = Vec::new();
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            let name = home.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "个人".into());
            out.extend(files::place(&name, &home, EntryKind::Place));
            for (name, sub) in [("桌面", "Desktop"), ("文稿", "Documents"), ("下载", "Downloads")] {
                out.extend(files::place(name, &home.join(sub), EntryKind::Place));
            }
        }
        let mut vols: Vec<files::DirEntry> = std::fs::read_dir("/Volumes")
            .map(|rd| {
                rd.flatten()
                    .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
                    .filter_map(|e| {
                        let p = e.path();
                        let root = std::fs::canonicalize(&p).ok().is_some_and(|c| c == std::path::Path::new("/"));
                        files::place(&e.file_name().to_string_lossy(), if root { std::path::Path::new("/") } else { p.as_path() }, EntryKind::Drive)
                    })
                    .collect()
            })
            .unwrap_or_default();
        vols.sort_by(|a, b| (a.path != "/").cmp(&(b.path != "/")).then_with(|| files::natural_cmp(&a.name, &b.name)));
        out.extend(vols);
        out
    }))
}

/// Shows `path` selected in Finder.
fn reveal(path: &std::path::Path) {
    let _ = std::process::Command::new("/usr/bin/open").arg("-R").arg(path).spawn();
}

extern "C" fn host_event(_ctx: *mut c_void, json: *const c_char) {
    let v: Value = serde_json::from_slice(unsafe { CStr::from_ptr(json) }.to_bytes()).unwrap_or(Value::Null);
    let token = v["token"].as_u64().unwrap_or(0) as u32;
    match v["event"].as_str() {
        Some("host_status") => {
            if let Some(f) = HOST_STATUS.lock().unwrap().as_ref() {
                f(v["peer"].as_str().map(str::to_string));
            }
        }
        Some("file_conn") => {
            if let Some(fd) = v["fd"].as_i64().filter(|&fd| fd >= 0) {
                accept_host_file_conn(fd as i32, token);
            }
        }
        Some("file_pull") => {
            let paths: Vec<PathBuf> =
                v["paths"].as_array().map(|a| a.iter().filter_map(|p| p.as_str()).map(PathBuf::from).collect()).unwrap_or_default();
            let own = v["viewers"].as_bool().unwrap_or(false);
            // The viewer asks as soon as its file connection is answered, which can be just before
            // it is in HOST_FILES: wait for it, off the main thread.
            let _ = std::thread::Builder::new().name("host-file-pull".into()).spawn(move || {
                let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
                let link = loop {
                    if let Some(l) = host_file_link(token) {
                        break l;
                    }
                    if std::time::Instant::now() >= until {
                        return eprintln!("file pull without a file connection");
                    }
                    std::thread::sleep(std::time::Duration::from_millis(20));
                };
                if own {
                    link.notice("对方剪贴板里现在是你这台电脑刚复制的文件：要传给对方，直接在对方 Mac 里按 ⌘V 粘贴；要接收对方的文件，先在对方访达里选中它按 ⌘C");
                } else if paths.is_empty() {
                    link.notice("对方 Mac 的剪贴板里没有文件：先在那台 Mac 的访达里选中文件，按 ⌘C 复制");
                } else {
                    link.send(paths);
                }
            });
        }
        Some("session_end") => {
            end_host_file_session(token);
        }
        _ => {}
    }
}

extern "C" {
    fn CFRunLoopRun();
}

/// `uulan --host`: the host without the main window, until the process is killed.
pub fn run_host_cli(port: u16, password: &str) -> anyhow::Result<()> {
    MacHost.start(port, password, Box::new(|peer| eprintln!("host: {}", peer.as_deref().unwrap_or("no session"))))?;
    eprintln!("uulan host listening on TCP {port}");
    unsafe { CFRunLoopRun() };
    Ok(())
}

impl HostBackend for MacHost {
    fn autostart(&self) -> Option<bool> {
        match unsafe { ls_autostart() } {
            1 => Some(true),
            0 | 2 => Some(false),
            _ => None,
        }
    }

    fn set_autostart(&self, on: bool) -> Result<(), String> {
        take(unsafe { ls_set_autostart(on) }).map_or(Ok(()), Err)
    }

    fn start(&self, port: u16, password: &str, on_status: Box<dyn Fn(Option<String>) + Send + Sync>) -> anyhow::Result<()> {
        *HOST_STATUS.lock().unwrap() = Some(on_status);
        let pw = cstr(password);
        match take(unsafe { ls_host_start(port, pw.as_ptr(), host_event, std::ptr::null_mut()) }) {
            None => Ok(()),
            Some(e) => anyhow::bail!("无法开启被控端：{e}"),
        }
    }

    fn stop(&self) {
        unsafe { ls_host_stop() };
    }

    fn disconnect(&self) {
        unsafe { ls_host_disconnect() };
    }

    fn set_password(&self, password: &str) {
        let pw = cstr(password);
        unsafe { ls_host_set_password(pw.as_ptr()) };
    }

    fn permissions(&self) -> Vec<Permission> {
        let p = unsafe { ls_permissions() };
        vec![
            Permission {
                name: "屏幕录制",
                granted: p & 1 != 0,
                required: true,
                hint: "未允许：对方看不到这台 Mac 的画面",
                action: "打开系统设置",
                done: "已允许",
                warning: None,
            },
            Permission {
                name: "辅助功能",
                granted: p & 2 != 0,
                required: true,
                hint: "未允许：对方的键盘和鼠标操作无效",
                action: "打开系统设置",
                done: "已允许",
                warning: None,
            },
        ]
    }

    fn open_permission_settings(&self, index: usize) {
        unsafe { ls_open_permission_settings(index as i32) };
    }
}

// ---- viewer ----

/// The open viewer window, for the 远程 menu (0: none).
static ACTIVE_VIEWER: AtomicU64 = AtomicU64::new(0);
/// Event channel of the active Mac session so macOS app-menu commands go through the same
/// authoritative `session_ui` state machine as the in-session toolbar/menus.
/// Tagged with the session's serial so a session that ends doesn't clear a newer one's channel.
static ACTIVE_SESSION_TX: Mutex<Option<(u64, mpsc::Sender<Value>)>> = Mutex::new(None);
static SESSION_SERIAL: AtomicU64 = AtomicU64::new(1);

fn dispatch_app_command(cmd: &str) {
    let mapped = match cmd {
        "fullscreen" => Some(Cmd::Fullscreen),
        "game" => Some(Cmd::Game),
        "swap" => Some(Cmd::SwapCtrlCmd),
        "stats" => Some(Cmd::Stats),
        "toolbar" => Some(Cmd::Toolbar),
        "minimize" => Some(Cmd::Minimize),
        "close" | "disconnect" => Some(Cmd::Disconnect),
        "refresh" => Some(Cmd::Refresh),
        _ => None,
    };
    if let Some(c) = mapped {
        if let Some((_, tx)) = ACTIVE_SESSION_TX.lock().unwrap().as_ref() {
            if tx.send(json!({ "event": "cmd", "id": c.id() })).is_ok() {
                return;
            }
        }
    }
    let id = ACTIVE_VIEWER.load(Relaxed);
    if id != 0 {
        let c = cstr(cmd);
        unsafe { ls_viewer_command(id, c.as_ptr()) };
    }
}

/// Called by Swift from any thread; ctx is a Box<Sender>, freed with the last ("closed") event.
extern "C" fn viewer_event(ctx: *mut c_void, json: *const c_char) {
    let v: Value = serde_json::from_slice(unsafe { CStr::from_ptr(json) }.to_bytes()).unwrap_or(Value::Null);
    let last = v["event"] == "closed";
    let tx = ctx as *mut mpsc::Sender<Value>;
    unsafe {
        let _ = (*tx).send(v);
        if last {
            drop(Box::from_raw(tx));
        }
    }
}

fn parse_rect(v: &Value) -> Option<Rect> {
    let a = v.as_array()?;
    if a.len() != 4 {
        return None;
    }
    Some(Rect::new(
        a[0].as_i64()? as i32,
        a[1].as_i64()? as i32,
        a[2].as_i64()? as i32,
        a[3].as_i64()? as i32,
    ))
}

fn resolve_window_placement(req: &mut SessionRequest) -> Option<Value> {
    struct MacMon {
        info: Monitor,
        display_id: u32,
        screen: Option<(u16, u16, u16)>,
    }
    let text = take(unsafe { ls_monitors_json() })?;
    let arr: Vec<Value> = serde_json::from_str(&text).ok()?;
    let mons: Vec<MacMon> = arr
        .into_iter()
        .filter_map(|m| {
            let id = m["id"].as_str()?.to_string();
            let rect = parse_rect(&m["rect"])?;
            let work = parse_rect(&m["work"])?;
            let primary = m["primary"].as_bool().unwrap_or(false);
            let display_id = m["display_id"].as_u64().unwrap_or(0) as u32;
            let sw = m["screen_w"].as_u64().unwrap_or(0) as u16;
            let sh = m["screen_h"].as_u64().unwrap_or(0) as u16;
            let sc = m["screen_scale"].as_u64().unwrap_or(100) as u16;
            let screen = (sw > 0 && sh > 0).then_some((sw, sh, sc.max(100)));
            Some(MacMon {
                info: Monitor { id, rect, work, primary, overhang: 0 },
                display_id,
                screen,
            })
        })
        .collect();
    let list: Vec<Monitor> = mons.iter().map(|m| m.info.clone()).collect();
    let host = placement::host_key(&req.addr, req.port);
    let target = placement::choose(&req.settings.window_places, &host, &list)?;
    let mon = &mons[target.monitor];
    if let Some(sc) = mon.screen {
        req.screen = Some(sc);
    }
    Some(json!({
        "display_id": mon.display_id,
        "rect": target.rect.map(|r| json!([r.left, r.top, r.right, r.bottom])),
        "maximized": target.maximized,
    }))
}

fn viewer_params_json(req: &SessionRequest, game: bool, window_place: Option<&Value>) -> String {
    let p = req.params(game);
    let mut obj = json!({
        "host": req.addr,
        "port": req.port,
        "password": p.password,
        "width": p.width,
        "height": p.height,
        "fps": p.fps,
        "kbps": p.bitrate_kbps,
        "hevc": p.hevc,
        "chroma_444": p.hevc && p.chroma_444 && hevc_444_available(),
        "video_transport": p.video_transport.id(),
        "audio": p.audio,
        "clipboard": p.clipboard,
        "display_id": p.display_id,
        "cursor_in_video": p.cursor_in_video,
        "swap_ctrl_cmd": req.settings.swap_ctrl_cmd,
        "show_stats": req.settings.show_stats,
        "show_toolbar": req.settings.show_toolbar,
        "edge_pos": req.settings.edge_pos,
        "fullscreen": req.settings.fullscreen,
    });
    if let Some((sw, sh, sc)) = p.screen {
        obj["screen_w"] = json!(sw);
        obj["screen_h"] = json!(sh);
        obj["screen_scale"] = json!(sc);
    }
    if let Some(wp) = window_place {
        obj["window_place"] = wp.clone();
    }
    obj.to_string()
}

fn save_settings(settings: &Settings) {
    let mut cfg = Config::load();
    cfg.settings = settings.clone();
    cfg.save();
}

enum FileJob {
    Send(Vec<PathBuf>),
    /// Copied here, pasted in the session (the pasteboard's change count tells copies apart).
    Paste(Vec<PathBuf>, u64),
    /// Copied on the host: offered on this Mac's pasteboard (tagged with Swift's hostClipGen).
    Offer(ClipFiles, u64),
    Pull,
    /// 从对方下载…: the sheet that browses the host's files.
    Browse,
}

/// Finder waits while files copied on the host are fetched for a paste (and gives up after a
/// very long wait): bigger copies are not offered on the pasteboard; 文件 › 接收对方复制的文件 takes them.
const MAC_PASTE_LIMIT: u64 = 1 << 30;

/// The viewer window's command for privacy mode `mode` (PRIVACY_MODE_*), with the size of 超级屏.
fn privacy_cmd(mode: u8, screen: Option<crate::session::Screen>) -> String {
    match (mode, screen) {
        (proto::PRIVACY_MODE_COVER, _) => "privacy_on".into(),
        (proto::PRIVACY_MODE_DISPLAYS_OFF, Some((w, h, scale))) => format!("super_screen {w} {h} {scale}"),
        (proto::PRIVACY_MODE_DISPLAYS_OFF, None) => "privacy_dark".into(),
        _ => "privacy_off".into(),
    }
}

struct MacSession {
    id: u64,
    /// Back to this session's own event loop (file connection results and events).
    tx: mpsc::Sender<Value>,
    /// The host's privacy screen (re-applied after an in-place reconnect). The answers' notes and
    /// the fallback for older hosts come from mobile-ffi's own copy.
    privacy: crate::session::Privacy,
    /// Where and with which token the file connection goes (from "connected" / "reconnected").
    file_target: Option<(SocketAddr, u32)>,
    /// Both sides support bidirectional virtual file clipboard (F_FILE_CLIP_BIDIR).
    file_clip_bidir: bool,
    /// The host answers FILE_DIR (从对方下载…).
    file_browse: bool,
    /// Bumped on every (re)connect: a file connection opened for an older one is dropped.
    conn_gen: u64,
    files: Option<(u64, FileLink)>,
    file_jobs: Vec<FileJob>,
    files_connecting: bool,
    /// The file connection being opened hands its result over here (with its generation).
    files_slot: Arc<Mutex<Option<(u64, Result<FileLink, String>)>>>,
    /// Events of the file connection, taken in on this thread ("file_events").
    file_events: Arc<Mutex<VecDeque<FileEvent>>>,
    /// The batches under way, shown in the window's transfer bar.
    transfers: Transfers,
    req: SessionRequest,
    good: SessionRequest,
    good_game: bool,
    stream: Option<session_ui::Stream>,
    fullscreen: bool,
    game: bool,
    reconnecting: bool,
    again: bool,
    game_reconnect: bool,
}

fn params_key(
    p: &uulan_core::net::Params,
) -> (u16, u16, u16, u32, bool, bool, uulan_core::config::VideoTransport, bool, bool, u32, bool) {
    (
        p.width,
        p.height,
        p.fps,
        p.bitrate_kbps,
        p.hevc,
        p.chroma_444,
        p.video_transport,
        p.audio,
        p.clipboard,
        p.display_id,
        p.cursor_in_video,
    )
}

impl MacSession {
    fn new(id: u64, req: SessionRequest, tx: mpsc::Sender<Value>) -> Self {
        let fullscreen = req.settings.fullscreen;
        let good = req.clone();
        Self {
            id,
            tx,
            privacy: Default::default(),
            file_target: None,
            file_clip_bidir: false,
            file_browse: false,
            conn_gen: 0,
            files: None,
            file_jobs: Vec::new(),
            files_connecting: false,
            files_slot: Arc::new(Mutex::new(None)),
            file_events: Arc::new(Mutex::new(VecDeque::new())),
            transfers: Transfers::default(),
            req,
            good,
            good_game: false,
            stream: None,
            fullscreen,
            game: false,
            reconnecting: false,
            again: false,
            game_reconnect: false,
        }
    }

    fn push_ui(&self) {
        let st = session_ui::State {
            viewer: Viewer::Mac,
            settings: &self.req.settings,
            stream: self.stream.as_ref(),
            resolution_overridden: self.req.size_override.is_some(),
            hevc_available: self.req.hevc_available,
            hevc_444_available: hevc_444_available(),
            fullscreen: self.fullscreen,
            game: self.game,
            privacy: self.privacy,
            transfers: self.transfers_active(),
        };
        let j = cstr(&session_ui::ui_json(&st).to_string());
        unsafe { ls_viewer_set_ui(self.id, j.as_ptr()) };
    }

    fn toast(&self, msg: &str) {
        let s = cstr(msg);
        unsafe { ls_viewer_toast(self.id, s.as_ptr()) };
    }

    fn viewer_cmd(&self, cmd: &str) {
        let s = cstr(cmd);
        unsafe { ls_viewer_command(self.id, s.as_ptr()) };
    }

    fn start_reconnect(&mut self, for_game: bool) {
        if self.reconnecting {
            self.again = true;
            return;
        }
        self.reconnecting = true;
        self.game_reconnect = for_game;
        if !for_game {
            self.toast("正在应用新设置…");
        }
        let j = cstr(&viewer_params_json(&self.req, self.game, None));
        unsafe { ls_viewer_reconnect(self.id, j.as_ptr()) };
    }

    fn on_connected(&mut self, v: &Value, ctl: &SessionCtl, end: &mut SessionEnd, reconnected: bool) {
        self.install_connected(v, ctl, end, reconnected, true);
    }

    fn install_connected(
        &mut self,
        v: &Value,
        ctl: &SessionCtl,
        end: &mut SessionEnd,
        reconnected: bool,
        show_switch_toast: bool,
    ) {
        let host_name = v["host_name"].as_str().unwrap_or("").to_string();
        let host_os = v["host_os"].as_u64().unwrap_or(proto::OS_MAC as u64) as u8;
        let display_id = v["display_id"].as_u64().unwrap_or(0) as u32;
        let width = v["width"].as_u64().unwrap_or(0) as u32;
        let height = v["height"].as_u64().unwrap_or(0) as u32;
        let fps = v["fps"].as_u64().unwrap_or(0) as u32;
        let kbps = v["kbps"].as_u64().unwrap_or(0) as u32;
        let hevc = v["hevc"].as_bool().unwrap_or(false);
        let chroma_444 = v["chroma_444"].as_bool().unwrap_or(false);
        let video_tcp = v["video_tcp"].as_bool().unwrap_or(false);
        let displays: Vec<proto::DisplayInfo> = v["displays"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|d| proto::DisplayInfo {
                        id: d["id"].as_u64().unwrap_or(0) as u32,
                        width: d["width"].as_u64().unwrap_or(0) as u16,
                        height: d["height"].as_u64().unwrap_or(0) as u16,
                        main: d["main"].as_bool().unwrap_or(false),
                        name: d["name"].as_str().unwrap_or("").to_string(),
                    })
                    .collect()
            })
            .unwrap_or_default();

        // A new session on the host: new token, the old file connection is gone with the old one
        // (and with it the files copied on the host that were offered on this pasteboard).
        self.conn_gen += 1;
        self.file_jobs.clear();
        self.files_connecting = false;
        if let Some((_, l)) = self.files.take() {
            l.close();
        }
        uulan_mobile::set_viewer_link(self.id, None);
        unsafe { ls_viewer_withdraw_files(self.id) };
        let token = v["token"].as_u64().unwrap_or(0) as u32;
        self.file_clip_bidir = v["file_clip_bidir"].as_bool().unwrap_or(false);
        self.file_browse = v["file_browse"].as_bool().unwrap_or(false);
        self.file_target = v["peer_ip"]
            .as_str()
            .and_then(|ip| ip.parse::<std::net::Ipv4Addr>().ok())
            .filter(|_| token != 0)
            .map(|ip| (SocketAddr::from((ip, self.req.port)), token));
        if self.file_clip_bidir {
            self.ensure_file_link();
        }
        if let Some(mode) = self.privacy.reapply() {
            self.viewer_cmd(&privacy_cmd(mode, self.privacy.screen)); // the host turned it off with the old session
        }

        self.req.display_id = display_id;
        if let Some(d) = displays.iter().find(|d| d.id == display_id) {
            self.req.native = Some((d.width as u32, d.height as u32));
        }

        end.host_name = Some(host_name.clone());
        end.host_os = Some(host_os);
        end.display_id = display_id;
        end.displays = displays.clone();

        let codec_name = if hevc {
            if chroma_444 { "HEVC 4:4:4" } else { "HEVC" }
        } else if chroma_444 {
            "H.264 4:4:4"
        } else {
            "H.264"
        };
        *ctl.status.lock().unwrap() = format!(
            "{} {}×{} @ {} fps · {} Mbit/s · {}",
            host_name,
            width,
            height,
            fps,
            kbps / 1000,
            codec_name
        );

        self.stream = Some(session_ui::Stream {
            host_name,
            host_os,
            width,
            height,
            fps,
            kbps,
            hevc,
            chroma_444,
            video_tcp,
            display_id,
            displays,
            decoder: None,
        });
        self.good = self.req.clone();
        self.good_game = self.game;
        *ctl.host_os.lock().unwrap() = Some(host_os);

        let was_reconnecting = std::mem::replace(&mut self.reconnecting, false);
        let was_game = std::mem::replace(&mut self.game_reconnect, false);
        save_settings(&self.req.settings);
        self.push_ui();

        if !reconnected {
            ACTIVE_VIEWER.store(self.id, Relaxed);
            ctl.connected.store(true, Relaxed);
            ctl.notify();
        } else {
            ctl.notify();
            if was_reconnecting {
                if std::mem::replace(&mut self.again, false) {
                    self.start_reconnect(false);
                } else if was_game {
                    self.toast(if self.game {
                        "游戏模式：鼠标已锁定，⌃⌥⇧G 退出"
                    } else {
                        "已退出游戏模式"
                    });
                } else if show_switch_toast {
                    self.toast(&format!(
                        "已切换：{}×{} @ {} fps · {}",
                        width,
                        height,
                        fps,
                        codec_name
                    ));
                }
            }
        }
    }

    fn on_reconnect_failed(&mut self, v: &Value, ctl: &SessionCtl, end: &mut SessionEnd) {
        self.reconnecting = false;
        self.again = false;
        self.game_reconnect = false;
        let restored = v["restored"].as_bool().unwrap_or(false);
        let err = v["error"].as_str().unwrap_or("连接失败");
        self.req = self.good.clone();
        if self.game != self.good_game {
            self.game = self.good_game;
            self.viewer_cmd(if self.game { "game_on" } else { "game_off" });
        }
        if restored && v["info"].is_object() {
            self.install_connected(&v["info"], ctl, end, true, false);
            self.toast("新设置无法生效，已恢复原设置");
            return;
        }
        save_settings(&self.req.settings);
        self.push_ui();
        if restored {
            self.toast("新设置无法生效，已恢复原设置");
        } else {
            self.toast(&format!("切换失败：{err}"));
        }
    }

    fn on_cmd(&mut self, cmd: Cmd) {
        let before = params_key(&self.req.params(self.game));
        if let Some(need_reconnect) = session_ui::apply(cmd, &mut self.req.settings, self.game) {
            match cmd {
                Cmd::Resolution(_) => self.req.size_override = None,
                Cmd::Quality(_) => self.req.bitrate_override = None,
                Cmd::Stats => self.viewer_cmd(if self.req.settings.show_stats { "stats_on" } else { "stats_off" }),
                Cmd::SwapCtrlCmd => {
                    let effective = self.req.settings.swap_ctrl_cmd
                        && self.stream.as_ref().is_some_and(|s| s.host_os != proto::OS_MAC);
                    self.viewer_cmd(if effective { "swap_on" } else { "swap_off" });
                }
                Cmd::Clipboard => {
                    self.viewer_cmd(if self.req.settings.clipboard { "clipboard_on" } else { "clipboard_off" });
                }
                _ => {}
            }
            save_settings(&self.req.settings);
            self.push_ui();
            if need_reconnect && params_key(&self.req.params(self.game)) != before {
                self.start_reconnect(false);
            }
            return;
        }
        match cmd {
            Cmd::Display(k) => {
                let target = self.stream.as_ref().and_then(|s| s.displays.get(k)).cloned();
                if let Some(d) = target {
                    if self.req.display_id != d.id {
                        self.req.display_id = d.id;
                        self.req.native = Some((d.width as u32, d.height as u32));
                        self.push_ui();
                        self.start_reconnect(false);
                    }
                }
            }
            Cmd::Fullscreen => self.viewer_cmd("fullscreen"),
            Cmd::Game => {
                self.game = !self.game;
                self.viewer_cmd(if self.game { "game_on" } else { "game_off" });
                self.push_ui();
                if !self.req.settings.cursor_in_video {
                    // Do not mutate saved settings.cursor_in_video: req.params(self.game) ORs it.
                    self.start_reconnect(true);
                } else {
                    self.toast(if self.game {
                        "游戏模式：鼠标已锁定，⌃⌥⇧G 退出"
                    } else {
                        "已退出游戏模式"
                    });
                }
            }
            Cmd::Minimize => self.viewer_cmd("minimize"),
            Cmd::Privacy | Cmd::DisplayOff => {
                use crate::proto::{PRIVACY_MODE_COVER, PRIVACY_MODE_DISPLAYS_OFF};
                let mode = if cmd == Cmd::DisplayOff { PRIVACY_MODE_DISPLAYS_OFF } else { PRIVACY_MODE_COVER };
                let (send, note) = self.privacy.toggle(mode);
                self.toast(note);
                self.viewer_cmd(&privacy_cmd(send, self.privacy.screen));
            }
            Cmd::SuperScreen(k) => {
                if let Some((_, screen)) = crate::session::SUPER_SCREENS.get(k) {
                    let (send, note) = self.privacy.super_screen(*screen);
                    self.toast(note);
                    self.viewer_cmd(&privacy_cmd(send, self.privacy.screen));
                }
            }
            Cmd::PickPrivacyImage => self.viewer_cmd("pick_privacy_image"),
            Cmd::ClearPrivacyImage => match crate::config::set_privacy_image(None) {
                Ok(()) => {
                    self.viewer_cmd("sync_privacy_image");
                    self.toast("隐私屏已恢复为黑屏");
                    self.push_ui();
                }
                Err(e) => self.toast(&e),
            },
            // The Mac panel picks files and folders alike.
            Cmd::SendFiles | Cmd::SendFolder => self.viewer_cmd("pick_files"),
            Cmd::PullFiles => self.file_job(FileJob::Pull),
            Cmd::BrowseFiles => self.browse_files(),
            Cmd::CancelFiles => self.cancel_files(None),
            Cmd::Disconnect => unsafe { ls_viewer_close(self.id) },
            Cmd::Refresh => self.viewer_cmd("refresh"),
            Cmd::Combo(k) => {
                let host_os = self.stream.as_ref().map_or(proto::OS_MAC, |s| s.host_os);
                if let Some(combo) = session_ui::combos(host_os).get(k) {
                    let j = cstr(&json!(combo.scancodes).to_string());
                    unsafe { ls_viewer_send_combo(self.id, j.as_ptr()) };
                }
            }
            _ => {}
        }
    }
}

impl MacSession {
    /// The host's answer, with mobile-ffi's note for it.
    fn on_privacy(&mut self, state: u8, note: &str) {
        let was = std::mem::replace(&mut self.privacy.state, state);
        if !note.is_empty() {
            self.toast(note);
        }
        if state != was {
            self.push_ui();
        }
    }

    /// Ensures the file connection is open (or connecting) so the host can reach our ClipShelf.
    fn ensure_file_link(&mut self) {
        let Some((addr, token)) = self.file_target else { return };
        if let Some((g, link)) = &self.files {
            if *g == self.conn_gen && !link.is_closed() {
                return;
            }
        }
        if std::mem::replace(&mut self.files_connecting, true) {
            return;
        }
        self.connect_file_link(addr, token);
    }

    fn connect_file_link(&mut self, addr: SocketAddr, token: u32) {
        let (tx, slot, gen) = (self.tx.clone(), self.files_slot.clone(), self.conn_gen);
        let queue = self.file_events.clone();
        let _ = std::thread::Builder::new().name("files-connect".into()).spawn(move || {
            let etx = std::sync::Mutex::new(tx.clone());
            let ev: EventFn = Arc::new(move |e: FileEvent| {
                queue.lock().unwrap().push_back(e);
                let _ = etx.lock().unwrap().send(json!({ "event": "file_events" }));
            });
            let r = FileLink::connect(addr, token, Arc::new(files::default_dest), ev).map_err(|e| format!("{e:#}"));
            *slot.lock().unwrap() = Some((gen, r));
            let _ = tx.send(json!({ "event": "files_link" }));
        });
    }

    /// Runs `job` on the file connection, opening it first if need be (off this thread).
    fn file_job(&mut self, job: FileJob) {
        let Some((addr, token)) = self.file_target else {
            return self.toast("未连接，无法传输文件");
        };
        if let Some((g, link)) = &self.files {
            if *g == self.conn_gen && !link.is_closed() {
                let link = link.clone();
                return self.run_file_job(&link, job);
            }
        }
        self.file_jobs.push(job);
        if std::mem::replace(&mut self.files_connecting, true) {
            return;
        }
        self.connect_file_link(addr, token);
    }

    fn on_files_link(&mut self) {
        let Some((gen, r)) = self.files_slot.lock().unwrap().take() else { return };
        self.files_connecting = false;
        let jobs = std::mem::take(&mut self.file_jobs);
        match r {
            Ok(link) if gen == self.conn_gen => {
                uulan_mobile::set_viewer_link(self.id, Some(link.clone()));
                for j in jobs {
                    self.run_file_job(&link, j);
                }
                if let Some((_, old)) = self.files.replace((gen, link)) {
                    old.close();
                }
            }
            Ok(link) => {
                link.close();
                if !jobs.is_empty() {
                    self.toast("连接已重建，请再操作一次");
                }
            }
            Err(e) => self.toast(&format!("无法传输文件：{e}")),
        }
    }

    fn run_file_job(&mut self, link: &FileLink, job: FileJob) {
        match job {
            FileJob::Send(paths) => {
                if !link.send(paths) {
                    self.toast("文件传输连接已断开");
                }
            }
            FileJob::Paste(paths, key) => match link.paste(paths, key) {
                PasteStart::Sending | PasteStart::Again => {}
                PasteStart::Busy => self.toast("这些文件还在传往对方电脑，传完会自动粘贴"),
                PasteStart::Closed => self.toast("文件传输连接已断开"),
            },
            FileJob::Offer(clip, gen) => {
                let mut obj = uulan_mobile::clip_json(&clip);
                obj["gen"] = json!(gen);
                let j = cstr(&obj.to_string());
                unsafe { ls_viewer_offer_files(self.id, j.as_ptr()) };
            }
            FileJob::Pull => {
                self.toast("正在接收对方复制的文件…");
                self.viewer_cmd("file_pull");
            }
            FileJob::Browse => self.viewer_cmd("browse_files"),
        }
    }

    /// 从对方下载…: needs a host that answers FILE_DIR.
    fn browse_files(&mut self) {
        if self.file_browse {
            self.file_job(FileJob::Browse);
        } else {
            self.toast("对方的 uulan 版本较旧，不能浏览它的文件；请先更新对方，或在对方电脑上复制文件后用「接收对方复制的文件」");
        }
    }

    /// Files were copied on the host: offered on this Mac's pasteboard (fetched when pasted),
    /// unless too big to wait for in Finder.
    fn on_host_copied(&mut self, clip: ClipFiles, gen: u64) {
        // Drop any older queued Offer so it cannot run after a newer announcement/withdrawal.
        self.file_jobs.retain(|j| !matches!(j, FileJob::Offer(..)));
        if clip.tops.is_empty() {
            unsafe { ls_viewer_withdraw_files(self.id) };
            return;
        }
        match clip.total {
            Some(t) if t > MAC_PASTE_LIMIT => {
                unsafe { ls_viewer_withdraw_files(self.id) };
                let size = files::size(t);
                self.toast(&format!(
                    "对方复制的{}（{size}）超过直接粘贴上限（1 GB），请用「文件 › 接收对方复制的文件」或「从对方下载…」",
                    clip.label()
                ));
            }
            Some(t) => {
                if t > (256 << 20) {
                    let size = files::size(t);
                    self.toast(&format!(
                        "对方复制了{}（{size}），直接粘贴时将按需传输",
                        clip.label()
                    ));
                }
                self.file_job(FileJob::Offer(clip, gen));
            }
            None => {
                self.toast(&format!(
                    "对方复制了{}（文件较多），直接粘贴时将按需传输",
                    clip.label()
                ));
                self.file_job(FileJob::Offer(clip, gen));
            }
        }
    }

    /// File connection events: batches under way go to the transfer bar, the rest (done,
    /// failed, cancelled, notices) to toasts.
    fn on_file_events(&mut self) {
        let evs: Vec<FileEvent> = self.file_events.lock().unwrap().drain(..).collect();
        let was = self.transfers_active();
        let mut changed = false;
        for e in evs {
            if let Some(line) = e.log_line() {
                eprintln!("{line}");
            }
            changed |= self.transfers.apply(&e);
            if let Some(m) = e.message().filter(|_| !e.is_progress()) {
                self.toast(&m);
            }
            // In fullscreen Finder would come up over the session; the toast says where they are.
            if let (FileEvent::Done { dir: Dir::Recv, purpose: Purpose::Save, items, .. }, false) = (&e, self.fullscreen) {
                if let Some(p) = items.first() {
                    reveal(p);
                }
            }
        }
        if changed {
            self.push_transfers();
        }
        if self.transfers_active() != was {
            self.push_ui(); // 取消所有传输 is enabled only with something under way
        }
    }

    fn transfers_active(&self) -> bool {
        self.transfers.is_active() || self.file_jobs.iter().any(|j| matches!(j, FileJob::Send(_) | FileJob::Paste(..)))
    }

    fn push_transfers(&self) {
        let j = cstr(&self.transfers.to_json().to_string());
        unsafe { ls_viewer_transfers(self.id, j.as_ptr()) };
    }

    /// 取消 on a row of the transfer bar (`Some(dir)`), or 取消所有传输 (None).
    fn cancel_files(&mut self, dir: Option<Dir>) {
        let was = self.transfers_active();
        let mut any = false;
        if dir != Some(Dir::Recv) {
            // Still waiting for the file connection to open.
            let n = self.file_jobs.len();
            self.file_jobs.retain(|j| !matches!(j, FileJob::Send(_) | FileJob::Paste(..)));
            any |= self.file_jobs.len() != n;
        }
        let dirs = match dir {
            Some(d) => vec![d],
            None => vec![Dir::Send, Dir::Recv],
        };
        if let Some((_, link)) = self.files.as_ref().filter(|(_, l)| !l.is_closed()) {
            for d in dirs {
                if link.cancel(d) {
                    any = true;
                    self.transfers.set_cancelling(d);
                }
            }
        }
        if !any {
            self.toast("没有正在进行的文件传输");
        }
        self.push_transfers();
        if self.transfers_active() != was {
            self.push_ui();
        }
    }
}

/// One viewer session in a Swift window, from connect to close (on the session thread).
fn run_session(mut req: SessionRequest, ctl: SessionCtl) -> SessionEnd {
    req.resolve_native();
    let window_place = resolve_window_placement(&mut req);
    let params = viewer_params_json(&req, false, window_place.as_ref());
    let mut end = SessionEnd {
        settings: req.settings.clone(),
        display_id: req.display_id,
        host_name: None,
        displays: Vec::new(),
        host_os: None,
        error: None,
    };
    let (tx, rx) = mpsc::channel::<Value>();
    let serial = SESSION_SERIAL.fetch_add(1, Relaxed);
    *ACTIVE_SESSION_TX.lock().unwrap() = Some((serial, tx.clone()));
    let own_tx = tx.clone();
    let ctx = Box::into_raw(Box::new(tx)) as *mut c_void;
    let json = cstr(&params);
    let id = unsafe { ls_viewer_open(json.as_ptr(), viewer_event, ctx) };
    let mut sess = MacSession::new(id, req, own_tx);
    *ctl.status.lock().unwrap() = format!("正在连接 {}…", sess.req.addr);
    let mut last_privacy_rev = ctl.privacy_image_rev.load(Relaxed);
    let mut close_sent = false;
    loop {
        let rev = ctl.privacy_image_rev.load(Relaxed);
        if rev != last_privacy_rev && sess.stream.is_some() {
            last_privacy_rev = rev;
            sess.viewer_cmd("sync_privacy_image");
            sess.push_ui();
        }
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(v) if v["event"] == "connected" => {
                sess.on_connected(&v, &ctl, &mut end, false);
            }
            Ok(v) if v["event"] == "reconnected" => {
                sess.on_connected(&v, &ctl, &mut end, true);
            }
            Ok(v) if v["event"] == "reconnect_failed" => {
                sess.on_reconnect_failed(&v, &ctl, &mut end);
            }
            Ok(v) if v["event"] == "chroma" => {
                let c444 = v["chroma_444"].as_bool().unwrap_or(false);
                if let Some(s) = sess.stream.as_mut() {
                    if s.chroma_444 != c444 {
                        s.chroma_444 = c444;
                        sess.push_ui();
                    }
                }
                sess.toast(if c444 { "画面色彩已切换为 4:4:4" } else { "对方编码不支持当前尺寸 4:4:4，已回退为 4:2:0" });
            }
            Ok(v) if v["event"] == "cmd" => {
                if let Some(cmd) = v["id"].as_u64().and_then(|n| Cmd::from_id(n as u32)) {
                    sess.on_cmd(cmd);
                }
            }
            Ok(v) if v["event"] == "privacy" => {
                sess.on_privacy(v["state"].as_u64().unwrap_or(0) as u8, v["note"].as_str().unwrap_or(""));
            }
            Ok(v) if v["event"] == "privacy_image" => {
                if let Some(p) = v["path"].as_str().filter(|s| !s.is_empty()) {
                    match uulan_ui::set_privacy_image_file(std::path::Path::new(p)) {
                        Ok(()) => {
                            sess.viewer_cmd("sync_privacy_image");
                            sess.toast("隐私屏图片已更新（开启隐私屏时将在对方电脑显示）");
                            sess.push_ui();
                        }
                        Err(e) => sess.toast(&e),
                    }
                }
            }
            Ok(v) if v["event"] == "files" => {
                let paths: Vec<PathBuf> = v["paths"]
                    .as_array()
                    .map(|a| a.iter().filter_map(|p| p.as_str()).map(PathBuf::from).collect())
                    .unwrap_or_default();
                if !paths.is_empty() {
                    sess.file_job(FileJob::Send(paths));
                }
            }
            Ok(v) if v["event"] == "paste_files" => {
                let paths: Vec<PathBuf> = v["paths"]
                    .as_array()
                    .map(|a| a.iter().filter_map(|p| p.as_str()).map(PathBuf::from).collect())
                    .unwrap_or_default();
                if !paths.is_empty() {
                    eprintln!("paste: {} item(s) copied here", paths.len());
                    sess.file_job(FileJob::Paste(paths, v["key"].as_u64().unwrap_or(0)));
                }
            }
            Ok(v) if v["event"] == "host_copied" => {
                if let Some(clip) = uulan_mobile::clip_from_json(&v["clip"]) {
                    let gen = v["clip"]["gen"].as_u64().unwrap_or(0);
                    sess.on_host_copied(clip, gen);
                }
            }
            Ok(v) if v["event"] == "host_text" => {
                sess.file_jobs.retain(|j| !matches!(j, FileJob::Offer(..)));
            }
            Ok(v) if v["event"] == "ensure_file_link" => sess.ensure_file_link(),
            Ok(v) if v["event"] == "files_link" => sess.on_files_link(),
            Ok(v) if v["event"] == "file_events" => sess.on_file_events(),
            Ok(v) if v["event"] == "file_cancel" => {
                sess.cancel_files(Some(if v["dir"] == "recv" { Dir::Recv } else { Dir::Send }));
            }
            Ok(v) if v["event"] == "edge_pos" => {
                if let Some(pos) = v["pos"].as_f64() {
                    sess.req.settings.edge_pos = (pos as f32).clamp(0.0, 1.0);
                    save_settings(&sess.req.settings);
                }
            }
            Ok(v) if v["event"] == "window_state" => {
                let mut changed = false;
                if let Some(fs) = v["fullscreen"].as_bool() {
                    if sess.fullscreen != fs {
                        sess.fullscreen = fs;
                        sess.req.settings.fullscreen = fs;
                        save_settings(&sess.req.settings);
                        changed = true;
                    }
                }
                if let Some(g) = v["game"].as_bool() {
                    if sess.game != g {
                        sess.game = g;
                        changed = true;
                    }
                }
                if changed {
                    sess.push_ui();
                }
            }
            Ok(v) if v["event"] == "closed" => {
                end.error = v["error"].as_str().map(str::to_string);
                if let Some(pos) = v["edge_pos"].as_f64() {
                    sess.req.settings.edge_pos = (pos as f32).clamp(0.0, 1.0);
                }
                if let Some(b) = v["fullscreen"].as_bool() {
                    sess.req.settings.fullscreen = b;
                }
                if let Some(b) = v["show_stats"].as_bool() {
                    sess.req.settings.show_stats = b;
                }
                if let Some(b) = v["swap_ctrl_cmd"].as_bool() {
                    if sess.stream.as_ref().is_some_and(|s| s.host_os != proto::OS_MAC) {
                        sess.req.settings.swap_ctrl_cmd = b;
                    }
                }
                if let Some(wp) = v.get("window_place").filter(|x| x.is_object()) {
                    if let (Some(monitor), Some(monitor_rect), Some(work), Some(rect)) = (
                        wp["monitor"].as_str(),
                        parse_rect(&wp["monitor_rect"]),
                        parse_rect(&wp["work"]),
                        parse_rect(&wp["rect"]),
                    ) {
                        let place = WindowPlace {
                            host: placement::host_key(&sess.req.addr, sess.req.port),
                            monitor: monitor.to_string(),
                            monitor_rect,
                            work,
                            rect,
                            maximized: wp["maximized"].as_bool().unwrap_or(false),
                        };
                        placement::remember(&mut sess.req.settings.window_places, place);
                    }
                }
                end.settings = sess.req.settings.clone();
                end.display_id = sess.req.display_id;
                break;
            }
            Ok(_) => {}
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if !close_sent && ctl.stop.load(Relaxed) {
                    close_sent = true;
                    unsafe { ls_viewer_close(id) };
                }
            }
            // The callback owns the sender until "closed"; this can't happen before that.
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    {
        let mut active = ACTIVE_SESSION_TX.lock().unwrap();
        if active.as_ref().is_some_and(|(s, _)| *s == serial) {
            *active = None;
        }
    }
    let _ = ACTIVE_VIEWER.compare_exchange(id, 0, Relaxed, Relaxed);
    uulan_mobile::set_viewer_link(id, None);
    if let Some((_, l)) = sess.files.take() {
        l.close();
    }
    end
}
