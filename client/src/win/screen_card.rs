//! This window as the host's second screen (副屏): the host's own mouse and keyboard work it, and
//! until the person allows it here this PC's do nothing in it but what they do on this PC. The
//! little it says over the picture, one line at a time (the Mac's twin: SecondScreenCard.swift): at
//! the edge where the host's pointer comes in, an arrow (at the start and when it was moved); and,
//! when someone clicks or types here, whose keyboard and mouse to use, with the two things they may
//! want instead.

use super::chrome::{inside, paint_buffered, rgb, round_fill, round_frame, text};
use super::*;
use uulan_core::second_screen::{self, Side};
use windows::Win32::System::Power::{SetThreadExecutionState, ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED};

pub(super) const CLASS: windows::core::PCWSTR = w!("uulan.card");
/// The card's time is up.
pub(super) const TIMER_CARD: usize = 6;
/// The pointer has rested: it leaves the picture.
pub(super) const TIMER_IDLE: usize = 7;
const ENTER: u32 = 7_000;
const HANDS_OFF: u32 = 5_000;
const IDLE: u32 = 2_500;

const BG: COLORREF = rgb(24, 24, 24);
const BORDER: COLORREF = rgb(80, 80, 80);
const TEXT: COLORREF = rgb(255, 255, 255);
const ARROW: COLORREF = rgb(107, 166, 255);
const BUTTON: COLORREF = rgb(62, 62, 62);
const BUTTON_HOVER: COLORREF = rgb(80, 80, 80);
const BUTTON_PRESS: COLORREF = rgb(48, 48, 48);

#[derive(Clone, Default)]
struct Words {
    text: String,
    /// The edge of the picture it is at, with an arrow the way the pointer comes.
    edge: Option<Side>,
    buttons: bool,
}

/// A second screen's state (all idle for an ordinary session).
#[derive(Default)]
pub(super) struct Screen {
    /// The card's window.
    pub wnd: Cell<HWND>,
    /// This session is a second screen.
    pub on: bool,
    /// The mouse and keyboard here work the host.
    pub input: Cell<bool>,
    /// Where the host has it (outer None: not said yet; inner: it has no other display).
    pub side: Cell<Option<Option<Side>>>,
    /// The pointer hasn't moved for a moment: it and the floating button are out of the way.
    pub idle: Cell<bool>,
    pointer: Cell<(i32, i32)>,
    words: RefCell<Words>,
    hover: Cell<Option<usize>>,
    press: Cell<Option<usize>>,
    shape: Cell<(i32, i32)>,
}

impl Screen {
    pub fn new(req: &SessionRequest) -> Self {
        let on = req.second_screen.is_some();
        Screen { on, input: Cell::new(!on || req.settings.second_screen_input), idle: Cell::new(on), ..Default::default() }
    }

    pub fn as_screen(&self) -> Option<session_ui::AsScreen> {
        self.on.then(|| session_ui::AsScreen { side: self.side.get().flatten(), input: self.input.get() })
    }
}

fn font(px: f32, weight: FONT_WEIGHT) -> HFONT {
    unsafe {
        CreateFontW(
            -(px.round() as i32),
            0,
            0,
            0,
            weight.0 as i32,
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

const ALLOW: &str = "允许在这里操作";
const END: &str = "结束";

struct Layout {
    size: (i32, i32),
    arrow: RECT,
    text: RECT,
    buttons: [RECT; 2],
}

impl Ui {
    /// This PC's display stays on while it is a screen that shows something (called on the
    /// window's thread, whose state it is).
    pub(super) fn keep_awake(&self, on: bool) {
        if self.screen.on {
            unsafe {
                SetThreadExecutionState(if on { ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED } else { ES_CONTINUOUS });
            }
        }
    }

    /// The host said where this screen is.
    pub(super) fn placed(&self, side: Option<Side>) {
        if self.screen.side.replace(Some(side)) != Some(side) {
            let text = second_screen::enter(&self.host_name(), side);
            self.show_card(Words { text, edge: side.map(Side::enters), buttons: false }, ENTER);
        }
    }

    /// Someone works this screen with the mouse or keyboard here, which it doesn't take.
    pub(super) fn hands_off(&self) {
        let text = second_screen::hands_off(&self.host_name());
        self.show_card(Words { text, edge: None, buttons: true }, HANDS_OFF);
    }

    /// Whether the mouse and keyboard here work the host.
    pub(super) fn set_screen_input(&self, on: bool) {
        if !self.screen.on {
            return;
        }
        if !on {
            self.focus_lost();
        }
        self.screen.input.set(on);
        if let Some(i) = self.input() {
            i.set_input_on(on);
        }
        self.hide_card();
        self.set_notice(&second_screen::input_note(&self.host_name(), on));
        self.refresh_cursor();
    }

    /// The mouse moved over the picture: the pointer and the floating button show, for a moment.
    pub(super) fn pointer_moved(&self, at: (i32, i32)) {
        // (Windows also says so when something under a resting pointer changes.)
        if !self.screen.on || self.screen.pointer.replace(at) == at {
            return;
        }
        unsafe {
            SetTimer(self.hwnd, TIMER_IDLE, IDLE, None);
        }
        if self.screen.idle.replace(false) {
            self.refresh_cursor();
            self.update_edge();
        }
    }

    pub(super) fn pointer_rested(&self) {
        unsafe {
            let _ = KillTimer(self.hwnd, TIMER_IDLE);
        }
        self.screen.idle.set(true);
        self.refresh_cursor();
        self.update_edge();
    }

    fn show_card(&self, words: Words, ms: u32) {
        *self.screen.words.borrow_mut() = words;
        self.screen.press.set(None);
        self.screen.hover.set(None);
        unsafe {
            SetTimer(self.hwnd, TIMER_CARD, ms, None);
        }
        self.place_card(true);
    }

    pub(super) fn hide_card(&self) {
        unsafe {
            let _ = KillTimer(self.hwnd, TIMER_CARD);
            let _ = ShowWindow(self.screen.wnd.get(), SW_HIDE);
        }
    }

    /// At its edge of the picture, or over the lower part. `show`: bring it up, else only where it is up.
    pub(super) fn place_card(&self, show: bool) {
        let wnd = self.screen.wnd.get();
        unsafe {
            if wnd.is_invalid() || !show && !IsWindowVisible(wnd).as_bool() {
                return;
            }
            if IsIconic(self.hwnd).as_bool() || !IsWindowVisible(self.hwnd).as_bool() {
                return self.hide_card();
            }
            let mut vr = RECT::default();
            let _ = GetWindowRect(self.video_wnd, &mut vr);
            let (w, h) = self.card_layout().size;
            let margin = (10.0 * self.scale()) as i32;
            let mid = (vr.left + (vr.right - vr.left - w) / 2, vr.top + (vr.bottom - vr.top - h) / 2);
            let (x, y) = match self.screen.words.borrow().edge {
                Some(Side::Left) => (vr.left + margin, mid.1),
                Some(Side::Right) => (vr.right - w - margin, mid.1),
                Some(Side::Above) => (mid.0, vr.top + margin),
                Some(Side::Below) => (mid.0, vr.bottom - h - margin),
                None => (mid.0, vr.bottom - h - (vr.bottom - vr.top) * 8 / 100),
            };
            let z = if IsWindowVisible(wnd).as_bool() { SWP_NOZORDER } else { SET_WINDOW_POS_FLAGS(0) };
            let _ = SetWindowPos(wnd, HWND_TOP, x, y.max(vr.top), w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW | z);
            if self.screen.shape.replace((w, h)) != (w, h) {
                let r = (24.0 * self.scale()) as i32;
                SetWindowRgn(wnd, CreateRoundRectRgn(0, 0, w + 1, h + 1, r, r), true);
            }
            let _ = InvalidateRect(wnd, None, false);
        }
    }

    fn measure(&self, s: &str, f: HFONT) -> i32 {
        unsafe {
            let hdc = GetDC(self.hwnd);
            let old = SelectObject(hdc, f);
            let mut sz = SIZE::default();
            let w: Vec<u16> = s.encode_utf16().collect();
            if !w.is_empty() {
                let _ = GetTextExtentPoint32W(hdc, &w, &mut sz);
            }
            SelectObject(hdc, old);
            ReleaseDC(self.hwnd, hdc);
            sz.cx
        }
    }

    /// All in one line; an arrow up or down goes above or below the words, towards its edge.
    fn card_layout(&self) -> Layout {
        let s = self.scale();
        let px = |v: f32| (v * s).round() as i32;
        let words = self.screen.words.borrow();
        let f = font(15.0 * s, FW_MEDIUM);
        let text_w = self.measure(&words.text, f);
        unsafe {
            let _ = DeleteObject(f);
        }
        let mut vr = RECT::default();
        unsafe {
            let _ = GetWindowRect(self.video_wnd, &mut vr);
        }
        let (gap, pad, icon, line, button_h) = (px(12.0), (px(18.0), px(12.0)), px(26.0), px(24.0), px(34.0));
        let button = [ALLOW, END].map(|t| self.text_width(t) + px(32.0));
        let buttons_w = if words.buttons { gap + button[0] + gap + button[1] } else { 0 };
        let sideways = matches!(words.edge, Some(Side::Left | Side::Right));
        let upright = matches!(words.edge, Some(Side::Above | Side::Below));
        let rest = buttons_w + if sideways { icon + gap } else { 0 } + 2 * pad.0;
        let text_w = text_w.min((vr.right - vr.left - px(40.0) - rest).max(px(60.0)));
        let inner_h = if upright { line + px(4.0) + icon } else if words.buttons { button_h } else { line };
        let size = (text_w + rest, inner_h + 2 * pad.1);
        let at = |x: i32, y: i32, w: i32, h: i32| RECT { left: x, top: y, right: x + w, bottom: y + h };
        let mid = |h: i32| (size.1 - h) / 2;

        let mut x = pad.0;
        let mut arrow = RECT::default();
        if words.edge == Some(Side::Left) {
            arrow = at(x, mid(icon), icon, icon);
            x += icon + gap;
        }
        let text_y = match words.edge {
            Some(Side::Above) => pad.1 + icon + px(4.0),
            Some(Side::Below) => pad.1,
            _ => mid(line),
        };
        let text = at(x, text_y, text_w, line);
        x += text_w + gap;
        match words.edge {
            Some(Side::Right) => arrow = at(x, mid(icon), icon, icon),
            Some(Side::Above) => arrow = at((size.0 - icon) / 2, pad.1, icon, icon),
            Some(Side::Below) => arrow = at((size.0 - icon) / 2, size.1 - pad.1 - icon, icon, icon),
            _ => {}
        }
        let mut buttons = [RECT::default(); 2];
        if words.buttons {
            for (rc, w) in buttons.iter_mut().zip(button) {
                *rc = at(x, mid(button_h), w, button_h);
                x += w + gap;
            }
        }
        Layout { size, arrow, text, buttons }
    }

    fn paint_card(&self) {
        let s = self.scale();
        let l = self.card_layout();
        let words = self.screen.words.borrow().clone();
        unsafe {
            paint_buffered(self.screen.wnd.get(), None, |hdc, rc| {
                chrome::fill(hdc, &rc, BG);
                round_frame(hdc, &rc, (24.0 * s) as i32, BG, BORDER);
                let medium = font(15.0 * s, FW_MEDIUM);
                let old = SelectObject(hdc, medium);
                text(hdc, &words.text, &l.text, TEXT, DT_CENTER | DT_END_ELLIPSIS);
                // The way the pointer comes: away from the edge.
                let arrow = words.edge.map(|e| match e {
                    Side::Left => "→",
                    Side::Right => "←",
                    Side::Above => "↓",
                    Side::Below => "↑",
                });
                if let Some(a) = arrow {
                    let bold = font(24.0 * s, FW_BOLD);
                    SelectObject(hdc, bold);
                    text(hdc, a, &l.arrow, ARROW, DT_CENTER);
                    SelectObject(hdc, medium);
                    let _ = DeleteObject(bold);
                }
                if words.buttons {
                    SelectObject(hdc, self.font.get());
                    for (i, (rc, label)) in l.buttons.iter().zip([ALLOW, END]).enumerate() {
                        let (hover, press) = (self.screen.hover.get() == Some(i), self.screen.press.get() == Some(i));
                        let bg = if press { BUTTON_PRESS } else if hover { BUTTON_HOVER } else { BUTTON };
                        round_fill(hdc, rc, (12.0 * s) as i32, bg);
                        text(hdc, label, rc, TEXT, DT_CENTER);
                    }
                }
                SelectObject(hdc, old);
                let _ = DeleteObject(medium);
            });
        }
    }

    fn card_mouse(&self, msg: u32, x: i32, y: i32) {
        let at = self.card_layout().buttons.iter().position(|b| inside(b, x, y));
        let wnd = self.screen.wnd.get();
        match msg {
            WM_MOUSEMOVE => {
                track_leave(wnd, false);
                self.screen.hover.set(at);
            }
            WM_LBUTTONDOWN => self.screen.press.set(at),
            WM_LBUTTONUP => {
                let hit = self.screen.press.take().filter(|p| Some(*p) == at);
                match hit {
                    Some(0) => return self.run_cmd(Cmd::ScreenInput),
                    Some(_) => return self.run_cmd(Cmd::Disconnect),
                    None => {}
                }
            }
            _ => {
                self.screen.hover.set(None);
                self.screen.press.set(None);
            }
        }
        unsafe {
            let _ = InvalidateRect(wnd, None, false);
        }
    }

    /// A key while the host doesn't take this PC's: it stays this PC's own, and a key that types
    /// or steers gets the reason why nothing happens here.
    pub(super) fn local_key(&self, k: &KBDLLHOOKSTRUCT) {
        let held = |vk: VIRTUAL_KEY| unsafe { GetAsyncKeyState(vk.0 as i32) } as u16 & 0x8000 != 0;
        let typing = matches!(k.vkCode, 0x08 | 0x09 | 0x0D | 0x1B | 0x20..=0x28 | 0x2D | 0x2E | 0x30..=0x5A | 0x60..=0x6F | 0xBA..=0xDF | 0xE5);
        if k.flags.0 & LLKHF_UP.0 == 0 && typing && ![VK_CONTROL, VK_MENU, VK_LWIN, VK_RWIN].into_iter().any(held) {
            // Not from inside the hook.
            post(self.hwnd.0 as isize, WM_APP_HANDS_OFF, 0);
        }
    }
}

pub(super) unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let _cb = CbGuard::enter(6, hwnd, msg, wparam.0, lparam.0 as usize);
    let Some(ui) = ui().filter(|u| u.screen.wnd.get() == hwnd) else {
        if msg == WM_PAINT {
            let mut ps = PAINTSTRUCT::default();
            BeginPaint(hwnd, &mut ps);
            let _ = EndPaint(hwnd, &ps);
            return LRESULT(0);
        }
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    };
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        // In the way of the mouse only while it has buttons.
        WM_NCHITTEST => LRESULT(if ui.screen.words.borrow().buttons { HTCLIENT as isize } else { HTTRANSPARENT as isize }),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            ui.paint_card();
            LRESULT(0)
        }
        WM_SETCURSOR => {
            SetCursor(ui.arrow);
            LRESULT(1)
        }
        WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_MOUSELEAVE => {
            ui.card_mouse(msg, lo(lparam), hi(lparam));
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
