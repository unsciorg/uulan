//! The windows during 熄屏 and after it. Windows 11 takes it for monitors being unplugged and minimizes
//! what was on them: the viewer would be left with an empty desktop, so they are opened again on the
//! virtual one.
//!
//! After it Windows 11 puts them back by itself, one after another once the monitors are on. But it forgets the place of a window
//! when the virtual monitor changed its size meanwhile, some programs make theirs bigger when the
//! display scaling changes twice, and Windows 10 leaves them all on the main monitor.

use super::log;
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
use windows::Win32::UI::WindowsAndMessaging::*;

/// How long windows may get minimized after the monitors went off, and how long none does before they
/// are opened again (all at once, so that they lie on each other as before).
const MINIMIZING: Duration = Duration::from_secs(6);
const QUIET: Duration = Duration::from_millis(500);
/// How long after the monitors are back windows are looked after, and how long one has to stay where it
/// is before it counts as left there: Windows may still be busy with it.
const WATCH: Duration = Duration::from_secs(12);
const STILL: Duration = Duration::from_millis(1500);
/// A program may answer a move with one of its own.
const TRIES: u32 = 2;

/// Bumped when it gets dark and when it ends: what still goes on for the time before stops.
static LATEST: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, PartialEq)]
struct Look {
    rect: RECT,
    maximized: bool,
    minimized: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Window {
    hwnd: isize,
    pid: u32,
    was: Look,
}

pub struct Places {
    /// The topmost first.
    windows: Vec<Window>,
    /// The one with the keyboard.
    front: isize,
    gen: u64,
}

#[derive(Debug, PartialEq)]
enum Step {
    Wait,
    PutBack,
    /// Someone else moved it, or it won't go back.
    Leave,
}

/// What to do about a window that was as in `was` and has been as in `now` for `still`.
fn step(was: &Look, now: &Look, still: Duration, tries: u32) -> Step {
    if now.minimized || now == was {
        // (Minimized by Windows, it comes back by itself.)
        Step::Wait
    } else if now.maximized != was.maximized || tries >= TRIES && still >= STILL {
        Step::Leave
    } else if still < STILL {
        Step::Wait
    } else {
        Step::PutBack
    }
}

unsafe fn look(h: HWND) -> Option<Look> {
    let mut rect = RECT::default();
    GetWindowRect(h, &mut rect).ok()?;
    Some(Look { rect, maximized: IsZoomed(h).as_bool(), minimized: IsIconic(h).as_bool() })
}

unsafe fn pid_of(h: HWND) -> u32 {
    let mut pid = 0;
    GetWindowThreadProcessId(h, Some(&mut pid));
    pid
}

unsafe extern "system" fn each(h: HWND, list: LPARAM) -> BOOL {
    let list = &mut *(list.0 as *mut Vec<Window>);
    let mut cloaked = 0u32;
    let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut _ as *mut _, 4);
    let mut class = [0u16; 32];
    let n = GetClassNameW(h, &mut class) as usize;
    let class = String::from_utf16_lossy(&class[..n]);
    let desktop = ["Progman", "WorkerW", "Shell_TrayWnd", "Shell_SecondaryTrayWnd"].contains(&class.as_str());
    let tool = GetWindowLongPtrW(h, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0;
    let pid = pid_of(h);
    if IsWindowVisible(h).as_bool() && cloaked == 0 && !desktop && !tool && pid != std::process::id() {
        if let Some(was) = look(h).filter(|l| !l.minimized && l.rect.right > l.rect.left && l.rect.bottom > l.rect.top) {
            list.push(Window { hwnd: h.0 as isize, pid, was });
        }
    }
    true.into()
}

impl Places {
    /// The open windows, as they are now.
    pub fn note() -> Places {
        let gen = LATEST.fetch_add(1, SeqCst) + 1;
        let mut windows: Vec<Window> = Vec::new();
        unsafe {
            let _ = EnumWindows(Some(each), LPARAM(&mut windows as *mut _ as isize));
        }
        Places { windows, front: unsafe { GetForegroundWindow() }.0 as isize, gen }
    }

    /// It is dark now: opens again what Windows minimizes for that, without waiting for it.
    pub fn keep_open(&self) {
        let (windows, front, gen) = (self.windows.clone(), self.front, self.gen);
        if !windows.is_empty() {
            let _ = std::thread::Builder::new().name("window-places".into()).spawn(move || unsafe { open_again(windows, front, gen) });
        }
    }

    /// The real monitors are on again: looks after the windows for a while, without waiting for that.
    pub fn put_back(&mut self) {
        let (windows, gen) = (std::mem::take(&mut self.windows), LATEST.fetch_add(1, SeqCst) + 1);
        if !windows.is_empty() {
            let _ = std::thread::Builder::new().name("window-places".into()).spawn(move || unsafe { watch(windows, gen) });
        }
    }
}

unsafe fn open_again(mut windows: Vec<Window>, front: isize, gen: u64) {
    let start = Instant::now();
    let (mut minimized, mut since, mut opened) = (Vec::new(), start, 0);
    while start.elapsed() < MINIMIZING {
        std::thread::sleep(Duration::from_millis(100));
        if LATEST.load(SeqCst) != gen {
            return;
        }
        let now: Vec<Window> = windows.iter().filter(|w| IsIconic(HWND(w.hwnd as *mut _)).as_bool() && pid_of(HWND(w.hwnd as *mut _)) == w.pid).copied().collect();
        if now != minimized {
            (minimized, since) = (now, Instant::now());
        }
        if minimized.is_empty() || since.elapsed() < QUIET {
            continue;
        }
        // Each goes on top of those before.
        for w in minimized.iter().rev() {
            let how = if w.was.maximized {
                SW_SHOWMAXIMIZED
            } else if w.hwnd == front {
                SW_RESTORE
            } else {
                SW_SHOWNOACTIVATE
            };
            let _ = ShowWindowAsync(HWND(w.hwnd as *mut _), how);
        }
        opened += minimized.len();
        // Once: minimized again, that was the user.
        windows.retain(|w| !minimized.contains(w));
        minimized.clear();
    }
    if opened > 0 {
        log(format!("displays off: {opened} window(s) Windows minimized opened again"));
    }
}

unsafe fn watch(windows: Vec<Window>, gen: u64) {
    let start = Instant::now();
    let mut list: Vec<_> = windows.into_iter().map(|w| (w, w.was, start, 0u32)).collect();
    let mut moved = 0;
    while start.elapsed() < WATCH && !list.is_empty() && LATEST.load(SeqCst) == gen {
        std::thread::sleep(Duration::from_millis(100));
        let dragging = GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000 != 0;
        list.retain_mut(|(w, last, since, tries)| {
            let h = HWND(w.hwnd as *mut _);
            // Closed, or its number is another window's now.
            let Some(now) = look(h).filter(|_| pid_of(h) == w.pid) else { return false };
            if now != *last {
                if dragging {
                    return false;
                }
                (*last, *since) = (now, Instant::now());
            }
            match step(&w.was, &now, since.elapsed(), *tries) {
                Step::Wait => true,
                Step::Leave => false,
                Step::PutBack => {
                    let r = w.was.rect;
                    let flags = SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS;
                    let _ = SetWindowPos(h, None, r.left, r.top, r.right - r.left, r.bottom - r.top, flags);
                    (*tries, *since) = (*tries + 1, Instant::now());
                    moved += (*tries == 1) as usize;
                    true
                }
            }
        });
    }
    if moved > 0 {
        log(format!("displays back: {moved} window(s) put back where they were"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(left: i32, w: i32) -> Look {
        Look { rect: RECT { left, top: 0, right: left + w, bottom: 100 }, maximized: false, minimized: false }
    }

    #[test]
    fn puts_back_what_windows_left_elsewhere() {
        let (was, other) = (at(-700, 3840), at(0, 2560));
        assert_eq!(step(&was, &was, STILL, 0), Step::Wait);
        // Windows may still be about to move it.
        assert_eq!(step(&was, &other, STILL / 2, 0), Step::Wait);
        assert_eq!(step(&was, &other, STILL, 0), Step::PutBack);
        assert_eq!(step(&was, &other, STILL, TRIES), Step::Leave);
        assert_eq!(step(&was, &other, STILL / 2, TRIES), Step::Wait);
    }

    #[test]
    fn leaves_what_someone_changed() {
        let was = at(0, 500);
        assert_eq!(step(&was, &Look { minimized: true, ..at(-32000, 200) }, STILL, 0), Step::Wait);
        assert_eq!(step(&was, &Look { maximized: true, ..at(0, 2560) }, STILL, 0), Step::Leave);
    }
}
