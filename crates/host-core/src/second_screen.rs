//! 副屏 on the main computer: the session streams a virtual display made for the viewer's device
//! beside the real ones. The platform makes it, says where the displays are and moves it; what is
//! here decides where it goes, remembers that per device and tells the viewer and this computer's UI.

use crate::platform::HostSession;
use crate::log;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use uulan_core::net::ScreenDevice;
use uulan_core::second_screen::{Desk, Places, Side};

pub(crate) struct SecondScreen {
    pub device: ScreenDevice,
    platform: Arc<dyn HostSession>,
    /// Where each device's place is kept (None: not kept).
    file: Option<PathBuf>,
    /// One move at a time.
    moving: Mutex<()>,
    /// Ended by a person, or replaced by something else: no reconnect to keep the display for.
    leaving: AtomicBool,
}

impl SecondScreen {
    pub fn new(device: ScreenDevice, platform: Arc<dyn HostSession>, file: Option<PathBuf>) -> Self {
        SecondScreen { device, platform, file, moving: Mutex::new(()), leaving: AtomicBool::new(false) }
    }

    fn places(&self) -> Places {
        self.file.as_deref().map(Places::load).unwrap_or_default()
    }

    /// Puts the new display where this device's was last. The side it is on then (None: this
    /// computer has no other display).
    pub fn arrange(&self) -> Option<Side> {
        let _one = self.moving.lock().unwrap();
        let desk = self.platform.desk()?;
        self.put(&desk, self.places().place(&self.device.id, &desk))
    }

    /// The person picked another side.
    pub fn move_to(&self, side: Side) -> Option<Side> {
        let _one = self.moving.lock().unwrap();
        let desk = self.platform.desk()?;
        let now = self.put(&desk, desk.beside(side));
        self.remember();
        now
    }

    fn put(&self, desk: &Desk, at: (i32, i32)) -> Option<Side> {
        if at == (desk.screen.left, desk.screen.top) {
            return Some(desk.side());
        }
        if let Err(e) = self.platform.place(at) {
            log(format!("second screen: could not be moved to {at:?}: {e:#}"));
        }
        let now = self.platform.desk().unwrap_or_else(|| desk.clone());
        let r = now.screen;
        log(format!("second screen \"{}\": {}x{} at ({}, {}), {:?} of the main display", self.device.name, r.width(), r.height(), r.left, r.top, now.side()));
        Some(now.side())
    }

    /// Keeps where it is now, also when it was dragged there in the system's display settings.
    fn remember(&self) {
        let (Some(file), Some(desk)) = (&self.file, self.platform.desk()) else { return };
        let mut places = self.places();
        if places.remember(&self.device.id, &self.device.name, &desk) {
            if let Err(e) = places.save(file) {
                log(format!("second screen: its place could not be kept in {}: {e}", file.display()));
            }
        }
    }

    pub fn leave(&self) {
        self.leaving.store(true, Relaxed);
    }

    /// The session is ending, the display still there.
    pub fn end(&self) {
        self.remember();
        if self.leaving.load(Relaxed) {
            self.platform.leave();
        }
    }
}
