//! Session window placement on Windows: the live monitor list and where the window is, for
//! uulan_core::placement, which decides and is remembered in the settings (per host).

use uulan_core::config::Settings;
use uulan_core::placement::{self, Monitor, Rect, WindowPlace};
use uulan_core::session::SessionRequest;
use std::cell::RefCell;
use windows::core::PCWSTR;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetSystemMetricsForDpi, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::*;

fn from_win(r: RECT) -> Rect {
    Rect::new(r.left, r.top, r.right, r.bottom)
}

fn to_win(r: Rect) -> RECT {
    RECT { left: r.left, top: r.top, right: r.right, bottom: r.bottom }
}

struct Mon {
    info: Monitor,
    dpi: u32,
}

unsafe fn describe(h: HMONITOR) -> Option<Mon> {
    let mut mi = MONITORINFOEXW::default();
    mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    if !GetMonitorInfoW(h, &mut mi as *mut MONITORINFOEXW as *mut MONITORINFO).as_bool() {
        return None;
    }
    let (mut dx, mut dy) = (96, 96);
    let _ = GetDpiForMonitor(h, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
    let dpi = dx.max(96);
    let m = &mi.monitorInfo;
    Some(Mon {
        info: Monitor {
            id: monitor_id(&mi.szDevice),
            rect: from_win(m.rcMonitor),
            work: from_win(m.rcWork),
            primary: m.dwFlags & MONITORINFOF_PRIMARY != 0,
            // The invisible resize border (Ui::frame_thickness at this DPI).
            overhang: GetSystemMetricsForDpi(SM_CXFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi),
        },
        dpi,
    })
}

/// The device interface path of the monitor on GDI display `dev`
/// (\\?\DISPLAY#DEL40F3#5&..&UID4357#{..}: model and port, so it survives reboots and
/// rearranging, unlike \\.\DISPLAYn, which is the fallback).
unsafe fn monitor_id(dev: &[u16; 32]) -> String {
    let mut dd = DISPLAY_DEVICEW { cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
    let mut i = 0;
    while EnumDisplayDevicesW(PCWSTR(dev.as_ptr()), i, &mut dd, EDD_GET_DEVICE_INTERFACE_NAME).as_bool() {
        if dd.StateFlags & DISPLAY_DEVICE_ACTIVE != 0 && dd.DeviceID[0] != 0 {
            return wstr(&dd.DeviceID);
        }
        i += 1;
        dd = DISPLAY_DEVICEW { cb: dd.cb, ..Default::default() };
    }
    wstr(dev)
}

fn wstr(s: &[u16]) -> String {
    String::from_utf16_lossy(&s[..s.iter().position(|&c| c == 0).unwrap_or(s.len())])
}

fn monitors() -> Vec<Mon> {
    unsafe extern "system" fn each(h: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
        (*(data.0 as *mut Vec<HMONITOR>)).push(h);
        true.into()
    }
    let mut hs: Vec<HMONITOR> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(each), LPARAM(&mut hs as *mut _ as isize));
        let mut out: Vec<Mon> = hs.into_iter().filter_map(|h| describe(h)).collect();
        if out.is_empty() {
            out.extend(describe(MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY)));
        }
        out
    }
}

/// Monitor `h` for Hello's screen trailer: physical pixels (its current display mode, whatever
/// this process's DPI awareness) and its scale in percent.
unsafe fn screen_of(h: HMONITOR) -> Option<(u16, u16, u16)> {
    let mut mi = MONITORINFOEXW::default();
    mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    if !GetMonitorInfoW(h, &mut mi as *mut MONITORINFOEXW as *mut MONITORINFO).as_bool() {
        return None;
    }
    let mut dm = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
    let (w, ht) = if EnumDisplaySettingsW(PCWSTR(mi.szDevice.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm).as_bool() {
        (dm.dmPelsWidth, dm.dmPelsHeight)
    } else {
        let r = mi.monitorInfo.rcMonitor;
        ((r.right - r.left).max(0) as u32, (r.bottom - r.top).max(0) as u32)
    };
    let (mut dx, mut dy) = (96, 96);
    let _ = GetDpiForMonitor(h, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
    let clamp = |v: u32| v.min(u16::MAX as u32) as u16;
    (w > 0 && ht > 0).then(|| (clamp(w), clamp(ht), clamp(dx.max(96) * 100 / 96)))
}

/// The monitor a new session window for `host` opens on (as `start` picks it), as `screen_of`.
pub(super) fn screen(places: &[WindowPlace], host: &str) -> Option<(u16, u16, u16)> {
    let mons = monitors();
    let list: Vec<Monitor> = mons.iter().map(|m| m.info.clone()).collect();
    let t = placement::choose(places, host, &list)?;
    unsafe { screen_of(MonitorFromRect(&to_win(mons[t.monitor].info.rect), MONITOR_DEFAULTTONEAREST)) }
}

/// The monitor `hwnd` is on, as `screen_of`.
pub(super) fn window_screen(hwnd: HWND) -> Option<(u16, u16, u16)> {
    unsafe { screen_of(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST)) }
}

/// Where a new session window goes: outer rectangle, the DPI of that monitor, maximized.
pub(super) struct Start {
    pub rect: RECT,
    pub dpi: u32,
    pub maximized: bool,
}

/// `default_size(work area, dpi)`: outer size of a window that wasn't placed before.
pub(super) fn start(places: &[WindowPlace], host: &str, default_size: impl Fn(&RECT, u32) -> (i32, i32)) -> Option<Start> {
    let mons = monitors();
    let list: Vec<Monitor> = mons.iter().map(|m| m.info.clone()).collect();
    let t = placement::choose(places, host, &list)?;
    let m = &mons[t.monitor];
    let rect = match t.rect {
        Some(r) => to_win(r),
        None => {
            let work = to_win(m.info.work);
            let (w, h) = default_size(&work, m.dpi);
            let x = work.left + ((work.right - work.left - w) / 2).max(0);
            let y = work.top + ((work.bottom - work.top - h) / 2).max(0);
            RECT { left: x, top: y, right: x + w, bottom: y + h }
        }
    };
    Some(Start { rect, dpi: m.dpi, maximized: t.maximized })
}

/// The window's place, taken while it still exists (WM_DESTROY) and saved with the settings.
pub(super) struct Memory {
    host: String,
    closed: RefCell<Option<WindowPlace>>,
}

impl Memory {
    /// As a host's second screen the window has a place of its own, which is above all the monitor
    /// it filled.
    pub fn new(req: &SessionRequest) -> Memory {
        let host = placement::host_key(&req.addr, req.port);
        let host = if req.second_screen.is_some() { format!("{host} screen") } else { host };
        Memory { host, closed: RefCell::new(None) }
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    /// `before_fullscreen`: the placement taken when the window went fullscreen.
    pub fn capture(&self, hwnd: HWND, before_fullscreen: Option<&WINDOWPLACEMENT>) {
        let place = unsafe { where_is(hwnd, before_fullscreen) };
        if let Some(p) = place {
            *self.closed.borrow_mut() = Some(WindowPlace { host: self.host.clone(), ..p });
        }
    }

    pub fn save(&self, settings: &mut Settings) {
        if let Some(p) = self.closed.borrow_mut().take() {
            placement::remember(&mut settings.window_places, p);
        }
    }
}

unsafe fn where_is(hwnd: HWND, before_fullscreen: Option<&WINDOWPLACEMENT>) -> Option<WindowPlace> {
    let mon = describe(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST))?.info;
    // WINDOWPLACEMENT is in workspace coordinates: relative to the work area of the window's
    // monitor (as Chromium and Firefox convert them).
    let normal = |wp: &WINDOWPLACEMENT| {
        let r = wp.rcNormalPosition;
        let (dx, dy) = (mon.work.left - mon.rect.left, mon.work.top - mon.rect.top);
        Rect::new(r.left + dx, r.top + dy, r.right + dx, r.bottom + dy)
    };
    let (rect, maximized) = if let Some(wp) = before_fullscreen {
        (normal(wp), wp.showCmd == SW_SHOWMAXIMIZED.0 as u32)
    } else if IsIconic(hwnd).as_bool() || IsZoomed(hwnd).as_bool() {
        let mut wp = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
        GetWindowPlacement(hwnd, &mut wp).ok()?;
        let maximized = IsZoomed(hwnd).as_bool() || wp.flags.0 & WPF_RESTORETOMAXIMIZED.0 != 0;
        (normal(&wp), maximized)
    } else {
        // What is on screen: a snapped window's placement is where it was before snapping.
        let mut r = RECT::default();
        GetWindowRect(hwnd, &mut r).ok()?;
        (from_win(r), false)
    };
    Some(WindowPlace { host: String::new(), monitor: mon.id, monitor_rect: mon.rect, work: mon.work, rect, maximized })
}
