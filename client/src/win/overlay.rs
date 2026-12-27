//! What lies on the video in fullscreen (UI_SPEC.md, 全屏), each in an owned, non-activating popup:
//! - the floating button: a small square at an edge of the screen that opens 控制中心. Left alone
//!   it slides behind the edge but for a lip; it can be dragged to any edge (`uulan_core::overlay`).
//! - the statistics panel: translucent, bottom right, clicks go through it.

use super::*;
use chrome::{fill, inside, paint_buffered, rgb, text};
use picture::Look;
use uulan_core::config::EdgeSide;
use uulan_core::overlay::{dock, fab, StatsView, FAB_MARGIN, FAB_SIZE};

#[path = "fab.rs"]
mod picture;

const STATS_CLASS: windows::core::PCWSTR = w!("uulan.stats");
/// Shown in full this long when it comes up, and after the pointer has left it.
const FIRST_MS: u32 = 4000;
const LEAVE_MS: u32 = 900;
/// The slide takes about 10 steps of 15 ms.
const STEP: f32 = 0.1;
const TIMER_TUCK: usize = 1;
const TIMER_SLIDE: usize = 2;

/// The statistics panel (logical px).
const PAD_X: f32 = 14.0;
const PAD_Y: f32 = 10.0;
const LINE: f32 = 20.0;
const COLUMN_GAP: f32 = 14.0;
const STATS_RADIUS: f32 = 12.0;
/// Above the host's taskbar, or its Dock's lower half.
const MARGIN: (f32, f32) = (16.0, 64.0);
const STATS_ALPHA: u8 = 196;

/// A press on the floating button: the pointer and the button's corner then, on the screen.
#[derive(Clone, Copy)]
struct Press {
    at: POINT,
    corner: (i32, i32),
    /// It has moved: the button goes along.
    dragging: bool,
}

#[derive(Default)]
pub(super) struct Overlay {
    /// 1 all of the button shows, 0 tucked away; and which of the two it goes to.
    out: Cell<f32>,
    to: Cell<f32>,
    hover: Cell<bool>,
    press: Cell<Option<Press>>,
    /// The menu is open from the button (drawn lit).
    menu: Cell<bool>,
    /// Dropped: how far it still is from its place at the edge.
    glide: Cell<(f32, f32)>,
    /// The visible part's offset in the button.
    cut: Cell<(i32, i32)>,
    /// The panel; created on first use.
    stats: Cell<HWND>,
    stats_size: Cell<(i32, i32)>,
    pub(super) view: RefCell<StatsView>,
}

impl Ui {
    fn monitor_rect(&self) -> RECT {
        unsafe {
            let mon = MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(mon, &mut mi);
            mi.rcMonitor
        }
    }

    /// Fullscreen, on the screen, and not in game mode: there nothing lies on the picture (a
    /// popup over the swap chain costs a frame or two, and the mouse is locked anyway).
    fn overlay_shows(&self) -> bool {
        self.fullscreen() && !self.game.get() && unsafe { IsWindowVisible(self.hwnd).as_bool() && !IsIconic(self.hwnd).as_bool() }
    }

    /// The window changed its scale or its monitor: everything is laid out anew.
    pub(super) fn reset_overlay(&self) {
        self.overlay.glide.set((0.0, 0.0));
        self.overlay.stats_size.set((0, 0));
    }

    // ---- floating button ------------------------------------------------------------

    fn fab_size(&self) -> i32 {
        (FAB_SIZE * self.scale()).round() as i32
    }

    pub(super) fn update_edge(&self) {
        let o = &self.overlay;
        // On a second screen even its lip would lie over the desktop's windows: only while the
        // mouse here moves.
        let away = self.screen.on && self.screen.idle.get() && !o.menu.get() && !o.hover.get();
        if !(self.overlay_shows() && self.req.borrow().settings.show_toolbar) || away {
            unsafe {
                let _ = ShowWindow(self.edge, SW_HIDE);
                let _ = KillTimer(self.edge, TIMER_TUCK);
                let _ = KillTimer(self.edge, TIMER_SLIDE);
            }
            o.hover.set(false);
            return;
        }
        if unsafe { !IsWindowVisible(self.edge).as_bool() } {
            // Coming up: all of it for a moment, so that one sees where it is.
            o.out.set(1.0);
            o.to.set(1.0);
            self.tuck_in(FIRST_MS);
        }
        if !o.press.get().is_some_and(|p| p.dragging) {
            self.place_edge();
        }
    }

    /// Puts the button where the settings say, as far out as it is now.
    fn place_edge(&self) {
        let o = &self.overlay;
        let mon = self.monitor_rect();
        let size = self.fab_size();
        let (side, pos) = {
            let r = self.req.borrow();
            (r.settings.edge_side, r.settings.edge_pos)
        };
        let f = fab(side, pos, size, self.edge_out(), (mon.right - mon.left, mon.bottom - mon.top));
        let (gx, gy) = o.glide.get();
        self.show_edge(mon.left + f.x + gx as i32, mon.top + f.y + gy as i32, f.w, f.h, (f.cut_x, f.cut_y));
    }

    /// How far out it is, slow at both ends of the slide.
    fn edge_out(&self) -> f32 {
        let t = self.overlay.out.get();
        t * t * (3.0 - 2.0 * t)
    }

    /// Draws the visible part and puts it on the screen, both at once (`fab.rs` has the picture).
    fn show_edge(&self, x: i32, y: i32, w: i32, h: i32, cut: (i32, i32)) {
        let o = &self.overlay;
        let look = if o.menu.get() {
            Look::Menu
        } else if o.press.get().is_some() {
            Look::Press
        } else if o.hover.get() {
            Look::Hover
        } else {
            Look::Idle
        };
        let toward = match self.req.borrow().settings.edge_side {
            EdgeSide::Top => (0.0, -1.0),
            EdgeSide::Bottom => (0.0, 1.0),
            EdgeSide::Left => (-1.0, 0.0),
            EdgeSide::Right => (1.0, 0.0),
        };
        if w <= 0 || h <= 0 {
            return;
        }
        o.cut.set(cut);
        let px = picture::paint(self.scale(), (cut.0, cut.1, w, h), look, self.edge_out(), toward);
        unsafe {
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h, // top-down
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
            let Ok(bmp) = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else { return };
            if !bits.is_null() {
                std::ptr::copy_nonoverlapping(px.as_ptr(), bits as *mut u32, px.len());
                let dc = CreateCompatibleDC(None);
                let old = SelectObject(dc, bmp);
                let blend = BLENDFUNCTION {
                    BlendOp: AC_SRC_OVER as u8,
                    SourceConstantAlpha: 255,
                    AlphaFormat: AC_SRC_ALPHA as u8,
                    ..Default::default()
                };
                let _ = UpdateLayeredWindow(
                    self.edge,
                    None,
                    Some(&POINT { x, y }),
                    Some(&SIZE { cx: w, cy: h }),
                    dc,
                    Some(&POINT::default()),
                    COLORREF(0),
                    Some(&blend),
                    ULW_ALPHA,
                );
                SelectObject(dc, old);
                let _ = DeleteDC(dc);
            }
            let _ = DeleteObject(bmp);
            if !IsWindowVisible(self.edge).as_bool() {
                // Coming up: on top of the session window (its owner), which may have been raised
                // over it in the meantime.
                let keep = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW;
                let _ = SetWindowPos(self.edge, HWND_TOP, 0, 0, 0, 0, keep);
            }
        }
    }

    /// Its look changed.
    fn redraw_edge(&self) {
        if !self.overlay.press.get().is_some_and(|p| p.dragging) {
            self.place_edge();
        }
    }

    /// It slides away in `ms`, unless the pointer is on it then.
    fn tuck_in(&self, ms: u32) {
        unsafe {
            SetTimer(self.edge, TIMER_TUCK, ms, None);
        }
    }

    fn slide_to(&self, to: f32) {
        self.overlay.to.set(to);
        if self.overlay.out.get() != to {
            unsafe {
                SetTimer(self.edge, TIMER_SLIDE, 15, None);
            }
        }
    }

    fn pointer_on_edge(&self) -> bool {
        let (mut p, mut r) = (POINT::default(), RECT::default());
        unsafe {
            let _ = GetCursorPos(&mut p);
            let _ = GetWindowRect(self.edge, &mut r);
        }
        inside(&r, p.x, p.y)
    }

    pub(super) fn edge_timer(&self, id: usize) {
        let o = &self.overlay;
        unsafe {
            if id == TIMER_TUCK {
                if o.menu.get() || o.press.get().is_some() || self.pointer_on_edge() {
                    return self.tuck_in(LEAVE_MS);
                }
                let _ = KillTimer(self.edge, TIMER_TUCK);
                o.hover.set(false);
                self.slide_to(0.0);
            } else if id == TIMER_SLIDE {
                let (out, to) = (o.out.get(), o.to.get());
                let next = if out < to { (out + STEP).min(to) } else { (out - STEP).max(to) };
                o.out.set(next);
                let (gx, gy) = o.glide.get();
                let near = gx.abs().max(gy.abs()) < 2.0;
                o.glide.set(if near { (0.0, 0.0) } else { (gx * 0.65, gy * 0.65) });
                if next == to && near {
                    let _ = KillTimer(self.edge, TIMER_SLIDE);
                }
                if !o.press.get().is_some_and(|p| p.dragging) {
                    self.place_edge();
                }
            }
        }
    }

    /// 控制中心 next to the button, away from its edge; lit while it is open.
    pub(super) fn open_edge_menu(&self) {
        let o = &self.overlay;
        o.menu.set(true);
        o.hover.set(false);
        o.out.set(1.0);
        o.to.set(1.0);
        self.place_edge();
        let mut r = RECT::default();
        unsafe {
            let _ = GetWindowRect(self.edge, &mut r);
        }
        // The button itself, without the room around it.
        let room = (FAB_MARGIN * self.scale()) as i32;
        r = RECT { left: r.left + room, top: r.top + room, right: r.right - room, bottom: r.bottom - room };
        let mon = self.monitor_rect();
        let right = (r.left + r.right) / 2 > (mon.left + mon.right) / 2;
        let low = (r.top + r.bottom) / 2 > (mon.top + mon.bottom) / 2;
        let gap = (6.0 * self.scale()) as i32;
        use EdgeSide::*;
        let side = self.req.borrow().settings.edge_side;
        let x = match side {
            Left => r.right + gap,
            Right => r.left - gap,
            _ if right => r.right,
            _ => r.left,
        };
        let y = match side {
            Top => r.bottom + gap,
            Bottom => r.top - gap,
            _ if low => r.bottom,
            _ => r.top,
        };
        let h = if right { TPM_RIGHTALIGN } else { TPM_LEFTALIGN };
        let v = if low { TPM_BOTTOMALIGN } else { TPM_TOPALIGN };
        self.popup_menu_aligned(MenuKind::Full, POINT { x, y }, h | v);
        if chrome::ui_alive() {
            o.menu.set(false);
            self.update_edge();
            self.tuck_in(LEAVE_MS);
        }
    }

    pub(super) fn edge_mouse(&self, msg: u32, x: i32, y: i32) {
        let o = &self.overlay;
        let mut at = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut at);
        }
        match msg {
            WM_MOUSEMOVE => {
                track_leave(self.edge, false);
                if let Some(p) = o.press.get() {
                    let (dx, dy) = (at.x - p.at.x, at.y - p.at.y);
                    if p.dragging || dx.abs().max(dy.abs()) > (4.0 * self.scale()) as i32 {
                        // It goes along with the pointer, on this screen only.
                        o.press.set(Some(Press { dragging: true, ..p }));
                        o.out.set(1.0);
                        let (mon, size) = (self.monitor_rect(), self.fab_size());
                        let nx = (p.corner.0 + dx).clamp(mon.left, (mon.right - size).max(mon.left));
                        let ny = (p.corner.1 + dy).clamp(mon.top, (mon.bottom - size).max(mon.top));
                        self.show_edge(nx, ny, size, size, (0, 0));
                    }
                    return;
                }
                if !o.hover.replace(true) {
                    self.redraw_edge();
                }
                self.slide_to(1.0);
                self.tuck_in(LEAVE_MS);
            }
            WM_LBUTTONDOWN => {
                let mut r = RECT::default();
                let (cx, cy) = o.cut.get();
                unsafe {
                    SetCapture(self.edge);
                    let _ = GetWindowRect(self.edge, &mut r);
                }
                o.press.set(Some(Press { at, corner: (r.left - cx, r.top - cy), dragging: false }));
                o.glide.set((0.0, 0.0));
                self.redraw_edge();
            }
            WM_LBUTTONUP => {
                // (Taken first: letting go of the capture says WM_CAPTURECHANGED right away.)
                let press = o.press.take();
                unsafe {
                    let _ = ReleaseCapture();
                }
                let Some(p) = press else { return };
                if p.dragging {
                    let mon = self.monitor_rect();
                    let mut r = RECT::default();
                    unsafe {
                        let _ = GetWindowRect(self.edge, &mut r);
                    }
                    let center = ((r.left + r.right) / 2 - mon.left, (r.top + r.bottom) / 2 - mon.top);
                    let (side, pos) = dock(center, (mon.right - mon.left, mon.bottom - mon.top));
                    {
                        let mut req = self.req.borrow_mut();
                        (req.settings.edge_side, req.settings.edge_pos) = (side, pos);
                    }
                    // From here to its place at the edge.
                    let (sw, sh) = (mon.right - mon.left, mon.bottom - mon.top);
                    let f = fab(side, pos, self.fab_size(), 1.0, (sw, sh));
                    o.glide.set(((r.left - mon.left - f.x) as f32, (r.top - mon.top - f.y) as f32));
                    o.to.set(1.0);
                    unsafe {
                        SetTimer(self.edge, TIMER_SLIDE, 15, None);
                    }
                    self.place_edge();
                    self.tuck_in(LEAVE_MS);
                    self.report_settings();
                    return;
                }
                self.redraw_edge();
                let mut rc = RECT::default();
                unsafe {
                    let _ = GetClientRect(self.edge, &mut rc);
                }
                if inside(&rc, x, y) {
                    self.open_edge_menu();
                }
            }
            WM_MOUSELEAVE => {
                if o.hover.replace(false) {
                    self.redraw_edge();
                }
                self.tuck_in(LEAVE_MS);
            }
            // The press was taken away (another window came up): it is no click.
            WM_CAPTURECHANGED => {
                if o.press.take().is_some() {
                    self.place_edge();
                    self.tuck_in(LEAVE_MS);
                }
            }
            _ => {}
        }
    }

    // ---- statistics panel -------------------------------------------------------------

    pub(super) fn update_stats_panel(&self) {
        let o = &self.overlay;
        let rows = o.view.borrow().rows();
        if !(self.overlay_shows() && !self.screen.on && self.req.borrow().settings.show_stats && o.view.borrow().width > 0) {
            let w = o.stats.get();
            if !w.is_invalid() {
                unsafe {
                    let _ = ShowWindow(w, SW_HIDE);
                }
            }
            return;
        }
        let wnd = self.stats_wnd();
        if wnd.is_invalid() {
            return;
        }
        let s = self.scale();
        let px = |v: f32| (v * s).round() as i32;
        let names = rows.iter().map(|r| self.text_width(r.0)).max().unwrap_or(0);
        let values = rows.iter().map(|r| self.text_width(&r.1)).max().unwrap_or(0);
        let size = o.stats_size.get();
        // It only grows: a digit more or less doesn't make it jump about.
        let w = (names + values + px(2.0 * PAD_X + COLUMN_GAP)).max(size.0);
        let h = rows.len() as i32 * px(LINE) + 2 * px(PAD_Y);
        let mon = self.monitor_rect();
        unsafe {
            // Under the floating button, over the session window (their owner).
            let shown = IsWindowVisible(wnd).as_bool();
            let above = if IsWindowVisible(self.edge).as_bool() { self.edge } else { HWND_TOP };
            let z = if shown { SWP_NOZORDER } else { SET_WINDOW_POS_FLAGS(0) };
            let (x, y) = (mon.right - w - px(MARGIN.0), mon.bottom - h - px(MARGIN.1));
            let _ = SetWindowPos(wnd, above, x, y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW | z);
            if size != (w, h) {
                o.stats_size.set((w, h));
                let r = px(STATS_RADIUS);
                SetWindowRgn(wnd, CreateRoundRectRgn(0, 0, w + 1, h + 1, r, r), true);
            }
            let _ = InvalidateRect(wnd, None, false);
        }
    }

    fn paint_stats_panel(&self, hwnd: HWND) {
        let rows = self.overlay.view.borrow().rows();
        let s = self.scale();
        let px = |v: f32| (v * s).round() as i32;
        unsafe {
            paint_buffered(hwnd, None, |hdc, rc| {
                fill(hdc, &rc, rgb(24, 24, 24));
                let old = SelectObject(hdc, self.font.get());
                for (k, (name, value)) in rows.iter().enumerate() {
                    let top = px(PAD_Y) + k as i32 * px(LINE);
                    let line = RECT { left: px(PAD_X), top, right: rc.right - px(PAD_X), bottom: top + px(LINE) };
                    text(hdc, name, &line, rgb(178, 178, 178), DT_LEFT);
                    text(hdc, value, &line, rgb(255, 255, 255), DT_RIGHT);
                }
                SelectObject(hdc, old);
            });
        }
    }

    fn stats_wnd(&self) -> HWND {
        let w = self.overlay.stats.get();
        if !w.is_invalid() {
            return w;
        }
        static CLASS: OnceLock<bool> = OnceLock::new();
        unsafe {
            let Ok(hinst) = GetModuleHandleW(None).map(HINSTANCE::from) else { return HWND::default() };
            let registered = *CLASS.get_or_init(|| {
                let c = WNDCLASSEXW {
                    cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                    lpfnWndProc: Some(stats_proc),
                    hInstance: hinst,
                    hCursor: self.arrow,
                    lpszClassName: STATS_CLASS,
                    ..Default::default()
                };
                RegisterClassExW(&c) != 0
            });
            if !registered {
                return HWND::default();
            }
            let w = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT,
                STATS_CLASS,
                w!(""),
                WS_POPUP,
                0,
                0,
                10,
                10,
                self.hwnd,
                None,
                hinst,
                None,
            )
            .unwrap_or_default();
            if !w.is_invalid() {
                let _ = SetLayeredWindowAttributes(w, COLORREF(0), STATS_ALPHA, LWA_ALPHA);
            }
            self.overlay.stats.set(w);
            w
        }
    }
}

unsafe extern "system" fn stats_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let _cb = CbGuard::enter(7, hwnd, msg, wparam.0, lparam.0 as usize);
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            match ui().filter(|u| u.overlay.stats.get() == hwnd) {
                Some(ui) => ui.paint_stats_panel(hwnd),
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
