//! Viewer window: input capture, local (Mac-shaped) cursor, self-drawn title bar, what lies on the
//! picture in fullscreen, menus,
//! game mode (locked relative mouse), clipboard sync, and the connection itself,
//! which is replaced in place when a stream setting changes.

#[path = "chrome.rs"]
mod chrome;
#[path = "overlay.rs"]
mod overlay;
#[path = "place.rs"]
mod place;
#[path = "screen_card.rs"]
mod screen_card;
#[path = "xfer.rs"]
mod xfer;

const WM_MOUSELEAVE: u32 = 0x02A3;

use super::cursor::{Cursors, Shape};
use chrome::{Btn, TITLE_H};
use super::renderer::fit;
use super::{
    clipboard, post, shell, CbGuard, Shared, Stream, WM_APP_CONNECTED, WM_APP_EVENTS, WM_APP_FATAL,
    WM_APP_CLIP_NOTICE, WM_APP_FILES, WM_APP_FILE_EVENTS, WM_APP_NO_444, WM_APP_HOTKEY, WM_APP_MENU, WM_APP_PASTE, WM_APP_PING,
    WM_APP_CLIP_IMAGE, WM_APP_HANDS_OFF, WM_APP_STREAM_SIZE, WM_APP_VIDEO_STUCK,
};
use crate::files::{Dir, FileEvent, FileLink, PasteStart, Purpose};
use std::path::PathBuf;
use crate::config::Settings;
use crate::net::{Client, Closer, Event, InputSender, SessionInfo, Stats};
use crate::session::{bye_message, SessionCtl, SessionRequest};
use uulan_core::keymap::KeyMap;
use uulan_core::proto::ScrollKind;
use uulan_core::overlay::StatsView;
use uulan_core::session_ui::{self, Action, Cmd, Entry, Icon, MenuKind, Tool, Viewer};
use anyhow::{anyhow, Result};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering::Relaxed};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows::core::{w, HSTRING};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, GetDpiForWindow, GetSystemMetricsForDpi, SetProcessDpiAwarenessContext,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Input::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// The monitor the session window will open on: Hello's screen trailer (net::Params::screen).
pub(super) fn session_screen(req: &SessionRequest) -> Option<(u16, u16, u16)> {
    place::screen(&req.settings.window_places, place::Memory::new(req).host())
}

pub struct Config {
    pub req: SessionRequest,
    pub ctl: SessionCtl,
    pub shared: Arc<Shared>,
    pub streams: Sender<Stream>,
}

pub struct Outcome {
    pub settings: Settings,
    pub display_id: u32,
    pub error: Option<String>,
}

// Set-1 scancodes used locally.
const SC_LCTRL: u16 = 0x1D;
const SC_RCTRL: u16 = 0xE01D;
const SC_LALT: u16 = 0x38;
const SC_RALT: u16 = 0xE038;
const SC_LSHIFT: u16 = 0x2A;
const SC_RSHIFT: u16 = 0x36;
const SC_F: u16 = 0x21;
const SC_S: u16 = 0x1F;
const SC_Q: u16 = 0x10;
const SC_M: u16 = 0x32;
const SC_G: u16 = 0x22;
const SC_T: u16 = 0x14;
const SC_O: u16 = 0x18;
const SC_D: u16 = 0x20;

fn scancode_hotkey(sc: u16) -> Option<Action> {
    let letter = match sc {
        SC_F => 'F',
        SC_G => 'G',
        SC_O => 'O',
        SC_D => 'D',
        SC_T => 'T',
        SC_S => 'S',
        SC_M => 'M',
        SC_Q => 'Q',
        _ => return None,
    };
    session_ui::hotkey(letter)
}

const VIEW_CLASS: windows::core::PCWSTR = w!("uulan.view");
const VIDEO_CLASS: windows::core::PCWSTR = w!("uulan.video");
const BAR_CLASS: windows::core::PCWSTR = w!("uulan.bar");
const EDGE_CLASS: windows::core::PCWSTR = w!("uulan.edge");
const TIMER_CLIP_RETRY: usize = 4;
/// `free_video` is over: the video window gets its size back.
const TIMER_VIDEO_FREED: usize = 5;

enum FileJob {
    Send(Vec<PathBuf>),
    /// Copied here, pasted in the session (the clipboard's sequence number tells copies apart).
    Paste(Vec<PathBuf>, u64),
    /// Copied here on a bidirectional session: announce to the host once FileLink is ready.
    Announce(crate::files::ClipFiles),
    /// Copied on the host: offered on this PC's clipboard.
    Offer(crate::files::ClipFiles),
    /// A picture copied on the host (its clip, host_clip_gen): fetched and put on the clipboard.
    Image(u32, u64),
    Pull,
    /// 从对方下载…: the window that browses the host's files.
    Browse,
}

struct Conn {
    gen: u32,
    info: SessionInfo,
    input: Arc<InputSender>,
    stats: Arc<Stats>,
    closer: Closer,
}

struct Ui {
    /// Top-level window: our title bar on top, the video child below it.
    hwnd: HWND,
    /// Child window that holds the swap chain and takes the mouse.
    video_wnd: HWND,
    /// Notice toast (click-through).
    bar: HWND,
    /// Fullscreen floating button (opens the menu).
    edge: HWND,
    font: Cell<HFONT>,
    glyph_font: Cell<HFONT>,
    cap_font: Cell<HFONT>,
    /// Window is active (title text brightness).
    active: Cell<bool>,
    title_hover: Cell<Option<Btn>>,
    title_press: Cell<Option<Btn>>,
    /// The floating button's state and the statistics panel (overlay.rs).
    overlay: overlay::Overlay,
    /// DWM frame set to dark (None: not set yet).
    frame_dark: Cell<Option<bool>>,
    ctl: SessionCtl,
    last_privacy_rev: Cell<u64>,
    shared: Arc<Shared>,
    streams: Sender<Stream>,
    /// Current settings (changed from the menu).
    req: RefCell<SessionRequest>,
    /// The settings as last reported to the launcher (`report_settings`).
    reported: RefCell<Settings>,
    /// Last request that connected, to fall back to.
    good: RefCell<SessionRequest>,
    conn: RefCell<Option<Conn>>,
    gen: Cell<u32>,
    pending: Cell<bool>,
    again: Cell<bool>,
    reverting: Cell<bool>,
    lost: RefCell<Option<String>>,
    last_auto: Cell<Option<Instant>>,
    bye: Cell<Option<u8>>,
    /// T_HOST_ERROR: the host is closing because of a problem on its side (retry?, words).
    host_error: RefCell<Option<(bool, String)>>,
    video: Cell<(u32, u32)>,
    buttons: Cell<u32>,
    last_mouse: Cell<Option<(u16, u16)>>,
    mods: Cell<u8>, // bit0 ctrl, bit1 alt, bit2 shift (physical, for local hotkeys)
    swallowed: RefCell<Vec<u16>>,
    saved: Cell<Option<(isize, WINDOWPLACEMENT)>>,
    cursors: RefCell<Cursors>,
    cursor_id: Cell<u32>,
    hook: Cell<HHOOK>,
    arrow: HCURSOR,
    game: Cell<bool>,
    /// The host's privacy screen: what was asked, what it said (re-applied after an in-place
    /// reconnect).
    privacy: Cell<crate::session::Privacy>,
    /// File connection of the current session (opened on first use), with its generation.
    files: RefCell<Option<(u32, FileLink)>>,
    /// What waits for the file connection to open.
    file_jobs: RefCell<Vec<FileJob>>,
    files_connecting: Cell<bool>,
    /// The transfer bar (file batches under way).
    xfer: xfer::Xfer,
    /// Window is minimized; the host has been told to slow down.
    minimized: Cell<bool>,
    menu_open: Cell<bool>,
    clip_seq: Cell<u32>,
    clip_listening: Cell<bool>,
    /// Files copied on this PC for a bidirectional session, served to the host via FileLink.
    local_shelf: Arc<crate::files::Shelf>,
    /// Clipboard sequence number of the last local file copy announced in the current session.
    announced_file_seq: Cell<Option<u32>>,
    latest_local_clip_id: Cell<u32>,
    /// What a local copy announces (crate::clip_watch).
    watch: RefCell<crate::clip_watch::ClipWatch>,
    /// 4:4:4 failed to decode or show on this PC: stream 4:2:0 for the rest of this window.
    no_444: Cell<bool>,
    /// Virtual file clipboard owner for files copied on the host.
    ole_clip: super::clipfiles::OleClip,
    clip_notices: Arc<Mutex<VecDeque<String>>>,
    /// Counts what the host copied: a picture still being fetched is dropped when it changes.
    host_clip_gen: Cell<u64>,
    /// A picture copied on the host, fetched: (host_clip_gen, PNG).
    host_image: Arc<Mutex<Option<(u64, Vec<u8>)>>>,
    bar_label: RefCell<String>,
    bar_size: Cell<(i32, i32)>,
    stats_short: RefCell<String>,
    notice: RefCell<Option<(String, Instant)>>,
    /// The session began (for the statistics panel).
    started: Instant,
    /// Where the window was when it closed (remembered per host in the settings).
    place: place::Memory,
    /// This window as the host's second screen.
    screen: screen_card::Screen,
}

thread_local! {
    static UI: RefCell<Option<Rc<Ui>>> = const { RefCell::new(None) };
}

fn ui() -> Option<Rc<Ui>> {
    UI.with(|u| u.borrow().clone())
}

pub struct Handle {
    hwnd: HWND,
    video_wnd: HWND,
    hinst: HINSTANCE,
    cleaned: bool,
    /// Shown maximized (it was when this host's last session closed).
    maximize: bool,
}

/// Outer size of a window that wasn't placed before, on a monitor with this work area and DPI:
/// the video at 1:1 under the title bar if it fits, else 90% of the work area.
fn default_size(video: (u32, u32), work: &RECT, dpi: u32) -> (i32, i32) {
    let (ww, wh) = ((work.right - work.left).max(0) as u32, (work.bottom - work.top).max(0) as u32);
    let th = (TITLE_H * dpi as f32 / 96.0).round() as u32;
    let max = ((ww as f32 * 0.9) as u32, ((wh as f32 * 0.9) as u32).saturating_sub(th));
    let (cw, ch) = if video.0 <= max.0 && video.1 <= max.1 {
        video
    } else {
        let r = fit(max, video);
        ((r.right - r.left) as u32, (r.bottom - r.top) as u32)
    };
    let mut rc = RECT { left: 0, top: 0, right: cw as i32, bottom: (ch + th) as i32 };
    unsafe {
        let _ = AdjustWindowRectExForDpi(&mut rc, WS_OVERLAPPEDWINDOW, false, WINDOW_EX_STYLE(0), dpi);
    }
    // No caption or top frame: the client starts at the window's top edge.
    (rc.right - rc.left, rc.bottom)
}

fn register_classes(hinst: HINSTANCE) -> bool {
    static DONE: OnceLock<bool> = OnceLock::new();
    *DONE.get_or_init(|| unsafe {
        let arrow = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
        let view = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst,
            hCursor: arrow,
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            lpszClassName: VIEW_CLASS,
            ..Default::default()
        };
        let video = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(video_proc),
            hInstance: hinst,
            hCursor: arrow,
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            lpszClassName: VIDEO_CLASS,
            ..Default::default()
        };
        let bar = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(bar_proc),
            hInstance: hinst,
            hCursor: arrow,
            lpszClassName: BAR_CLASS,
            ..Default::default()
        };
        let edge = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(edge_proc),
            hInstance: hinst,
            hCursor: arrow,
            lpszClassName: EDGE_CLASS,
            ..Default::default()
        };
        let card = WNDCLASSEXW { lpfnWndProc: Some(screen_card::proc), lpszClassName: screen_card::CLASS, ..edge };
        RegisterClassExW(&view) != 0
            && RegisterClassExW(&video) != 0
            && RegisterClassExW(&bar) != 0
            && RegisterClassExW(&edge) != 0
            && RegisterClassExW(&card) != 0
    })
}

fn make_font(scale: f32) -> HFONT {
    unsafe {
        CreateFontW(
            -(13.5 * scale) as i32,
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET.0 as u32,
            OUT_DEFAULT_PRECIS.0 as u32,
            CLIP_DEFAULT_PRECIS.0 as u32,
            CLEARTYPE_QUALITY.0 as u32,
            (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
            w!("Microsoft YaHei UI"),
        )
    }
}

pub fn create(cfg: Config, client: Client) -> Result<Handle> {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let hinst: HINSTANCE = GetModuleHandleW(None)?.into();
        if !register_classes(hinst) {
            return Err(anyhow!("RegisterClassExW failed"));
        }
        let arrow = LoadCursorW(None, IDC_ARROW)?;
        let video = (client.info.width, client.info.height);
        // On the monitor, at the spot and size the window had when this host's (else the last)
        // session closed; centered on the primary monitor at the default size if there is none
        // or that monitor is gone. Created right there, so it starts with that monitor's DPI.
        let place = place::Memory::new(&cfg.req);
        let screen = screen_card::Screen::new(&cfg.req);
        let start = place::start(&cfg.req.settings.window_places, place.host(), |work, dpi| default_size(video, work, dpi));
        let (x, y, w, h) = start.as_ref().map_or((CW_USEDEFAULT, CW_USEDEFAULT, 800, 600), |s| {
            (s.rect.left, s.rect.top, s.rect.right - s.rect.left, s.rect.bottom - s.rect.top)
        });
        let maximize = start.as_ref().is_some_and(|s| s.maximized);
        super::log_crumb(&format!(
            "window_place {x},{y} {w}x{h} dpi={} max={maximize}",
            start.as_ref().map_or(0, |s| s.dpi)
        ));
        // WS_OVERLAPPEDWINDOW keeps the resize frame, snap and shadow; the caption itself is
        // removed in WM_NCCALCSIZE and drawn by us (with the toolbar in it).
        let style = WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN;
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            VIEW_CLASS,
            &HSTRING::from(format!("uulan — {}", client.info.host_name)),
            style,
            x,
            y,
            w,
            h,
            None,
            None,
            hinst,
            None,
        )?;
        let video_wnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            VIDEO_CLASS,
            w!(""),
            WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS,
            0,
            0,
            10,
            10,
            hwnd,
            None,
            hinst,
            None,
        )?;
        // Notice toast: an owned, non-activating, click-through popup above the video.
        let bar = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT,
            BAR_CLASS,
            w!(""),
            WS_POPUP,
            0,
            0,
            10,
            10,
            hwnd,
            None,
            hinst,
            None,
        )?;
        let _ = SetLayeredWindowAttributes(bar, COLORREF(0), 230, LWA_ALPHA);
        // Fullscreen floating button.
        let edge = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
            EDGE_CLASS,
            w!(""),
            WS_POPUP,
            0,
            0,
            10,
            10,
            hwnd,
            None,
            hinst,
            None,
        )?;
        if screen.on {
            let card = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
                screen_card::CLASS,
                w!(""),
                WS_POPUP,
                0,
                0,
                10,
                10,
                hwnd,
                None,
                hinst,
                None,
            )?;
            let _ = SetLayeredWindowAttributes(card, COLORREF(0), 238, LWA_ALPHA);
            screen.wnd.set(card);
        } else {
            // Files dropped on the session window go to the other computer.
            shell::accept_drops(hwnd);
            shell::accept_drops(video_wnd);
        }
        let dpi = GetDpiForWindow(hwnd).max(96);
        let scale = dpi as f32 / 96.0;

        let req = cfg.req;
        let clip_notices = Arc::new(Mutex::new(VecDeque::new()));
        let ole_clip = {
            let notices = clip_notices.clone();
            let raw_hwnd = hwnd.0 as isize;
            super::clipfiles::OleClip::new(Arc::new(move |msg| {
                super::log_crumb(&format!("clip files: {msg}"));
                notices.lock().unwrap().push_back(msg);
                post(raw_hwnd, WM_APP_CLIP_NOTICE, 0);
            }))
        };
        let ui = Rc::new(Ui {
            hwnd,
            video_wnd,
            bar,
            edge,
            font: Cell::new(make_font(scale)),
            glyph_font: Cell::new(chrome::make_glyph_font(16.0 * scale)),
            cap_font: Cell::new(chrome::make_glyph_font(10.0 * scale)),
            active: Cell::new(true),
            title_hover: Cell::new(None),
            title_press: Cell::new(None),
            overlay: Default::default(),
            frame_dark: Cell::new(None),
            last_privacy_rev: Cell::new(cfg.ctl.privacy_image_rev.load(Relaxed)),
            ctl: cfg.ctl,
            shared: cfg.shared,
            streams: cfg.streams,
            good: RefCell::new(req.clone()),
            reported: RefCell::new(req.settings.clone()),
            req: RefCell::new(req),
            conn: RefCell::new(None),
            gen: Cell::new(1),
            pending: Cell::new(false),
            again: Cell::new(false),
            reverting: Cell::new(false),
            lost: RefCell::new(None),
            last_auto: Cell::new(None),
            bye: Cell::new(None),
            host_error: RefCell::new(None),
            video: Cell::new(video),
            buttons: Cell::new(0),
            last_mouse: Cell::new(None),
            mods: Cell::new(0),
            swallowed: RefCell::new(Vec::new()),
            saved: Cell::new(None),
            cursors: RefCell::new(Cursors::default()),
            cursor_id: Cell::new(0),
            hook: Cell::new(HHOOK::default()),
            arrow,
            game: Cell::new(false),
            privacy: Cell::new(Default::default()),
            files: RefCell::new(None),
            file_jobs: RefCell::new(Vec::new()),
            files_connecting: Cell::new(false),
            xfer: Default::default(),
            minimized: Cell::new(false),
            menu_open: Cell::new(false),
            clip_seq: Cell::new(clipboard::sequence()),
            clip_listening: Cell::new(false),
            local_shelf: Arc::new(crate::files::Shelf::default()),
            announced_file_seq: Cell::new(None),
            latest_local_clip_id: Cell::new(0),
            watch: RefCell::new(crate::clip_watch::ClipWatch::new(false)),
            no_444: Cell::new(false),
            ole_clip,
            clip_notices,
            host_clip_gen: Cell::new(0),
            host_image: Arc::new(Mutex::new(None)),
            bar_label: RefCell::new(String::new()),
            bar_size: Cell::new((0, 0)),
            stats_short: RefCell::new(String::new()),
            notice: RefCell::new(None),
            started: Instant::now(),
            place,
            screen,
        });
        UI.with(|u| *u.borrow_mut() = Some(ui.clone()));

        // Same place and size; drops the system caption now that wndproc sees the Ui.
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
        ui.layout();
        let (cw, ch) = ui.client_size();
        ui.shared.set_size(cw, ch);

        SetTimer(hwnd, 1, 1000, None);
        SetTimer(hwnd, 2, 200, None);
        ui.install(client, 1);
        Ok(Handle { hwnd, video_wnd, hinst, cleaned: false, maximize })
    }
}

impl Handle {
    /// The child window the swap chain belongs to.
    pub fn video_hwnd(&self) -> HWND {
        self.video_wnd
    }

    pub fn hwnd_raw(&self) -> isize {
        self.hwnd.0 as isize
    }

    /// Shows the window, applies initial fullscreen/toolbar state, and installs the low-level
    /// keyboard hook right before entering the message loop (never before Renderer::new).
    pub fn show_and_hook(&self) -> Result<()> {
        let ui = ui().expect("ui state");
        unsafe {
            let _ = ShowWindow(self.hwnd, if self.maximize { SW_SHOWMAXIMIZED } else { SW_SHOW });
            let fullscreen = ui.req.borrow().settings.fullscreen;
            if fullscreen || ui.screen.on {
                ui.toggle_fullscreen();
            }
            ui.keep_awake(true);
            ui.update_bar();
            super::log_crumb("show_window_ok");
            let hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(kb_hook), self.hinst, 0)?;
            ui.hook.set(hook);
            if ACTIVE_HOOKS.fetch_add(1, Relaxed) == 0 {
                Ui::resync_mods();
            }
            super::log_crumb("kb_hook_ok");
        }
        Ok(())
    }

    fn cleanup(&mut self) -> Option<Outcome> {
        if self.cleaned {
            return None;
        }
        self.cleaned = true;
        let ui = ui()?;
        unsafe {
            if !ui.hook.get().is_invalid() {
                let _ = UnhookWindowsHookEx(ui.hook.get());
                ui.hook.set(HHOOK::default());
                ACTIVE_HOOKS.fetch_sub(1, Relaxed);
            }
            if GetCapture() == self.hwnd {
                let _ = ReleaseCapture();
            }
            raw_mouse_leave(self.hwnd);
            clip_release(self.hwnd);
            ui.keep_awake(false);
            let _ = DeleteObject(ui.font.get());
            let _ = DeleteObject(ui.glyph_font.get());
            let _ = DeleteObject(ui.cap_font.get());
        }
        if let Some(c) = ui.conn.borrow_mut().take() {
            c.input.release_all();
        }
        let r = ui.req.borrow();
        let mut out = Outcome {
            settings: r.settings.clone(),
            display_id: r.display_id,
            error: ui.shared.fatal.lock().unwrap().take(),
        };
        drop(r);
        ui.place.save(&mut out.settings);
        UI.with(|u| *u.borrow_mut() = None);
        Some(out)
    }

    pub fn message_loop(mut self) -> Outcome {
        if let Some(ui) = ui() {
            ui.shared.hb_ui.store(crate::net::now_us(), Relaxed);
        }
        unsafe {
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                if super::browse::pre_translate(&msg) {
                    continue;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        self.cleanup().expect("ui state")
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.cleaned {
            unsafe {
                if IsWindow(self.hwnd).as_bool() {
                    let _ = DestroyWindow(self.hwnd);
                }
            }
            let _ = self.cleanup();
        }
    }
}

/// The modifier keys as a host with `os` gets them: only a Mac's keyboard is another.
fn host_keys(s: &Settings, os: u8) -> KeyMap {
    if os == crate::proto::OS_MAC {
        s.keys()
    } else {
        KeyMap::DIRECT
    }
}

/// A precision touchpad, or a wheel some tool smooths, sends anything but whole notches.
fn scroll_kind(delta: i16) -> ScrollKind {
    if delta % 120 != 0 {
        ScrollKind::Fingers
    } else {
        ScrollKind::Wheel
    }
}

fn lo(l: LPARAM) -> i32 {
    (l.0 & 0xFFFF) as i16 as i32
}
fn hi(l: LPARAM) -> i32 {
    ((l.0 >> 16) & 0xFFFF) as i16 as i32
}

fn add_item(menu: HMENU, flags: MENU_ITEM_FLAGS, id: usize, text: &str) {
    unsafe {
        let _ = AppendMenuW(menu, flags, id, &HSTRING::from(text));
    }
}

fn add_sub(menu: HMENU, sub: HMENU, text: &str) {
    unsafe {
        let _ = AppendMenuW(menu, MF_POPUP, sub.0 as usize, &HSTRING::from(text));
    }
}

/// `icons`: their size and color (`chrome::prepare_menu`).
unsafe fn populate_menu(menu: HMENU, entries: &[Entry], icons: (i32, COLORREF)) {
    // One column for the check mark or the icon: a toggle that is on shows the check.
    let mi = MENUINFO { cbSize: std::mem::size_of::<MENUINFO>() as u32, fMask: MIM_STYLE, dwStyle: MNS_CHECKORBMP, ..Default::default() };
    let _ = SetMenuInfo(menu, &mi);
    for e in entries {
        match e {
            Entry::Separator => add_item(menu, MF_SEPARATOR, 0, ""),
            Entry::Header(label) => add_item(menu, MF_STRING | MF_GRAYED, 0, label),
            Entry::Sub { label, icon, items } => {
                if let Ok(sub) = CreatePopupMenu() {
                    populate_menu(sub, items, icons);
                    add_sub(menu, sub, label);
                    set_menu_icon(menu, *icon, icons);
                }
            }
            Entry::Item { label, cmd, checked, enabled, keys, icon } => {
                let mut flags = MF_STRING;
                if *checked {
                    flags |= MF_CHECKED;
                }
                if !*enabled {
                    flags |= MF_GRAYED;
                }
                let text = match keys {
                    Some(k) => format!("{label}\t{k}"),
                    None => label.clone(),
                };
                let id = cmd.map_or(0, |c| c.id() as usize);
                add_item(menu, flags, id, &text);
                set_menu_icon(menu, *icon, icons);
            }
        }
    }
}

/// The icon of the item just appended.
unsafe fn set_menu_icon(menu: HMENU, icon: Option<Icon>, (px, color): (i32, COLORREF)) {
    let Some(bmp) = icon.and_then(|i| chrome::menu_icon(i, px, color)) else { return };
    let n = GetMenuItemCount(menu);
    if n > 0 {
        let mii = MENUITEMINFOW { cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32, fMask: MIIM_BITMAP, hbmpItem: bmp, ..Default::default() };
        let _ = SetMenuItemInfoW(menu, (n - 1) as u32, true, &mii);
    }
}

impl Ui {
    // ---- connection -------------------------------------------------------------

    /// Tells the host how many physical pixels the video gets, so it can shrink the stream (same aspect).
    fn send_viewport(&self) {
        if self.minimized.get() {
            return;
        }
        let (w, h) = self.client_size();
        if w >= 64 && h >= 64 {
            if let Some(i) = self.input() {
                i.viewport(w, h);
            }
        }
    }

    fn input(&self) -> Option<Arc<InputSender>> {
        self.conn.borrow().as_ref().map(|c| c.input.clone())
    }

    fn install(&self, client: Client, gen: u32) {
        // Frames go through the channel to the decoder thread (decoding must not run on udp-rx).
        let Client { info, input, stats, audio, frames, frame_sink: _, events, closer } = client;
        {
            let shared = self.shared.clone();
            let hwnd = self.hwnd.0 as isize;
            let _ = std::thread::Builder::new().name("events".into()).spawn(move || {
                while let Ok(ev) = events.recv() {
                    shared.events.lock().unwrap().push_back((gen, ev));
                    post(hwnd, WM_APP_EVENTS, 0);
                }
            });
        }
        input.set_keys(host_keys(&self.req.borrow().settings, info.host_os));
        if self.screen.on {
            input.set_input_on(self.screen.input.get());
        }
        let _ = self.streams.send(Stream {
            frames,
            video: (info.width, info.height),
            hevc: info.hevc,
            regions: info.regions,
            chroma_444: info.chroma_444,
            dual_atlas: info.dual_atlas,
            fps: info.fps,
            stats: stats.clone(),
            input: input.clone(),
        });
        *self.shared.audio.lock().unwrap() = info.audio.then_some(audio);
        if info.clipboard != self.clip_listening.get() {
            clipboard::listen(self.hwnd, info.clipboard);
            self.clip_listening.set(info.clipboard);
            self.clip_seq.set(clipboard::sequence());
        }
        self.announced_file_seq.set(None);
        self.watch.borrow_mut().set_files(info.clipboard && info.file_clip_bidir);
        self.watch.borrow_mut().reset();
        self.local_shelf.clear();
        self.video.set((info.width, info.height));
        if gen > 1 {
            self.ctl.notify_display_picked(info.display_id);
        }
        {
            let mut r = self.req.borrow_mut();
            r.display_id = info.display_id;
            r.host_os = Some(info.host_os);
            if let Some(d) = info.display() {
                r.native = Some((d.width as u32, d.height as u32));
            }
        }
        self.bye.set(None);
        *self.host_error.borrow_mut() = None;
        self.last_mouse.set(None);
        if let Some(mode) = self.privacy.get().reapply() {
            input.privacy(mode, self.privacy.get().screen); // an older host turned it off with the old session
        }
        *self.ctl.host_os.lock().unwrap() = Some(info.host_os);
        self.ctl.notify();
        let rev = self.ctl.privacy_image_rev.load(Relaxed);
        if rev != self.last_privacy_rev.get() {
            self.last_privacy_rev.set(rev);
            input.sync_privacy_image();
        }
        *self.conn.borrow_mut() = Some(Conn { gen, info, input, stats, closer });
        self.sync_local_files_if_needed();
        self.refresh_cursor();
        self.update_title();
        self.update_bar();
    }

    /// Closes the connection, to connect again right away.
    fn drop_conn(&self) {
        if let Some(c) = self.conn.borrow_mut().take() {
            c.input.release_all();
            c.closer.coming_back();
        }
        if let Some((_, l)) = self.files.borrow_mut().take() {
            l.close(); // belongs to the old session's token
        }
        self.file_jobs.borrow_mut().clear();
        // Files the host copied can't be pasted from this session any more, nor its files browsed.
        self.ole_clip.withdraw();
        self.local_shelf.clear();
        self.announced_file_seq.set(None);
        self.watch.borrow_mut().reset();
        self.latest_local_clip_id.set(0);
        super::browse::close();
        *self.shared.audio.lock().unwrap() = None;
        self.buttons.set(0);
    }

    fn start_connect(&self, tries: u32) {
        let req = self.req.borrow().clone();
        let mut params = req.params(self.game.get());
        // (Region updates need no 4:4:4 decoder.)
        if params.chroma_444 && (self.no_444.get() || !params.regions && !super::decoder::hevc_444_available()) {
            params.chroma_444 = false;
            super::log_crumb(&format!(
                "4:4:4 not requested: {} ({})",
                if self.no_444.get() { "failed earlier in this window" } else { "this GPU can't" },
                super::d3d11va::describe_444()
            ));
        }
        let (w, h) = self.client_size();
        if !self.minimized.get() && w >= 64 && h >= 64 {
            params.viewport = Some((w.min(u16::MAX as u32) as u16, h.min(u16::MAX as u32) as u16));
        }
        // The monitor the window is on now (it may have moved since the first connect).
        // A second screen's monitor stays the one it was made as.
        if let Some(s) = place::window_screen(self.hwnd).filter(|_| !self.screen.on) {
            params.screen = Some(s);
        }
        params.resume_privacy = self.privacy.get().reapply().is_some();
        let gen = self.gen.get() + 1;
        self.gen.set(gen);
        self.pending.set(true);
        let shared = self.shared.clone();
        let hwnd = self.hwnd.0 as isize;
        let _ = std::thread::Builder::new().name("connect".into()).spawn(move || {
            let mut result = Err(String::from("cancelled"));
            for i in 0..tries {
                if i > 0 {
                    std::thread::sleep(Duration::from_millis(1000));
                }
                if shared.quit.load(Relaxed) {
                    break;
                }
                match super::connect(&req.addr, req.port, &params) {
                    Ok(c) => {
                        result = Ok(c);
                        break;
                    }
                    Err(e) => {
                        let msg = format!("{e:#}");
                        let permanent = msg.contains("密码") || msg.contains("版本");
                        result = Err(msg);
                        if permanent {
                            break;
                        }
                    }
                }
            }
            *shared.connected.lock().unwrap() = Some((gen, result));
            post(hwnd, WM_APP_CONNECTED, 0);
        });
    }

    /// Applies changed stream settings: the host restarts capture/encoding with them.
    fn reconnect(&self) {
        if self.pending.get() {
            self.again.set(true);
            return;
        }
        self.drop_conn();
        self.set_notice("正在应用新设置…");
        self.start_connect(1);
    }

    fn on_connected(&self) {
        let Some((gen, result)) = self.shared.connected.lock().unwrap().take() else { return };
        if gen != self.gen.get() {
            return;
        }
        self.pending.set(false);
        match result {
            Ok(client) => {
                if self.again.replace(false) {
                    client.closer.coming_back();
                    self.start_connect(1);
                    return;
                }
                self.install(client, gen);
                self.send_viewport();
                *self.good.borrow_mut() = self.req.borrow().clone();
                *self.lost.borrow_mut() = None;
                if self.reverting.replace(false) {
                    self.set_notice("新设置无法生效，已恢复原设置");
                } else if self.notice.borrow().as_ref().is_some_and(|(n, _)| n.starts_with("正在") || n.starts_with("连接中断")) {
                    self.clear_notice();
                }
            }
            Err(e) => {
                if let Some(why) = self.lost.borrow_mut().take() {
                    return self.fail(format!("连接已断开：{why}\n重连失败：{e}"));
                }
                if self.reverting.get() {
                    return self.fail(format!("无法重新连接：{e}"));
                }
                self.set_notice(&format!("切换失败：{e}"));
                {
                    // Back to the stream settings that worked; keep local toggles.
                    let good = self.good.borrow();
                    let mut r = self.req.borrow_mut();
                    r.display_id = good.display_id;
                    r.native = good.native;
                    r.size_override = good.size_override;
                    r.bitrate_override = good.bitrate_override;
                    let (g, s) = (&good.settings, &mut r.settings);
                    s.max_resolution = g.max_resolution;
                    s.fps = g.fps;
                    s.quality = g.quality;
                    s.custom_mbps = g.custom_mbps;
                    s.codec = g.codec;
                    s.chroma_444 = g.chroma_444;
                    s.regions = g.regions;
                    s.audio = g.audio;
                    s.clipboard = g.clipboard;
                    s.cursor_in_video = g.cursor_in_video;
                }
                self.report_settings();
                self.reverting.set(true);
                self.start_connect(2);
            }
        }
    }

    fn connection_lost(&self, why: String) {
        if let Some(code) = self.bye.take() {
            return self.fail(bye_message(code).to_string());
        }
        // The host said what went wrong: say that, not how the socket closed.
        let host_error = self.host_error.borrow_mut().take();
        let retry = match &host_error {
            Some((false, text)) => return self.fail(text.clone()),
            Some((true, _)) => true,
            None => false,
        };
        let why = host_error.map_or(why, |(_, text)| text);
        // A network hiccup or the Mac restarting capture: reconnect in place, but not in a loop.
        let now = Instant::now();
        if self.last_auto.get().is_some_and(|t| now - t < Duration::from_secs(10)) {
            return self.fail(format!("连接已断开：{why}"));
        }
        self.last_auto.set(Some(now));
        self.drop_conn();
        self.set_notice(&if retry { format!("连接中断，正在重连…（{why}）") } else { "连接中断，正在重连…".to_string() });
        *self.lost.borrow_mut() = Some(why);
        self.start_connect(3);
    }

    fn fail(&self, msg: String) {
        *self.shared.fatal.lock().unwrap() = Some(msg);
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }

    fn handle_events(&self) {
        let events: Vec<(u32, Event)> = self.shared.events.lock().unwrap().drain(..).collect();
        for (gen, ev) in events {
            if self.conn.borrow().as_ref().map(|c| c.gen) != Some(gen) {
                continue; // from a connection we already replaced
            }
            match ev {
                Event::CursorShape { id, hot_x, hot_y, w, h, bgra, .. } => {
                    self.cursors.borrow_mut().add(
                        id,
                        Shape { w: w as u32, h: h as u32, hot_x: hot_x as u32, hot_y: hot_y as u32, bgra },
                    );
                    self.cursor_id.set(id);
                    self.refresh_cursor();
                }
                Event::CursorSet(id) => {
                    if self.cursors.borrow().has(id) {
                        self.cursor_id.set(id);
                        self.refresh_cursor();
                    }
                }
                Event::Clipboard(text) => {
                    self.host_clip_gen.set(self.host_clip_gen.get() + 1);
                    self.file_jobs.borrow_mut().retain(|j| !matches!(j, FileJob::Offer(_) | FileJob::Image(..)));
                    self.ole_clip.invalidate();
                    self.watch.borrow_mut().remote_text();
                    if let Some(seq) = clipboard::set_text(self.hwnd, &text) {
                        self.clip_seq.set(seq);
                        self.announced_file_seq.set(None);
                    }
                }
                Event::ClipboardFiles(clip) => self.on_host_copied(clip),
                Event::StreamTargets { .. } => {
                    // Live target_fps / target_kbps are already stored atomically on Stats by tcp-rx.
                }
                Event::Bye(code) => self.bye.set(Some(code)),
                Event::HostError { retry, text } => *self.host_error.borrow_mut() = Some((retry, text)),
                Event::SecureDesktop(true) => self.set_notice(crate::session::SECURE_DESKTOP_NOTICE),
                Event::SecureDesktop(false) => {}
                Event::InputBlocked(Some(app)) => self.set_notice(&crate::session::input_blocked_notice(&app)),
                Event::InputBlocked(None) => {
                    if self.notice.borrow().as_ref().is_some_and(|(n, _)| n.contains("Windows 拦下了远程的鼠标键盘")) {
                        self.clear_notice();
                    }
                }
                Event::Privacy(state, why) => {
                    let mut p = self.privacy.get();
                    let (note, resend) = p.on_state(state, &why);
                    self.privacy.set(p);
                    if let (Some(mode), Some(i)) = (resend, self.input()) {
                        i.privacy(mode, p.screen);
                    }
                    if let Some(n) = note {
                        self.set_notice(&n);
                    }
                }
                Event::Notice(text) => self.set_notice(&text),
                Event::SecondScreen(side) => self.placed(side),
                Event::Chroma(chroma_444) => {
                    if let Some(c) = self.conn.borrow_mut().as_mut() {
                        c.info.chroma_444 = chroma_444;
                    }
                    // (The setting stays as the user has it: this is what this host can do.)
                    self.tick_stats();
                    if !chroma_444 {
                        self.set_notice("对端已回退到 4:2:0（不支持 4:4:4）");
                    }
                }
                Event::Disconnected(why) => {
                    self.connection_lost(why);
                    return;
                }
            }
        }
    }

    // ---- file transfer ------------------------------------------------------------

    /// Runs `job` on the file connection, opening it first if need be (off the UI thread).
    fn file_job(&self, job: FileJob) {
        let Some((gen, addr, token)) = self.conn.borrow().as_ref().map(|c| (c.gen, c.info.addr, c.info.token)) else {
            return self.set_notice("未连接，无法传输文件");
        };
        if let Some((g, link)) = self.files.borrow().as_ref() {
            if *g == gen && !link.is_closed() {
                return self.run_file_job(link, job);
            }
        }
        self.file_jobs.borrow_mut().push(job);
        if self.files_connecting.replace(true) {
            return;
        }
        let (shared, hwnd) = (self.shared.clone(), self.hwnd.0 as isize);
        let _ = std::thread::Builder::new().name("files-connect".into()).spawn(move || {
            let s2 = shared.clone();
            let ev: crate::files::EventFn = Arc::new(move |e| {
                s2.file_events.lock().unwrap().push_back(e);
                post(hwnd, WM_APP_FILE_EVENTS, 0);
            });
            let dest: crate::files::DestFn = Arc::new(|p| match p {
                crate::files::Purpose::Save => shell::save_dir(),
                p => crate::files::default_dest(p),
            });
            let r = FileLink::connect(addr, token, dest, ev).map_err(|e| format!("{e:#}"));
            *shared.files_link.lock().unwrap() = Some((gen, r));
            post(hwnd, WM_APP_FILES, 0);
        });
    }

    fn on_files_link(&self) {
        let Some((gen, r)) = self.shared.files_link.lock().unwrap().take() else { return };
        self.files_connecting.set(false);
        let jobs: Vec<FileJob> = self.file_jobs.borrow_mut().drain(..).collect();
        let current = self.conn.borrow().as_ref().map(|c| c.gen) == Some(gen);
        match r {
            Ok(link) if current => {
                link.set_shelf(self.local_shelf.clone());
                for j in jobs {
                    self.run_file_job(&link, j);
                }
                if let Some((_, old)) = self.files.borrow_mut().replace((gen, link)) {
                    old.close();
                }
            }
            Ok(link) => {
                link.close();
                if !jobs.is_empty() {
                    self.set_notice("连接已重建，请再操作一次");
                }
            }
            Err(e) => self.set_notice(&format!("无法传输文件：{e}")),
        }
    }

    fn run_file_job(&self, link: &FileLink, job: FileJob) {
        match job {
            FileJob::Send(paths) => {
                if !link.send(paths) {
                    self.set_notice("文件传输连接已断开");
                }
            }
            FileJob::Paste(paths, key) => match link.paste(paths, key) {
                PasteStart::Sending | PasteStart::Again => {}
                PasteStart::Busy => self.set_notice("这些文件还在传往对方电脑，传完会自动粘贴"),
                PasteStart::Closed => self.set_notice("文件传输连接已断开"),
            },
            FileJob::Announce(clip) => {
                if clip.id == self.latest_local_clip_id.get() && self.watch.borrow().announced() {
                    if let Some(i) = self.input() {
                        i.clipboard_files(&clip);
                    }
                }
            }
            FileJob::Offer(clip) => {
                self.ole_clip.offer(clip, super::clipfiles::ClipLink::Ready(link.clone()));
            }
            FileJob::Image(clip, gen) => {
                let (link, slot, hwnd) = (link.clone(), self.host_image.clone(), self.hwnd.0 as isize);
                let _ = std::thread::Builder::new().name("clip-image".into()).spawn(move || {
                    let png = link.fetch_clip(clip).recv().unwrap_or_else(|_| Err("连接已断开".into())).and_then(|paths| {
                        let p = paths.first().ok_or("没有收到")?;
                        let b = std::fs::read(p).map_err(|e| e.to_string());
                        let _ = std::fs::remove_file(p);
                        b
                    });
                    match png {
                        Ok(png) => {
                            let png = uulan_core::srgb::as_srgb(png);
                            *slot.lock().unwrap() = Some((gen, png));
                            post(hwnd, WM_APP_CLIP_IMAGE, 0);
                        }
                        Err(e) => super::log_crumb(&format!("picture copied on the host: {e}")),
                    }
                });
            }
            FileJob::Pull => {
                if let Some(i) = self.input() {
                    self.set_notice("正在接收对方复制的文件…");
                    i.file_pull();
                }
            }
            FileJob::Browse => {
                self.focus_lost();
                // Popup menus and this window follow the title bar's appearance.
                let dark = !chrome::title_light();
                chrome::prepare_menu(false, 96);
                let host = self.conn.borrow().as_ref().map(|c| c.info.host_name.clone()).unwrap_or_default();
                let notice = Box::new(|label: String| {
                    if let Some(ui) = ui() {
                        ui.set_notice(&format!("正在请对方发送{label}…"));
                    }
                });
                super::browse::open(self.hwnd, link.clone(), &format!("从「{host}」下载"), dark, notice);
            }
        }
    }

    /// 从对方下载…: needs a host that answers FILE_DIR.
    fn browse_files(&self) {
        let browse = self.conn.borrow().as_ref().map(|c| c.info.file_browse);
        match browse {
            Some(true) => self.file_job(FileJob::Browse),
            Some(false) => self.set_notice("对方的 uulan 版本较旧，不能浏览它的文件；请先更新对方，或在对方电脑上复制文件后用「接收对方复制的文件」"),
            None => self.set_notice("未连接，无法传输文件"),
        }
    }

    /// Files were copied on the host: offered on this PC's clipboard (pasted on demand), or
    /// withdrawn when `clip.tops` is empty.
    fn on_host_copied(&self, clip: crate::files::ClipFiles) {
        let on = self.conn.borrow().as_ref().is_some_and(|c| c.info.file_clip) && self.req.borrow().settings.clipboard;
        if !on {
            return;
        }
        self.host_clip_gen.set(self.host_clip_gen.get() + 1);
        self.file_jobs.borrow_mut().retain(|j| !matches!(j, FileJob::Offer(_) | FileJob::Image(..)));
        if clip.tops.is_empty() {
            self.ole_clip.withdraw();
        } else if clip.image {
            // A picture: fetched now and put on the clipboard as one, like a local copy.
            self.ole_clip.withdraw();
            self.file_job(FileJob::Image(clip.id, self.host_clip_gen.get()));
        } else {
            self.file_job(FileJob::Offer(clip));
        }
    }

    /// WM_APP_CLIP_IMAGE: the picture copied on the host, fetched.
    fn on_host_image(&self) {
        let Some((gen, png)) = self.host_image.lock().unwrap().take() else { return };
        if gen != self.host_clip_gen.get() || !self.req.borrow().settings.clipboard {
            return;
        }
        self.ole_clip.invalidate();
        match clipboard::set_image(self.hwnd, &png) {
            Ok(seq) => {
                self.watch.borrow_mut().remote_picture(&png);
                self.clip_seq.set(seq);
                self.announced_file_seq.set(None);
                super::log_crumb(&format!("picture copied on the host: on the clipboard ({} bytes)", png.len()));
            }
            Err(e) => super::log_crumb(&format!("picture copied on the host: {e}")),
        }
    }

    /// The paste key goes to the host as a paste of the files copied here (instead of the key),
    /// only when connected to an older host without bidirectional virtual file clipboard.
    /// Called from the keyboard hook: quick checks only.
    fn pastes_files(&self, sc: u16) -> bool {
        let c = self.conn.borrow();
        let Some(c) = c.as_ref() else { return false };
        !c.info.file_clip_bidir
            && c.info.file_clip
            && self.req.borrow().settings.clipboard
            && clipboard::has_files()
            && c.input.is_paste(sc, c.info.host_os)
    }

    /// WM_APP_PASTE: send what is on the clipboard to be pasted on the host.
    fn on_paste_key(&self) {
        let paths = shell::clipboard_files();
        if paths.is_empty() {
            // The clipboard changed meanwhile: let the host paste what it has after all.
            if let Some(i) = self.input() {
                i.key(0x2F, true);
                i.key(0x2F, false);
            }
            return;
        }
        super::log_crumb(&format!("paste: {} item(s) copied here", paths.len()));
        self.file_job(FileJob::Paste(paths, clipboard::sequence() as u64));
    }

    fn on_file_events(&self) {
        let evs: Vec<FileEvent> = self.shared.file_events.lock().unwrap().drain(..).collect();
        for e in evs {
            if let Some(line) = e.log_line() {
                super::log_crumb(&line);
            }
            // Batches under way show in the transfer bar, the rest (done, failed, ...) as notices.
            self.xfer_event(&e);
            if let Some(m) = e.message().filter(|_| !e.is_progress()) {
                self.set_notice(&m);
            }
            if let FileEvent::Done { dir: Dir::Recv, purpose: Purpose::Save, items, .. } = &e {
                // In fullscreen Explorer would cover the session; the notice says where they are.
                if let (Some(p), false) = (items.first(), self.fullscreen()) {
                    shell::reveal(p);
                }
            }
        }
    }

    fn pick_privacy_image(&self) {
        self.menu_open.set(true);
        self.focus_lost();
        let picked = shell::pick_image(self.hwnd, "选择隐私屏图片");
        self.menu_open.set(false);
        self.clip(); // the window got the focus back while the dialog still counted as open
        let Some(p) = picked else { return };
        // Shrinking a large picture takes a moment: off the UI thread. The window's timer sends
        // it to the host once the revision moves.
        let notices = self.clip_notices.clone();
        let rev = self.ctl.privacy_image_rev.clone();
        let hwnd = self.hwnd.0 as isize;
        let _ = std::thread::Builder::new().name("privacy-image".into()).spawn(move || {
            let msg = match uulan_ui::set_privacy_image_file(&p) {
                Ok(()) => {
                    rev.fetch_add(1, Relaxed);
                    "隐私屏图片已更新（开启隐私屏时将在对方电脑显示）".to_string()
                }
                Err(e) => e,
            };
            notices.lock().unwrap().push_back(msg);
            post(hwnd, WM_APP_CLIP_NOTICE, 0);
        });
    }

    fn pick_and_send(&self, folders: bool) {
        self.menu_open.set(true); // keys typed in the dialog stay local
        self.focus_lost();
        let paths = if folders {
            shell::pick_folders(self.hwnd, "选择要发送到对方电脑的文件夹")
        } else {
            shell::pick_files(self.hwnd, "选择要发送到对方电脑的文件")
        };
        self.menu_open.set(false);
        self.clip(); // the window got the focus back while the dialog still counted as open
        if !paths.is_empty() {
            self.file_job(FileJob::Send(paths));
        }
    }

    fn on_drop(&self, paths: Vec<PathBuf>) {
        if !paths.is_empty() {
            self.file_job(FileJob::Send(paths));
        }
    }

    fn announce_local_files(&self, paths: Vec<PathBuf>, seq: u32) {
        let clip = self.local_shelf.offer(paths);
        super::log_crumb(&format!(
            "local clip files: {} ({:?} files, {:?} bytes), clip {}, seq={seq}",
            clip.label(),
            clip.files,
            clip.total,
            clip.id
        ));
        self.announced_file_seq.set(Some(seq));
        self.latest_local_clip_id.set(clip.id);
        self.file_job(FileJob::Announce(clip));
    }

    /// Checks whether the local clipboard already holds files not yet announced to this host
    /// (called right after connecting and whenever the viewer window regains focus).
    fn sync_local_files_if_needed(&self) {
        if super::clipfiles::is_writing() {
            unsafe {
                let _ = SetTimer(self.hwnd, TIMER_CLIP_RETRY, 10, None);
            }
            return;
        }
        let seq = clipboard::sequence();
        if super::clipfiles::is_our_seq(seq) {
            return;
        }
        let bidir = self.conn.borrow().as_ref().is_some_and(|c| c.info.clipboard && c.info.file_clip_bidir);
        if !bidir || !self.req.borrow().settings.clipboard || !clipboard::has_files() {
            return;
        }
        if self.announced_file_seq.get() == Some(seq) {
            return;
        }
        let paths = shell::clipboard_files();
        if !paths.is_empty() {
            self.clip_seq.set(seq);
            self.local_files_copied(paths, seq);
        }
    }

    /// Files are on this PC's clipboard.
    fn local_files_copied(&self, paths: Vec<PathBuf>, seq: u32) {
        self.announced_file_seq.set(Some(seq)); // not looked at again when focused
        let todo = self.watch.borrow_mut().changed(crate::clip_watch::Copy::Files(paths));
        self.local_copied(todo, seq);
    }

    /// Does what crate::clip_watch says about a copy here.
    fn local_copied(&self, todo: crate::clip_watch::Do, seq: u32) {
        use crate::clip_watch::Do;
        match todo {
            Do::Nothing => {}
            Do::Text(text) => {
                self.announced_file_seq.set(None);
                if let Some(input) = self.input() {
                    input.clipboard(&text);
                }
            }
            Do::Files(paths) => self.announce_local_files(paths, seq),
            Do::Picture(png) => {
                let Some(clip) = self.local_shelf.offer_image(&png) else { return };
                super::log_crumb(&format!("local clip picture: {} bytes, clip {}, seq={seq}", png.len(), clip.id));
                self.announced_file_seq.set(Some(seq));
                self.latest_local_clip_id.set(clip.id);
                self.file_job(FileJob::Announce(clip));
            }
            Do::PutBack(png) => {
                self.ole_clip.invalidate();
                match clipboard::set_image(self.hwnd, &png) {
                    Ok(seq) => {
                        self.clip_seq.set(seq);
                        super::log_crumb(&format!("微信输入法 made the picture a file: put back ({} bytes), seq={seq}", png.len()));
                    }
                    Err(e) => super::log_crumb(&format!("微信输入法 made the picture a file: {e}")),
                }
            }
            Do::Withdraw => {
                self.announced_file_seq.set(None);
                self.local_shelf.clear();
                if let Some(input) = self.input() {
                    input.clipboard_files(&crate::files::ClipFiles::empty());
                }
            }
        }
    }

    fn on_clipboard_update(&self) {
        use crate::clip_watch::Copy;
        if super::clipfiles::is_writing() {
            unsafe {
                let _ = SetTimer(self.hwnd, TIMER_CLIP_RETRY, 10, None);
            }
            return;
        }
        let seq = clipboard::sequence();
        if super::clipfiles::is_our_seq(seq) {
            self.watch.borrow_mut().remote_files(); // files copied on the host
            return;
        }
        if seq == self.clip_seq.get() {
            return; // our own write
        }
        self.clip_seq.set(seq);
        let clip_on = self.conn.borrow().as_ref().is_some_and(|c| c.info.clipboard);
        if !clip_on || !self.req.borrow().settings.clipboard {
            return;
        }
        let files = self.watch.borrow().files();
        let paths = match files && clipboard::has_files() {
            true => shell::clipboard_files(),
            false => Vec::new(),
        };
        if !paths.is_empty() {
            self.local_files_copied(paths, seq);
            return;
        }
        let copy = if let Some(text) = clipboard::get_text(self.hwnd).filter(|t| !t.is_empty()) {
            Copy::Text(text)
        } else if files && clipboard::has_image() {
            match clipboard::get_image(self.hwnd, crate::files::MAX_CLIP_IMAGE as usize) {
                Ok(Some(png)) => Copy::Picture(png),
                Ok(None) => Copy::Other,
                Err(e) => {
                    super::log_crumb(&format!("local clip picture not synced: {e}"));
                    Copy::Other
                }
            }
        } else {
            Copy::Other
        };
        let todo = self.watch.borrow_mut().changed(copy);
        self.local_copied(todo, seq);
    }

    // ---- geometry, cursor, mouse ------------------------------------------------

    /// The video area (the child window below the title bar).
    fn client_size(&self) -> (u32, u32) {
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(self.video_wnd, &mut rc);
        }
        ((rc.right - rc.left).max(0) as u32, (rc.bottom - rc.top).max(0) as u32)
    }

    fn scale(&self) -> f32 {
        unsafe { GetDpiForWindow(self.hwnd).max(96) as f32 / 96.0 }
    }

    /// Client pixel -> normalized 0..65535 over the letterboxed video.
    fn map(&self, x: i32, y: i32) -> (u16, u16) {
        let r = fit(self.client_size(), self.video.get());
        let w = (r.right - r.left - 1).max(1) as i64;
        let h = (r.bottom - r.top - 1).max(1) as i64;
        let nx = ((x - r.left) as i64 * 65535 / w).clamp(0, 65535);
        let ny = ((y - r.top) as i64 * 65535 / h).clamp(0, 65535);
        (nx as u16, ny as u16)
    }

    fn cursor_scale(&self) -> f32 {
        let r = fit(self.client_size(), self.video.get());
        (r.right - r.left) as f32 / self.video.get().0.max(1) as f32
    }

    fn current_cursor(&self) -> HCURSOR {
        if !self.screen.input.get() {
            return if self.screen.idle.get() { HCURSOR::default() } else { self.arrow };
        }
        // Hidden only when the host draws it into the video: hosts that can't keep sending pointer
        // shapes, and hiding ours then would leave no pointer at all. Game mode locks the mouse.
        let in_video = self.conn.borrow().as_ref().is_some_and(|c| c.info.cursor_in_video);
        if self.game.get() || in_video {
            return HCURSOR::default();
        }
        let id = self.cursor_id.get();
        if id == 0 {
            return self.arrow;
        }
        self.cursors.borrow_mut().get(id, self.cursor_scale()).unwrap_or(self.arrow)
    }

    fn cursor_inside(&self) -> bool {
        unsafe {
            let mut p = POINT::default();
            if GetCursorPos(&mut p).is_err() || GetForegroundWindow() != self.hwnd {
                return false;
            }
            let _ = ScreenToClient(self.video_wnd, &mut p);
            let (w, h) = self.client_size();
            p.x >= 0 && p.y >= 0 && (p.x as u32) < w && (p.y as u32) < h
        }
    }

    fn refresh_cursor(&self) {
        if self.cursor_inside() {
            unsafe {
                SetCursor(self.current_cursor());
            }
        }
    }

    fn button(&self, b: u8, down: bool, l: LPARAM) {
        if !self.screen.input.get() {
            if down {
                self.hands_off();
            }
            return;
        }
        let bit = 1u32 << b;
        let before = self.buttons.get();
        if down {
            if before == 0 {
                unsafe {
                    SetCapture(self.video_wnd);
                }
            }
            self.buttons.set(before | bit);
        } else {
            if before & bit == 0 {
                return; // press happened outside our window
            }
            self.buttons.set(before & !bit);
        }
        if let Some(input) = self.input() {
            if self.game.get() {
                input.mouse_button_here(b, down);
            } else {
                let (x, y) = self.map(lo(l), hi(l));
                self.last_mouse.set(Some((x, y)));
                input.mouse_button(b, down, x, y);
            }
        }
        if !down && self.buttons.get() == 0 {
            unsafe {
                let _ = ReleaseCapture();
            }
        }
    }

    fn focus_lost(&self) {
        unsafe {
            if GetCapture() == self.video_wnd {
                let _ = ReleaseCapture();
            }
        }
        self.buttons.set(0);
        self.last_mouse.set(None);
        self.mods.set(0);
        self.swallowed.borrow_mut().clear();
        if let Some(i) = self.input() {
            i.release_all();
        }
        if self.game.get() {
            clip_release(self.hwnd);
        }
    }

    // ---- game mode --------------------------------------------------------------

    fn clip(&self) {
        unsafe {
            if !self.game.get() || self.menu_open.get() || GetForegroundWindow() != self.hwnd || IsIconic(self.hwnd).as_bool() {
                return;
            }
            raw_mouse_enter(self.hwnd);
            let mut rc = RECT::default();
            let _ = GetClientRect(self.video_wnd, &mut rc);
            let mut tl = POINT { x: rc.left, y: rc.top };
            let mut br = POINT { x: rc.right, y: rc.bottom };
            let _ = ClientToScreen(self.video_wnd, &mut tl);
            let _ = ClientToScreen(self.video_wnd, &mut br);
            let r = RECT { left: tl.x, top: tl.y, right: br.x, bottom: br.y };
            clip_acquire(self.hwnd, &r);
        }
    }

    fn toggle_game(&self) {
        let on = !self.game.get();
        self.game.set(on);
        if on {
            raw_mouse_enter(self.hwnd);
            self.clip();
        } else {
            raw_mouse_leave(self.hwnd);
            clip_release(self.hwnd);
        }
        // The local cursor is hidden in game mode, so the Mac draws it into the video.
        if !self.req.borrow().settings.cursor_in_video {
            self.reconnect();
        }
        self.refresh_cursor();
        self.set_notice(if on {
            "游戏模式：鼠标已锁定，Ctrl+Alt+Shift+G 退出"
        } else {
            "已退出游戏模式"
        });
    }

    fn on_raw_input(&self, l: LPARAM) {
        if !self.game.get() || self.menu_open.get() || unsafe { GetForegroundWindow() != self.hwnd } {
            return;
        }
        unsafe {
            let mut raw: RAWINPUT = std::mem::zeroed();
            let mut size = std::mem::size_of::<RAWINPUT>() as u32;
            let n = GetRawInputData(
                HRAWINPUT(l.0 as *mut _),
                RID_INPUT,
                Some(&mut raw as *mut _ as *mut _),
                &mut size,
                std::mem::size_of::<RAWINPUTHEADER>() as u32,
            );
            if n == u32::MAX || raw.header.dwType != RIM_TYPEMOUSE.0 {
                return;
            }
            let m = raw.data.mouse;
            if m.usFlags.0 & MOUSE_MOVE_ABSOLUTE.0 == 0 && (m.lLastX != 0 || m.lLastY != 0) {
                if let Some(i) = self.input() {
                    i.mouse_relative(m.lLastX, m.lLastY);
                }
            }
        }
    }

    // ---- window state -----------------------------------------------------------

    fn fullscreen(&self) -> bool {
        let s = self.saved.take();
        let on = s.is_some();
        self.saved.set(s);
        on
    }

    /// Makes Windows take the video window's pictures again (see `watchdog`): a line shorter for a
    /// moment, it no longer covers the monitor and is set up afresh. Popups over it, new swap chain
    /// buffers or a frame change don't do it.
    fn free_video(&self) {
        if self.minimized.get() {
            return;
        }
        let (w, h) = self.client_size();
        unsafe {
            let _ = SetWindowPos(self.video_wnd, None, 0, 0, w as i32, h.max(2) as i32 - 1, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
            SetTimer(self.hwnd, TIMER_VIDEO_FREED, 60, None);
        }
    }

    fn toggle_fullscreen(&self) {
        self.switch_fullscreen();
        // (A second screen always starts in fullscreen: no setting of an ordinary session's.)
        if !self.screen.on {
            self.req.borrow_mut().settings.fullscreen = self.fullscreen();
            self.report_settings();
        }
    }

    fn switch_fullscreen(&self) {
        unsafe {
            let hwnd = self.hwnd;
            match self.saved.take() {
                None => {
                    let mut wp = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
                    let _ = GetWindowPlacement(hwnd, &mut wp);
                    let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
                    self.saved.set(Some((style, wp)));
                    let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
                    let _ = GetMonitorInfoW(mon, &mut mi);
                    let r = mi.rcMonitor;
                    SetWindowLongPtrW(hwnd, GWL_STYLE, (WS_POPUP | WS_VISIBLE).0 as isize);
                    // Not SWP_NOOWNERZORDER: with it the window goes on top of its own popups
                    // (the floating button, the toast), which then stay hidden behind the
                    // video until the window is activated again.
                    let _ = SetWindowPos(
                        hwnd,
                        HWND_TOP,
                        r.left,
                        r.top,
                        r.right - r.left,
                        r.bottom - r.top,
                        SWP_FRAMECHANGED,
                    );
                }
                Some((style, wp)) => {
                    SetWindowLongPtrW(hwnd, GWL_STYLE, style);
                    let _ = SetWindowPlacement(hwnd, &wp);
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_FRAMECHANGED,
                    );
                }
            }
        }
        unsafe {
            // Shown again by update_bar, on top.
            let _ = ShowWindow(self.edge, SW_HIDE);
        }
        self.reset_overlay();
        self.layout();
        self.clip();
        self.update_bar();
    }

    fn minimize(&self) {
        if self.fullscreen() {
            // Only to get out of the way: the next session still opens in fullscreen.
            self.switch_fullscreen();
        }
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_MINIMIZE);
        }
    }

    // ---- stats, title, toolbar --------------------------------------------------

    /// Once a second: take the stats of the last interval.
    fn tick_stats(&self) {
        let conn = self.conn.borrow();
        let Some(c) = conn.as_ref() else { return };
        let s = c.stats.take();
        let i = &c.info;
        let codec = session_ui::codec_name(i.hevc, i.chroma_444, i.regions);
        let ss = self.shared.stream_size.load(Relaxed);
        let (sw, sh) = if ss != 0 { ((ss >> 32) as u32, ss as u32) } else { (i.width, i.height) };
        let mbps = s.bytes as f64 * 8.0 / 1e6;
        let tgt_fps = if s.target_fps > 0 { s.target_fps } else { i.fps };
        *self.overlay.view.borrow_mut() = StatsView {
            elapsed_s: self.started.elapsed().as_secs(),
            width: sw,
            height: sh,
            codec: codec.clone(),
            fps: s.rendered,
            target_fps: (tgt_fps != i.fps).then_some(tgt_fps),
            mbps,
            latency_ms: Some(s.latency_avg_ms),
            rtt_ms: s.rtt_ms,
            loss: s.loss,
        };
        let fps_tag = if tgt_fps != i.fps {
            format!("{}/{} fps", s.rendered, tgt_fps)
        } else {
            format!("{} fps", s.rendered)
        };
        let transport_tag = if s.video_tcp { " TCP" } else { "" };
        *self.stats_short.borrow_mut() = format!(
            "{}×{} {}{}  ·  {}  ·  延迟 {:.0} ms  ·  {:.0} Mbit/s",
            sw, sh, codec, transport_tag, fps_tag, s.latency_avg_ms, mbps
        );
    }

    fn host_name(&self) -> String {
        match self.conn.borrow().as_ref() {
            Some(c) => c.info.host_name.clone(),
            None => self.req.borrow().addr.clone(),
        }
    }

    /// Taskbar / Alt-Tab text; the stats live in the title bar we draw.
    fn update_title(&self) {
        let title = format!("uulan — {}{}", self.host_name(), if self.screen.on { " 的副屏" } else { "" });
        unsafe {
            let _ = SetWindowTextW(self.hwnd, &HSTRING::from(title));
        }
    }

    /// The render thread gave up on the 4:4:4 stream: reconnect once without it.
    fn on_no_444(&self) {
        if self.no_444.replace(true) {
            return;
        }
        super::log_crumb("4:4:4 off for this window: reconnecting in 4:2:0");
        self.reconnect();
        self.set_notice("这台电脑的显卡无法显示 4:4:4 画面，已改用普通画质（4:2:0）");
    }

    fn set_notice(&self, s: &str) {
        *self.notice.borrow_mut() = Some((s.to_string(), Instant::now()));
        self.update_bar();
    }

    fn clear_notice(&self) {
        *self.notice.borrow_mut() = None;
        self.update_bar();
    }

    /// Title bar, what lies on the picture in fullscreen, notice toast, transfer bar.
    fn update_bar(&self) {
        self.invalidate_title();
        self.update_edge();
        self.update_stats_panel();
        self.update_toast();
        self.update_xfer();
        self.place_card(false);
    }

    // ---- menu -------------------------------------------------------------------

    fn ui_stream(&self) -> Option<session_ui::Stream> {
        let dec = self.shared.decoder_name.lock().unwrap().clone();
        let dec = (!dec.is_empty()).then_some(dec);
        self.conn.borrow().as_ref().map(|c| session_ui::Stream::from_info(&c.info, dec))
    }

    fn with_ui_state<R>(&self, f: impl FnOnce(&session_ui::State<'_>) -> R) -> R {
        let req = self.req.borrow();
        let stream = self.ui_stream();
        let st = session_ui::State {
            viewer: Viewer::Windows,
            settings: &req.settings,
            stream: stream.as_ref(),
            resolution_overridden: req.size_override.is_some(),
            hevc_available: req.hevc_available,
            hevc_444_available: super::decoder::hevc_444_available(),
            fullscreen: self.fullscreen(),
            game: self.game.get(),
            privacy: self.privacy.get(),
            transfers: self.transfers_active(),
            as_screen: self.screen.as_screen(),
        };
        f(&st)
    }

    /// Hotkey: 控制中心 under its button in the title bar, or at the floating button.
    fn open_menu(&self) {
        let anchor = if self.fullscreen() {
            let mut r = RECT::default();
            unsafe {
                if IsWindowVisible(self.edge).as_bool() {
                    return self.open_edge_menu();
                }
                let _ = GetWindowRect(self.hwnd, &mut r);
                r.left += (r.right - r.left) / 2;
                r.bottom = r.top;
            }
            r
        } else {
            self.title_button_rect(Btn::Tool(Tool::Center))
        };
        self.popup_menu(MenuKind::Full, POINT { x: anchor.left, y: anchor.bottom + 2 });
    }

    fn build_menu(&self, kind: MenuKind) -> Option<HMENU> {
        let entries = self.with_ui_state(|st| session_ui::menu(kind, st));
        unsafe {
            let icons = chrome::prepare_menu(self.fullscreen(), GetDpiForWindow(self.hwnd));
            let menu = CreatePopupMenu().ok()?;
            populate_menu(menu, &entries, icons);
            Some(menu)
        }
    }

    fn popup_menu(&self, kind: MenuKind, pt: POINT) {
        self.popup_menu_aligned(kind, pt, TPM_LEFTALIGN | TPM_TOPALIGN);
    }

    /// `align`: which corner of the menu is at `pt`.
    pub(super) fn popup_menu_aligned(&self, kind: MenuKind, pt: POINT, align: TRACK_POPUP_MENU_FLAGS) {
        let Some(menu) = self.build_menu(kind) else { return };
        unsafe {
            // Keys typed while the menu is open belong to the menu, not the remote host.
            self.menu_open.set(true);
            self.focus_lost();
            let _ = SetForegroundWindow(self.hwnd);
            let cmd = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_NONOTIFY | align,
                pt.x,
                pt.y,
                0,
                self.hwnd,
                None,
            )
            .0 as u32;
            let _ = PostMessageW(self.hwnd, WM_NULL, WPARAM(0), LPARAM(0));
            self.menu_open.set(false);
            let _ = DestroyMenu(menu);
            self.clip();
            if let Some(c) = Cmd::from_id(cmd) {
                self.run_cmd(c);
            }
        }
    }

    /// Tells the launcher what changed in the settings since the last report, so a session that
    /// ends later doesn't put them back over newer changes made elsewhere.
    fn report_settings(&self) {
        let now = self.req.borrow().settings.clone();
        let before = self.reported.replace(now.clone());
        self.ctl.notify_settings_saved(&before, &now);
    }

    fn run_cmd(&self, cmd: Cmd) {
        if self.screen.on && !session_ui::for_screen(cmd) {
            return;
        }
        let conn_info = self.conn.borrow().as_ref().map(|c| (c.info.host_os, c.info.displays.clone()));
        let cmd = match (cmd, &conn_info) {
            (Cmd::NextDisplay, Some((_, displays))) => match session_ui::next_display(displays, self.req.borrow().display_id) {
                Some(k) => Cmd::Display(k),
                None => return self.set_notice("对方只有一个显示屏"),
            },
            _ => cmd,
        };
        let mut reconnect = false;
        {
            let mut r = self.req.borrow_mut();
            if let Some(need_reconnect) = session_ui::apply(cmd, &mut r.settings, self.game.get()) {
                reconnect = need_reconnect;
                match cmd {
                    Cmd::Resolution(_) => r.size_override = None,
                    Cmd::Quality(_) => r.bitrate_override = None,
                    Cmd::MapKey(..) | Cmd::ResetKeys => {
                        if let Some(c) = self.conn.borrow().as_ref() {
                            c.input.set_keys(host_keys(&r.settings, c.info.host_os));
                        }
                    }
                    Cmd::Vsync => self.shared.vsync.store(r.settings.vsync, Relaxed),
                    _ => {}
                }
            } else if let Cmd::Display(k) = cmd {
                if let Some((_, displays)) = &conn_info {
                    if let Some(d) = displays.get(k) {
                        if r.display_id != d.id {
                            r.display_id = d.id;
                            r.native = Some((d.width as u32, d.height as u32));
                            reconnect = true;
                        }
                    }
                }
            }
        }
        self.report_settings();
        match cmd {
            Cmd::Fullscreen => self.toggle_fullscreen(),
            Cmd::Game => self.toggle_game(),
            Cmd::Minimize => self.minimize(),
            Cmd::Place(side) => {
                if let Some(i) = self.input() {
                    i.move_second_screen(side);
                }
            }
            Cmd::ScreenInput => {
                let on = self.req.borrow().settings.second_screen_input;
                self.set_screen_input(on);
            }
            Cmd::Disconnect => unsafe {
                let _ = DestroyWindow(self.hwnd);
                return;
            },
            // (Hotkey S: say why nothing shows.)
            Cmd::Stats if self.game.get() && self.fullscreen() => {
                let on = self.req.borrow().settings.show_stats;
                self.set_notice(if on { "统计已打开，退出游戏模式后显示" } else { "统计已关闭" });
            }
            Cmd::Refresh => {
                if let Some(i) = self.input() {
                    i.request_keyframe();
                }
            }
            Cmd::SendFiles => self.pick_and_send(false),
            Cmd::SendFolder => self.pick_and_send(true),
            Cmd::PullFiles => self.file_job(FileJob::Pull),
            Cmd::BrowseFiles => self.browse_files(),
            Cmd::CancelFiles => self.cancel_files(None),
            Cmd::Privacy | Cmd::DisplayOff => {
                if let Some(i) = self.input() {
                    let mut p = self.privacy.get();
                    use crate::proto::{PRIVACY_MODE_COVER, PRIVACY_MODE_DISPLAYS_OFF};
                    let mode = if cmd == Cmd::DisplayOff { PRIVACY_MODE_DISPLAYS_OFF } else { PRIVACY_MODE_COVER };
                    let (send, note) = p.toggle(mode);
                    self.privacy.set(p);
                    self.set_notice(note);
                    i.privacy(send, p.screen);
                }
            }
            Cmd::SuperScreen(k) => {
                if let (Some(i), Some((_, screen))) = (self.input(), crate::session::SUPER_SCREENS.get(k)) {
                    let mut p = self.privacy.get();
                    let (send, note) = p.super_screen(*screen);
                    self.privacy.set(p);
                    self.set_notice(note);
                    i.privacy(send, p.screen);
                }
            }
            Cmd::PickPrivacyImage => self.pick_privacy_image(),
            Cmd::ClearPrivacyImage => match crate::config::set_privacy_image(None) {
                Ok(()) => {
                    if let Some(i) = self.input() {
                        i.sync_privacy_image();
                    }
                    self.set_notice("隐私屏已恢复为黑屏");
                }
                Err(e) => self.set_notice(&e),
            },
            Cmd::Combo(k) => {
                let host_os = conn_info.map_or(crate::proto::OS_MAC, |(os, _)| os);
                if let Some(combo) = session_ui::combos(host_os).get(k) {
                    if let Some(i) = self.input() {
                        i.combo(combo.scancodes);
                    }
                }
            }
            _ => {}
        }
        if reconnect {
            self.reconnect();
        }
        self.refresh_cursor();
        self.update_title();
        self.update_bar();
    }

    // ---- keyboard ---------------------------------------------------------------

    fn hotkey(&self, sc: u16) {
        match scancode_hotkey(sc) {
            Some(Action::Cmd(cmd)) => self.run_cmd(cmd),
            Some(Action::OpenMenu) => self.open_menu(),
            None => {}
        }
    }

    /// Ctrl+Alt+Shift physically held right now, from `HOOK_MODS` (see there).
    fn hotkey_mods_down() -> bool {
        let m = HOOK_MODS.load(Relaxed);
        m & 0b000011 != 0 && m & 0b001100 != 0 && m & 0b110000 != 0
    }

    /// Re-reads the modifiers from the system when the window gets focus. Keys pressed while it was
    /// in the background were not swallowed, so the system's view is exact at that moment.
    fn resync_mods() {
        let down = |vk: VIRTUAL_KEY| unsafe { GetAsyncKeyState(vk.0 as i32) } as u16 & 0x8000 != 0;
        let mut m = 0u8;
        for (i, vk) in [VK_LCONTROL, VK_RCONTROL, VK_LMENU, VK_RMENU, VK_LSHIFT, VK_RSHIFT].into_iter().enumerate() {
            if down(vk) {
                m |= 1 << i;
            }
        }
        HOOK_MODS.store(m, Relaxed);
    }

    fn same_process_window(hwnd: HWND) -> bool {
        if hwnd.is_invalid() {
            return false;
        }
        unsafe {
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            pid != 0 && pid == GetCurrentProcessId()
        }
    }

    /// Returns true when the key was consumed (forwarded or used as hotkey).
    fn on_key(&self, k: &KBDLLHOOKSTRUCT) -> bool {
        let up = k.flags.0 & LLKHF_UP.0 != 0;
        let ext = k.flags.0 & LLKHF_EXTENDED.0 != 0;
        if k.scanCode & 0x200 != 0 {
            return true; // synthetic LCtrl that AltGr sends on some layouts
        }
        let mut sc = (k.scanCode & 0xFF) as u16;
        if k.vkCode == VK_NUMLOCK.0 as u32 {
            sc = 0x45;
        } else if k.vkCode == VK_PAUSE.0 as u32 {
            sc = 0xE11D;
        } else {
            if sc == 0 {
                sc = unsafe { MapVirtualKeyW(k.vkCode, MAPVK_VK_TO_VSC_EX) } as u16;
                if sc == 0 {
                    return false;
                }
            }
            // The hook marks the right Shift as extended, which as a scancode (E0 36) is no key: a
            // Mac host dropped it, so the right Shift did nothing there.
            if ext && sc != SC_RSHIFT {
                sc |= 0xE000;
            }
        }

        let bit = match sc {
            SC_LCTRL | SC_RCTRL => 1,
            SC_LALT | SC_RALT => 2,
            SC_LSHIFT | SC_RSHIFT => 4,
            _ => 0,
        };
        if bit != 0 {
            let m = self.mods.get();
            self.mods.set(if up { m & !bit } else { m | bit });
        }

        if up {
            let mut sw = self.swallowed.borrow_mut();
            if let Some(i) = sw.iter().position(|s| *s == sc) {
                sw.swap_remove(i);
                return true;
            }
        } else if scancode_hotkey(sc).is_some() && Self::hotkey_mods_down() {
            self.swallowed.borrow_mut().push(sc);
            post(self.hwnd.0 as isize, WM_APP_HOTKEY, sc as usize);
            return true;
        }
        if !self.screen.input.get() {
            self.local_key(k);
            return false;
        }
        if !up && self.pastes_files(sc) {
            let mut sw = self.swallowed.borrow_mut();
            if !sw.contains(&sc) {
                sw.push(sc); // its key-up stays here too
                post(self.hwnd.0 as isize, WM_APP_PASTE, 0);
            }
            return true;
        }
        if (sc == 0x12 || sc == 0x32) && KEY_DIAG.fetch_add(1, Relaxed) < 40 {
            super::log_crumb(&format!(
                "key diag: sc=0x{sc:02x} vk=0x{:02x} up={up} flags=0x{:x} tracked_mods={} input={}",
                k.vkCode,
                k.flags.0,
                self.mods.get(),
                self.input().is_some()
            ));
        }
        if let Some(i) = self.input() {
            i.key(sc, !up);
        }
        true
    }
}

/// Process-wide Raw Input mouse registration (usage page 1, usage 2) shared across game-mode
/// windows. Only the active owner holds the OS registration; leaving hands it off to another live
/// game-mode window instead of revoking it for the whole process.
struct RawMouseState {
    owner: isize,
    /// Active game-mode HWNDs (most recently activated / entered last).
    active: Vec<isize>,
}

static RAW_MOUSE: Mutex<RawMouseState> = Mutex::new(RawMouseState { owner: 0, active: Vec::new() });
static CLIP_OWNER: AtomicIsize = AtomicIsize::new(0);
static ACTIVE_HOOKS: AtomicU32 = AtomicU32::new(0);

fn raw_mouse_reg(target: HWND, enable: bool) -> bool {
    let rid = RAWINPUTDEVICE {
        usUsagePage: 1, // generic desktop
        usUsage: 2,     // mouse
        dwFlags: if enable { RAWINPUTDEVICE_FLAGS(0) } else { RIDEV_REMOVE },
        hwndTarget: if enable { target } else { HWND::default() },
    };
    unsafe { RegisterRawInputDevices(&[rid], std::mem::size_of::<RAWINPUTDEVICE>() as u32).is_ok() }
}

fn raw_mouse_enter(hwnd: HWND) {
    let h = hwnd.0 as isize;
    if h == 0 {
        return;
    }
    let mut st = RAW_MOUSE.lock().unwrap_or_else(|e| e.into_inner());
    if st.owner == h && st.active.last() == Some(&h) {
        return;
    }
    st.active.retain(|&x| x != h);
    st.active.push(h);
    if st.owner != h && raw_mouse_reg(hwnd, true) {
        st.owner = h;
    }
}

fn raw_mouse_leave(hwnd: HWND) {
    let h = hwnd.0 as isize;
    if h == 0 {
        return;
    }
    let mut st = RAW_MOUSE.lock().unwrap_or_else(|e| e.into_inner());
    st.active.retain(|&x| x != h);
    if st.owner != h {
        return;
    }
    while let Some(&other) = st.active.last() {
        let target = HWND(other as *mut _);
        if unsafe { IsWindow(target).as_bool() } && raw_mouse_reg(target, true) {
            st.owner = other;
            return;
        }
        st.active.pop();
    }
    let _ = raw_mouse_reg(HWND::default(), false);
    st.owner = 0;
}

fn clip_acquire(hwnd: HWND, r: &RECT) {
    unsafe {
        if ClipCursor(Some(r)).is_ok() {
            CLIP_OWNER.store(hwnd.0 as isize, Relaxed);
        }
    }
}

fn clip_release(hwnd: HWND) {
    if CLIP_OWNER.compare_exchange(hwnd.0 as isize, 0, Relaxed, Relaxed).is_ok() {
        unsafe {
            let _ = ClipCursor(None);
        }
    }
}

/// Physical modifier state for local hotkeys, one bit per key: LCtrl RCtrl LAlt RAlt LShift RShift.
/// Tracked from every hook event, also while the window is in the background or a menu is open, so
/// no release is missed. (GetAsyncKeyState can't be used: keys the hook swallows never reach it.)
static HOOK_MODS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

fn track_mods(k: &KBDLLHOOKSTRUCT) {
    if k.scanCode & 0x200 != 0 {
        return; // synthetic LCtrl from AltGr
    }
    let bit = match VIRTUAL_KEY(k.vkCode as u16) {
        VK_LCONTROL => 1,
        VK_RCONTROL => 2,
        VK_LMENU => 4,
        VK_RMENU => 8,
        VK_LSHIFT => 16,
        VK_RSHIFT => 32,
        _ => return,
    };
    if k.flags.0 & LLKHF_UP.0 != 0 {
        HOOK_MODS.fetch_and(!bit, Relaxed);
    } else {
        HOOK_MODS.fetch_or(bit, Relaxed);
    }
}

/// Logged E / M key events (diagnostics for keys reported as not reaching the Mac).
static KEY_DIAG: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

unsafe extern "system" fn kb_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let _cb = CbGuard::enter(3, HWND::default(), code as u32, wparam.0, lparam.0 as usize);
    if code == HC_ACTION as i32 {
        track_mods(&*(lparam.0 as *const KBDLLHOOKSTRUCT));
        if let Some(ui) = ui() {
            if !ui.menu_open.get() && GetForegroundWindow() == ui.hwnd && !IsIconic(ui.hwnd).as_bool() {
                let k = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
                if ui.on_key(k) {
                    return LRESULT(1);
                }
            }
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

unsafe extern "system" fn bar_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let _cb = CbGuard::enter(2, hwnd, msg, wparam.0, lparam.0 as usize);
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            match ui() {
                Some(ui) => ui.paint_toast(hwnd),
                None => {
                    let mut ps = PAINTSTRUCT::default();
                    BeginPaint(hwnd, &mut ps);
                    let _ = EndPaint(hwnd, &ps);
                }
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe extern "system" fn edge_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let _cb = CbGuard::enter(5, hwnd, msg, wparam.0, lparam.0 as usize);
    // (Nothing to paint: show_edge hands Windows the picture.)
    let Some(ui) = ui().filter(|u| u.edge == hwnd) else {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    };
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_SETCURSOR => {
            SetCursor(ui.arrow);
            LRESULT(1)
        }
        WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_MOUSELEAVE | WM_CAPTURECHANGED => {
            ui.edge_mouse(msg, lo(lparam), hi(lparam));
            LRESULT(0)
        }
        WM_TIMER => {
            ui.edge_timer(wparam.0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// The video child: swap chain target and everything the mouse does to the Mac.
unsafe extern "system" fn video_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let _cb = CbGuard::enter(4, hwnd, msg, wparam.0, lparam.0 as usize);
    let Some(ui) = ui().filter(|u| u.video_wnd == hwnd) else {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    };
    match msg {
        WM_SIZE => {
            ui.shared.set_size(lo(lparam) as u16 as u32, hi(lparam) as u16 as u32);
            ui.refresh_cursor();
            if wparam.0 as u32 != SIZE_MINIMIZED {
                // Report the new video area once the drag settles; the host re-sizes the stream to it.
                SetTimer(ui.hwnd, 3, 400, None);
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_DROPFILES => {
            ui.on_drop(shell::dropped(wparam.0));
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            ui.pointer_moved((lo(lparam), hi(lparam)));
            if !ui.game.get() && ui.screen.input.get() {
                const MK_LBUTTON: usize = 0x0001;
                if ui.buttons.get() & 1 != 0 && (wparam.0 & MK_LBUTTON) == 0 {
                    // Self-heal a missed WM_LBUTTONUP so the Mac never gets stuck dragging.
                    ui.button(0, false, lparam);
                }
                if let Some(i) = ui.input() {
                    let (x, y) = ui.map(lo(lparam), hi(lparam));
                    if ui.last_mouse.get() != Some((x, y)) {
                        ui.last_mouse.set(Some((x, y)));
                        i.mouse_move(x, y);
                    }
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN | WM_LBUTTONUP => {
            ui.button(0, msg == WM_LBUTTONDOWN, lparam);
            LRESULT(0)
        }
        WM_RBUTTONDOWN | WM_RBUTTONUP => {
            ui.button(1, msg == WM_RBUTTONDOWN, lparam);
            LRESULT(0)
        }
        WM_MBUTTONDOWN | WM_MBUTTONUP => {
            ui.button(2, msg == WM_MBUTTONDOWN, lparam);
            LRESULT(0)
        }
        WM_XBUTTONDOWN | WM_XBUTTONUP => {
            let b = if (wparam.0 >> 16) & 0xFFFF == 1 { 3 } else { 4 };
            ui.button(b, msg == WM_XBUTTONDOWN, lparam);
            LRESULT(1)
        }
        WM_CAPTURECHANGED => {
            if ui.buttons.get() != 0 && HWND(lparam.0 as *mut _) != hwnd {
                // Capture stolen (e.g. a system dialog): lift buttons at current Mac pointer pos.
                if let Some(i) = ui.input() {
                    for b in 0..5u8 {
                        if ui.buttons.get() & (1 << b) != 0 {
                            i.mouse_button_here(b, false);
                        }
                    }
                }
                ui.buttons.set(0);
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            if (lparam.0 & 0xFFFF) as u32 == HTCLIENT {
                SetCursor(ui.current_cursor());
                LRESULT(1)
            } else {
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// How long a notice stays up: 4 s, longer for a long one (about 7 characters a second).
fn notice_time(text: &str) -> Duration {
    Duration::from_millis((text.chars().count() as u64 * 150).clamp(4_000, 12_000))
}

fn track_leave(hwnd: HWND, nonclient: bool) {
    let mut tme = TRACKMOUSEEVENT {
        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: if nonclient { TME_LEAVE | TME_NONCLIENT } else { TME_LEAVE },
        hwndTrack: hwnd,
        dwHoverTime: 0,
    };
    unsafe {
        let _ = TrackMouseEvent(&mut tme);
    }
}

fn caption_btn(ht: u32) -> Option<Btn> {
    match ht {
        HTMINBUTTON => Some(Btn::CapMin),
        HTMAXBUTTON => Some(Btn::CapMax),
        HTCLOSE => Some(Btn::CapClose),
        _ => None,
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let _cb = CbGuard::enter(1, hwnd, msg, wparam.0, lparam.0 as usize);
    let Some(ui) = ui() else {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    };
    if hwnd != ui.hwnd {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    match msg {
        // Drop the system caption (keep the side / bottom resize frame); our title bar is client area.
        WM_NCCALCSIZE if wparam.0 != 0 && !ui.fullscreen() => {
            let p = lparam.0 as *mut NCCALCSIZE_PARAMS;
            let top = (*p).rgrc[0].top;
            let r = DefWindowProcW(hwnd, msg, wparam, lparam);
            // Maximized windows hang over the screen edge by the frame thickness.
            (*p).rgrc[0].top = top + if IsZoomed(hwnd).as_bool() { ui.frame_thickness() } else { 0 };
            r
        }
        WM_NCHITTEST if !ui.fullscreen() => {
            let def = DefWindowProcW(hwnd, msg, wparam, lparam);
            if def.0 as u32 != HTCLIENT {
                return def;
            }
            let mut p = POINT { x: lo(lparam), y: hi(lparam) };
            let _ = ScreenToClient(hwnd, &mut p);
            let f = ui.frame_thickness();
            if !IsZoomed(hwnd).as_bool() && p.y < f {
                let (w, _) = ui.client_size();
                let ht = if p.x < f * 2 {
                    HTTOPLEFT
                } else if p.x >= w as i32 - f * 2 {
                    HTTOPRIGHT
                } else {
                    HTTOP
                };
                return LRESULT(ht as isize);
            }
            if p.y < ui.title_h() {
                let ht = match ui.title_hit(p.x, p.y) {
                    Some(Btn::CapMin) => HTMINBUTTON,
                    Some(Btn::CapMax) => HTMAXBUTTON, // Windows 11 shows snap layouts on hover
                    Some(Btn::CapClose) => HTCLOSE,
                    Some(_) => HTCLIENT,
                    None => HTCAPTION,
                };
                return LRESULT(ht as isize);
            }
            def
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            ui.paint_title();
            LRESULT(0)
        }
        WM_ACTIVATE => {
            let active = (wparam.0 & 0xFFFF) as u32 != WA_INACTIVE;
            ui.active.set(active);
            ui.invalidate_title();
            if active {
                ui.clip();
                ui.sync_local_files_if_needed();
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_SIZE => {
            let minimized = wparam.0 as u32 == SIZE_MINIMIZED;
            if ui.minimized.get() != minimized {
                ui.minimized.set(minimized);
                if let Some(i) = ui.input() {
                    i.set_visible(!minimized);
                }
                ui.keep_awake(!minimized);
                // A size from right before it was minimized, or a connection since, went unreported.
                SetTimer(hwnd, 3, 400, None);
            }
            if !minimized {
                ui.layout();
                ui.clip();
                ui.update_bar();
            }
            LRESULT(0)
        }
        WM_MOVE => {
            ui.clip();
            ui.update_bar();
            LRESULT(0)
        }
        // Mouse over our title bar (its client part: the toolbar buttons).
        WM_MOUSEMOVE => {
            track_leave(hwnd, false);
            ui.set_title_hover(ui.title_hit(lo(lparam), hi(lparam)));
            LRESULT(0)
        }
        WM_NCMOUSEMOVE => {
            track_leave(hwnd, true);
            ui.set_title_hover(caption_btn(wparam.0 as u32));
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_MOUSELEAVE | WM_NCMOUSELEAVE => {
            ui.refresh_title_hover();
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let hit = ui.title_hit(lo(lparam), hi(lparam));
            ui.title_press.set(hit);
            if hit.is_some() {
                SetCapture(hwnd);
            }
            ui.invalidate_title();
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if GetCapture() == hwnd {
                let _ = ReleaseCapture();
            }
            let pressed = ui.title_press.take();
            ui.invalidate_title();
            let hit = ui.title_hit(lo(lparam), hi(lparam));
            if let Some(b) = pressed.filter(|p| Some(*p) == hit) {
                let anchor = ui.title_button_rect(b);
                ui.act(b, anchor);
            }
            LRESULT(0)
        }
        // Caption buttons: handled here so DefWindowProc never draws classic ones.
        WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if caption_btn(wparam.0 as u32).is_some() => {
            ui.title_press.set(caption_btn(wparam.0 as u32));
            ui.invalidate_title();
            LRESULT(0)
        }
        WM_NCLBUTTONUP if caption_btn(wparam.0 as u32).is_some() => {
            let b = caption_btn(wparam.0 as u32).unwrap();
            let pressed = ui.title_press.take();
            ui.invalidate_title();
            if pressed == Some(b) {
                ui.act(b, RECT::default());
            }
            LRESULT(0)
        }
        WM_INPUT => {
            ui.on_raw_input(lparam);
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        // The wheel goes to the focus window (this one): forward it when over the video.
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL if !ui.screen.input.get() => {
            if ui.cursor_inside() {
                ui.hands_off();
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            if ui.cursor_inside() {
                if let Some(i) = ui.input() {
                    let d = ((wparam.0 >> 16) & 0xFFFF) as u16 as i16;
                    i.scroll(0, d, scroll_kind(d));
                }
            }
            LRESULT(0)
        }
        WM_MOUSEHWHEEL => {
            if ui.cursor_inside() {
                if let Some(i) = ui.input() {
                    let d = ((wparam.0 >> 16) & 0xFFFF) as u16 as i16;
                    i.scroll(d, 0, scroll_kind(d));
                }
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            if (lparam.0 & 0xFFFF) as u32 == HTCLIENT && HWND(wparam.0 as *mut _) == hwnd {
                SetCursor(ui.arrow);
                LRESULT(1)
            } else {
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
        }
        WM_SETFOCUS => {
            // Another window of this process (e.g. a sibling session) shares the active
            // WH_KEYBOARD_LL hook and may have swallowed keys that GetAsyncKeyState cannot see.
            if ACTIVE_HOOKS.load(Relaxed) == 0 || !Ui::same_process_window(HWND(wparam.0 as *mut _)) {
                Ui::resync_mods();
            }
            ui.clip();
            ui.sync_local_files_if_needed();
            LRESULT(0)
        }
        WM_KILLFOCUS => {
            ui.focus_lost();
            LRESULT(0)
        }
        WM_ACTIVATEAPP => {
            if wparam.0 == 0 {
                ui.focus_lost();
            }
            LRESULT(0)
        }
        WM_SYSCOMMAND if (wparam.0 & 0xFFF0) as u32 == SC_KEYMENU => LRESULT(0),
        WM_CLIPBOARDUPDATE => {
            ui.on_clipboard_update();
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == TIMER_CLIP_RETRY {
                let _ = KillTimer(hwnd, TIMER_CLIP_RETRY);
                ui.on_clipboard_update();
                ui.sync_local_files_if_needed();
            } else if wparam.0 == screen_card::TIMER_CARD {
                ui.hide_card();
            } else if wparam.0 == screen_card::TIMER_IDLE {
                ui.pointer_rested();
            } else if wparam.0 == TIMER_VIDEO_FREED {
                let _ = KillTimer(hwnd, TIMER_VIDEO_FREED);
                ui.layout();
            } else if wparam.0 == 3 {
                let _ = KillTimer(hwnd, 3);
                ui.send_viewport();
            } else if wparam.0 == 1 {
                ui.tick_stats();
                ui.update_title();
                ui.update_bar();
            } else {
                if ui.ctl.stop.load(Relaxed) {
                    let _ = DestroyWindow(hwnd);
                    return LRESULT(0);
                }
                let rev = ui.ctl.privacy_image_rev.load(Relaxed);
                if rev != ui.last_privacy_rev.get() {
                    ui.last_privacy_rev.set(rev);
                    if let Some(i) = ui.input() {
                        i.sync_privacy_image();
                    }
                }
                let expired = ui.notice.borrow().as_ref().is_some_and(|(n, t)| t.elapsed() > notice_time(n));
                if expired && !ui.pending.get() {
                    ui.clear_notice();
                }
            }
            LRESULT(0)
        }
        // The system switched light / dark (the title bar may follow it).
        WM_SETTINGCHANGE => {
            chrome::system_theme_changed();
            ui.invalidate_title();
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_DPICHANGED => {
            let r = &*(lparam.0 as *const RECT);
            let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
            let sc = ((wparam.0 & 0xFFFF) as f32 / 96.0).max(1.0);
            let old = ui.font.replace(make_font(sc));
            let _ = DeleteObject(old);
            let old = ui.glyph_font.replace(chrome::make_glyph_font(16.0 * sc));
            let _ = DeleteObject(old);
            let old = ui.cap_font.replace(chrome::make_glyph_font(10.0 * sc));
            let _ = DeleteObject(old);
            ui.bar_size.set((0, 0));
            ui.reset_overlay();
            ui.layout();
            ui.update_bar();
            LRESULT(0)
        }
        WM_APP_EVENTS => {
            ui.handle_events();
            LRESULT(0)
        }
        WM_APP_CONNECTED => {
            ui.on_connected();
            LRESULT(0)
        }
        WM_APP_HOTKEY => {
            ui.hotkey(wparam.0 as u16);
            LRESULT(0)
        }
        WM_APP_MENU => {
            ui.open_menu();
            LRESULT(0)
        }
        WM_APP_FATAL => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_APP_PING => {
            ui.shared.hb_ui.store(crate::net::now_us(), Relaxed);
            LRESULT(0)
        }
        WM_APP_VIDEO_STUCK => {
            ui.free_video();
            LRESULT(0)
        }
        WM_APP_FILES => {
            ui.on_files_link();
            LRESULT(0)
        }
        WM_APP_FILE_EVENTS => {
            ui.on_file_events();
            LRESULT(0)
        }
        WM_APP_HANDS_OFF => {
            ui.hands_off();
            LRESULT(0)
        }
        WM_APP_PASTE => {
            ui.on_paste_key();
            LRESULT(0)
        }
        WM_APP_NO_444 => {
            ui.on_no_444();
            LRESULT(0)
        }
        WM_APP_STREAM_SIZE => {
            let ss = ui.shared.stream_size.load(Relaxed);
            if ss != 0 {
                let (w, h) = ((ss >> 32) as u32, ss as u32);
                if w > 0 && h > 0 {
                    ui.video.set((w, h));
                    ui.refresh_cursor();
                }
            }
            LRESULT(0)
        }
        WM_APP_CLIP_IMAGE => {
            ui.on_host_image();
            LRESULT(0)
        }
        WM_APP_CLIP_NOTICE => {
            let msgs: Vec<String> = ui.clip_notices.lock().unwrap().drain(..).collect();
            for m in msgs {
                ui.set_notice(&m);
            }
            LRESULT(0)
        }
        WM_DROPFILES => {
            ui.on_drop(shell::dropped(wparam.0));
            LRESULT(0)
        }
        WM_DESTROY => {
            ui.shared.quit.store(true, Relaxed);
            // Ended here, not broken off: the host needn't keep the display for a reconnect.
            if ui.screen.on && ui.shared.fatal.lock().unwrap().is_none() {
                if let Some(i) = ui.input() {
                    i.end_second_screen();
                }
            }
            raw_mouse_leave(hwnd);
            clip_release(hwnd);
            // Remembered for this host's next session (the window still exists here).
            let fs = ui.saved.take();
            ui.place.capture(hwnd, fs.as_ref().map(|(_, wp)| wp));
            ui.saved.set(fs);
            if ui.clip_listening.get() {
                clipboard::listen(hwnd, false);
            }
            ui.ole_clip.shutdown();
            ui.local_shelf.clear();
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
