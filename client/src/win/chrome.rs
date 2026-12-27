//! Window chrome, drawn by us:
//! - window mode: a title bar that carries the toolbar and the min / max / close buttons, so
//!   nothing covers the video;
//! - a click-through toast for short notices.
//! (Fullscreen has the floating button and the statistics panel: overlay.rs.)

use super::*;

pub(super) const TITLE_H: f32 = 34.0;
const CAP_W: f32 = 46.0;
/// 控制中心 (Equalizer), in the title bar and on the fullscreen floating button.
pub(super) const GLYPH_CENTER: u16 = 0xE9E9;

pub(super) const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(r as u32 | (g as u32) << 8 | (b as u32) << 16)
}
const CLOSE_HOVER: COLORREF = rgb(196, 43, 28);
const CLOSE_PRESS: COLORREF = rgb(150, 30, 20);
const WHITE: COLORREF = rgb(255, 255, 255);

/// Colors of the title bar (light or dark, after the app's appearance) and of what lies on the
/// video (always dark).
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Pal {
    pub(super) bg: COLORREF,
    pub(super) hover: COLORREF,
    pub(super) press: COLORREF,
    /// A toggle that is on.
    pub(super) active: COLORREF,
    pub(super) text: COLORREF,
    pub(super) dim: COLORREF,
    pub(super) accent: COLORREF,
    /// The current display's tab.
    pub(super) tab: COLORREF,
    pub(super) tab_border: COLORREF,
}

pub(super) const DARK: Pal = Pal {
    bg: rgb(32, 32, 32),
    hover: rgb(55, 55, 55),
    press: rgb(68, 68, 68),
    active: rgb(38, 56, 74),
    text: rgb(235, 235, 235),
    dim: rgb(150, 150, 150),
    accent: rgb(96, 205, 255),
    tab: rgb(58, 58, 58),
    tab_border: rgb(74, 74, 74),
};

const LIGHT: Pal = Pal {
    bg: rgb(243, 243, 243),
    hover: rgb(228, 228, 228),
    press: rgb(214, 214, 214),
    active: rgb(218, 232, 248),
    text: rgb(27, 27, 27),
    dim: rgb(105, 105, 105),
    accent: rgb(0, 95, 184),
    tab: rgb(255, 255, 255),
    tab_border: rgb(208, 208, 208),
};

/// 0: not read yet, 1: light, 2: dark.
static SYSTEM_LIGHT: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// The system's light / dark setting changed (WM_SETTINGCHANGE "ImmersiveColorSet").
pub(super) fn system_theme_changed() {
    SYSTEM_LIGHT.store(0, Relaxed);
}

fn system_light() -> bool {
    match SYSTEM_LIGHT.load(Relaxed) {
        1 => true,
        2 => false,
        _ => {
            use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
            let mut v: u32 = 0;
            let mut n = 4u32;
            let r = unsafe {
                RegGetValueW(
                    HKEY_CURRENT_USER,
                    w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
                    w!("AppsUseLightTheme"),
                    RRF_RT_REG_DWORD,
                    None,
                    Some(&mut v as *mut u32 as *mut core::ffi::c_void),
                    Some(&mut n),
                )
            };
            // No value (older Windows): light, Windows' default.
            let light = r.is_err() || v != 0;
            SYSTEM_LIGHT.store(if light { 1 } else { 2 }, Relaxed);
            light
        }
    }
}

/// The title bar follows the app's appearance (设置 › 外观), by default the system's.
pub(super) fn title_light() -> bool {
    match uulan_core::config::Appearance::current() {
        uulan_core::config::Appearance::Light => true,
        uulan_core::config::Appearance::Dark => false,
        uulan_core::config::Appearance::System => system_light(),
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Btn {
    Tool(Tool),
    /// Display tab: index into the host's display list.
    Display(usize),
    CapMin,
    CapMax,
    CapClose,
}

impl Btn {
    fn caption(self) -> bool {
        matches!(self, Btn::CapMin | Btn::CapMax | Btn::CapClose)
    }
}

#[derive(Clone, Copy)]
pub(super) struct Item {
    pub btn: Btn,
    glyph: u16,
    label: &'static str,
    active: bool,
}

/// A laid-out button: item, rectangle (client coordinates of its window), label shown.
pub(super) type Placed = (Item, RECT, bool);

/// A laid-out display tab.
pub(super) struct TabPlaced {
    k: usize,
    text: String,
    rc: RECT,
    current: bool,
}

/// Icon font: Segoe Fluent Icons (Windows 11), else Segoe MDL2 Assets (same code points).
pub(super) fn make_glyph_font(px: f32) -> HFONT {
    glyph_font(px, CLEARTYPE_QUALITY)
}

fn glyph_font(px: f32, quality: FONT_QUALITY) -> HFONT {
    unsafe {
        for face in ["Segoe Fluent Icons", "Segoe MDL2 Assets"] {
            let f = CreateFontW(
                -(px.round() as i32),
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
                quality.0 as u32,
                (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
                &HSTRING::from(face),
            );
            let hdc = GetDC(None);
            let old = SelectObject(hdc, f);
            let mut name = [0u16; 64];
            let n = GetTextFaceW(hdc, Some(&mut name)).max(0) as usize;
            SelectObject(hdc, old);
            ReleaseDC(None, hdc);
            let got: String = String::from_utf16_lossy(&name[..n.min(64)]).trim_end_matches('\0').to_string();
            if got.eq_ignore_ascii_case(face) || face == "Segoe MDL2 Assets" {
                return f;
            }
            let _ = DeleteObject(f);
        }
        HFONT::default()
    }
}

// ---- session menu: icons and theme ----------------------------------------------------------

/// The Segoe Fluent / MDL2 glyph of a menu icon.
fn menu_glyph(i: Icon) -> u16 {
    match i {
        Icon::Display => 0xE7F4,        // TVMonitor
        Icon::NextDisplay => 0xE8AB,    // Switch
        Icon::Quality => 0xE8B9,        // Photo
        Icon::Audio => 0xE767,          // Volume
        Icon::Security => 0xEA18,       // Shield
        Icon::Devices => 0xE765,        // KeyboardClassic
        Icon::Tools => 0xE90F,          // Repair
        Icon::More => 0xE712,           // More
        Icon::Fullscreen => 0xE740,     // FullScreen
        Icon::ExitFullscreen => 0xE73F, // BackToWindow
        Icon::Minimize => 0xE921,       // ChromeMinimize
        Icon::Disconnect => 0xE7E8,     // PowerButton
        Icon::Place => 0xE7C2,          // Move
        Icon::Input => 0xE962,          // Mouse
        Icon::TextSize => 0xE8E9,       // FontSize
    }
}

thread_local! {
    /// (glyph, size, color) -> bitmap. Kept for the life of the process: menus only borrow
    /// them, and there are a few dozen at most (icons × sizes × two colors).
    static MENU_ICONS: RefCell<std::collections::HashMap<(u16, i32, u32), HBITMAP>> = Default::default();
}

/// How the session menu looks now: popup menus switched to the dark or light theme, and the
/// icons' size and color for it. Dark in fullscreen (the floating button is dark too), else
/// after the title bar.
pub(super) fn prepare_menu(fullscreen: bool, dpi: u32) -> (i32, COLORREF) {
    let dark = fullscreen || !title_light();
    set_menu_theme(dark);
    let px = (16 * dpi.max(96) as i32 + 48) / 96;
    (px, if dark { DARK.text } else { LIGHT.text })
}

/// Popup menus in the dark or light theme: uxtheme's undocumented SetPreferredAppMode (ordinal
/// 135, Windows 10 1903+; ForceDark 2, ForceLight 3) and FlushMenuThemes (136), as Explorer and
/// Notepad++ use them. On older systems the menus stay light.
fn set_menu_theme(dark: bool) {
    static MODE: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
    let want = if dark { 2 } else { 3 };
    if MODE.swap(want, Relaxed) == want {
        return;
    }
    use windows::core::PCSTR;
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    unsafe {
        let Ok(ux) = LoadLibraryW(w!("uxtheme.dll")) else { return };
        if let (Some(set), Some(flush)) = (GetProcAddress(ux, PCSTR(135 as *const u8)), GetProcAddress(ux, PCSTR(136 as *const u8))) {
            let set: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(set);
            let flush: unsafe extern "system" fn() = std::mem::transmute(flush);
            set(want);
            flush();
        }
    }
}

/// A menu icon: the glyph as a 32-bit premultiplied-alpha bitmap (menus draw those with alpha).
/// None when GDI failed.
pub(super) fn menu_icon(i: Icon, px: i32, color: COLORREF) -> Option<HBITMAP> {
    // 断开连接 in red, a lighter one on the dark menu.
    let color = match i {
        Icon::Disconnect if color == DARK.text => rgb(255, 99, 89),
        Icon::Disconnect => CLOSE_HOVER,
        _ => color,
    };
    let key = (menu_glyph(i), px, color.0);
    if let Some(b) = MENU_ICONS.with(|c| c.borrow().get(&key).copied()) {
        return Some(b);
    }
    let b = unsafe { render_glyph(key.0, px, color)? };
    MENU_ICONS.with(|c| c.borrow_mut().insert(key, b));
    Some(b)
}

unsafe fn render_glyph(glyph: u16, px: i32, color: COLORREF) -> Option<HBITMAP> {
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: px,
            biHeight: -px, // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
    let bmp = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
    if bits.is_null() {
        let _ = DeleteObject(bmp);
        return None;
    }
    // White on black with grey (not ClearType) antialiasing: the grey level is the coverage.
    let dc = CreateCompatibleDC(None);
    let old = SelectObject(dc, bmp);
    let font = glyph_font(px as f32, ANTIALIASED_QUALITY);
    let old_font = SelectObject(dc, font);
    SetBkMode(dc, TRANSPARENT);
    text(dc, &String::from_utf16_lossy(&[glyph]), &RECT { left: 0, top: 0, right: px, bottom: px }, WHITE, DT_CENTER);
    let _ = GdiFlush();
    SelectObject(dc, old_font);
    let _ = DeleteObject(font);
    SelectObject(dc, old);
    let _ = DeleteDC(dc);
    let (r, g, b) = (color.0 & 0xFF, (color.0 >> 8) & 0xFF, (color.0 >> 16) & 0xFF);
    for v in std::slice::from_raw_parts_mut(bits as *mut u32, (px * px) as usize) {
        let a = (*v >> 8) & 0xFF;
        *v = a << 24 | (r * a / 255) << 16 | (g * a / 255) << 8 | (b * a / 255);
    }
    Some(bmp)
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

pub(super) unsafe fn fill(hdc: HDC, rc: &RECT, c: COLORREF) {
    let b = CreateSolidBrush(c);
    FillRect(hdc, rc, b);
    let _ = DeleteObject(b);
}

pub(super) unsafe fn round_fill(hdc: HDC, rc: &RECT, r: i32, c: COLORREF) {
    let b = CreateSolidBrush(c);
    let ob = SelectObject(hdc, b);
    let op = SelectObject(hdc, GetStockObject(NULL_PEN));
    let _ = RoundRect(hdc, rc.left, rc.top, rc.right + 1, rc.bottom + 1, r, r);
    SelectObject(hdc, op);
    SelectObject(hdc, ob);
    let _ = DeleteObject(b);
}

pub(super) unsafe fn round_frame(hdc: HDC, rc: &RECT, r: i32, fill_c: COLORREF, border: COLORREF) {
    let b = CreateSolidBrush(fill_c);
    let pen = CreatePen(PS_SOLID, 1, border);
    let ob = SelectObject(hdc, b);
    let op = SelectObject(hdc, pen);
    let _ = RoundRect(hdc, rc.left, rc.top, rc.right, rc.bottom, r, r);
    SelectObject(hdc, op);
    SelectObject(hdc, ob);
    let _ = DeleteObject(pen);
    let _ = DeleteObject(b);
}

pub(super) unsafe fn text(hdc: HDC, s: &str, rc: &RECT, color: COLORREF, flags: DRAW_TEXT_FORMAT) {
    // An empty Vec's pointer is dangling (0x2) and DrawTextW reads it even for length 0.
    if s.is_empty() {
        return;
    }
    let mut w = wide(s);
    let mut r = *rc;
    SetTextColor(hdc, color);
    DrawTextW(hdc, &mut w, &mut r, flags | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX);
}

pub(super) fn inside(rc: &RECT, x: i32, y: i32) -> bool {
    x >= rc.left && x < rc.right && y >= rc.top && y < rc.bottom
}

/// Double-buffered paint of a whole window.
pub(super) unsafe fn paint_buffered(hwnd: HWND, height: Option<i32>, f: impl FnOnce(HDC, RECT)) {
    let mut ps = PAINTSTRUCT::default();
    let hdc = BeginPaint(hwnd, &mut ps);
    let mut rc = RECT::default();
    let _ = GetClientRect(hwnd, &mut rc);
    if let Some(h) = height {
        rc.bottom = rc.top + h;
    }
    let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
    if w > 0 && h > 0 {
        let mem = CreateCompatibleDC(hdc);
        let bmp = CreateCompatibleBitmap(hdc, w, h);
        let old = SelectObject(mem, bmp);
        SetBkMode(mem, TRANSPARENT);
        f(mem, rc);
        let _ = BitBlt(hdc, 0, 0, w, h, mem, 0, 0, SRCCOPY);
        SelectObject(mem, old);
        let _ = DeleteObject(bmp);
        let _ = DeleteDC(mem);
    }
    let _ = EndPaint(hwnd, &ps);
}

impl Ui {
    // ---- geometry -----------------------------------------------------------------

    pub(super) fn title_h(&self) -> i32 {
        if self.fullscreen() {
            0
        } else {
            (TITLE_H * self.scale()).round() as i32
        }
    }

    fn main_client(&self) -> (i32, i32) {
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut rc);
        }
        (rc.right - rc.left, rc.bottom - rc.top)
    }

    /// Resize border inside the client area at the top (the caption was removed there).
    pub(super) fn frame_thickness(&self) -> i32 {
        unsafe {
            let dpi = GetDpiForWindow(self.hwnd).max(96);
            GetSystemMetricsForDpi(SM_CYFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi)
        }
    }

    /// Video child below the title bar (whole window in fullscreen).
    pub(super) fn layout(&self) {
        let (w, h) = self.main_client();
        let t = self.title_h().min(h.max(0));
        unsafe {
            let _ = SetWindowPos(self.video_wnd, None, 0, t, w.max(1), (h - t).max(1), SWP_NOZORDER | SWP_NOACTIVATE);
        }
        self.invalidate_title();
    }

    pub(super) fn invalidate_title(&self) {
        let t = self.title_h();
        if t > 0 {
            let (w, _) = self.main_client();
            unsafe {
                let _ = InvalidateRect(self.hwnd, Some(&RECT { left: 0, top: 0, right: w, bottom: t }), false);
            }
        }
    }

    pub(super) fn text_width(&self, s: &str) -> i32 {
        if s.is_empty() {
            return 0;
        }
        unsafe {
            let hdc = GetDC(self.hwnd);
            let old = SelectObject(hdc, self.font.get());
            let mut sz = SIZE::default();
            let _ = GetTextExtentPoint32W(hdc, &wide(s), &mut sz);
            SelectObject(hdc, old);
            ReleaseDC(self.hwnd, hdc);
            sz.cx
        }
    }

    fn tool_items(&self) -> Vec<Item> {
        self.with_ui_state(|st| {
            session_ui::toolbar(st)
                .into_iter()
                .map(|t| {
                    let glyph = match t.tool {
                        // (As in 控制中心.)
                        Tool::Quality => menu_glyph(Icon::Quality),
                        Tool::Security => menu_glyph(Icon::Security),
                        Tool::Devices => menu_glyph(Icon::Devices),
                        Tool::Tools => menu_glyph(Icon::Tools),
                        Tool::Audio => if t.active { menu_glyph(Icon::Audio) } else { 0xE74F }, // Mute
                        Tool::Fullscreen => menu_glyph(if t.active { Icon::ExitFullscreen } else { Icon::Fullscreen }),
                        Tool::Center => GLYPH_CENTER,
                        Tool::Place => menu_glyph(Icon::Place),
                    };
                    // Something of this category is on; 声音 and 全屏 say it with their icon.
                    let active = t.active && t.tool.menu().is_some();
                    Item { btn: Btn::Tool(t.tool), glyph, label: t.label, active }
                })
                .collect()
        })
    }

    fn btn_width(&self, it: &Item, label: bool) -> i32 {
        let s = self.scale();
        if !label || it.label.is_empty() {
            (36.0 * s) as i32
        } else {
            (36.0 * s) as i32 + self.text_width(it.label) + (8.0 * s) as i32
        }
    }

    /// Title bar: (buttons right to left, text area).
    pub(super) fn title_layout(&self) -> (Vec<Placed>, RECT) {
        let s = self.scale();
        let (w, _) = self.main_client();
        let th = self.title_h();
        let mut out = Vec::new();
        let mut x = w;
        let maxed = unsafe { IsZoomed(self.hwnd).as_bool() };
        for (btn, glyph) in [(Btn::CapClose, 0xE8BB), (Btn::CapMax, if maxed { 0xE923 } else { 0xE922 }), (Btn::CapMin, 0xE921)] {
            let bw = (CAP_W * s) as i32;
            out.push((Item { btn, glyph, label: "", active: false }, RECT { left: x - bw, top: 0, right: x, bottom: th }, false));
            x -= bw;
        }
        x -= (8.0 * s) as i32;
        let items = self.tool_items();
        let gap = (2.0 * s) as i32;
        let with_labels: i32 = items.iter().map(|i| self.btn_width(i, true) + gap).sum();
        let labels = x - with_labels >= (220.0 * s) as i32;
        let pad = (4.0 * s) as i32;
        for it in items.iter().rev() {
            let bw = self.btn_width(it, labels);
            out.push((*it, RECT { left: x - bw, top: pad, right: x, bottom: th - pad }, labels));
            x -= bw + gap;
        }
        let text = RECT { left: (14.0 * s) as i32, top: 0, right: x - (8.0 * s) as i32, bottom: th };
        (out, text)
    }

    pub(super) fn title_hit(&self, x: i32, y: i32) -> Option<Btn> {
        if y < 0 || y >= self.title_h() {
            return None;
        }
        let (items, text) = self.title_layout();
        if let Some((i, _, _)) = items.into_iter().find(|(_, rc, _)| inside(rc, x, y)) {
            return Some(i.btn);
        }
        self.title_tabs(&text).0.into_iter().find(|t| inside(&t.rc, x, y)).map(|t| Btn::Display(t.k))
    }

    /// Display tabs after the host name in the title bar's text area, and where the status
    /// text starts. Full labels if they fit, else "显示屏 N", else as many as fit.
    fn title_tabs(&self, text: &RECT) -> (Vec<TabPlaced>, i32) {
        let s = self.scale();
        let host_w = self.text_width(&self.host_name());
        let tabs = self.with_ui_state(session_ui::display_tabs);
        let mut x = text.left + host_w + (12.0 * s) as i32;
        if tabs.is_empty() {
            return (Vec::new(), text.left + host_w + (14.0 * s) as i32);
        }
        let pad = (10.0 * s) as i32;
        let gap = (4.0 * s) as i32;
        let room = text.right - x - (60.0 * s) as i32;
        let full: i32 = tabs.iter().map(|t| self.text_width(&t.label) + 2 * pad + gap).sum();
        let short = full > room;
        let (top, bottom) = ((6.0 * s) as i32, self.title_h() - (6.0 * s) as i32);
        let mut out = Vec::new();
        for (k, t) in tabs.into_iter().enumerate() {
            let label = if short { t.short } else { t.label };
            let w = self.text_width(&label) + 2 * pad;
            if x + w > text.right {
                break;
            }
            out.push(TabPlaced { k, text: label, rc: RECT { left: x, top, right: x + w, bottom }, current: t.current });
            x += w + gap;
        }
        (out, x + (10.0 * s) as i32)
    }

    unsafe fn draw_tab(&self, hdc: HDC, t: &TabPlaced, hover: bool, press: bool, pal: &Pal) {
        let r = (7.0 * self.scale()) as i32;
        if t.current {
            round_frame(hdc, &t.rc, r, pal.tab, pal.tab_border);
        } else if press {
            round_fill(hdc, &t.rc, r, pal.press);
        } else if hover {
            round_fill(hdc, &t.rc, r, pal.hover);
        }
        let color = if t.current || hover { pal.text } else { pal.dim };
        text(hdc, &t.text, &t.rc, color, DT_CENTER);
    }

    pub(super) fn title_pal(&self) -> &'static Pal {
        if title_light() {
            &LIGHT
        } else {
            &DARK
        }
    }

    fn title_status(&self) -> String {
        let mut t = String::new();
        if self.game.get() {
            t += "游戏模式  ·  ";
        }
        if self.req.borrow().settings.show_stats {
            t += &self.stats_short.borrow();
        }
        t
    }

    // ---- drawing ------------------------------------------------------------------

    unsafe fn draw_button(&self, hdc: HDC, p: &Placed, hover: bool, press: bool, pal: &Pal) {
        let (it, rc, label) = p;
        let s = self.scale();
        if it.btn.caption() {
            let close = it.btn == Btn::CapClose;
            let c = match (close, hover, press) {
                (true, _, true) => Some(CLOSE_PRESS),
                (true, true, _) => Some(CLOSE_HOVER),
                (false, _, true) => Some(pal.press),
                (false, true, _) => Some(pal.hover),
                _ => None,
            };
            if let Some(c) = c {
                fill(hdc, rc, c);
            }
            let old = SelectObject(hdc, self.cap_font.get());
            let color = if close && (hover || press) {
                WHITE
            } else if self.active.get() || hover {
                pal.text
            } else {
                pal.dim
            };
            text(hdc, &String::from_utf16_lossy(&[it.glyph]), rc, color, DT_CENTER);
            SelectObject(hdc, old);
            return;
        }
        let back = if press {
            Some(pal.press)
        } else if hover {
            Some(pal.hover)
        } else if it.active {
            Some(pal.active)
        } else {
            None
        };
        if let Some(c) = back {
            round_fill(hdc, rc, (8.0 * s) as i32, c);
        }
        let color = if it.active { pal.accent } else { pal.text };
        let icon = if *label && !it.label.is_empty() {
            RECT { left: rc.left + (10.0 * s) as i32, top: rc.top, right: rc.left + (30.0 * s) as i32, bottom: rc.bottom }
        } else {
            *rc
        };
        let old = SelectObject(hdc, self.glyph_font.get());
        text(hdc, &String::from_utf16_lossy(&[it.glyph]), &icon, color, DT_CENTER);
        SelectObject(hdc, self.font.get());
        if *label && !it.label.is_empty() {
            let lr = RECT { left: icon.right + (4.0 * s) as i32, top: rc.top, right: rc.right, bottom: rc.bottom };
            text(hdc, it.label, &lr, color, DT_LEFT);
        }
        SelectObject(hdc, old);
    }

    /// WM_PAINT of the main window: only the title bar is ours, the rest is the video child.
    pub(super) fn paint_title(&self) {
        let th = self.title_h();
        unsafe {
            if th == 0 {
                let mut ps = PAINTSTRUCT::default();
                BeginPaint(self.hwnd, &mut ps);
                let _ = EndPaint(self.hwnd, &ps);
                return;
            }
            let pal = self.title_pal();
            self.sync_frame_theme(pal);
            paint_buffered(self.hwnd, Some(th), |hdc, rc| {
                fill(hdc, &rc, pal.bg);
                let (items, trc) = self.title_layout();
                let hover = self.title_hover.get();
                let press = self.title_press.get();
                for p in &items {
                    self.draw_button(hdc, p, hover == Some(p.0.btn), press == Some(p.0.btn), pal);
                }
                let old = SelectObject(hdc, self.font.get());
                let host = self.host_name();
                let main_color = if self.active.get() { pal.text } else { pal.dim };
                text(hdc, &host, &trc, main_color, DT_LEFT | DT_END_ELLIPSIS);
                let (tabs, status_left) = self.title_tabs(&trc);
                for t in &tabs {
                    let b = Some(Btn::Display(t.k));
                    self.draw_tab(hdc, t, hover == b, press == b, pal);
                }
                let status = self.title_status();
                if !status.is_empty() {
                    let s = self.scale();
                    let r2 = RECT { left: status_left, ..trc };
                    if r2.right - r2.left > (40.0 * s) as i32 {
                        text(hdc, &status, &r2, pal.dim, DT_LEFT | DT_END_ELLIPSIS);
                    }
                }
                SelectObject(hdc, old);
            });
        }
    }

    /// The window frame (DWM: the thin border, the resize edges) in the title bar's mode.
    fn sync_frame_theme(&self, pal: &Pal) {
        let dark = *pal == DARK;
        if self.frame_dark.get() != Some(dark) {
            self.frame_dark.set(Some(dark));
            use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
            let v = BOOL::from(dark);
            unsafe {
                let _ = DwmSetWindowAttribute(
                    self.hwnd,
                    DWMWA_USE_IMMERSIVE_DARK_MODE,
                    &v as *const BOOL as *const core::ffi::c_void,
                    std::mem::size_of::<BOOL>() as u32,
                );
            }
        }
    }

    // ---- title bar mouse ------------------------------------------------------------

    pub(super) fn set_title_hover(&self, b: Option<Btn>) {
        if self.title_hover.get() != b {
            self.title_hover.set(b);
            self.invalidate_title();
        }
    }

    /// Hover from the current cursor position (after enter / leave in either client or NC area).
    pub(super) fn refresh_title_hover(&self) {
        let mut p = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut p);
            let _ = ScreenToClient(self.hwnd, &mut p);
        }
        let h = self.title_hit(p.x, p.y);
        self.set_title_hover(h);
        if h.is_none() {
            self.title_press.set(None);
        }
    }

    pub(super) fn title_button_rect(&self, b: Btn) -> RECT {
        let rc = self.title_layout().0.into_iter().find(|(i, _, _)| i.btn == b).map(|(_, r, _)| r).unwrap_or_default();
        let mut tl = POINT { x: rc.left, y: rc.top };
        let mut br = POINT { x: rc.right, y: rc.bottom };
        unsafe {
            let _ = ClientToScreen(self.hwnd, &mut tl);
            let _ = ClientToScreen(self.hwnd, &mut br);
        }
        RECT { left: tl.x, top: tl.y, right: br.x, bottom: br.y }
    }

    /// A toolbar / caption button was clicked; `anchor` is its screen rectangle.
    pub(super) fn act(&self, b: Btn, anchor: RECT) {
        let below = POINT { x: anchor.left, y: anchor.bottom + 2 };
        match b {
            Btn::Tool(t) => {
                if let Some(menu) = t.menu() {
                    self.popup_menu(menu, below);
                } else if let Some(cmd) = t.cmd() {
                    self.run_cmd(cmd);
                }
            }
            Btn::Display(k) => self.run_cmd(Cmd::Display(k)),
            Btn::CapMin => self.run_cmd(Cmd::Minimize),
            Btn::CapClose => self.run_cmd(Cmd::Disconnect),
            Btn::CapMax => unsafe {
                let zoomed = IsZoomed(self.hwnd).as_bool();
                let _ = ShowWindow(self.hwnd, if zoomed { SW_RESTORE } else { SW_MAXIMIZE });
            },
        }
    }

    // ---- toast ------------------------------------------------------------------------

    pub(super) fn update_toast(&self) {
        unsafe {
            let notice = self.notice.borrow().as_ref().map(|(n, _)| n.clone());
            let show = notice.is_some() && IsWindowVisible(self.hwnd).as_bool() && !IsIconic(self.hwnd).as_bool();
            let Some(text) = notice.filter(|_| show) else {
                let _ = ShowWindow(self.bar, SW_HIDE);
                return;
            };
            *self.bar_label.borrow_mut() = text.clone();
            let s = self.scale();
            let bw = self.text_width(&text) + (36.0 * s) as i32;
            let bh = (32.0 * s) as i32;
            let mut vr = RECT::default();
            let _ = GetWindowRect(self.video_wnd, &mut vr);
            let x = vr.left + ((vr.right - vr.left) - bw) / 2;
            let top_gap = if self.fullscreen() { uulan_core::overlay::FAB_SIZE + 2.0 } else { 12.0 };
            let y = vr.top + (top_gap * s) as i32;
            let z = if IsWindowVisible(self.bar).as_bool() { SWP_NOZORDER } else { SET_WINDOW_POS_FLAGS(0) };
            let _ = SetWindowPos(self.bar, HWND_TOP, x, y, bw, bh, SWP_NOACTIVATE | SWP_SHOWWINDOW | z);
            if self.bar_size.get() != (bw, bh) {
                self.bar_size.set((bw, bh));
                let r = (14.0 * s) as i32;
                let rgn = CreateRoundRectRgn(0, 0, bw + 1, bh + 1, r, r);
                SetWindowRgn(self.bar, rgn, true);
            }
            let _ = InvalidateRect(self.bar, None, false);
        }
    }

    pub(super) fn paint_toast(&self, hwnd: HWND) {
        unsafe {
            paint_buffered(hwnd, None, |hdc, rc| {
                fill(hdc, &rc, DARK.bg);
                let old = SelectObject(hdc, self.font.get());
                text(hdc, &self.bar_label.borrow(), &rc, DARK.text, DT_CENTER);
                SelectObject(hdc, old);
            });
        }
    }
}

/// The window may be gone after an action (disconnect destroys it).
pub(super) fn ui_alive() -> bool {
    ui().is_some_and(|u| unsafe { IsWindow(u.hwnd).as_bool() })
}
