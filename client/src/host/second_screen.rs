//! 副屏 on this PC: a virtual monitor (vdisplay.rs) beside the real ones, the shape and scaling of
//! the device that shows it. Where the monitors are and moving that one; where it goes is decided
//! in host-core.

use super::display_off;
use super::displays::{self, Display, Target};
use super::log;
use super::vdisplay::{self, DeviceScreen, Hold, Spec, Status};
use anyhow::{bail, Result};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use uulan_core::placement::Rect;
use uulan_core::second_screen::Desk;
use windows::Win32::Devices::Display::*;
use windows::Win32::Foundation::RECT;

/// What this PC lacks to have a second screen, for its own UI. (As far as this process can tell:
/// the app asks for the service's host, too.)
pub fn missing() -> Option<String> {
    match vdisplay::status_lately() {
        Status::Missing(why) => Some(why),
        _ => None,
    }
}

/// This host can make one: the driver is there, and this process may turn its device on.
pub fn possible() -> bool {
    (super::system_mode() || super::self_elevated()) && missing().is_none()
}

/// Where each device's screen was last, next to the host's log.
pub fn places_file() -> Option<PathBuf> {
    let dir = if super::system_mode() { Some(super::service::data_dir()) } else { uulan_core::config::data_dir() };
    dir.map(|d| d.join("second-screens.json"))
}

fn rect(r: &RECT) -> Rect {
    Rect::new(r.left, r.top, r.right, r.bottom)
}

/// The monitor for a device, on and on the desktop beside the others.
pub fn open(spec: Spec, screen: DeviceScreen) -> Result<(Hold, Display)> {
    let hold = vdisplay::acquire_for(spec, screen)?;
    hold.appear()?;
    // Windows may show what another monitor shows on a new one (复制这些显示器).
    let copies = || {
        let on = displays::active().unwrap_or_default();
        let device = on.iter().find(|m| m.target == hold.target()).map(|m| m.device.clone());
        on.iter().any(|m| m.target != hold.target() && Some(&m.device) == device.as_ref())
    };
    if copies() {
        super::desktop::follow();
        let r = display_off::add(hold.target());
        log(format!("second screen: duplicates another monitor, giving it a picture of its own: {r:?}"));
        let end = Instant::now() + Duration::from_secs(3);
        while copies() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    let d = hold.fit(spec, true)?;
    Ok((hold, d))
}

/// Where the monitors are, the second screen being `target`. None: it is the only one.
pub fn desk(target: Target) -> Option<Desk> {
    let all: Vec<Display> = displays::all().into_iter().filter(|d| !d.gone).collect();
    let screen = all.iter().find(|d| d.target == target)?;
    let mut real: Vec<&Display> = all.iter().filter(|d| d.target != target).collect();
    // The main one first; the second screen itself may be that if Windows remembers it so.
    real.sort_by_key(|d| !d.main);
    let (main, others) = real.split_first()?;
    Some(Desk { main: rect(&main.rect), others: others.iter().map(|d| rect(&d.rect)).collect(), screen: rect(&screen.rect) })
}

/// Moves monitor `target` so its top left corner is at `at`. Returns it as Windows lists it then.
/// `keep`: Windows remembers it there (ours; not another program's monitor).
pub fn place(target: Target, at: (i32, i32), keep: bool) -> Result<Display> {
    super::desktop::follow();
    let mut l = display_off::query(QDC_ONLY_ACTIVE_PATHS)?;
    if !l.set_position(target, at) {
        bail!("the virtual monitor is not in the display layout");
    }
    let mut flags = SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES;
    if keep {
        flags |= SDC_SAVE_TO_DATABASE;
    }
    display_off::apply(Some(&l), flags)?;
    let end = Instant::now() + Duration::from_secs(3);
    loop {
        let now = displays::all().into_iter().find(|d| d.target == target);
        match now {
            Some(d) if (d.rect.left, d.rect.top) == at => return Ok(d),
            // Windows puts monitors edge to edge itself: near enough is where it stays.
            Some(d) if Instant::now() >= end => return Ok(d),
            None if Instant::now() >= end => bail!("the virtual monitor is gone"),
            _ => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}
