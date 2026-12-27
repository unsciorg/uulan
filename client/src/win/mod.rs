//! Windows viewer: Win32 window + low-level keyboard hook on the session thread,
//! decode + present on a dedicated high-priority render thread, WASAPI audio thread.
//!
//! The window and the D3D11 swap chain live for the whole session; a connection
//! (and its decoder) is replaced in place when a stream setting changes.

mod audio;
mod browse;
pub(crate) mod clipboard;
pub(crate) mod clipfiles;
mod cursor;
pub(crate) mod d3d11va;
mod decode_test;
mod decoder;
mod hevc;
mod regions;
pub(crate) mod instance;
mod renderer;
pub(crate) mod shell;
mod window;

pub use decode_test::run as decode_test;
pub use decoder::hevc_available;

use crate::net::{now_us, AudioQueue, Client, Frame, InputSender, Stats};
use crate::session::{SessionCtl, SessionEnd, SessionRequest};
use anyhow::{Context, Result};
use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, AtomicUsize, Ordering::Acquire, Ordering::AcqRel, Ordering::Relaxed, Ordering::Release};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, EXCEPTION_ACCESS_VIOLATION, GENERIC_WRITE, HANDLE, HMODULE, HWND, LPARAM,
    STATUS_FATAL_USER_CALLBACK_EXCEPTION, WPARAM,
};
use windows::Win32::Media::MediaFoundation::{MFShutdown, MFStartup, MFSTARTUP_NOSOCKET, MF_VERSION};
use windows::Win32::Media::{timeBeginPeriod, timeEndPeriod};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FlushFileBuffers, WriteFile, CREATE_ALWAYS, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
use windows::Win32::System::Diagnostics::Debug::{
    AddVectoredExceptionHandler, RtlCaptureStackBackTrace, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS,
};
use windows::Win32::System::LibraryLoader::{
    GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
    GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
};
use windows::Win32::System::Threading::{
    GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
};
use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, PostMessageW, MB_ICONERROR, MB_OK, WM_APP};

/// Viewer sessions running now (each has its own window and threads; client.log is started
/// afresh by the first).
static OPEN_SESSIONS: AtomicU32 = AtomicU32::new(0);

/// Thread IDs captured for lock-free VEH crash reporting across concurrent sessions.
const MAX_TRACKED_TIDS: usize = 16;
#[allow(clippy::declare_interior_mutable_const)]
const ZERO_TID: AtomicU32 = AtomicU32::new(0);
static MAIN_TID: AtomicU32 = AtomicU32::new(0);
static SESSION_TIDS: [AtomicU32; MAX_TRACKED_TIDS] = [ZERO_TID; MAX_TRACKED_TIDS];
static RENDER_TIDS: [AtomicU32; MAX_TRACKED_TIDS] = [ZERO_TID; MAX_TRACKED_TIDS];

struct TidGuard {
    table: &'static [AtomicU32; MAX_TRACKED_TIDS],
    slot: Option<usize>,
}

impl TidGuard {
    fn register(table: &'static [AtomicU32; MAX_TRACKED_TIDS], tid: u32) -> Self {
        let mut slot = None;
        for (i, entry) in table.iter().enumerate() {
            if entry.compare_exchange(0, tid, Relaxed, Relaxed).is_ok() {
                slot = Some(i);
                break;
            }
        }
        TidGuard { table, slot }
    }
}

impl Drop for TidGuard {
    fn drop(&mut self) {
        if let Some(i) = self.slot {
            self.table[i].store(0, Relaxed);
        }
    }
}

fn tid_listed(table: &[AtomicU32; MAX_TRACKED_TIDS], tid: u32) -> bool {
    tid != 0 && table.iter().any(|entry| entry.load(Relaxed) == tid)
}

fn tid_first(table: &[AtomicU32; MAX_TRACKED_TIDS]) -> u32 {
    table.iter().map(|entry| entry.load(Relaxed)).find(|&t| t != 0).unwrap_or(0)
}

/// Pre-opened raw HANDLE to `%APPDATA%\uulan\crash.log` (0 = unavailable).
static CRASH_LOG_HANDLE: AtomicIsize = AtomicIsize::new(0);
static VEH_REGISTERED: OnceLock<()> = OnceLock::new();
static VEH_ACTIVE: AtomicBool = AtomicBool::new(false);
static VEH_COUNT: AtomicU32 = AtomicU32::new(0);

/// Lock-free Win32 callback breadcrumb (1=wndproc, 2=bar_proc, 3=kb_hook).
static CB_ID: AtomicU32 = AtomicU32::new(0);
static CB_IN: AtomicBool = AtomicBool::new(false);
static CB_DEPTH: AtomicU32 = AtomicU32::new(0);
static CB_HWND: AtomicUsize = AtomicUsize::new(0);
static CB_MSG: AtomicU32 = AtomicU32::new(0);
static CB_WPARAM: AtomicUsize = AtomicUsize::new(0);
static CB_LPARAM: AtomicUsize = AtomicUsize::new(0);

pub(crate) struct CbGuard;

impl CbGuard {
    #[inline]
    pub(crate) fn enter(id: u32, hwnd: HWND, msg: u32, wparam: usize, lparam: usize) -> Self {
        CB_ID.store(id, Relaxed);
        CB_HWND.store(hwnd.0 as usize, Relaxed);
        CB_MSG.store(msg, Relaxed);
        CB_WPARAM.store(wparam, Relaxed);
        CB_LPARAM.store(lparam, Relaxed);
        CB_DEPTH.fetch_add(1, Relaxed);
        CB_IN.store(true, Relaxed);
        CbGuard
    }
}

impl Drop for CbGuard {
    #[inline]
    fn drop(&mut self) {
        let prev = CB_DEPTH.fetch_sub(1, Relaxed);
        if prev <= 1 {
            CB_IN.store(false, Relaxed);
        }
    }
}

/// Fixed stack buffer for allocation-free, lock-free VEH formatting.
struct StackBuf {
    buf: [u8; 4096],
    len: usize,
}

impl StackBuf {
    fn new() -> Self {
        Self { buf: [0; 4096], len: 0 }
    }

    fn as_bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }

    fn push_byte(&mut self, b: u8) {
        if self.len < self.buf.len() {
            self.buf[self.len] = b;
            self.len += 1;
        }
    }

    fn push_str(&mut self, s: &str) {
        let bytes = s.as_bytes();
        let avail = self.buf.len().saturating_sub(self.len);
        let n = bytes.len().min(avail);
        self.buf[self.len..self.len + n].copy_from_slice(&bytes[..n]);
        self.len += n;
    }

    fn push_hex(&mut self, mut v: u64) {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        self.push_str("0x");
        if v == 0 {
            self.push_byte(b'0');
            return;
        }
        let mut tmp = [0u8; 16];
        let mut i = 0;
        while v != 0 {
            tmp[i] = HEX[(v & 0xF) as usize];
            v >>= 4;
            i += 1;
        }
        while i > 0 {
            i -= 1;
            self.push_byte(tmp[i]);
        }
    }

    fn push_hex32(&mut self, v: u32) {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        self.push_str("0x");
        for shift in (0..8).rev() {
            self.push_byte(HEX[((v >> (shift * 4)) & 0xF) as usize]);
        }
    }

    fn push_u32(&mut self, mut v: u32) {
        if v == 0 {
            self.push_byte(b'0');
            return;
        }
        let mut tmp = [0u8; 10];
        let mut i = 0;
        while v != 0 {
            tmp[i] = b'0' + (v % 10) as u8;
            v /= 10;
            i += 1;
        }
        while i > 0 {
            i -= 1;
            self.push_byte(tmp[i]);
        }
    }

    fn push_utf16_ascii(&mut self, units: &[u16]) {
        for &u in units {
            let b = if (0x20..=0x7E).contains(&u) { u as u8 } else { b'?' };
            self.push_byte(b);
        }
    }
}

unsafe fn push_module_addr(out: &mut StackBuf, addr: usize) {
    out.push_hex(addr as u64);
    out.push_str(" (");
    if addr != 0 {
        let mut hmod = HMODULE::default();
        let flags = GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
        if GetModuleHandleExW(flags, PCWSTR(addr as *const u16), &mut hmod).is_ok() && !hmod.is_invalid() {
            let mut path = [0u16; 260];
            let n = GetModuleFileNameW(hmod, &mut path) as usize;
            let slice = &path[..n.min(path.len())];
            let mut start = 0usize;
            for (idx, &ch) in slice.iter().enumerate() {
                if ch == b'\\' as u16 || ch == b'/' as u16 {
                    start = idx + 1;
                }
            }
            if start < slice.len() {
                out.push_utf16_ascii(&slice[start..]);
            } else {
                out.push_str("module");
            }
            out.push_byte(b'+');
            out.push_hex(addr.saturating_sub(hmod.0 as usize) as u64);
            out.push_byte(b')');
            return;
        }
    }
    out.push_str("unknown)");
}

struct VehActiveGuard;

impl Drop for VehActiveGuard {
    fn drop(&mut self) {
        VEH_ACTIVE.store(false, Release);
    }
}

unsafe extern "system" fn veh_handler(info: *mut EXCEPTION_POINTERS) -> i32 {
    if info.is_null() {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let rec = (*info).ExceptionRecord;
    if rec.is_null() {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let code = (*rec).ExceptionCode;
    if code != EXCEPTION_ACCESS_VIOLATION && code != STATUS_FATAL_USER_CALLBACK_EXCEPTION {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    if VEH_ACTIVE.compare_exchange(false, true, Acquire, Relaxed).is_err() {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let _active = VehActiveGuard;
    let seq = VEH_COUNT.fetch_add(1, Relaxed);
    if seq >= 2 {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let raw_h = CRASH_LOG_HANDLE.load(Acquire);
    if raw_h == 0 {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let h = HANDLE(raw_h as *mut core::ffi::c_void);

    let mut out = StackBuf::new();
    out.push_str("=== VEH #");
    out.push_u32(seq + 1);
    out.push_str(" ===\ncode=");
    out.push_hex32(code.0 as u32);
    out.push_str(if code == EXCEPTION_ACCESS_VIOLATION {
        " (ACCESS_VIOLATION)"
    } else {
        " (FATAL_USER_CALLBACK_EXCEPTION)"
    });
    out.push_str(" addr=");
    push_module_addr(&mut out, (*rec).ExceptionAddress as usize);
    out.push_byte(b'\n');

    if (*rec).NumberParameters >= 2 {
        let op = (*rec).ExceptionInformation[0];
        let va = (*rec).ExceptionInformation[1];
        out.push_str("access=");
        out.push_str(match op {
            0 => "READ",
            1 => "WRITE",
            8 => "DEP",
            _ => "OTHER",
        });
        out.push_byte(b'(');
        out.push_hex(op as u64);
        out.push_str(") va=");
        out.push_hex(va as u64);
        out.push_byte(b'\n');
    }

    let tid = GetCurrentThreadId();
    let main_tid = MAIN_TID.load(Relaxed);
    let is_session = tid_listed(&SESSION_TIDS, tid);
    let is_render = tid_listed(&RENDER_TIDS, tid);
    let sess_tid = if is_session { tid } else { tid_first(&SESSION_TIDS) };
    let rend_tid = if is_render { tid } else { tid_first(&RENDER_TIDS) };
    out.push_str("tid=");
    out.push_u32(tid);
    out.push_str(" (");
    out.push_str(if is_session {
        "session"
    } else if tid == main_tid && main_tid != 0 {
        "main"
    } else if is_render {
        "render"
    } else {
        "other"
    });
    out.push_str(") main=");
    out.push_u32(main_tid);
    out.push_str(" session=");
    out.push_u32(sess_tid);
    out.push_str(" render=");
    out.push_u32(rend_tid);
    out.push_byte(b'\n');

    #[cfg(target_arch = "x86_64")]
    {
        let ctx = (*info).ContextRecord;
        if !ctx.is_null() {
            out.push_str("rip=");
            out.push_hex((*ctx).Rip);
            out.push_str(" rsp=");
            out.push_hex((*ctx).Rsp);
            out.push_str(" rcx=");
            out.push_hex((*ctx).Rcx);
            out.push_str(" rdx=");
            out.push_hex((*ctx).Rdx);
            out.push_str(" r8=");
            out.push_hex((*ctx).R8);
            out.push_str(" r9=");
            out.push_hex((*ctx).R9);
            out.push_byte(b'\n');
        }
    }

    let cb_id = CB_ID.load(Relaxed);
    out.push_str("cb: id=");
    out.push_u32(cb_id);
    out.push_str(match cb_id {
        1 => "(wndproc)",
        2 => "(bar_proc)",
        3 => "(kb_hook)",
        4 => "(video_proc)",
        5 => "(edge_proc)",
        6 => "(card_proc)",
        _ => "(none)",
    });
    out.push_str(" in_cb=");
    out.push_byte(if CB_IN.load(Relaxed) { b'1' } else { b'0' });
    out.push_str(" depth=");
    out.push_u32(CB_DEPTH.load(Relaxed));
    out.push_str(" hwnd=");
    out.push_hex(CB_HWND.load(Relaxed) as u64);
    out.push_str(" msg=");
    out.push_hex(CB_MSG.load(Relaxed) as u64);
    out.push_str(" wparam=");
    out.push_hex(CB_WPARAM.load(Relaxed) as u64);
    out.push_str(" lparam=");
    out.push_hex(CB_LPARAM.load(Relaxed) as u64);
    out.push_byte(b'\n');

    let mut frames: [*mut core::ffi::c_void; 24] = [core::ptr::null_mut(); 24];
    let n = RtlCaptureStackBackTrace(0, &mut frames, None) as usize;
    let count = n.min(frames.len());
    out.push_str("stack (");
    out.push_u32(count as u32);
    out.push_str(" frames):\n");
    for i in 0..count {
        out.push_str("  #");
        out.push_u32(i as u32);
        out.push_byte(b' ');
        push_module_addr(&mut out, frames[i] as usize);
        out.push_byte(b'\n');
    }

    let mut written = 0u32;
    let _ = WriteFile(h, Some(out.as_bytes()), Some(&mut written), None);
    let _ = FlushFileBuffers(h);

    EXCEPTION_CONTINUE_SEARCH
}

fn crash_log_path() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join("uulan").join("crash.log"))
}

fn open_crash_log() {
    let Some(path) = crash_log_path() else { return };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let h_res = unsafe {
        CreateFileW(
            &HSTRING::from(path.as_os_str()),
            GENERIC_WRITE.0,
            FILE_SHARE_READ,
            None,
            CREATE_ALWAYS,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    };
    if let Ok(h) = h_res {
        if !h.is_invalid() {
            VEH_COUNT.store(0, Relaxed);
            let old = CRASH_LOG_HANDLE.swap(h.0 as isize, AcqRel);
            if old != 0 && !VEH_ACTIVE.load(Acquire) {
                unsafe {
                    let _ = CloseHandle(HANDLE(old as *mut core::ffi::c_void));
                }
            }
        }
    }
}

/// Registers the first-chance VEH crash logger and records the main thread ID.
pub fn init_crash_diagnostics() {
    unsafe {
        MAIN_TID.store(GetCurrentThreadId(), Relaxed);
    }
    open_crash_log();
    VEH_REGISTERED.get_or_init(|| unsafe {
        let _ = AddVectoredExceptionHandler(1, Some(veh_handler));
    });
}

/// Logs which threads stall: the UDP receiver, the renderer, the UI thread (via a
/// non-blocking WM_APP_PING heartbeat), or the whole process (this thread's own sleep overshooting).
///
/// Also frees a stuck `Present`. When a fullscreen video window goes back from being composed to
/// being scanned out directly (a popup over it has closed), Windows now and then stops taking its
/// pictures: every `Present` then waits out 1-3 s, until the windows on screen change again.
fn watchdog(shared: &Shared, hwnd: isize) {
    const LIMIT: u64 = 400_000;
    const PRESENT_LIMIT: u64 = 150_000;
    let mut in_episode = false;
    let mut episode_start = 0u64;
    let mut last_log = 0u64;
    let mut logs = 0u32;
    while !shared.quit.load(Relaxed) {
        let t0 = now_us();
        std::thread::sleep(Duration::from_millis(200));
        let t1 = now_us();
        if shared.quit.load(Relaxed) {
            break;
        }
        let overshoot = t1.saturating_sub(t0).saturating_sub(200_000);
        post(hwnd, WM_APP_PING, 0);
        let now = now_us();
        let age = |hb: u64| if hb == 0 { 0 } else { now.saturating_sub(hb) };
        let drawing = age(shared.drawing_since.load(Relaxed));
        if drawing > PRESENT_LIMIT {
            post(hwnd, WM_APP_VIDEO_STUCK, 0);
            if logs < 300 {
                logs += 1;
                log_crumb(&format!("present stuck for {} ms: re-placing the video window", drawing / 1000));
            }
        }
        let udp = age(crate::net::HB_UDP.load(Relaxed));
        let render = age(shared.hb_render.load(Relaxed));
        let ui = age(shared.hb_ui.load(Relaxed));
        let bad = overshoot > LIMIT || udp > LIMIT || render > LIMIT || ui > LIMIT;
        let line = |tag: &str| {
            format!(
                "watchdog {tag}: udp-rx idle {} ms, render idle {} ms, ui idle {} ms, watchdog oversleep {} ms",
                udp / 1000, render / 1000, ui / 1000, overshoot / 1000
            )
        };
        if bad && logs < 300 {
            if !in_episode {
                in_episode = true;
                episode_start = now;
                last_log = now;
                logs += 1;
                log_crumb(&line("STALL"));
            } else if now.saturating_sub(last_log) >= 1_000_000 {
                last_log = now;
                logs += 1;
                log_crumb(&line("still"));
            }
        } else if !bad && in_episode {
            in_episode = false;
            logs += 1;
            log_crumb(&format!("watchdog recovered after {} ms", now.saturating_sub(episode_start) / 1000));
        }
    }
}

// ---- lightweight startup & panic breadcrumb log (%APPDATA%\uulan\client.log) ----

struct LogState {
    start: Instant,
    file: Option<File>,
}

static CLIENT_LOG: OnceLock<Mutex<LogState>> = OnceLock::new();
static PANIC_HOOK_SET: OnceLock<()> = OnceLock::new();
static MF_INIT_LOCK: Mutex<()> = Mutex::new(());

fn log_path() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join("uulan").join("client.log"))
}

/// Opens client.log and crash.log for a session under the log lock so simultaneous session
/// starts never race to truncate each other's logs. Returns the count of already-running sessions.
fn log_session_open() -> u32 {
    VEH_REGISTERED.get_or_init(|| unsafe {
        let _ = AddVectoredExceptionHandler(1, Some(veh_handler));
    });
    PANIC_HOOK_SET.get_or_init(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            log_crumb(&format!("PANIC: {info}"));
            prev(info);
        }));
    });
    let state = CLIENT_LOG.get_or_init(|| Mutex::new(LogState { start: Instant::now(), file: None }));
    let mut g = state.lock().unwrap_or_else(|e| e.into_inner());
    let others = OPEN_SESSIONS.fetch_add(1, Relaxed);
    if others > 0 && g.file.is_some() {
        return others;
    }
    if others == 0 || CRASH_LOG_HANDLE.load(Acquire) == 0 {
        open_crash_log();
    }
    g.start = Instant::now();
    g.file = log_path().and_then(|p| {
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        OpenOptions::new().create(true).write(true).truncate(true).open(p).ok()
    });
    others
}

pub(crate) fn log_crumb(msg: &str) {
    let Some(state) = CLIENT_LOG.get() else { return };
    if let Ok(mut g) = state.lock() {
        let ms = g.start.elapsed().as_millis();
        if let Some(f) = g.file.as_mut() {
            let _ = writeln!(f, "[{ms:6}ms] {msg}");
            let _ = f.flush();
        }
    }
}

// ---- RAII guards for COM / Media Foundation / timer period ----

pub(crate) struct ComGuard {
    uninit: bool,
}

impl ComGuard {
    pub(crate) fn init() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        ComGuard { uninit: hr.is_ok() }
    }

    /// Single-threaded apartment (shell dialogs); a no-op on a thread that already chose one.
    pub(crate) fn init_sta() -> Self {
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        ComGuard { uninit: hr.is_ok() }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.uninit {
            unsafe { CoUninitialize() };
        }
    }
}

pub(crate) struct MfGuard;

impl MfGuard {
    pub(crate) fn startup() -> Result<Self> {
        let _lock = MF_INIT_LOCK.lock().unwrap();
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET)? };
        Ok(MfGuard)
    }
}

impl Drop for MfGuard {
    fn drop(&mut self) {
        let _lock = MF_INIT_LOCK.lock().unwrap();
        unsafe {
            let _ = MFShutdown();
        }
    }
}

struct TimerPeriodGuard;

impl TimerPeriodGuard {
    fn new() -> Self {
        unsafe {
            timeBeginPeriod(1);
        }
        TimerPeriodGuard
    }
}

impl Drop for TimerPeriodGuard {
    fn drop(&mut self) {
        unsafe {
            timeEndPeriod(1);
        }
    }
}

struct NotifyOnDrop<'a>(&'a SessionCtl);

impl Drop for NotifyOnDrop<'_> {
    fn drop(&mut self) {
        self.0.notify();
    }
}

pub const WM_APP_EVENTS: u32 = WM_APP + 1;
pub const WM_APP_FATAL: u32 = WM_APP + 2;
pub const WM_APP_HOTKEY: u32 = WM_APP + 3;
pub const WM_APP_CONNECTED: u32 = WM_APP + 4;
pub const WM_APP_MENU: u32 = WM_APP + 5;
pub const WM_APP_PING: u32 = WM_APP + 6;
pub const WM_APP_FILES: u32 = WM_APP + 7;
pub const WM_APP_FILE_EVENTS: u32 = WM_APP + 8;
/// The paste key was pressed with files on the clipboard (copy-paste to the host).
pub const WM_APP_PASTE: u32 = WM_APP + 9;
/// Something to tell about files copied on the host and pasted here (clipfiles::take_notices).
pub const WM_APP_CLIP_NOTICE: u32 = WM_APP + 10;
/// The 4:4:4 stream can't be decoded or shown here: reconnect in 4:2:0.
pub const WM_APP_NO_444: u32 = WM_APP + 11;
/// Stream dimensions changed mid-session via T_STREAM_SIZE: sync Ui.video and cursor scale.
pub const WM_APP_STREAM_SIZE: u32 = WM_APP + 12;
/// A picture copied on the host was fetched: onto this PC's clipboard.
pub const WM_APP_CLIP_IMAGE: u32 = WM_APP + 13;
/// Windows has stopped taking the video window's pictures: `Ui::free_video`.
pub const WM_APP_VIDEO_STUCK: u32 = WM_APP + 14;
/// A key was pressed in a second screen that doesn't take this PC's: `Ui::hands_off`.
pub const WM_APP_HANDS_OFF: u32 = WM_APP + 15;

/// A connection's video, handed to the render thread.
pub struct Stream {
    pub frames: Receiver<Frame>,
    pub video: (u32, u32),
    pub hevc: bool,
    /// Region updates: the pictures are composed on a canvas (regions.rs).
    pub regions: bool,
    /// Region updates: the canvas has full chroma.
    pub chroma_444: bool,
    pub dual_atlas: bool,
    pub fps: u32,
    pub stats: Arc<Stats>,
    pub input: Arc<InputSender>,
}

/// State shared between the UI thread and the worker threads.
pub struct Shared {
    client_size: AtomicU64,
    pub resized: AtomicBool,
    /// Size of the stream being decoded (w << 32 | h); changes when the host re-sizes it.
    pub stream_size: AtomicU64,
    pub quit: AtomicBool,
    pub vsync: AtomicBool,
    pub fatal: Mutex<Option<String>>,
    /// (connection generation, event)
    pub events: Mutex<VecDeque<(u32, crate::net::Event)>>,
    pub decoder_name: Mutex<String>,
    pub tearing: AtomicBool,
    /// Audio of the current connection, if it has any.
    pub audio: Mutex<Option<Arc<AudioQueue>>>,
    /// Result of a (re)connect attempt: (generation, client or error).
    pub connected: Mutex<Option<(u32, Result<Client, String>)>>,
    /// Result of opening the file connection: (generation, link or error).
    pub files_link: Mutex<Option<(u32, Result<crate::files::FileLink, String>)>>,
    pub file_events: Mutex<VecDeque<crate::files::FileEvent>>,
    /// now_us() when the render thread began to draw and present a picture; 0 between pictures.
    drawing_since: AtomicU64,
    /// now_us() at the top of the last render loop iteration (stall watchdog).
    pub hb_render: AtomicU64,
    /// now_us() when wndproc last processed WM_APP_PING (non-blocking UI liveness).
    pub hb_ui: AtomicU64,
}

impl Shared {
    pub fn set_size(&self, w: u32, h: u32) {
        self.client_size.store(((w as u64) << 32) | h as u64, Relaxed);
        self.resized.store(true, Relaxed);
    }
    pub fn size(&self) -> (u32, u32) {
        let v = self.client_size.load(Relaxed);
        ((v >> 32) as u32, v as u32)
    }
    /// `Renderer::draw`, with the watchdog looking out for a stuck `Present`.
    fn watched_draw(&self, renderer: &mut renderer::Renderer, d: &decoder::Decoded, video: (u32, u32)) -> Result<()> {
        self.drawing_since.store(now_us(), Relaxed);
        let drawn = renderer.draw(d, video);
        self.drawing_since.store(0, Relaxed);
        drawn
    }
}

pub fn error_box(msg: &str) {
    unsafe {
        MessageBoxW(None, &HSTRING::from(msg), &HSTRING::from("uulan"), MB_ICONERROR | MB_OK);
    }
}

/// Command-line mode in a GUI-subsystem exe: print to the console we were started from.
pub fn attach_console() {
    use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

pub fn post(hwnd: isize, msg: u32, wparam: usize) {
    unsafe {
        let _ = PostMessageW(HWND(hwnd as *mut _), msg, WPARAM(wparam), LPARAM(0));
    }
}

/// Connects. Without a 4:4:4 decoder only region updates bring 4:4:4: once more in 4:2:0 where the
/// host granted it without them (a Windows host, a Mac host without region updates).
pub(super) fn connect(addr: &str, port: u16, params: &crate::net::Params) -> Result<Client> {
    let client = crate::net::connect(addr, port, params)?;
    if !client.info.chroma_444 || client.info.regions || decoder::hevc_444_available() {
        return Ok(client);
    }
    log_crumb("4:4:4 granted without region updates, this GPU can't decode it: again in 4:2:0");
    client.closer.coming_back();
    crate::net::connect(addr, port, &crate::net::Params { chroma_444: false, ..params.clone() })
}

/// Connects, then runs the viewer window until the user disconnects.
pub fn run_session(mut req: SessionRequest, ctl: SessionCtl) -> SessionEnd {
    struct Open;
    impl Drop for Open {
        fn drop(&mut self) {
            OPEN_SESSIONS.fetch_sub(1, Relaxed);
        }
    }
    let others = log_session_open();
    let _open = Open;
    if others > 0 {
        log_crumb(&format!("another session starts ({} running): {}:{}", others, req.addr, req.port));
    }
    let _notify = NotifyOnDrop(&ctl);
    let mut end = SessionEnd {
        settings: req.settings.clone(),
        display_id: req.display_id,
        host_name: None,
        host_id: None,
        displays: Vec::new(),
        host_os: None,
        error: None,
    };
    req.resolve_native();
    if req.screen.is_none() {
        req.screen = window::session_screen(&req);
    }
    // (Region updates need no 4:4:4 decoder.)
    let can_444 = req.regions() || decoder::hevc_444_available();
    let params = if req.settings.chroma_444 && !can_444 {
        let mut r = req.clone();
        r.settings.chroma_444 = false;
        log_crumb(&format!("4:4:4 not requested on connect: this GPU can't ({})", d3d11va::describe_444()));
        r.params(false)
    } else {
        req.params(false)
    };
    log_crumb(&format!("connect_start {}:{} screen {:?}", req.addr, req.port, req.screen));
    let client = match connect(&req.addr, req.port, &params) {
        Ok(c) => c,
        Err(e) => {
            let msg = format!("{e:#}");
            log_crumb(&format!("connect_err {msg}"));
            end.error = Some(msg);
            return end;
        }
    };
    log_crumb(&format!(
        "connect_ok {}x{}@{} {} kbps hevc={} telem={}",
        client.info.width, client.info.height, client.info.fps, client.info.bitrate_kbps, client.info.hevc, client.info.telemetry
    ));
    end.host_name = Some(client.info.host_name.clone());
    end.host_id = Some(client.info.host_id.clone());
    end.displays = client.info.displays.clone();
    end.host_os = Some(client.info.host_os);
    end.display_id = client.info.display_id;
    match session(req, ctl.clone(), client) {
        Ok(out) => {
            end.settings = out.settings;
            end.display_id = out.display_id;
            if let Some(err) = &out.error {
                log_crumb(&format!("session_end error={err}"));
            } else {
                log_crumb("session_end ok");
            }
            end.error = out.error;
        }
        Err(e) => {
            let msg = in_words(&e, "打开远程窗口时");
            log_crumb(&format!("session_err {e:#}"));
            end.error = Some(msg);
        }
    }
    end
}

/// A viewer-side failure for the user: as is when it already explains itself (in Chinese), else
/// the technical text inside a sentence saying where it broke and what to do.
fn in_words(e: &anyhow::Error, when: &str) -> String {
    let msg = format!("{e:#}");
    if !e.to_string().is_ascii() {
        return msg;
    }
    format!("{when}出错了（{msg}）。可以再连一次；一直这样的话，在「关于 › 导出日志」后把日志发给开发者")
}

/// The video decoder couldn't be opened.
fn decoder_error(e: anyhow::Error, hevc: bool) -> anyhow::Error {
    if !e.to_string().is_ascii() {
        return e; // already says why (no HEVC decoder or extension)
    }
    let (codec, other) = if hevc { ("HEVC", "H.264") } else { ("H.264", "HEVC") };
    e.context(format!(
        "这台电脑打不开 {codec} 硬件解码，没法显示画面：显卡驱动没装好，或显卡不支持（没有显卡的电脑、虚拟机）。\
         更新显卡驱动，或在连接设置里把编码换成 {other} 试试"
    ))
}

fn session(req: SessionRequest, ctl: SessionCtl, client: Client) -> Result<window::Outcome> {
    let _session_tid = TidGuard::register(&SESSION_TIDS, unsafe { GetCurrentThreadId() });
    let _timer = TimerPeriodGuard::new();
    let shared = Arc::new(Shared {
        client_size: AtomicU64::new(0),
        resized: AtomicBool::new(false),
        stream_size: AtomicU64::new(0),
        quit: AtomicBool::new(false),
        vsync: AtomicBool::new(req.settings.vsync),
        fatal: Mutex::new(None),
        events: Mutex::new(VecDeque::new()),
        decoder_name: Mutex::new(String::new()),
        tearing: AtomicBool::new(false),
        audio: Mutex::new(None),
        connected: Mutex::new(None),
        files_link: Mutex::new(None),
        file_events: Mutex::new(VecDeque::new()),
        drawing_since: AtomicU64::new(0),
        hb_render: AtomicU64::new(0),
        hb_ui: AtomicU64::new(0),
    });
    let (stream_tx, stream_rx) = channel::<Stream>();
    log_crumb("window_create_start");
    let ui = window::create(window::Config { req, ctl: ctl.clone(), shared: shared.clone(), streams: stream_tx }, client)?;
    log_crumb("window_create_ok");

    // Create the D3D11 device and DXGI swap chain on the HWND owner thread BEFORE showing the
    // window, installing WH_KEYBOARD_LL, or minimizing eframe's OpenGL launcher window.
    log_crumb("renderer_new_start");
    let renderer = renderer::Renderer::new(ui.video_hwnd(), shared.size(), shared.vsync.load(Relaxed))
        .context("这台电脑没法用 Direct3D 11 显示画面：显卡驱动没装好，或是在远程桌面 / 虚拟机里")?;
    shared.tearing.store(renderer.tearing(), Relaxed);
    log_crumb("renderer_new_ok");

    // Safe to minimize the eframe/OpenGL launcher now that D3D11/DXGI swapchain init completed.
    ctl.connected.store(true, Relaxed);
    ctl.notify();

    ui.show_and_hook()?;
    let hwnd = ui.hwnd_raw();

    let render = {
        let shared = shared.clone();
        std::thread::Builder::new().name("render".into()).spawn(move || {
            if let Err(e) = render_thread(renderer, &shared, stream_rx, hwnd) {
                log_crumb(&format!("render_fatal {e:#}"));
                let msg = in_words(&e, "显示画面时");
                if !shared.quit.load(Relaxed) {
                    *shared.fatal.lock().unwrap() = Some(msg);
                    post(hwnd, WM_APP_FATAL, 0);
                }
            }
        })?
    };
    let audio = {
        let shared = shared.clone();
        std::thread::Builder::new().name("audio".into()).spawn(move || audio::run(&shared))?
    };
    let watchdog_h = {
        let shared = shared.clone();
        std::thread::Builder::new().name("watchdog".into()).spawn(move || watchdog(&shared, hwnd)).ok()
    };

    let out = ui.message_loop();
    shared.quit.store(true, Relaxed);
    if let Some(h) = watchdog_h {
        let _ = h.join();
    }
    let _ = render.join();
    let _ = audio.join();
    Ok(out)
}

#[derive(Clone, Copy)]
struct FrameTiming {
    id: u32,
    capture_us: Option<u64>,
}

struct Current {
    s: Stream,
    decoder: decoder::Decoder,
    /// Region updates: the canvas and the atlas decoders.
    canvas: Option<(regions::Canvas, regions::Regions)>,
    last_id: Option<u32>,
    errors: u32,
    /// Dropped a backlog or hit a decode error: wait for the next keyframe.
    skip_until_key: bool,
    /// Maps MFT input sample_time (`frame_id * 10_000`) -> FrameTiming for output correlation.
    pending: VecDeque<(i64, FrameTiming)>,
}

impl Current {
    fn flush_decoder(&mut self) {
        if let Some((canvas, r)) = &mut self.canvas {
            canvas.invalidate();
            r.invalidate();
        }
        self.decoder.flush();
        self.pending.clear();
        self.last_id = None;
    }

    fn match_output(&mut self, sample_time: Option<i64>, fallback: FrameTiming) -> FrameTiming {
        if let Some(ts) = sample_time {
            while let Some(&(pts, _)) = self.pending.front() {
                if pts < ts {
                    self.pending.pop_front();
                } else if pts == ts {
                    return self.pending.pop_front().unwrap().1;
                } else {
                    break;
                }
            }
        }
        self.pending.pop_front().map(|(_, t)| t).unwrap_or(fallback)
    }
}

/// The stream's decoder at `w`×`h`; for region updates one that gives each frame's picture at once,
/// and the canvas they are composed on.
fn open_decoder(
    renderer: &renderer::Renderer,
    s: &Stream,
    (w, h): (u32, u32),
) -> Result<(decoder::Decoder, Option<(regions::Canvas, regions::Regions)>)> {
    if !s.regions {
        return Ok((decoder::Decoder::new(&renderer.device, s.hevc, w, h, s.fps)?, None));
    }
    let d = decoder::Decoder::prompt(&renderer.device, s.hevc, w, h, s.fps)
        .context("无法初始化局部更新所需的逐帧即时解码器")?;
    let canvas = regions::Canvas::new(&renderer.device, s.chroma_444)?;
    let r = regions::Regions::new(&renderer.device, s.hevc, (w, h), s.fps)?;
    Ok((d, Some((canvas, r))))
}

fn render_thread(renderer: renderer::Renderer, shared: &Shared, streams: Receiver<Stream>, hwnd: isize) -> Result<()> {
    let _render_tid = TidGuard::register(&RENDER_TIDS, unsafe { GetCurrentThreadId() });
    // Declare COM/MF guards first so `last`, `cur`, and `renderer` drop BEFORE MFShutdown/CoUninitialize
    // on both normal exit and early `?` error returns.
    let _com = ComGuard::init();
    let _mf = MfGuard::startup()
        .context("这台电脑的 Windows 缺少媒体功能（N / KN 版系统），装上「媒体功能包」才能显示画面")?;
    let mut renderer = renderer;
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }

    let mut cur: Option<Current> = None;
    // Last picture and its size, redrawn on resize and kept on screen while reconnecting.
    let mut last: Option<(decoder::Decoded, (u32, u32))> = None;
    let mut batch: Vec<Frame> = Vec::with_capacity(8);
    let mut first_decode_logged = false;
    let mut first_present_logged = false;

    while !shared.quit.load(Relaxed) {
        shared.hb_render.store(now_us(), Relaxed);
        // A newer connection replaces the current stream (and its decoder).
        while let Ok(s) = streams.try_recv() {
            drop(cur.take());
            renderer.invalidate_inputs();
            log_crumb(&format!("decoder_new_start {}x{}@{} hevc={} regions={}", s.video.0, s.video.1, s.fps, s.hevc, s.regions));
            let (decoder, canvas) = open_decoder(&renderer, &s, s.video).map_err(|e| decoder_error(e, s.hevc))?;
            log_crumb(&format!("decoder_new_ok {}", decoder.name));
            *shared.decoder_name.lock().unwrap() = decoder.name.to_string();
            s.stats.flag_vsync.store(shared.vsync.load(Relaxed), Relaxed);
            s.stats.flag_tearing.store(renderer.tearing(), Relaxed);
            // Release UdpRx to send U_HELLO only now that both renderer and decoder are ready.
            s.stats.video_ready.store(true, Relaxed);
            shared.stream_size.store((s.video.0 as u64) << 32 | s.video.1 as u64, Relaxed);
            first_decode_logged = false;
            first_present_logged = false;
            cur = Some(Current {
                s,
                decoder,
                canvas,
                last_id: None,
                errors: 0,
                skip_until_key: false,
                pending: VecDeque::with_capacity(16),
            });
        }
        renderer.vsync = shared.vsync.load(Relaxed);

        let mut newest: Option<(decoder::Decoded, FrameTiming)> = None;
        let mut video = (0, 0);
        if let Some(c) = cur.as_mut() {
            c.s.stats.flag_vsync.store(renderer.vsync, Relaxed);
            c.s.stats.flag_tearing.store(renderer.tearing(), Relaxed);

            match c.s.frames.recv_timeout(Duration::from_millis(8)) {
                Ok(f) => batch.push(f),
                Err(RecvTimeoutError::Timeout) => {
                    if c.skip_until_key {
                        c.s.input.request_keyframe_throttled();
                    }
                }
                Err(RecvTimeoutError::Disconnected) => {
                    cur = None; // connection closed; keep showing the last picture
                    continue;
                }
            }
            // If we fell behind, drain queued frames to decide whether to catch up or drop.
            while let Ok(f) = c.s.frames.try_recv() {
                batch.push(f);
            }
            video = c.s.video;
            if !batch.is_empty() {
                let target_fps = c.s.stats.target_fps.load(Relaxed).max(1) as u64;
                let frame_interval_us = 1_000_000 / target_fps;
                let backlog_limit_us = (2 * frame_interval_us).max(35_000);
                let now = now_us();
                let oldest_age = now.saturating_sub(batch[0].assembled_us);
                let q_len = if c.canvas.is_some() && oldest_age <= frame_interval_us { 1 } else { batch.len() as u32 };
                c.s.stats.record_decode_queue_len(q_len);

                if c.skip_until_key {
                    if let Some(k) = batch.iter().rposition(|f| f.key) {
                        let behind = batch.len() - 1 - k;
                        let key_age = now.saturating_sub(batch[k].assembled_us);
                        if c.canvas.is_none() && behind > 3 && (key_age > backlog_limit_us || batch.len() - k > 6) {
                            c.s.stats.record_drop_decode(batch.len() as u64);
                            batch.clear();
                            c.s.input.request_keyframe_throttled();
                        } else {
                            if k > 0 {
                                c.s.stats.record_drop_decode(k as u64);
                                batch.drain(..k);
                            }
                            c.skip_until_key = false;
                        }
                    } else {
                        c.s.stats.record_drop_decode(batch.len() as u64);
                        batch.clear();
                        // Already waiting for keyframe: do not re-flush, only retry throttled request.
                        c.s.input.request_keyframe_throttled();
                    }
                } else if c.canvas.is_some() && batch.iter().filter(|f| !f.region || uulan_core::regions::masked(&f.data)).count() <= 6 {
                    // Region updates are small and composed on one canvas, shown once at the end of
                    // the batch: a repaired loss lets go of many at once, and they are decoded
                    // sooner than a new keyframe comes. (Whole pictures are not: below.)
                    if let Some(k) = batch.iter().rposition(|f| f.key) {
                        if k > 0 {
                            if oldest_age > backlog_limit_us {
                                c.s.stats.record_drop_decode(k as u64);
                            }
                            batch.drain(..k);
                            c.flush_decoder();
                        }
                    } else if oldest_age > 200_000 && batch.len() > 32 {
                        c.s.stats.record_drop_decode(batch.len() as u64);
                        batch.clear();
                        c.flush_decoder();
                        c.skip_until_key = true;
                        c.s.input.request_keyframe_throttled();
                    }
                } else if oldest_age > backlog_limit_us || batch.len() > 6 {
                    if let Some(k) = batch.iter().rposition(|f| f.key) {
                        let behind = batch.len() - 1 - k;
                        if k == 0 && behind > 3 && (oldest_age > backlog_limit_us || batch.len() > 6) {
                            c.s.stats.record_drop_decode(batch.len() as u64);
                            batch.clear();
                            c.flush_decoder();
                            c.skip_until_key = true;
                            c.s.input.request_keyframe_throttled();
                        } else if k > 0 {
                            c.s.stats.record_drop_decode(k as u64);
                            batch.drain(..k);
                            c.flush_decoder();
                        }
                    } else {
                        c.s.stats.record_drop_decode(batch.len() as u64);
                        batch.clear();
                        c.flush_decoder();
                        c.skip_until_key = true;
                        c.s.input.request_keyframe_throttled();
                    }
                }
            }
            for f in batch.drain(..) {
                // The host re-sized the stream: frames from `first` on come from a new encoder at the new
                // size. Switch decoders on its first keyframe; drop anything newer until then.
                let ps = c.s.stats.pending_size.load(Relaxed);
                if ps != 0 && (f.id.wrapping_sub(ps as u32) as i32) >= 0 {
                    if !f.key {
                        c.s.stats.record_drop_decode(1);
                        c.s.input.request_keyframe_throttled();
                        continue;
                    }
                    let (w, h) = ((ps >> 48) as u32, ((ps >> 32) & 0xFFFF) as u32);
                    log_crumb(&format!("stream_resize {}x{} -> {}x{} at frame {}", c.s.video.0, c.s.video.1, w, h, f.id));
                    let (d, canvas) = open_decoder(&renderer, &c.s, (w, h))?;
                    *shared.decoder_name.lock().unwrap() = d.name.to_string();
                    c.decoder = d;
                    c.canvas = canvas;
                    c.s.video = (w, h);
                    video = (w, h);
                    shared.stream_size.store((w as u64) << 32 | h as u64, Relaxed);
                    post(hwnd, WM_APP_STREAM_SIZE, 0);
                    newest = None;
                    renderer.invalidate_inputs();
                    c.pending.clear();
                    c.last_id = None;
                    c.skip_until_key = false;
                    let _ = c.s.stats.pending_size.compare_exchange(ps, 0, Relaxed, Relaxed);
                }
                if c.skip_until_key {
                    if !f.key {
                        c.s.stats.record_drop_decode(1);
                        continue;
                    }
                    c.skip_until_key = false;
                }
                if f.key && c.last_id.is_some_and(|l| f.id != l.wrapping_add(1)) {
                    c.flush_decoder();
                }
                c.last_id = Some(f.id);
                let decode_start = now_us();
                c.s.stats.record_queue_wait(decode_start.saturating_sub(f.assembled_us));
                let timing = FrameTiming { id: f.id, capture_us: f.capture_us };
                if let Some((canvas, r)) = &mut c.canvas {
                    // A region packet: composed on the canvas, nothing comes out of the decoder later.
                    let result = if f.region {
                        if !c.s.dual_atlas && f.data.starts_with(b"UHR3") {
                            Err(anyhow::anyhow!("unnegotiated dual atlas update"))
                        } else {
                            r.apply(canvas, &mut c.decoder, &f.data, f.id)
                        }
                    } else {
                        if f.key {
                            r.invalidate();
                        }
                        c.decoder.picture(&f.data, f.id).and_then(|d| canvas.video(&d, video, f.id))
                    };
                    match result {
                        Ok(d) => {
                            if !r.take_cold_start() && !c.decoder.stream_changed {
                                c.s.stats.record_decode(now_us().saturating_sub(decode_start));
                            }
                            if !first_decode_logged {
                                first_decode_logged = true;
                                log_crumb(&format!("first_decode frame_id={}", f.id));
                            }
                            newest = Some((d, timing));
                            c.errors = 0;
                        }
                        Err(e) => {
                            c.errors += 1;
                            log_crumb(&format!("region frame {} (region={} key={}) rejected: {e:#}", f.id, f.region, f.key));
                            c.flush_decoder();
                            c.skip_until_key = true;
                            newest = None;
                            if c.s.chroma_444 && c.errors == 3 {
                                log_crumb("4:4:4 canvas keeps failing: reconnecting in 4:2:0");
                                post(hwnd, WM_APP_NO_444, 0);
                            }
                            c.s.input.request_keyframe_throttled();
                            if c.errors > 30 {
                                return Err(e.context("decoder keeps failing"));
                            }
                        }
                    }
                    continue;
                }
                let sample_time = (f.id as i64) * 10_000;
                c.pending.push_back((sample_time, timing));
                while c.pending.len() > 32 {
                    c.pending.pop_front();
                }
                let decoded = c.decoder.decode(&f.data, f.id);
                let took = now_us().saturating_sub(decode_start);
                if took > 50_000 {
                    log_crumb(&format!("slow decode: frame {} key={} {} bytes took {} ms", f.id, f.key, f.data.len(), took / 1000));
                }
                match decoded {
                    Ok(Some(d)) => {
                        let decode_end = now_us();
                        let out_timing = c.match_output(d.sample_time, timing);
                        c.s.stats.record_mft_queued(f.id.saturating_sub(out_timing.id));
                        c.s.stats.record_decode(decode_end.saturating_sub(decode_start));
                        if !first_decode_logged {
                            first_decode_logged = true;
                            log_crumb(&format!("first_decode frame_id={}", out_timing.id));
                        }
                        newest = Some((d, out_timing));
                        c.errors = 0;
                    }
                    Ok(None) => {
                        let decode_end = now_us();
                        c.s.stats.record_decode(decode_end.saturating_sub(decode_start));
                    }
                    Err(e) => {
                        c.errors += 1;
                        eprintln!("decode error: {e:#}");
                        log_crumb(&format!("decode error (frame {} key={}): {e:#}", f.id, f.key));
                        c.flush_decoder();
                        c.skip_until_key = true;
                        // A 4:4:4 stream that keeps failing (no decoder for its size, or the video
                        // processor can't take AYUV): ask the window to reconnect in 4:2:0.
                        if c.decoder.is_444() && c.errors == 3 {
                            log_crumb("4:4:4 stream keeps failing: reconnecting in 4:2:0");
                            post(hwnd, WM_APP_NO_444, 0);
                        }
                        c.s.input.request_keyframe_throttled();
                        if c.errors > 30 {
                            return Err(e.context("decoder keeps failing"));
                        }
                    }
                }
            }
            if c.decoder.stream_changed {
                c.decoder.stream_changed = false;
                *shared.decoder_name.lock().unwrap() = c.decoder.name.to_string();
                renderer.invalidate_inputs();
            }
        } else {
            std::thread::sleep(Duration::from_millis(8));
        }

        let mut redraw = false;
        if shared.resized.swap(false, Relaxed) {
            renderer.resize(shared.size())?;
            redraw = true;
        }
        if let Some((d, out_timing)) = newest {
            let draw_start = now_us();
            if let Err(e) = shared.watched_draw(&mut renderer, &d, video) {
                // AYUV (or BGRA) pictures the video processor won't take: drop this stream and let
                // the window reconnect in 4:2:0 instead of closing.
                if !cur.as_ref().is_some_and(|c| c.decoder.is_444() || c.canvas.is_some() && c.s.chroma_444) {
                    return Err(e);
                }
                log_crumb(&format!("4:4:4 picture can't be shown ({e:#}): reconnecting in 4:2:0"));
                post(hwnd, WM_APP_NO_444, 0);
                cur = None;
                renderer.invalidate_inputs();
                continue;
            }
            let draw_end = now_us();
            if draw_end.saturating_sub(draw_start) > 50_000 {
                log_crumb(&format!("slow present: {} ms", (draw_end - draw_start) / 1000));
            }
            if !first_present_logged {
                first_present_logged = true;
                log_crumb(&format!("first_present frame_id={}", out_timing.id));
            }
            if let Some(cur) = cur.as_ref() {
                cur.s.stats.record_present(draw_end.saturating_sub(draw_start));
                if let Some(cap) = out_timing.capture_us {
                    cur.s.stats.record_end_to_end(draw_end.saturating_sub(cap));
                }
                cur.s.stats.record_rendered();
            }
            last = Some((d, video));
        } else if redraw {
            if let Some((d, v)) = last.as_ref() {
                shared.watched_draw(&mut renderer, d, *v)?;
            }
        }
    }
    Ok(())
}
