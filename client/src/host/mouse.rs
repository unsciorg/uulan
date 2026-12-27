//! The mouse pointer of a PC with no mouse plugged in. Windows then draws none at all and reports
//! it hidden, so the viewer had nothing to show, whichever way the cursor is sent. While a viewer
//! is connected Mouse Keys (moving the pointer with the number pad, an accessibility setting) is
//! turned on, which makes Windows treat the PC as having a mouse: Sunshine's way. The setting is
//! put back afterwards and never saved to the user's profile.

use super::log;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Mutex;
use windows::Win32::UI::Accessibility::MOUSEKEYS;
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, LoadCursorW, SystemParametersInfoW, CURSORINFO, CURSOR_SHOWING, CURSOR_SUPPRESSED, HCURSOR,
    IDC_ARROW, SM_MOUSEPRESENT, SPI_GETMOUSEKEYS, SPI_SETMOUSEKEYS, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
};

// MOUSEKEYS.dwFlags (the windows crate lacks them).
const MKF_MOUSEKEYSON: u32 = 1;
const MKF_AVAILABLE: u32 = 2;

/// Sessions holding the pointer, and the setting to put back after the last (a session replacing
/// another overlaps it).
static HELD: Mutex<(u32, Option<MOUSEKEYS>)> = Mutex::new((0, None));
/// Mouse Keys is on, by us or by the user: what Windows says about the pointer can be believed.
static MOUSE_KEYS: AtomicBool = AtomicBool::new(false);

const SIZE: u32 = std::mem::size_of::<MOUSEKEYS>() as u32;

fn mouse_present() -> bool {
    // UULAN_TEST_NO_MOUSE=1: as on a PC without one.
    static TEST: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    !*TEST.get_or_init(|| std::env::var_os("UULAN_TEST_NO_MOUSE").is_some())
        && unsafe { GetSystemMetrics(SM_MOUSEPRESENT) } != 0
}

unsafe fn set(keys: &mut MOUSEKEYS) -> windows::core::Result<()> {
    // No SPIF_UPDATEINIFILE: for this sign-in only, should the host die before putting it back.
    let flags = SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0);
    SystemParametersInfoW(SPI_SETMOUSEKEYS, SIZE, Some(keys as *mut _ as *mut _), flags)
}

/// Keeps the pointer visible until dropped, mouse or no mouse.
pub struct Pointer(());

impl Pointer {
    pub fn hold() -> Pointer {
        let mut held = HELD.lock().unwrap();
        held.0 += 1;
        if held.0 == 1 && !mouse_present() {
            unsafe {
                let mut was = MOUSEKEYS { cbSize: SIZE, ..Default::default() };
                let flags = SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0);
                let got = SystemParametersInfoW(SPI_GETMOUSEKEYS, SIZE, Some(&mut was as *mut _ as *mut _), flags);
                match got {
                    Ok(()) if was.dwFlags & MKF_MOUSEKEYSON != 0 => MOUSE_KEYS.store(true, Relaxed),
                    Ok(()) => {
                        let mut keys = MOUSEKEYS {
                            cbSize: SIZE,
                            dwFlags: MKF_AVAILABLE | MKF_MOUSEKEYSON,
                            iMaxSpeed: 10,
                            iTimeToMaxSpeed: 1000,
                            ..Default::default()
                        };
                        match set(&mut keys) {
                            Ok(()) => {
                                log("no mouse on this PC: Mouse Keys on for the session, or Windows shows no pointer");
                                held.1 = Some(was);
                                MOUSE_KEYS.store(true, Relaxed);
                            }
                            Err(e) => log(format!("no mouse on this PC, and Mouse Keys can't be turned on: {e}")),
                        }
                    }
                    Err(e) => log(format!("no mouse on this PC, and Mouse Keys can't be read: {e}")),
                }
            }
        }
        Pointer(())
    }
}

impl Drop for Pointer {
    fn drop(&mut self) {
        let mut held = HELD.lock().unwrap();
        held.0 -= 1;
        if held.0 > 0 {
            return;
        }
        MOUSE_KEYS.store(false, Relaxed);
        if let Some(mut was) = held.1.take() {
            if let Err(e) = unsafe { set(&mut was) } {
                log(format!("Mouse Keys couldn't be put back: {e}"));
            }
        }
    }
}

fn arrow() -> HCURSOR {
    unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default()
}

/// The pointer a viewer should see: None only when an app hid it (a game, a video). Windows also
/// hides it after a touch on the PC's own screen and without a mouse, which is no reason to leave
/// the viewer without one.
pub fn visible(ci: &CURSORINFO) -> Option<HCURSOR> {
    if ci.flags.0 & CURSOR_SHOWING.0 != 0 && !ci.hCursor.is_invalid() {
        return Some(ci.hCursor);
    }
    let by_windows = ci.flags.0 & CURSOR_SUPPRESSED.0 != 0 || (!mouse_present() && !MOUSE_KEYS.load(Relaxed));
    if !by_windows {
        return None;
    }
    let h = if ci.hCursor.is_invalid() { arrow() } else { ci.hCursor };
    (!h.is_invalid()).then_some(h)
}

/// `cursor::render`, or the plain arrow for a cursor that can't be drawn.
pub unsafe fn render(h: HCURSOR, scale: f32, stroke: u32) -> Option<super::cursor::Shape> {
    super::cursor::render(h, scale, stroke).or_else(|| super::cursor::render(arrow(), scale, stroke))
}
