//! The viewer's connection behind a C interface, shared by every viewer that isn't written in
//! Rust: the Mac app (linked into the `uulan` binary as a Rust library; Swift calls it through
//! `host/Sources/CUulan/include/uulan.h`), iOS (`UulanMobileFFI.xcframework`, built by
//! tools/build-ios-ffi.sh) and Android (`libuulan_mobile.so` through the JNI bridge in
//! jni_android.rs, built by tools/build-android-ffi.sh).
//!
//! The session itself is `uulan_core::net` (TCP control, UDP reassembly with NACK, clock sync,
//! telemetry, input), the same code as the Windows viewer. The phones also get initialization,
//! LAN discovery, config, menus and file sending (`crates/mobile-ffi/include/uulan_mobile.h`).
//!
//! A handle lives from `uulan_net_connect` to `uulan_net_free`. `uulan_net_close` ends the
//! session; the handle stays valid (input is then dropped) until it is freed. Callbacks come
//! from two threads of ours: frames from `udp-rx` (the receive thread itself, so the frame
//! callback must not block), events from `viewer-events`. `release` is called once both are
//! done, after which none follow.

#[cfg(target_os = "android")]
mod jni_android;

use serde_json::{json, Value};
use std::ffi::{c_char, c_void, CStr, CString};
use std::net::ToSocketAddrs;
use std::path::PathBuf;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use uulan_core::config::{self, Config, Settings};
use uulan_core::discovery;
use uulan_core::files::{self, ClipFiles, ClipShelf, Dir, EventFn, FileEvent, FileLink, Transfers};
use uulan_core::net::{self, AudioQueue, Closer, Event, Frame, FrameSinkSlot, InputSender, Params, SessionInfo, Stats};
use uulan_core::proto::{ScrollKind, CAP_SECOND_SCREEN, DEFAULT_PORT};
use uulan_core::second_screen::{self, Side};
use uulan_core::session_ui;

pub(crate) const EV_CURSOR_SHAPE: u32 = 1;
pub(crate) const EV_CURSOR_SET: u32 = 2;
pub(crate) const EV_CLIPBOARD: u32 = 3;
pub(crate) const EV_PRIVACY: u32 = 4;
pub(crate) const EV_STREAM_SIZE: u32 = 5;
pub(crate) const EV_CLOSED: u32 = 6;
pub(crate) const EV_CLIPBOARD_FILES: u32 = 7;
pub(crate) const EV_NOTICE: u32 = 8;
pub(crate) const EV_TRANSFER: u32 = 9;
pub(crate) const EV_CHROMA: u32 = 10;
pub(crate) const EV_SECOND_SCREEN: u32 = 11;

pub(crate) const CLOSED_RETRY: u32 = 1 << 0;
pub(crate) const CLOSED_BY_HOST_BYE: u32 = 1 << 1;

type FrameCb = extern "C" fn(ctx: *mut c_void, data: *const u8, len: usize, id: u32, key: bool);
type EventCb =
    extern "C" fn(ctx: *mut c_void, kind: u32, a: u32, b: u32, c: u32, d: u32, e: u32, data: *const u8, len: usize);
type ReleaseCb = extern "C" fn(ctx: *mut c_void);

pub(crate) type EventSinkRef = Arc<Mutex<Option<mpsc::Sender<CombinedEvent>>>>;

pub(crate) enum CombinedEvent {
    Net(Event),
    FileTransfer(String),
    FileNotice(String),
}

#[derive(Default)]
struct Totals {
    frames: u64,
    bytes: u64,
    /// Percent of the packets lost, over the last interval asked for.
    loss: f64,
    win: Window,
}

#[derive(Default)]
struct Window {
    since_us: u64,
    frames: u64,
    bytes: u64,
    nacks: u64,
    dropped: u64,
    keyframe_requests: u64,
    lat_sum: f64,
    lat_n: u64,
    lat_max: f64,
}

pub struct NetSession {
    pub(crate) info: SessionInfo,
    pub(crate) tcp_fd: i32,
    pub(crate) input: Arc<InputSender>,
    pub(crate) stats: Arc<Stats>,
    pub(crate) audio: Arc<AudioQueue>,
    closer: Mutex<Option<Closer>>,
    rx: Mutex<Option<(FrameSinkSlot, Receiver<Event>)>>,
    totals: Mutex<Totals>,
    pub(crate) event_tx: EventSinkRef,
    /// The host's privacy screen: what was asked, what the host said (T_PRIVACY).
    pub(crate) privacy: Arc<Mutex<uulan_core::session::Privacy>>,
}

impl Drop for NetSession {
    fn drop(&mut self) {
        *self.event_tx.lock().unwrap() = None;
    }
}

struct Ctx {
    ptr: *mut c_void,
    release: ReleaseCb,
}
unsafe impl Send for Ctx {}
unsafe impl Sync for Ctx {}
impl Drop for Ctx {
    fn drop(&mut self) {
        (self.release)(self.ptr);
    }
}

fn log(msg: &str) {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
    write_log(&format!("[{:.3}] {msg}", t % 100_000.0));
}

/// A log line: to logcat (tag "uulan") on Android, whose stderr goes nowhere; to stderr elsewhere
/// (Xcode's console on iOS).
fn write_log(line: &str) {
    #[cfg(target_os = "android")]
    {
        #[link(name = "log")]
        extern "C" {
            fn __android_log_write(prio: std::ffi::c_int, tag: *const c_char, text: *const c_char) -> std::ffi::c_int;
        }
        const ANDROID_LOG_INFO: std::ffi::c_int = 4;
        if let Ok(text) = CString::new(line.replace('\0', " ")) {
            unsafe { __android_log_write(ANDROID_LOG_INFO, c"uulan".as_ptr(), text.as_ptr()) };
        }
    }
    #[cfg(not(target_os = "android"))]
    eprintln!("{line}");
}

fn str_arg(p: *const c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}

fn c_string(s: &str) -> *mut c_char {
    CString::new(s.replace('\0', " ")).map_or(std::ptr::null_mut(), CString::into_raw)
}

#[no_mangle]
pub unsafe extern "C" fn uulan_free_string(p: *mut c_char) {
    if !p.is_null() {
        drop(CString::from_raw(p));
    }
}

#[no_mangle]
pub unsafe extern "C" fn uulan_free_bytes(p: *mut u8, len: usize) {
    if !p.is_null() && len > 0 {
        drop(Vec::from_raw_parts(p, len, len));
    }
}

// ---- Mobile initialization, discovery, config & metadata ----

pub(crate) fn mobile_init_impl(data_dir: &str, download_dir: &str) {
    uulan_core::set_log_hook(write_log);
    files::clean_clip_images();
    if !data_dir.trim().is_empty() {
        let data = PathBuf::from(data_dir);
        let _ = std::fs::create_dir_all(&data);
        config::set_config_dir(data.clone());
        let stage = data.join("uulan-files");
        files::clean_stage(&stage);
        files::set_stage_dir(stage);
    }
    if !download_dir.trim().is_empty() {
        let dl = PathBuf::from(download_dir);
        let _ = std::fs::create_dir_all(&dl);
        files::set_download_dir(dl);
    }
}

#[no_mangle]
pub unsafe extern "C" fn uulan_mobile_init(data_dir: *const c_char, download_dir: *const c_char) {
    mobile_init_impl(&str_arg(data_dir), &str_arg(download_dir));
}

pub(crate) fn mobile_discover_impl(port: u16, saved_json: &str, timeout_ms: u32) -> String {
    let port = if port == 0 { DEFAULT_PORT } else { port };
    let wait = Duration::from_millis(if timeout_ms == 0 { 800 } else { timeout_ms as u64 });
    let mut saved: Vec<(String, u16)> = Vec::new();
    if !saved_json.trim().is_empty() {
        if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(saved_json) {
            for item in arr {
                if let Some(addr) = item["addr"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    let hport = item["port"].as_u64().unwrap_or(port as u64) as u16;
                    saved.push((addr.to_string(), hport));
                }
            }
        }
    }
    // iOS: no broadcasts without Apple's multicast entitlement (the simulator doesn't enforce
    // this, a real iPhone does), so ask every address on the Wi-Fi network directly as well.
    #[cfg(target_os = "ios")]
    saved.extend(discovery::local_subnet_hosts(1024).into_iter().map(|a| (a.to_string(), port)));
    let refs: Vec<(&str, u16)> = saved.iter().map(|(a, p)| (a.as_str(), *p)).collect();
    let found = discovery::discover_with_hosts(port, &refs, wait);
    let out: Vec<Value> = found
        .into_iter()
        .map(|f| {
            let displays: Vec<Value> = f
                .displays
                .iter()
                .map(|d| json!({ "id": d.id, "width": d.width, "height": d.height, "main": d.main, "name": d.name }))
                .collect();
            json!({
                "addr": f.addr.to_string(),
                "port": f.port,
                "version": f.version,
                "name": f.name,
                "os": f.os,
                "id": f.id,
                "caps": f.caps,
                "second_screen": match f.caps {
                    0 => "old",
                    c if c & CAP_SECOND_SCREEN != 0 => "yes",
                    _ => "no",
                },
                "via": f.via,
                "mac_via": f.mac_via,
                "displays": displays,
            })
        })
        .collect();
    Value::Array(out).to_string()
}

#[no_mangle]
pub unsafe extern "C" fn uulan_mobile_discover(port: u16, saved_json: *const c_char, timeout_ms: u32) -> *mut c_char {
    c_string(&mobile_discover_impl(port, &str_arg(saved_json), timeout_ms))
}

pub(crate) fn mobile_config_load_impl() -> String {
    let cfg = Config::load();
    serde_json::to_string(&cfg).unwrap_or_else(|_| "{}".into())
}

#[no_mangle]
pub unsafe extern "C" fn uulan_mobile_config_load() -> *mut c_char {
    c_string(&mobile_config_load_impl())
}

pub(crate) fn mobile_config_save_impl(json_str: &str) -> bool {
    let Ok(cfg) = serde_json::from_str::<Config>(json_str) else {
        return false;
    };
    cfg.save();
    true
}

#[no_mangle]
pub unsafe extern "C" fn uulan_mobile_config_save(json: *const c_char) -> bool {
    if json.is_null() {
        return false;
    }
    mobile_config_save_impl(&str_arg(json))
}

// ---- keys (uulan_core::keymap): every platform's key codes -> PC Set-1 scancodes; 0 = none ----

/// A USB HID keyboard usage (iOS `UIKeyboardHIDUsage`).
#[no_mangle]
pub extern "C" fn uulan_key_from_hid(usage: u16) -> u16 {
    uulan_core::keymap::from_hid(usage).unwrap_or(0)
}

/// A macOS virtual key code (a key on this Mac's keyboard).
#[no_mangle]
pub extern "C" fn uulan_key_from_mac(keycode: u16) -> u16 {
    uulan_core::keymap::from_mac(keycode).unwrap_or(0)
}

/// A character typed on a soft keyboard (US layout); `shift` says whether it needs Shift.
#[no_mangle]
pub unsafe extern "C" fn uulan_key_for_char(ch: u32, shift: *mut bool) -> u16 {
    let Some((sc, sh)) = char::from_u32(ch).and_then(uulan_core::keymap::for_char) else { return 0 };
    if !shift.is_null() {
        *shift = sh;
    }
    sc
}

#[no_mangle]
pub unsafe extern "C" fn uulan_mobile_combos(host_os: u8) -> *mut c_char {
    c_string(&session_ui::combos_json(host_os).to_string())
}

#[no_mangle]
pub unsafe extern "C" fn uulan_mobile_stream_options() -> *mut c_char {
    c_string(&session_ui::stream_options_json().to_string())
}

/// 检查更新：`releases_json` 是 update::RELEASES_URL 的内容（手机端用自己的网络库取），`channel`
/// "android" / "ios"，`current` 是「关于」里的版本（"0.1.0" 或 "0.1.0-nightly (abc1234)"）。
/// {"update": {version, nightly, url, date, notes} | null}，判断不了时 {"error": "…"}。
pub(crate) fn update_check_impl(releases_json: &str, channel: &str, current: &str) -> String {
    let Some(ch) = uulan_core::update::Channel::from_name(channel) else {
        return json!({ "error": format!("unknown channel {channel}") }).to_string();
    };
    match uulan_core::update::check(releases_json, ch, current) {
        Ok(u) => json!({ "update": u }).to_string(),
        Err(e) => json!({ "error": e }).to_string(),
    }
}

#[no_mangle]
pub unsafe extern "C" fn uulan_mobile_update_check(
    releases_json: *const c_char,
    channel: *const c_char,
    current: *const c_char,
) -> *mut c_char {
    c_string(&update_check_impl(&str_arg(releases_json), &str_arg(channel), &str_arg(current)))
}

pub(crate) fn mobile_build_params_impl(
    settings_json: &str,
    password: &str,
    display_id: u32,
    native_w: u32,
    native_h: u32,
    hevc_available: bool,
) -> String {
    let settings: Settings = serde_json::from_str(settings_json).unwrap_or_default();
    let native = (native_w > 0 && native_h > 0).then_some((native_w, native_h));
    params_json(&settings.to_params(password, display_id, native, hevc_available), settings.swap_ctrl_cmd).to_string()
}

/// What `uulan_net_connect` takes, less where to connect. (The phones have one switch for ⌘ and
/// Ctrl instead of the computers' key map.)
pub fn params_json(p: &Params, swap_ctrl_cmd: bool) -> Value {
    let mut v = json!({
        "width": p.width,
        "height": p.height,
        "fps": p.fps,
        "kbps": p.bitrate_kbps,
        "hevc": p.hevc,
        "prefer_hevc": p.prefer_hevc,
        "chroma_444": p.chroma_444,
        "video_transport": p.video_transport.id(),
        "cursor_in_video": p.cursor_in_video,
        "audio": p.audio,
        "clipboard": p.clipboard,
        "display_id": p.display_id,
        "password": p.password,
        "swap_ctrl_cmd": swap_ctrl_cmd,
    });
    if let Some((w, h, scale)) = p.screen {
        (v["screen_w"], v["screen_h"], v["screen_scale"]) = (w.into(), h.into(), scale.into());
    }
    if let Some((w, h)) = p.viewport {
        (v["viewport_w"], v["viewport_h"]) = (w.into(), h.into());
    }
    if let Some(d) = &p.second_screen {
        v["second_screen"] = d.name.as_str().into();
    }
    v
}

// ---- second screen (副屏) ----

/// The words a viewer that is `host`'s second screen shows, on `side` of it.
fn second_screen_words(host: &str, side: Option<Side>) -> Value {
    json!({
        "enter": second_screen::enter(host, side),
        "hands_off": second_screen::hands_off(host),
        "input_on": second_screen::input_note(host, true),
    })
}

/// The parameters for being the second screen of a host running `host_os` (0: not known), on a
/// screen of `screen_w`×`screen_h` pixels at `scale` percent, held the way it is now.
pub(crate) fn second_screen_params_impl(
    settings_json: &str,
    password: &str,
    host_os: u8,
    screen: (u32, u32, u32),
    device_name: &str,
    hevc_available: bool,
) -> String {
    let req = uulan_core::session::SessionRequest {
        addr: String::new(),
        port: 0,
        password: password.to_string(),
        display_id: 0,
        native: None,
        host_os: (host_os != 0).then_some(host_os),
        settings: serde_json::from_str(settings_json).unwrap_or_default(),
        hevc_available,
        size_override: None,
        bitrate_override: None,
        screen: Some((screen.0.min(65535) as u16, screen.1.min(65535) as u16, screen.2.clamp(100, 500) as u16)),
        second_screen: Some(device_name.to_string()),
    };
    params_json(&req.params(false), req.settings.swap_ctrl_cmd).to_string()
}

#[no_mangle]
pub unsafe extern "C" fn uulan_mobile_second_screen_params(
    settings_json: *const c_char,
    password: *const c_char,
    host_os: u8,
    screen_w: u32,
    screen_h: u32,
    scale: u32,
    device_name: *const c_char,
    hevc_available: bool,
) -> *mut c_char {
    let screen = (screen_w, screen_h, scale);
    c_string(&second_screen_params_impl(&str_arg(settings_json), &str_arg(password), host_os, screen, &str_arg(device_name), hevc_available))
}

/// What the two choices for a computer are called, the sides and the text sizes:
/// {control, screen, sides: [{code, label}], text_sizes: [{id, label}]}.
pub(crate) fn second_screen_labels_impl() -> String {
    json!({
        "control": second_screen::CONTROL_LABEL,
        "screen": second_screen::SCREEN_LABEL,
        "sides": Side::ALL.map(|s| json!({ "code": s.code(), "label": s.label() })),
        "text_sizes": second_screen::TextSize::ALL.map(|t| json!({ "id": t, "label": t.label() })),
    })
    .to_string()
}

#[no_mangle]
pub unsafe extern "C" fn uulan_mobile_second_screen_labels() -> *mut c_char {
    c_string(&second_screen_labels_impl())
}

/// Whether touches, the mouse and the keyboard here work the host (off when a second screen starts).
#[no_mangle]
pub unsafe extern "C" fn uulan_net_set_input(h: *const NetSession, on: bool) {
    if !h.is_null() {
        (*h).input.set_input_on(on);
    }
}

/// Moves this second screen to that side of the host's main display (Side::code).
#[no_mangle]
pub unsafe extern "C" fn uulan_net_move_second_screen(h: *const NetSession, side: u8) {
    if let Some(side) = Side::from_code(side).filter(|_| !h.is_null()) {
        (*h).input.move_second_screen(side);
    }
}

/// The person ended the second screen: before `uulan_net_close`, so the host takes the display away
/// at once.
#[no_mangle]
pub unsafe extern "C" fn uulan_net_end_second_screen(h: *const NetSession) {
    if !h.is_null() {
        (*h).input.end_second_screen();
    }
}

#[no_mangle]
pub unsafe extern "C" fn uulan_mobile_build_params(
    settings_json: *const c_char,
    password: *const c_char,
    display_id: u32,
    native_w: u32,
    native_h: u32,
    hevc_available: bool,
) -> *mut c_char {
    c_string(&mobile_build_params_impl(
        &str_arg(settings_json),
        &str_arg(password),
        display_id,
        native_w,
        native_h,
        hevc_available,
    ))
}

// ---- Viewer network session ----

pub(crate) fn net_connect_impl(params_json: &str) -> Result<Box<NetSession>, String> {
    let v: Value = serde_json::from_str(params_json).map_err(|e| format!("bad parameters: {e}"))?;
    let int = |k: &str, d: u64| v[k].as_u64().unwrap_or(d);
    let flag = |k: &str| v[k].as_bool().unwrap_or(false);
    let host = v["host"].as_str().unwrap_or_default().to_string();
    let port = int("port", DEFAULT_PORT as u64) as u16;
    let (vw, vh) = (int("viewport_w", 0) as u16, int("viewport_h", 0) as u16);
    let (hevc, regions) = (flag("hevc"), flag("regions"));
    let video_transport = v["video_transport"]
        .as_str()
        .map(config::VideoTransport::from_id)
        .unwrap_or(config::VideoTransport::Auto);
    let privacy = resumed(&v);
    let p = Params {
        width: int("width", 0) as u16,
        height: int("height", 0) as u16,
        fps: int("fps", 60) as u16,
        bitrate_kbps: int("kbps", 50_000) as u32,
        hevc,
        prefer_hevc: flag("prefer_hevc"),
        cursor_in_video: flag("cursor_in_video"),
        audio: flag("audio"),
        clipboard: flag("clipboard"),
        chroma_444: (hevc || regions) && flag("chroma_444"),
        video_transport,
        display_id: int("display_id", 0) as u32,
        password: v["password"].as_str().unwrap_or_default().to_string(),
        keys: uulan_core::keymap::KeyMap::from_swap(flag("swap_ctrl_cmd")),
        viewport: (vw > 0 && vh > 0).then_some((vw, vh)),
        screen: {
            let (sw, sh) = (int("screen_w", 0) as u16, int("screen_h", 0) as u16);
            (sw > 0 && sh > 0).then_some((sw, sh, int("screen_scale", 100) as u16))
        },
        // Region updates: a viewer that composes them (the Mac one; they need no 4:4:4 decoder).
        regions,
        sharp_pointer: false,
        resume_privacy: privacy.reapply().is_some(),
        second_screen: v["second_screen"].as_str().map(|name| net::ScreenDevice {
            name: name.to_string(),
            id: uulan_core::device::id().to_string(),
        }),
    };
    let mut c = net::connect(&host, port, &p).map_err(|e| format!("{e:#}"))?;
    // 4:4:4 granted without region updates (a Windows host, or one that couldn't make them) on a
    // viewer that can't decode it: once more in 4:2:0, as the Windows viewer does.
    if c.info.chroma_444 && !c.info.regions && p.regions && !flag("decodes_444") {
        log("viewer: 4:4:4 granted without region updates, can't decode it here: again in 4:2:0");
        c.closer.coming_back();
        c = net::connect(&host, port, &Params { chroma_444: false, ..p }).map_err(|e| format!("{e:#}"))?;
    }
    #[cfg(unix)]
    let tcp_fd = c.tcp_fd();
    #[cfg(not(unix))]
    let tcp_fd = -1;
    if let Some(mode) = privacy.reapply() {
        c.input.privacy(mode, privacy.screen); // an older host turned it off with the old session
    }
    Ok(Box::new(NetSession {
        info: c.info,
        tcp_fd,
        input: c.input,
        stats: c.stats,
        audio: c.audio,
        closer: Mutex::new(Some(c.closer)),
        rx: Mutex::new(Some((c.frame_sink, c.events))),
        totals: Mutex::new(Totals::default()),
        event_tx: Arc::new(Mutex::new(None)),
        privacy: Arc::new(Mutex::new(privacy)),
    }))
}

/// `resume` in the parameters: what `net_leave_impl` left of the connection before.
fn resumed(params: &Value) -> uulan_core::session::Privacy {
    let left: Value = params["resume"].as_str().and_then(|s| serde_json::from_str(s).ok()).unwrap_or_default();
    let mut privacy = uulan_core::session::Privacy::default();
    privacy.state = left["privacy"].as_u64().unwrap_or(0) as u8;
    privacy.screen = serde_json::from_value(left["screen"].clone()).ok();
    privacy
}

#[no_mangle]
pub unsafe extern "C" fn uulan_net_connect(params: *const c_char, err: *mut *mut c_char) -> *mut NetSession {
    match net_connect_impl(&str_arg(params)) {
        Ok(s) => Box::into_raw(s),
        Err(msg) => {
            if !err.is_null() {
                *err = c_string(&msg);
            }
            std::ptr::null_mut()
        }
    }
}

pub(crate) fn net_info_impl(s: &NetSession) -> String {
    let i = &s.info;
    let displays: Vec<Value> = i
        .displays
        .iter()
        .map(|d| json!({ "id": d.id, "width": d.width, "height": d.height, "main": d.main, "name": d.name }))
        .collect();
    json!({
        "token": i.token,
        "udp_port": i.udp_port,
        "width": i.width,
        "height": i.height,
        "fps": i.fps,
        "kbps": i.bitrate_kbps,
        "hevc": i.hevc,
        "chroma_444": i.chroma_444,
        "video_transport": i.video_transport.id(),
        "video_tcp": i.video_tcp,
        "regions": i.regions,
        "dual_atlas": i.dual_atlas,
        "audio": i.audio,
        "clipboard": i.clipboard,
        "file_clip": i.file_clip,
        "file_clip_bidir": i.file_clip_bidir,
        "file_browse": i.file_browse,
        "cursor_in_video": i.cursor_in_video,
        "telemetry": i.telemetry,
        "display_id": i.display_id,
        "displays": displays,
        "host_name": i.host_name,
        "host_id": i.host_id,
        "host_os": i.host_os,
        "caps": i.caps,
        "peer_ip": i.addr.ip().to_string(),
        "tcp_fd": s.tcp_fd,
    })
    .to_string()
}

#[no_mangle]
pub unsafe extern "C" fn uulan_net_info(h: *const NetSession) -> *mut c_char {
    if h.is_null() {
        return c_string("{}");
    }
    c_string(&net_info_impl(&*h))
}

pub(crate) fn net_start_impl<F, E>(s: &NetSession, on_frame: F, on_event: E)
where
    F: Fn(&[u8], u32, bool) + Send + Sync + 'static,
    E: Fn(u32, u32, u32, u32, u32, u32, &[u8]) + Send + Sync + 'static,
{
    let Some((frame_sink, events)) = s.rx.lock().unwrap().take() else {
        return;
    };
    let on_event = Arc::new(on_event);
    let (combined_tx, combined_rx) = mpsc::channel::<CombinedEvent>();
    *s.event_tx.lock().unwrap() = Some(combined_tx.clone());

    {
        let stats = s.stats.clone();
        let on_event_udp = on_event.clone();
        frame_sink.set(Box::new(move |f: Frame| {
            let ps = stats.pending_size.load(Relaxed);
            if ps != 0 && (f.id.wrapping_sub(ps as u32) as i32) >= 0 {
                let (w, hh) = ((ps >> 48) as u32, ((ps >> 32) & 0xFFFF) as u32);
                on_event_udp(EV_STREAM_SIZE, w, hh, ps as u32, 0, 0, &[]);
                let _ = stats.pending_size.compare_exchange(ps, 0, Relaxed, Relaxed);
            }
            on_frame(&f.data, f.id, f.key);
            stats.record_rendered();
            if let Some(c) = f.capture_us {
                stats.record_end_to_end(net::now_us().saturating_sub(c));
            }
        }));
    }

    {
        let sink_ref = s.event_tx.clone();
        let fwd = std::thread::Builder::new().name("net-events-fwd".into()).spawn(move || {
            for ev in events.iter() {
                if combined_tx.send(CombinedEvent::Net(ev)).is_err() {
                    break;
                }
            }
            *sink_ref.lock().unwrap() = None;
        });
        if let Err(e) = fwd {
            log(&format!("viewer: no event forward thread: {e}"));
            *s.event_tx.lock().unwrap() = None;
        }
    }

    {
        let (privacy, input) = (s.privacy.clone(), s.input.clone());
        let host_name = s.info.host_name.clone();
        let spawned = std::thread::Builder::new().name("viewer-events".into()).spawn(move || {
            let mut bye = None;
            let mut host_error: Option<(bool, String)> = None;
            for msg in combined_rx.iter() {
                match msg {
                    CombinedEvent::Net(ev) => match ev {
                        Event::CursorShape { id, hot_x, hot_y, w, h, bgra, .. } => {
                            on_event(EV_CURSOR_SHAPE, id, hot_x as u32, hot_y as u32, w as u32, h as u32, &bgra)
                        }
                        Event::CursorSet(id) => on_event(EV_CURSOR_SET, id, 0, 0, 0, 0, &[]),
                        Event::Clipboard(text) => on_event(EV_CLIPBOARD, 0, 0, 0, 0, 0, text.as_bytes()),
                        Event::ClipboardFiles(c) => {
                            on_event(EV_CLIPBOARD_FILES, c.id, 0, 0, 0, 0, clip_json(&c).to_string().as_bytes())
                        }
                        // a = the state, data = what to tell the user (may be empty).
                        Event::Privacy(state, why) => {
                            let (note, resend) = privacy.lock().unwrap().on_state(state, &why);
                            if let Some(mode) = resend {
                                input.privacy(mode, None);
                            }
                            on_event(EV_PRIVACY, state as u32, 0, 0, 0, 0, note.unwrap_or_default().as_bytes())
                        }
                        Event::Bye(code) => bye = Some(code),
                        Event::HostError { retry, text } => {
                            log(&format!("viewer: host error (retry={retry}): {text}"));
                            host_error = Some((retry, text));
                        }
                        // a = the side (Side::code; 0: the host has no other display), data = the words for it.
                        Event::SecondScreen(side) => {
                            let words = second_screen_words(&host_name, side).to_string();
                            on_event(EV_SECOND_SCREEN, side.map_or(0, |s| s.code() as u32), 0, 0, 0, 0, words.as_bytes())
                        }
                        Event::Chroma(is_444) => {
                            on_event(EV_CHROMA, is_444 as u32, 0, 0, 0, 0, &[]);
                        }
                        Event::Disconnected(reason) => {
                            log(&format!("viewer: disconnected: {reason}"));
                            // What the host said before closing beats how the socket closed.
                            let (flags, msg) = match (bye, host_error.take()) {
                                (Some(code), _) => (CLOSED_BY_HOST_BYE, uulan_core::session::bye_message(code).to_string()),
                                (None, Some((retry, text))) => (if retry { CLOSED_RETRY } else { 0 }, text),
                                (None, None) => (CLOSED_RETRY, format!("连接已断开：{reason}")),
                            };
                            on_event(EV_CLOSED, flags, 0, 0, 0, 0, msg.as_bytes());
                            break;
                        }
                        Event::SecureDesktop(true) => {
                            on_event(EV_NOTICE, 0, 0, 0, 0, 0, uulan_core::session::SECURE_DESKTOP_NOTICE.as_bytes())
                        }
                        Event::InputBlocked(Some(app)) => {
                            on_event(EV_NOTICE, 0, 0, 0, 0, 0, uulan_core::session::input_blocked_notice(&app).as_bytes())
                        }
                        Event::Notice(text) => on_event(EV_NOTICE, 0, 0, 0, 0, 0, text.as_bytes()),
                        Event::SecureDesktop(false) | Event::InputBlocked(None) | Event::StreamTargets { .. } => {}
                    },
                    CombinedEvent::FileTransfer(json) => on_event(EV_TRANSFER, 0, 0, 0, 0, 0, json.as_bytes()),
                    CombinedEvent::FileNotice(text) => on_event(EV_NOTICE, 0, 0, 0, 0, 0, text.as_bytes()),
                }
            }
        });
        if let Err(e) = spawned {
            log(&format!("viewer: no event thread: {e}"));
        }
    }

    s.stats.video_ready.store(true, Relaxed);
}

#[no_mangle]
pub unsafe extern "C" fn uulan_net_start(
    h: *const NetSession,
    ctx: *mut c_void,
    on_frame: FrameCb,
    on_event: EventCb,
    release: ReleaseCb,
) {
    let ctx = Arc::new(Ctx { ptr: ctx, release });
    if h.is_null() {
        return;
    }
    let s = &*h;
    let ctx_f = ctx.clone();
    let ctx_e = ctx;
    net_start_impl(
        s,
        move |data, id, key| on_frame(ctx_f.ptr, data.as_ptr(), data.len(), id, key),
        move |kind, a, b, c, d, e, data| on_event(ctx_e.ptr, kind, a, b, c, d, e, data.as_ptr(), data.len()),
    );
}

pub(crate) fn net_close_impl(s: &NetSession) {
    drop(s.closer.lock().unwrap().take());
    drop(s.rx.lock().unwrap().take());
    *s.event_tx.lock().unwrap() = None;
}

#[no_mangle]
pub unsafe extern "C" fn uulan_net_close(h: *const NetSession) {
    if !h.is_null() {
        net_close_impl(&*h);
    }
}

pub(crate) fn net_leave_impl(s: &NetSession) -> String {
    let privacy = *s.privacy.lock().unwrap();
    if let Some(c) = s.closer.lock().unwrap().take() {
        c.coming_back();
    }
    net_close_impl(s);
    privacy.reapply().map_or(Value::Null, |_| json!({ "privacy": privacy.state, "screen": privacy.screen })).to_string()
}

/// Ends the session like uulan_net_close, to connect again right away: the host's privacy screen
/// stays as it is meanwhile. Returns `resume` for that connection's parameters (free with
/// uulan_free_string).
#[no_mangle]
pub unsafe extern "C" fn uulan_net_leave(h: *const NetSession) -> *mut c_char {
    c_string(&if h.is_null() { String::new() } else { net_leave_impl(&*h) })
}

#[no_mangle]
pub unsafe extern "C" fn uulan_net_free(h: *mut NetSession) {
    if !h.is_null() {
        drop(Box::from_raw(h));
    }
}

// ---- input (any thread) ----

#[no_mangle]
pub unsafe extern "C" fn uulan_net_key(h: *const NetSession, sc: u16, down: bool) {
    if !h.is_null() {
        (*h).input.key(sc, down);
    }
}

#[no_mangle]
pub unsafe extern "C" fn uulan_net_is_paste(h: *const NetSession, sc: u16) -> bool {
    !h.is_null() && (*h).input.is_paste(sc, (*h).info.host_os)
}

#[no_mangle]
pub unsafe extern "C" fn uulan_net_mouse_move(h: *const NetSession, x: u16, y: u16) {
    if !h.is_null() {
        (*h).input.mouse_move(x, y);
    }
}

#[no_mangle]
pub unsafe extern "C" fn uulan_net_mouse_relative(h: *const NetSession, dx: i32, dy: i32) {
    if !h.is_null() {
        (*h).input.mouse_relative(dx, dy);
    }
}

#[no_mangle]
pub unsafe extern "C" fn uulan_net_mouse_button(h: *const NetSession, button: u8, down: bool, x: u16, y: u16, here: bool) {
    if h.is_null() {
        return;
    }
    let i = &(*h).input;
    if here {
        i.mouse_button_here(button, down);
    } else {
        i.mouse_button(button, down, x, y);
    }
}

#[no_mangle]
pub unsafe extern "C" fn uulan_net_scroll(h: *const NetSession, dx: i16, dy: i16, flags: u8) {
    if !h.is_null() {
        (*h).input.scroll(dx, dy, ScrollKind::from_flags(flags));
    }
}

#[no_mangle]
pub unsafe extern "C" fn uulan_net_release_all(h: *const NetSession) {
    if !h.is_null() {
        (*h).input.release_all();
    }
}

#[no_mangle]
pub unsafe extern "C" fn uulan_net_clipboard(h: *const NetSession, text: *const c_char) {
    if !h.is_null() {
        (*h).input.clipboard(&str_arg(text));
    }
}

pub(crate) fn net_clipboard_files_impl(s: &NetSession, text: &str) {
    let clip = if text.trim().is_empty() {
        ClipFiles::empty()
    } else {
        serde_json::from_str::<Value>(text)
            .ok()
            .and_then(|v| clip_from_json(&v))
            .unwrap_or_else(ClipFiles::empty)
    };
    s.input.clipboard_files(&clip);
}

#[no_mangle]
pub unsafe extern "C" fn uulan_net_clipboard_files(h: *const NetSession, clip_json: *const c_char) {
    if !h.is_null() {
        net_clipboard_files_impl(&*h, &str_arg(clip_json));
    }
}

#[no_mangle]
pub unsafe extern "C" fn uulan_net_withdraw_clipboard_files(h: *const NetSession) {
    if !h.is_null() {
        (*h).input.clipboard_files(&ClipFiles::empty());
    }
}

#[no_mangle]
pub unsafe extern "C" fn uulan_net_viewport(h: *const NetSession, w: u32, hh: u32) {
    if !h.is_null() {
        (*h).input.viewport(w, hh);
    }
}

#[no_mangle]
pub unsafe extern "C" fn uulan_net_visible(h: *const NetSession, visible: bool) {
    if !h.is_null() {
        (*h).input.set_visible(visible);
    }
}

/// Older apps: on = the black cover, off.
#[no_mangle]
pub unsafe extern "C" fn uulan_net_privacy(h: *const NetSession, on: bool) {
    uulan_net_privacy_mode(h, on as u8);
}

/// Privacy screen on the host: mode 0 off, 1 black cover, 2 displays dark (熄屏). The answer comes
/// as UULAN_EV_PRIVACY, with what to tell the user.
#[no_mangle]
pub unsafe extern "C" fn uulan_net_privacy_mode(h: *const NetSession, mode: u8) {
    if !h.is_null() {
        privacy_ask(&*h, mode);
    }
}

/// Syncs the viewer's configured privacy-screen picture (data_dir()/privacy-image) to the host
/// right away (updates the picture live if the privacy screen is already up).
#[no_mangle]
pub unsafe extern "C" fn uulan_net_sync_privacy_image(h: *const NetSession) {
    if !h.is_null() {
        (*h).input.sync_privacy_image();
    }
}

/// Saves `data[..len]` as the viewer's privacy-screen picture (or clears it when NULL/0).
/// Returns NULL on success, or an error string (free with `uulan_free_string`).
#[no_mangle]
pub unsafe extern "C" fn uulan_set_privacy_image(data: *const u8, len: usize) -> *mut c_char {
    let slice = if data.is_null() || len == 0 {
        None
    } else {
        Some(std::slice::from_raw_parts(data, len))
    };
    match uulan_core::config::set_privacy_image_bytes(slice) {
        Ok(()) => std::ptr::null_mut(),
        Err(e) => c_string(&e),
    }
}

/// Whether the viewer currently has a custom privacy-screen picture saved.
#[no_mangle]
pub extern "C" fn uulan_has_privacy_image() -> bool {
    uulan_core::config::has_privacy_image()
}

pub(crate) fn privacy_ask(s: &NetSession, mode: u8) {
    s.privacy.lock().unwrap().ask(mode);
    s.input.privacy(mode, None);
}

/// 超级屏: mode 2 of uulan_net_privacy_mode with the size of the virtual monitor the host's windows
/// gather on (pixels, scale in percent; 0 × 0: this viewer's screen).
#[no_mangle]
pub unsafe extern "C" fn uulan_net_super_screen(h: *const NetSession, w: u16, hgt: u16, scale: u16) {
    if !h.is_null() {
        let (mut p, screen) = ((*h).privacy.lock().unwrap(), (w, hgt, scale));
        p.ask(uulan_core::proto::PRIVACY_MODE_DISPLAYS_OFF);
        p.screen = Some(screen);
        drop(p);
        (*h).input.privacy(uulan_core::proto::PRIVACY_MODE_DISPLAYS_OFF, Some(screen));
    }
}

/// 超级屏's sizes for a host with this OS (uulan_core::session::super_screens), as JSON [{index,
/// label, width, height, scale}]: not every index is in it. 0 × 0 is this viewer's own screen.
pub(crate) fn super_screens_json(host_os: u8) -> String {
    let all: Vec<_> = uulan_core::session::super_screens(host_os)
        .map(|(k, label, (w, h, scale))| serde_json::json!({"index": k, "label": label, "width": w, "height": h, "scale": scale}))
        .collect();
    serde_json::Value::Array(all).to_string()
}

/// 超级屏 size `k` picked: on with that size, or off when it is already on with it. What to tell
/// the user meanwhile.
pub(crate) fn super_screen_pick(s: &NetSession, k: usize) -> &'static str {
    let Some(&(_, size)) = uulan_core::session::SUPER_SCREENS.get(k) else { return "" };
    let mut p = s.privacy.lock().unwrap();
    let (mode, note) = p.super_screen(size);
    let screen = p.screen;
    drop(p);
    s.input.privacy(mode, screen);
    note
}

/// The 超级屏 size that is on, or -1.
pub(crate) fn super_screen_current(s: &NetSession) -> i32 {
    let p = s.privacy.lock().unwrap();
    if !p.dark() {
        return -1;
    }
    uulan_core::session::SUPER_SCREENS.iter().position(|(_, size)| Some(*size) == p.screen).map_or(-1, |k| k as i32)
}

#[no_mangle]
pub extern "C" fn uulan_mobile_super_screens(host_os: u8) -> *mut c_char {
    c_string(&super_screens_json(host_os))
}

/// Picks 超级屏 size `index` of uulan_mobile_super_screens (again: off). Returns the note to show
/// (free with uulan_free_string).
#[no_mangle]
pub unsafe extern "C" fn uulan_net_super_screen_pick(h: *const NetSession, index: u32) -> *mut c_char {
    if h.is_null() {
        return c_string("");
    }
    c_string(super_screen_pick(&*h, index as usize))
}

/// The index of the 超级屏 size that is on, or -1.
#[no_mangle]
pub unsafe extern "C" fn uulan_net_super_screen_current(h: *const NetSession) -> i32 {
    if h.is_null() {
        return -1;
    }
    super_screen_current(&*h)
}

#[no_mangle]
pub unsafe extern "C" fn uulan_net_file_pull(h: *const NetSession) {
    if !h.is_null() {
        (*h).input.file_pull();
    }
}

#[no_mangle]
pub unsafe extern "C" fn uulan_net_request_keyframe(h: *const NetSession, throttled: bool) {
    if h.is_null() {
        return;
    }
    let i = &(*h).input;
    if throttled {
        i.request_keyframe_throttled();
    } else {
        i.request_keyframe();
    }
}

// ---- stats, sound ----

pub(crate) fn net_stats_impl(s: &NetSession) -> (u64, u64, u64) {
    let snap = s.stats.take();
    let mut t = s.totals.lock().unwrap();
    t.frames += snap.frames;
    t.bytes += snap.bytes;
    t.loss = snap.loss;
    let frames = t.frames;
    let bytes = t.bytes;
    let rtt_us = s.stats.rtt_us.load(Relaxed);

    let now = net::now_us();
    let w = &mut t.win;
    if w.since_us == 0 {
        w.since_us = now;
    }
    w.frames += snap.frames;
    w.bytes += snap.bytes;
    w.nacks += snap.nacks;
    w.dropped += snap.dropped;
    w.keyframe_requests += snap.keyframe_requests;
    if snap.latency_avg_ms > 0.0 {
        w.lat_sum += snap.latency_avg_ms * snap.rendered as f64;
        w.lat_n += snap.rendered;
    }
    w.lat_max = w.lat_max.max(snap.latency_max_ms);
    let dt = now.saturating_sub(w.since_us);
    if dt >= 10_000_000 {
        if w.frames > 0 {
            let secs = dt as f64 / 1e6;
            let e2e = if w.lat_n > 0 { w.lat_sum / w.lat_n as f64 } else { 0.0 };
            log(&format!(
                "viewer: {:.0} fps {:.1} Mbit/s, e2e avg {e2e:.1} max {:.1} ms, rtt {:.1} ms, nacks {}, dropped {}, keyframe requests {}",
                w.frames as f64 / secs,
                w.bytes as f64 * 8.0 / secs / 1e6,
                w.lat_max,
                snap.rtt_ms,
                w.nacks,
                w.dropped,
                w.keyframe_requests,
            ));
        }
        *w = Window { since_us: now, ..Window::default() };
    }
    (frames, bytes, rtt_us)
}

// ---- region updates (a viewer that composes them: the Mac one) ----

/// A block of a region update: from (`src_x`, `src_y`) of its picture (an atlas, the canvas
/// before the update for moves) to `x`, `y`, `w`, `h` of the canvas.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct UulanRegionMove {
    pub src_x: u16,
    pub src_y: u16,
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
}

/// A region packet as `uulan_core::regions::Update::decode` reads it. The pictures are byte
/// ranges of the packet: one Annex B access unit each (Route::Inline: the LZ4 row).
#[repr(C)]
#[derive(Default)]
pub struct UulanRegionUpdate {
    pub base: u32,
    /// uulan_core::regions::Route: 2 moves only, 3 atlas, 4 masked (a whole-size picture of
    /// which only the copies count), 5 inline.
    pub route: u8,
    /// The pictures have full chroma (Plan::packed_444).
    pub packed_444: bool,
    pub intra: bool,
    pub second_intra: bool,
    /// The first picture's size (route 3; 0 otherwise) and the second atlas' (0: none).
    pub atlas_w: u16,
    pub atlas_h: u16,
    pub second_w: u16,
    pub second_h: u16,
    pub data_off: u32,
    pub data_len: u32,
    pub second_off: u32,
    pub second_len: u32,
    pub n_moves: u32,
    pub n_copies: u32,
    /// Copies taken from the first picture; the rest come from the second.
    pub first_copies: u32,
}

/// The most blocks of one packet, moves or copies (uulan_core::regions' limit).
pub const REGION_MAX_RUNS: usize = 8192;

/// Reads region packet `bytes` for frame `id` of a `w`×`h` canvas into `out`, its moves and copies
/// into `moves` and `copies` (room for `cap` each). False if it isn't a valid one.
#[no_mangle]
pub unsafe extern "C" fn uulan_region_decode(
    bytes: *const u8,
    len: usize,
    w: u32,
    h: u32,
    id: u32,
    out: *mut UulanRegionUpdate,
    moves: *mut UulanRegionMove,
    copies: *mut UulanRegionMove,
    cap: usize,
) -> bool {
    use uulan_core::regions::{Route, Update};
    if bytes.is_null() || out.is_null() || moves.is_null() || copies.is_null() {
        return false;
    }
    let packet = std::slice::from_raw_parts(bytes, len);
    let Some(u) = Update::decode(packet, (w, h), id) else { return false };
    let plan = &u.plan;
    if plan.moves.len() > cap || plan.copies.len() > cap {
        return false;
    }
    let block = |m: &uulan_core::regions::Move| UulanRegionMove {
        src_x: m.src_x,
        src_y: m.src_y,
        x: m.dst.x,
        y: m.dst.y,
        w: m.dst.w,
        h: m.dst.h,
    };
    for (i, m) in plan.moves.iter().enumerate() {
        *moves.add(i) = block(m);
    }
    for (i, m) in plan.copies.iter().enumerate() {
        *copies.add(i) = block(m);
    }
    let offset = |d: &[u8]| (d.as_ptr() as usize).saturating_sub(bytes as usize) as u32;
    let (atlas_w, atlas_h) = match plan.route {
        Route::Atlas => match plan.dimensions(w as u16, h as u16) {
            Some(d) => d,
            None => return false,
        },
        _ => (0, 0),
    };
    let mut r = UulanRegionUpdate {
        base: u.base,
        route: plan.route as u8,
        packed_444: plan.packed_444,
        intra: u.intra,
        atlas_w,
        atlas_h,
        data_off: offset(u.data),
        data_len: u.data.len() as u32,
        n_moves: plan.moves.len() as u32,
        n_copies: plan.copies.len() as u32,
        first_copies: plan.copies.len() as u32,
        ..Default::default()
    };
    if let Some(e) = &u.second {
        r.second_intra = e.intra;
        (r.second_w, r.second_h) = e.size;
        r.second_off = offset(e.data);
        r.second_len = e.data.len() as u32;
        r.first_copies = e.first_copies as u32;
    }
    *out = r;
    true
}

/// The NV12 picture of an inline packet's data (Route::Inline) for a `w`×`h` canvas: luma rows,
/// then chroma rows, `*out_w` bytes each, into `out` (room for `cap` bytes). False if invalid.
#[no_mangle]
pub unsafe extern "C" fn uulan_region_inline(
    data: *const u8,
    len: usize,
    w: u16,
    h: u16,
    packed_444: bool,
    out: *mut u8,
    cap: usize,
    out_w: *mut u16,
    out_h: *mut u16,
) -> bool {
    if data.is_null() || out.is_null() || out_w.is_null() || out_h.is_null() {
        return false;
    }
    let bytes = std::slice::from_raw_parts(data, len);
    let Some((pixels, (pw, ph))) = uulan_core::regions::unpack_inline(bytes, w, h, packed_444) else {
        return false;
    };
    if pixels.len() > cap {
        return false;
    }
    std::ptr::copy_nonoverlapping(pixels.as_ptr(), out, pixels.len());
    (*out_w, *out_h) = (pw, ph);
    true
}

#[no_mangle]
pub unsafe extern "C" fn uulan_net_stats(h: *const NetSession, frames: *mut u64, bytes: *mut u64, rtt_us: *mut u64) {
    if h.is_null() {
        return;
    }
    let (f, b, r) = net_stats_impl(&*h);
    if !frames.is_null() {
        *frames = f;
    }
    if !bytes.is_null() {
        *bytes = b;
    }
    if !rtt_us.is_null() {
        *rtt_us = r;
    }
}

/// Percent of the packets that did not come the first time, between the last two
/// `uulan_net_stats` calls.
#[no_mangle]
pub unsafe extern "C" fn uulan_net_loss(h: *const NetSession) -> f64 {
    if h.is_null() {
        return 0.0;
    }
    (*h).totals.lock().unwrap().loss
}

#[no_mangle]
pub unsafe extern "C" fn uulan_net_video_tcp(h: *const NetSession) -> bool {
    if h.is_null() {
        return false;
    }
    (&*h).stats.video_tcp_active.load(Relaxed)
}

#[no_mangle]
pub unsafe extern "C" fn uulan_net_audio_format(h: *const NetSession, rate: *mut u32, channels: *mut u16) -> bool {
    if h.is_null() {
        return false;
    }
    match (*h).audio.format() {
        Some((r, c)) => {
            if !rate.is_null() {
                *rate = r;
            }
            if !channels.is_null() {
                *channels = c;
            }
            true
        }
        None => false,
    }
}

#[no_mangle]
pub unsafe extern "C" fn uulan_net_audio_pop(h: *const NetSession, out: *mut i16, n: usize, prebuffer_ms: u32) -> usize {
    if h.is_null() || out.is_null() || n == 0 {
        return 0;
    }
    (*h).audio.pop(std::slice::from_raw_parts_mut(out, n), prebuffer_ms)
}

// ---- copy-paste of files & file transfer ----

/// Files copied on the other side, for the app and back: {id, label, files, total (null:
/// unknown), tops: [[name, is_folder]]}.
pub fn clip_json(c: &ClipFiles) -> Value {
    let tops: Vec<Value> = c.tops.iter().map(|(n, d)| json!([n, d])).collect();
    json!({ "id": c.id, "label": c.label(), "files": c.files, "total": c.total, "tops": tops, "image": c.image })
}

pub fn clip_from_json(v: &Value) -> Option<ClipFiles> {
    let tops = v["tops"].as_array()?.iter().filter_map(|t| Some((t[0].as_str()?.to_string(), t[1].as_bool()?))).collect();
    Some(ClipFiles {
        id: v["id"].as_u64()? as u32,
        tops,
        files: v["files"].as_u64().map(|n| n as u32),
        total: v["total"].as_u64(),
        image: v["image"].as_bool().unwrap_or(false),
    })
}

/// The viewers' file connections (viewer id -> link) and ClipShelves, for the pasteboard and
/// the remote file browser to list and fetch with.
static VIEWER_LINKS: Mutex<Vec<(u64, FileLink)>> = Mutex::new(Vec::new());
static VIEWER_SHELVES: Mutex<Vec<(u64, Arc<ClipShelf>)>> = Mutex::new(Vec::new());
static VIEWER_TRANSFERS: Mutex<Vec<(u64, Arc<Mutex<Transfers>>)>> = Mutex::new(Vec::new());
static VIEWER_EVENT_SINKS: Mutex<Vec<(u64, Weak<Mutex<Option<mpsc::Sender<CombinedEvent>>>>)>> = Mutex::new(Vec::new());
pub(crate) fn viewer_bind_net_impl(viewer: u64, sink: &EventSinkRef) {
    let mut v = VIEWER_EVENT_SINKS.lock().unwrap();
    v.retain(|(id, w)| *id != viewer && w.strong_count() > 0);
    v.push((viewer, Arc::downgrade(sink)));
}

fn emit_viewer_event(viewer: u64, msg: CombinedEvent) {
    let sender = {
        let mut v = VIEWER_EVENT_SINKS.lock().unwrap();
        v.retain(|(_, w)| w.strong_count() > 0);
        v.iter().find(|(id, _)| *id == viewer).and_then(|(_, w)| w.upgrade())
    };
    if let Some(s) = sender {
        if let Some(tx) = s.lock().unwrap().as_ref() {
            let _ = tx.send(msg);
        }
    }
}

fn viewer_shelf(viewer: u64) -> Arc<ClipShelf> {
    let mut s = VIEWER_SHELVES.lock().unwrap();
    if let Some((_, shelf)) = s.iter().find(|(id, _)| *id == viewer) {
        return shelf.clone();
    }
    let shelf = Arc::new(ClipShelf::default());
    s.push((viewer, shelf.clone()));
    shelf
}

pub fn clear_viewer_shelf(viewer: u64) {
    let shelf = VIEWER_SHELVES.lock().unwrap().iter().find(|(id, _)| *id == viewer).map(|(_, s)| s.clone());
    if let Some(s) = shelf {
        s.clear();
    }
}

fn viewer_transfers(viewer: u64) -> Arc<Mutex<Transfers>> {
    let mut t = VIEWER_TRANSFERS.lock().unwrap();
    if let Some((_, tr)) = t.iter().find(|(id, _)| *id == viewer) {
        return tr.clone();
    }
    let tr = Arc::new(Mutex::new(Transfers::default()));
    t.push((viewer, tr.clone()));
    tr
}

/// Sets (or with None drops) viewer `viewer`'s file connection; the Mac's own Rust viewer
/// opens it and registers it here for the Swift side.
pub fn set_viewer_link(viewer: u64, link: Option<FileLink>) {
    let shelf = viewer_shelf(viewer);
    if let Some(ref l) = link {
        l.set_shelf(shelf);
    }
    let old = {
        let mut v = VIEWER_LINKS.lock().unwrap();
        let old = v.iter().position(|(id, _)| *id == viewer).map(|idx| v.remove(idx).1);
        if let Some(l) = link {
            v.push((viewer, l));
        }
        old
    };
    if let Some(l) = old {
        l.close();
    }
}

fn viewer_link(viewer: u64) -> Option<FileLink> {
    VIEWER_LINKS.lock().unwrap().iter().find(|(id, l)| *id == viewer && !l.is_closed()).map(|(_, l)| l.clone())
}

pub(crate) fn clip_decode_impl(slice: &[u8]) -> Option<String> {
    ClipFiles::decode(slice).map(|c| clip_json(&c).to_string())
}

#[no_mangle]
pub unsafe extern "C" fn uulan_clip_decode(data: *const u8, len: usize) -> *mut c_char {
    if data.is_null() {
        return std::ptr::null_mut();
    }
    let slice = std::slice::from_raw_parts(data, len);
    match clip_decode_impl(slice) {
        Some(s) => c_string(&s),
        None => std::ptr::null_mut(),
    }
}

pub(crate) fn viewer_offer_files_impl(viewer: u64, paths_json: &str) -> Option<String> {
    let v: Value = serde_json::from_str(paths_json).unwrap_or(Value::Null);
    let paths: Vec<PathBuf> = v
        .as_array()
        .map(|a| a.iter().filter_map(|p| p.as_str()).map(PathBuf::from).collect())
        .unwrap_or_default();
    if paths.is_empty() {
        return None;
    }
    let shelf = viewer_shelf(viewer);
    if let Some(link) = viewer_link(viewer) {
        link.set_shelf(shelf.clone());
    }
    let clip = shelf.offer(paths);
    log(&format!(
        "viewer {viewer}: copied here: {} ({:?} files, {:?} bytes), clip {}",
        clip.label(),
        clip.files,
        clip.total,
        clip.id
    ));
    Some(clip_json(&clip).to_string())
}

#[no_mangle]
pub unsafe extern "C" fn uulan_viewer_offer_files(viewer: u64, paths_json: *const c_char) -> *mut c_char {
    if paths_json.is_null() {
        return std::ptr::null_mut();
    }
    match viewer_offer_files_impl(viewer, &str_arg(paths_json)) {
        Some(s) => c_string(&s),
        None => std::ptr::null_mut(),
    }
}

/// A picture was copied on this device (`png`: PNG bytes): kept for the host and returned as the
/// clip JSON to announce with uulan_net_clipboard_files (its "image" is true). None: too big.
pub(crate) fn viewer_offer_image_impl(viewer: u64, png: &[u8]) -> Option<String> {
    let shelf = viewer_shelf(viewer);
    if let Some(link) = viewer_link(viewer) {
        link.set_shelf(shelf.clone());
    }
    let clip = shelf.offer_image(png)?;
    log(&format!("viewer {viewer}: copied here: a picture ({} bytes), clip {}", png.len(), clip.id));
    Some(clip_json(&clip).to_string())
}

#[no_mangle]
pub unsafe extern "C" fn uulan_viewer_offer_image(viewer: u64, png: *const u8, len: usize) -> *mut c_char {
    if png.is_null() || len == 0 {
        return std::ptr::null_mut();
    }
    match viewer_offer_image_impl(viewer, std::slice::from_raw_parts(png, len)) {
        Some(s) => c_string(&s),
        None => std::ptr::null_mut(),
    }
}

#[no_mangle]
pub unsafe extern "C" fn uulan_viewer_clear_files(viewer: u64) {
    clear_viewer_shelf(viewer);
}

pub(crate) fn viewer_file_connect_impl(viewer: u64, host: &str, port: u16, token: u32) -> Result<(), String> {
    let port = if port == 0 { DEFAULT_PORT } else { port };
    let addr = (host, port)
        .to_socket_addrs()
        .ok()
        .and_then(|mut a| a.find(|a| a.is_ipv4()))
        .ok_or_else(|| format!("找不到 {host}"))?;

    // Progress and notices go to the session bound with uulan_viewer_bind_net (the phones);
    // without one (the Mac) they are only logged.

    let transfers = viewer_transfers(viewer);
    transfers.lock().unwrap().clear();
    let ev: EventFn = Arc::new(move |e: FileEvent| {
        if let Some(line) = e.log_line() {
            log(&line);
        }
        let changed_json = {
            let mut tr = transfers.lock().unwrap();
            if tr.apply(&e) {
                Some(tr.to_json().to_string())
            } else {
                None
            }
        };
        if let Some(json) = changed_json {
            emit_viewer_event(viewer, CombinedEvent::FileTransfer(json));
        }
        if let Some(msg) = e.message().filter(|_| !e.is_progress()) {
            emit_viewer_event(viewer, CombinedEvent::FileNotice(msg));
        }
    });
    match FileLink::connect(addr, token, Arc::new(files::default_dest), ev) {
        Ok(link) => {
            set_viewer_link(viewer, Some(link));
            Ok(())
        }
        Err(e) => Err(format!("{e:#}")),
    }
}

#[no_mangle]
pub unsafe extern "C" fn uulan_viewer_file_connect(
    viewer: u64,
    host: *const c_char,
    port: u16,
    token: u32,
    err: *mut *mut c_char,
) -> bool {
    match viewer_file_connect_impl(viewer, &str_arg(host), port, token) {
        Ok(()) => true,
        Err(msg) => {
            if !err.is_null() {
                *err = c_string(&msg);
            }
            false
        }
    }
}

pub(crate) fn viewer_file_close_impl(viewer: u64) {
    let old = {
        let mut v = VIEWER_LINKS.lock().unwrap();
        v.iter().position(|(id, _)| *id == viewer).map(|idx| v.remove(idx).1)
    };
    if let Some(l) = old {
        l.close();
    }
    clear_viewer_shelf(viewer);
    VIEWER_SHELVES.lock().unwrap().retain(|(id, _)| *id != viewer);
    VIEWER_TRANSFERS.lock().unwrap().retain(|(id, _)| *id != viewer);
    VIEWER_EVENT_SINKS.lock().unwrap().retain(|(id, _)| *id != viewer);
}

#[no_mangle]
pub unsafe extern "C" fn uulan_viewer_file_close(viewer: u64) {
    viewer_file_close_impl(viewer);
}

#[no_mangle]
pub unsafe extern "C" fn uulan_viewer_bind_net(viewer: u64, h: *const NetSession) {
    if !h.is_null() {
        viewer_bind_net_impl(viewer, &(*h).event_tx);
    }
}

pub(crate) fn files_list_clip_impl(viewer: u64, clip: u32) -> String {
    list_clip_json(viewer_link(viewer), clip)
}

/// Blocking: the files in `clip` on the other side of `link`, as JSON {"entries": [{rel, dir,
/// size, modified_ms}]} or {"error": "..."}. Also the Mac host's (uulan_host_files_list).
pub fn list_clip_json(link: Option<FileLink>, clip: u32) -> String {
    let r = match link {
        Some(l) => l.list_clip(clip, Duration::from_secs(20)),
        None => Err("文件传输连接已断开".into()),
    };
    let v = match r {
        Ok(entries) => {
            let arr: Vec<Value> = entries
                .into_iter()
                .map(|e| json!({ "rel": e.rel, "dir": e.dir, "size": e.size, "modified_ms": e.modified_ms }))
                .collect();
            json!({ "entries": arr })
        }
        Err(e) => json!({ "error": e }),
    };
    v.to_string()
}

pub(crate) fn files_fetch_impl(viewer: u64, clip: u32) -> String {
    fetch_clip_json(viewer_link(viewer), clip, "the host")
}

/// Blocking: fetches `clip` from the other side of `link` (`who`, for the log) into a staged
/// folder. JSON {"paths": [...]} (the copied items, in order) or {"error": "..."}. Also the Mac
/// host's (uulan_host_files_fetch).
pub fn fetch_clip_json(link: Option<FileLink>, clip: u32, who: &str) -> String {
    let r = match link {
        Some(l) => {
            log(&format!("files: pasting clip {clip} from {who}"));
            l.fetch_clip(clip).recv_timeout(Duration::from_secs(3600)).unwrap_or_else(|_| Err("对方电脑没有回应".into()))
        }
        None => Err("文件传输连接已断开".into()),
    };
    let v = match r {
        Ok(paths) => json!({ "paths": paths.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>() }),
        Err(e) => json!({ "error": e }),
    };
    v.to_string()
}

pub(crate) fn files_list_dir_impl(viewer: u64, path: &str, hidden: bool) -> String {
    use uulan_core::files::EntryKind;
    let r = match viewer_link(viewer) {
        Some(l) => l.list_dir(path, hidden, Duration::from_secs(20)),
        None => Err("文件传输连接已断开".into()),
    };
    let v = match r {
        Ok(list) => {
            let entries: Vec<Value> = list
                .entries
                .iter()
                .map(|e| {
                    let kind = match e.kind {
                        EntryKind::File => "file",
                        EntryKind::Folder => "folder",
                        EntryKind::Drive => "drive",
                        EntryKind::Place => "place",
                    };
                    json!({ "name": e.name, "path": e.path, "kind": kind, "size": e.size, "modified_ms": e.modified_ms })
                })
                .collect();
            json!({ "dir": list.dir, "parent": list.parent, "entries": entries })
        }
        Err(e) => json!({ "error": e }),
    };
    v.to_string()
}

#[no_mangle]
pub unsafe extern "C" fn uulan_files_list_dir(viewer: u64, path: *const c_char, hidden: bool) -> *mut c_char {
    c_string(&files_list_dir_impl(viewer, &str_arg(path), hidden))
}

pub(crate) fn files_download_impl(viewer: u64, paths_json: &str) -> bool {
    let v: Value = serde_json::from_str(paths_json).unwrap_or(Value::Null);
    let paths: Vec<String> = v
        .as_array()
        .map(|a| a.iter().filter_map(|p| p.as_str().map(str::to_string)).collect())
        .unwrap_or_default();
    match viewer_link(viewer) {
        Some(l) => {
            log(&format!("files: downloading {} item(s) from the host", paths.len()));
            l.download(paths)
        }
        None => false,
    }
}

#[no_mangle]
pub unsafe extern "C" fn uulan_files_download(viewer: u64, paths_json: *const c_char) -> bool {
    files_download_impl(viewer, &str_arg(paths_json))
}

pub(crate) fn files_send_impl(viewer: u64, paths_json: &str) -> bool {
    let v: Value = serde_json::from_str(paths_json).unwrap_or(Value::Null);
    let paths: Vec<PathBuf> = v
        .as_array()
        .map(|a| a.iter().filter_map(|p| p.as_str().map(PathBuf::from)).collect())
        .unwrap_or_default();
    match viewer_link(viewer) {
        Some(l) => {
            log(&format!("files: sending {} item(s) to the host", paths.len()));
            l.send(paths)
        }
        None => false,
    }
}

#[no_mangle]
pub unsafe extern "C" fn uulan_files_send(viewer: u64, paths_json: *const c_char) -> bool {
    files_send_impl(viewer, &str_arg(paths_json))
}

#[no_mangle]
pub unsafe extern "C" fn uulan_files_fetch(viewer: u64, clip: u32) -> *mut c_char {
    c_string(&files_fetch_impl(viewer, clip))
}

#[no_mangle]
pub unsafe extern "C" fn uulan_files_list_clip(viewer: u64, clip: u32) -> *mut c_char {
    c_string(&files_list_clip_impl(viewer, clip))
}

fn files_cancel_dir(viewer: u64, dir: Dir) -> bool {
    let ok = viewer_link(viewer).is_some_and(|l| l.cancel(dir));
    if ok {
        let changed_json = {
            let tr = viewer_transfers(viewer);
            let mut guard = tr.lock().unwrap();
            if guard.set_cancelling(dir) {
                Some(guard.to_json().to_string())
            } else {
                None
            }
        };
        if let Some(json) = changed_json {
            emit_viewer_event(viewer, CombinedEvent::FileTransfer(json));
        }
    }
    ok
}

pub(crate) fn files_cancel_send_impl(viewer: u64) -> bool {
    files_cancel_dir(viewer, Dir::Send)
}

#[no_mangle]
pub unsafe extern "C" fn uulan_files_cancel_send(viewer: u64) -> bool {
    files_cancel_send_impl(viewer)
}

pub(crate) fn files_cancel_recv_impl(viewer: u64) -> bool {
    files_cancel_dir(viewer, Dir::Recv)
}

#[no_mangle]
pub unsafe extern "C" fn uulan_files_cancel_recv(viewer: u64) -> bool {
    files_cancel_recv_impl(viewer)
}

pub(crate) fn files_cancel_all_impl(viewer: u64) -> bool {
    let Some(link) = viewer_link(viewer) else {
        return false;
    };
    let send_cancelled = link.cancel(Dir::Send);
    let recv_cancelled = link.cancel(Dir::Recv);
    if send_cancelled || recv_cancelled {
        let changed_json = {
            let tr = viewer_transfers(viewer);
            let mut guard = tr.lock().unwrap();
            let mut changed = false;
            if send_cancelled {
                changed |= guard.set_cancelling(Dir::Send);
            }
            if recv_cancelled {
                changed |= guard.set_cancelling(Dir::Recv);
            }
            changed.then(|| guard.to_json().to_string())
        };
        if let Some(json) = changed_json {
            emit_viewer_event(viewer, CombinedEvent::FileTransfer(json));
        }
    }
    send_cancelled || recv_cancelled
}

#[no_mangle]
pub unsafe extern "C" fn uulan_files_cancel_all(viewer: u64) -> bool {
    files_cancel_all_impl(viewer)
}

pub(crate) fn files_transfer_status_impl(viewer: u64) -> String {
    let tr = VIEWER_TRANSFERS
        .lock()
        .unwrap()
        .iter()
        .find(|(id, _)| *id == viewer)
        .map(|(_, t)| t.clone());
    match tr {
        Some(t) => t.lock().unwrap().to_json().to_string(),
        None => "[]".into(),
    }
}

#[no_mangle]
pub unsafe extern "C" fn uulan_files_transfer_status(viewer: u64) -> *mut c_char {
    c_string(&files_transfer_status_impl(viewer))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use uulan_core::files::{Browse, ClipShelf, FileLink};
    use uulan_core::net::read_msg;
    use uulan_core::proto::{CLIP_FILES, FILE_HELLO, OS_MAC, OS_WINDOWS};

    fn take_c_str(p: *mut c_char) -> String {
        assert!(!p.is_null());
        let s = unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned();
        unsafe { uulan_free_string(p) };
        s
    }

    fn test_lock() -> std::sync::MutexGuard<'static, ()> {
        static TEST_LOCK: std::sync::OnceLock<Mutex<()>> = std::sync::OnceLock::new();
        TEST_LOCK.get_or_init(|| Mutex::new(())).lock().unwrap_or_else(|e| e.into_inner())
    }

    #[test]
    fn mobile_init_config_and_metadata_round_trip() {
        let _guard = test_lock();
        let base = std::env::temp_dir().join(format!("uulan-mobile-ffi-test-{}", std::process::id()));
        let data_dir = base.join("data");
        let dl_dir = base.join("downloads");
        let _ = std::fs::remove_dir_all(&base);

        let d_c = CString::new(data_dir.to_string_lossy().as_ref()).unwrap();
        let dl_c = CString::new(dl_dir.to_string_lossy().as_ref()).unwrap();
        unsafe { uulan_mobile_init(d_c.as_ptr(), dl_c.as_ptr()) };

        assert_eq!(config::data_dir().as_deref(), Some(data_dir.as_path()));
        assert_eq!(files::default_downloads(), dl_dir);
        assert_eq!(files::default_dest(files::Purpose::Save), dl_dir);
        assert_eq!(files::default_dest(files::Purpose::Paste), data_dir.join("uulan-files"));

        let initial_cfg = take_c_str(unsafe { uulan_mobile_config_load() });
        let mut parsed: Value = serde_json::from_str(&initial_cfg).unwrap();
        parsed["settings"]["fps"] = json!(90);
        parsed["hosts"] = json!([{"addr": "192.168.1.88", "port": 47800, "name": "StudioMac"}]);
        let save_c = CString::new(parsed.to_string()).unwrap();
        assert!(unsafe { uulan_mobile_config_save(save_c.as_ptr()) });
        assert!(data_dir.join("config.json").exists());

        let reloaded = take_c_str(unsafe { uulan_mobile_config_load() });
        let reloaded_v: Value = serde_json::from_str(&reloaded).unwrap();
        assert_eq!(reloaded_v["settings"]["fps"], 90);
        assert_eq!(reloaded_v["hosts"][0]["name"], "StudioMac");

        let mac_combos: Value = serde_json::from_str(&take_c_str(unsafe { uulan_mobile_combos(OS_MAC) })).unwrap();
        assert!(!mac_combos.as_array().unwrap().is_empty());
        assert_eq!(mac_combos[0]["index"], 0);
        assert_eq!(mac_combos[0]["keys"], "⌘⌥Esc");

        let sizes: Value = serde_json::from_str(&take_c_str(uulan_mobile_super_screens(OS_MAC))).unwrap();
        assert_eq!(sizes.as_array().unwrap().len(), uulan_core::session::SUPER_SCREENS.len());
        let on_windows: Value = serde_json::from_str(&take_c_str(uulan_mobile_super_screens(OS_WINDOWS))).unwrap();
        assert_eq!(on_windows[4]["index"], 5);
        assert_eq!((sizes[0]["width"].as_u64(), sizes[3]["width"].as_u64()), (Some(0), Some(3840)));
        assert_eq!(uulan_key_from_hid(0x04), 0x1E);
        assert_eq!(uulan_key_from_mac(0x00), 0x1E);
        let mut shift = false;
        assert_eq!((unsafe { uulan_key_for_char('A' as u32, &mut shift) }, shift), (0x1E, true));
        assert_eq!(unsafe { uulan_key_for_char('中' as u32, std::ptr::null_mut()) }, 0);
        let win_combos: Value = serde_json::from_str(&take_c_str(unsafe { uulan_mobile_combos(OS_WINDOWS) })).unwrap();
        assert!(!win_combos.as_array().unwrap().is_empty());
        assert_eq!(win_combos[0]["keys"], "Win");

        let releases = CString::new(
            r#"[{"tag_name":"android-v0.2.0","html_url":"https://github.com/jizizr/uulan/releases/tag/android-v0.2.0","body":"- 新功能"},
                {"tag_name":"v9.0.0","html_url":"x"}]"#,
        )
        .unwrap();
        let (android, ios, cur) =
            (CString::new("android").unwrap(), CString::new("ios").unwrap(), CString::new("0.1.0").unwrap());
        let found: Value = serde_json::from_str(&take_c_str(unsafe {
            uulan_mobile_update_check(releases.as_ptr(), android.as_ptr(), cur.as_ptr())
        }))
        .unwrap();
        assert_eq!(found["update"]["version"], "0.2.0");
        assert_eq!(found["update"]["notes"], json!(["新功能"]));
        let none: Value =
            serde_json::from_str(&take_c_str(unsafe { uulan_mobile_update_check(releases.as_ptr(), ios.as_ptr(), cur.as_ptr()) }))
                .unwrap();
        assert!(none["update"].is_null() && none.get("error").is_none());
        let bad: Value = serde_json::from_str(&update_check_impl("<html>", "android", "0.1.0")).unwrap();
        assert!(bad["error"].as_str().unwrap().contains("不是发布列表"));

        let opts: Value = serde_json::from_str(&take_c_str(unsafe { uulan_mobile_stream_options() })).unwrap();
        assert!(!opts["resolutions"].as_array().unwrap().is_empty());
        assert_eq!(opts["fps_choices"], json!([30, 60, 90, 120, 144]));

        let settings_c = CString::new(r#"{"max_resolution":"R1080","fps":60,"quality":"High"}"#).unwrap();
        let pw_c = CString::new("123456").unwrap();
        let built: Value = serde_json::from_str(&take_c_str(unsafe {
            uulan_mobile_build_params(settings_c.as_ptr(), pw_c.as_ptr(), 0, 1920, 1080, true)
        }))
        .unwrap();
        assert_eq!(built["width"], 1920);
        assert_eq!(built["height"], 1080);
        assert_eq!(built["fps"], 60);
        assert_eq!(built["password"], "123456");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn mobile_ffi_clip_send_list_dir_and_transfer_status() {
        let _guard = test_lock();
        let base = std::env::temp_dir().join(format!("uulan-mobile-files-test-{}", std::process::id()));
        let host_root = base.join("host_root");
        let mobile_dl = base.join("mobile_dl");
        let mobile_data = base.join("mobile_data");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&host_root).unwrap();
        std::fs::create_dir_all(&mobile_dl).unwrap();
        std::fs::create_dir_all(&mobile_data).unwrap();
        let local_file = base.join("send_me.txt");
        std::fs::write(&local_file, b"mobile to host payload").unwrap();
        std::fs::write(host_root.join("from_host.txt"), b"host to mobile payload").unwrap();

        let d_c = CString::new(mobile_data.to_string_lossy().as_ref()).unwrap();
        let dl_c = CString::new(mobile_dl.to_string_lossy().as_ref()).unwrap();
        unsafe { uulan_mobile_init(d_c.as_ptr(), dl_c.as_ptr()) };

        let token: u32 = 0x1122_3344;
        let viewer_id: u64 = 90_001;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();

        let host_root_clone = host_root.clone();
        let (host_done_tx, host_done_rx) = mpsc::channel();
        let host_t = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let (ty, body) = read_msg(&mut s).unwrap();
            assert_eq!(ty, FILE_HELLO);
            assert_eq!(FileLink::hello_token(&body), Some(token));
            let ev: EventFn = Arc::new(move |e| {
                if let FileEvent::Done { dir: Dir::Recv, items, .. } = e {
                    let _ = host_done_tx.send(items);
                }
            });
            let dest = Arc::new(move |_p| host_root_clone.clone());
            let link = FileLink::accept(s, dest, ev).unwrap();
            let shelf = Arc::new(ClipShelf::default());
            let clip = shelf.offer(vec![host_root.join("from_host.txt")]);
            link.set_shelf(shelf);
            let root_for_browse = host_root.clone();
            link.set_browse(Arc::new(Browse::plain(move || {
                vec![files::place("Root", &root_for_browse, files::EntryKind::Place).unwrap()]
            })));
            (link, clip)
        });

        let host_c = CString::new("127.0.0.1").unwrap();
        let mut err_ptr: *mut c_char = std::ptr::null_mut();
        assert!(unsafe { uulan_viewer_file_connect(viewer_id, host_c.as_ptr(), port, token, &mut err_ptr) });
        let (host_link, host_clip) = host_t.join().unwrap();

        let wire = host_clip.encode();
        assert_eq!(wire[0], CLIP_FILES);
        let decoded: Value = serde_json::from_str(&take_c_str(unsafe {
            uulan_clip_decode(wire[1..].as_ptr(), wire.len() - 1)
        }))
        .unwrap();
        assert_eq!(decoded["id"].as_u64().unwrap() as u32, host_clip.id);

        let root_c = CString::new("").unwrap();
        let listing: Value = serde_json::from_str(&take_c_str(unsafe {
            uulan_files_list_dir(viewer_id, root_c.as_ptr(), false)
        }))
        .unwrap();
        assert_eq!(listing["entries"][0]["name"], "Root");

        let send_json = CString::new(json!([local_file.to_string_lossy()]).to_string()).unwrap();
        assert!(unsafe { uulan_files_send(viewer_id, send_json.as_ptr()) });
        let recv_items = host_done_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(std::fs::read(&recv_items[0]).unwrap(), b"mobile to host payload");

        let status: Value = serde_json::from_str(&take_c_str(unsafe {
            uulan_files_transfer_status(viewer_id)
        }))
        .unwrap();
        assert!(status.is_array());

        // The host has all of it a moment before the sender here notes that it is done.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while unsafe { uulan_files_cancel_send(viewer_id) } {
            assert!(std::time::Instant::now() < deadline, "still sending");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!unsafe { uulan_files_cancel_recv(viewer_id) });
        assert!(!unsafe { uulan_files_cancel_all(viewer_id) });

        // Replacing the file link closes the previous link without clearing the viewer's shelf.
        let prev_link = viewer_link(viewer_id).unwrap();
        set_viewer_link(viewer_id, None);
        assert!(prev_link.is_closed());
        assert!(!host_link.list_clip(
            serde_json::from_str::<Value>(&viewer_offer_files_impl(viewer_id, &json!([local_file.to_string_lossy()]).to_string()).unwrap()).unwrap()["id"].as_u64().unwrap() as u32,
            Duration::from_millis(50)
        ).is_ok()); // link closed, shelf itself still holds entries

        unsafe { uulan_viewer_file_close(viewer_id) };
        host_link.close();
        let _ = std::fs::remove_dir_all(&base);
    }
}
