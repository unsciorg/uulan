//! A virtual monitor for a PC with none: its monitor went into deep standby and dropped off, or is
//! unplugged, and there is nothing to capture. And for 熄屏 and 超级屏 (display_off.rs). (The Mac host's
//! twin: VirtualScreen.swift.)
//!
//! Windows can't make one by itself. This drives the Virtual Display Driver
//! (github.com/VirtualDrivers/Virtual-Display-Driver, MIT, an IddCx driver signed by SignPath
//! Foundation), which the setup program puts in uulan's folder (vdd) and --install-service
//! installs on devices of our own, ROOT\UULANVDD\NNNN, left disabled. When a session finds no
//! monitor, the driver's settings get the viewer's screen as the first (preferred) mode and a
//! device is enabled: its monitor shows up like a plugged-in one. 15 s after the last session
//! using it, the device is disabled again.
//!
//! The driver reads its settings when a device starts, so they also list the sizes a session may
//! change to: then that is a change of mode. But Windows goes by the size in mm that a monitor
//! reports when it picks the scaling, so sizes that are to look different have a monitor each
//! (`size_for`). 熄屏 plugs all of them in when it begins, and has one of them on the desktop: changing
//! to another then takes 0.5 s and touches nothing else, while Windows turns on every monitor there
//! is, for a second or two, whenever one is plugged in or out. After it they stay plugged in, off the
//! desktop, until the session ends: the picture isn't cut off once more, and the next time is quick.
//!
//! Enabling a device takes administrator rights: the system service's host has them, the app's
//! own host goes without.
//!
//! The driver is not made for two programs: all its devices share one settings path (the
//! registry), one process and its globals, so a second one started next to another gets the
//! other's settings and spoils its mode list. (Ours all have the same list.) Where another program
//! has its device, uulan installs none and borrows that one as it is: turned on if it is off, at the
//! closest of the sizes it offers, and afterwards put back the way it was. Nothing of it is written
//! to: not its settings, not the driver, not the mode Windows keeps for it.

use super::display_off::{self, Layout};
use super::displays::{self, Display, Monitor, Target};
use super::log;
use anyhow::{anyhow, bail, Context, Result};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::*;
use windows::Win32::Devices::Display::{
    QDC_ONLY_ACTIVE_PATHS, SDC_ALLOW_CHANGES, SDC_APPLY, SDC_SAVE_TO_DATABASE, SDC_TOPOLOGY_EXTEND, SDC_USE_SUPPLIED_DISPLAY_CONFIG,
};
use windows::Win32::Foundation::{ERROR_NO_MORE_ITEMS, HWND};
use windows::Win32::System::Registry::*;

/// The driver's hardware ID (its INF), and the other one it goes by (devices made by a program
/// while it runs).
const HWID: &str = r"Root\MttVDD";
const HWIDS: [&str; 2] = [HWID, "MttVDD"];
/// Our devices: ROOT\UULANVDD\NNNN, one for each of `monitors`. (An older uulan installed only one.)
const DEVICE: &str = "UULANVDD";
const DEVICES: usize = 3;
const REG_KEY: &str = r"SOFTWARE\MikeTheTech\VirtualDisplayDriver";
/// Where the setup program puts the driver package (MttVDD.inf / .dll / .cat).
const FILES: [&str; 3] = ["MttVDD.inf", "MttVDD.dll", "MttVDD.cat"];
/// How long the monitor stays after the last session (a reconnect keeps it, and the windows on it).
const LINGER: Duration = Duration::from_secs(15);

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// vdd next to the installed exe: the driver package, and its settings (the driver's host reads them
/// as LOCAL SERVICE, so not in the SYSTEM-only %ProgramData%\uulan).
pub fn dir() -> PathBuf {
    super::service::installed_exe().parent().unwrap().join("vdd")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Spec {
    pub width: u32,
    pub height: u32,
    pub hz: u32,
}

impl Spec {
    /// The viewer's screen in pixels, whatever stream size it asked for; without one (older
    /// viewers), the requested stream size, else 1920x1080. Supports 60 / 120 / 144 Hz. Its scale is
    /// not used: Windows picks that itself (`edid`).
    pub fn new(screen: Option<(u16, u16, u16)>, req: (u32, u32), fps: u32) -> Spec {
        let (mut w, mut h) = match screen {
            Some((w, h, _)) if w > 0 && h > 0 => (w as u32, h as u32),
            _ if req.0 >= 640 && req.1 >= 480 => req,
            _ => (1920, 1080),
        };
        let fit = (7680.0 / w as f64).min(4320.0 / h as f64).min(1.0);
        w = ((w as f64 * fit) as u32).max(640) & !1;
        h = ((h as f64 * fit) as u32).max(480) & !1;
        let hz = if fps > 120 { 144 } else if fps > 60 { 120 } else { 60 };
        Spec { width: w, height: h, hz }
    }
}

/// What makes the monitor a device's own that is this PC's second screen (second_screen.rs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeviceScreen {
    /// The scaling Windows should start it at, in percent.
    pub scale: u32,
    /// Its serial number: Windows keeps a scaling the user changes, and the monitor's place, by it.
    pub serial: u32,
}

impl DeviceScreen {
    /// For device `id`, which asked for `screen` (`second_screen::monitor`).
    pub fn new(screen: Option<(u16, u16, u16)>, id: &str) -> DeviceScreen {
        let scale = screen.map_or(100, |s| s.2 as u32).clamp(100, 500);
        // FNV-1a. Another text size is another monitor to Windows: a scaling the user picked for
        // one says nothing about the other.
        let serial = id.bytes().chain(scale.to_le_bytes()).fold(0x811c_9dc5u32, |h, b| (h ^ b as u32).wrapping_mul(0x0100_0193));
        DeviceScreen { scale, serial }
    }
}

/// What a monitor of ours says about itself. Windows tells them apart by that.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Says {
    /// Its size in mm.
    size: (u32, u32),
    /// A second screen's (None: stands in for a monitor).
    serial: Option<u32>,
}

/// The one for `s`. A second screen has the size at which its pixels make the device's scaling: 100 %
/// is about 110 pixels per inch.
fn says(s: Spec, own: Spec, device: Option<DeviceScreen>) -> Says {
    let Some(d) = device else { return Says { size: size_for(s, own), serial: None } };
    let h = (s.height * 2540 / (110 * d.scale)).clamp(1, 4095);
    Says { size: ((h * s.width / s.height).min(4095), h), serial: Some(d.serial) }
}

/// The driver's own EDID ("VDD by MTT", EDID MTT 1337), the rest of its 256 bytes zeros.
#[rustfmt::skip]
const EDID: [u8; 160] = [
    0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00, 0x36, 0x94, 0x37, 0x13, 0xe7, 0x1e, 0xe7, 0x1e,
    0x1c, 0x22, 0x01, 0x03, 0x80, 0x32, 0x1f, 0x78, 0x07, 0xee, 0x95, 0xa3, 0x54, 0x4c, 0x99, 0x26,
    0x0f, 0x50, 0x54, 0x00, 0x00, 0x00, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01,
    0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x02, 0x3a, 0x80, 0x18, 0x71, 0x38, 0x2d, 0x40, 0x58, 0x2c,
    0x45, 0x00, 0x63, 0xc8, 0x10, 0x00, 0x00, 0x06, 0x00, 0x00, 0x00, 0xfd, 0x00, 0x17, 0xf0, 0x0f,
    0xff, 0x37, 0x00, 0x0a, 0x20, 0x20, 0x20, 0x20, 0x20, 0x20, 0x00, 0x00, 0x00, 0x10, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xfc,
    0x00, 0x56, 0x44, 0x44, 0x20, 0x62, 0x79, 0x20, 0x4d, 0x54, 0x54, 0x0a, 0x20, 0x20, 0x01, 0xc2,
    0x02, 0x03, 0x20, 0x40, 0xe6, 0x06, 0x0d, 0x01, 0xa2, 0xa2, 0x10, 0xe3, 0x05, 0xd8, 0x00, 0x67,
    0xd8, 0x5d, 0xc4, 0x01, 0x6e, 0x80, 0x00, 0x68, 0x03, 0x0c, 0x00, 0x00, 0x00, 0x30, 0x00, 0x0b,
];

/// How big a monitor for `s` says it is, width and height in mm: as an ordinary desktop monitor (27"
/// at 16:9; wider ones as high). Windows picks the display scaling by that, 150 % for 4K and 100 %
/// for 1440 lines, and keeps what the user changes it to for this monitor. So a size belongs on a
/// monitor that says what a new one for it would: on a 27" one, 5120 x 1440 would be 150 %. Those of
/// 超级屏 with 1440 lines share one that doesn't say, for which Windows takes 100 %.
fn size_for(s: Spec, own: Spec) -> (u32, u32) {
    if s.height == 1440 && (s.width, s.height) != (own.width, own.height) {
        return (0, 0);
    }
    ((336 * s.width / s.height).min(4095), 336)
}

/// The sizes 超级屏 has beside the viewer's own.
fn menu() -> impl Iterator<Item = (u32, u32)> {
    uulan_core::session::super_screens(crate::proto::OS_WINDOWS).map(|(_, _, (w, h, _))| (w as u32, h as u32)).filter(|&(w, _)| w > 0)
}

/// The monitors a session may need, one for each `size_for`, by a size to begin with: the one for `s`
/// first.
fn monitors(s: Spec, own: Spec) -> Vec<Spec> {
    let mut v: Vec<Spec> = Vec::new();
    for (width, height) in [(s.width, s.height), (own.width, own.height)].into_iter().chain(menu()) {
        let m = Spec { width, height, ..s };
        if !v.iter().any(|o| size_for(*o, own) == size_for(m, own)) {
            v.push(m);
        }
    }
    v
}

/// What the monitor says about itself: the driver's EDID, but of that size. (The driver's own says 355 x
/// 200 mm, a 16" laptop: 250 % for 4K.)
fn edid(Says { size: (w, h), serial }: Says) -> [u8; 256] {
    let mut e = [0; 256];
    e[..EDID.len()].copy_from_slice(&EDID);
    if let Some(n) = serial {
        e[12..16].copy_from_slice(&n.to_le_bytes());
        // The name descriptor's 13 characters: what Windows' display settings call it.
        e[113..126].copy_from_slice(b"uulan screen\n");
    }
    // In cm, then in mm in the detailed timing.
    (e[21], e[22]) = ((w / 10).min(255) as u8, (h / 10) as u8);
    (e[66], e[67], e[68]) = (w as u8, h as u8, ((w >> 8) << 4 | h >> 8) as u8);
    for block in e.chunks_mut(128) {
        block[127] = block[..127].iter().fold(0u8, |sum, b| sum.wrapping_sub(*b));
    }
    e
}

/// The modes our monitors offer: `first` (the driver's preferred one), then the others a session may
/// need: for `s` now, for the viewer's screen (`own`) and those of 超级屏. Each at every rate a viewer
/// asks for.
fn offered(first: Spec, s: Spec, own: Spec) -> Vec<Spec> {
    let mut v: Vec<Spec> = Vec::new();
    for (width, height) in [first, s, own].map(|s| (s.width, s.height)).into_iter().chain(menu()) {
        for hz in [first.hz, 144, 120, 60] {
            let m = Spec { width, height, hz };
            if !v.contains(&m) {
                v.push(m);
            }
        }
    }
    v
}

/// vdd_settings.xml offering `modes`.
fn settings_xml(modes: &[Spec]) -> String {
    let modes: String = modes
        .iter()
        .map(|m| format!("    <resolution><width>{}</width><height>{}</height><refresh_rate>{}</refresh_rate></resolution>\n", m.width, m.height, m.hz))
        .collect();
    format!(
        "<?xml version='1.0' encoding='utf-8'?>
<!-- Written by uulan for its virtual monitor (client/src/host/vdisplay.rs): each session rewrites it. -->
<vdd_settings>
  <monitors><count>1</count></monitors>
  <gpu><friendlyname>default</friendlyname></gpu>
  <resolutions>
{modes}  </resolutions>
  <logging><SendLogsThroughPipe>false</SendLogsThroughPipe><logging>false</logging><debuglogging>false</debuglogging></logging>
  <colour><SDR10bit>false</SDR10bit><HDRPlus>false</HDRPlus><ColourFormat>RGB</ColourFormat></colour>
  <cursor><HardwareCursor>true</HardwareCursor><CursorMaxX>128</CursorMaxX><CursorMaxY>128</CursorMaxY><AlphaCursorSupport>true</AlphaCursorSupport><XorCursorSupportLevel>2</XorCursorSupportLevel></cursor>
  <edid><CustomEdid>true</CustomEdid><CustomDisplayId>false</CustomDisplayId><PreventSpoof>false</PreventSpoof><EdidCeaOverride>false</EdidCeaOverride></edid>
  <iddcx><D3D12SwapChain>true</D3D12SwapChain><VirtualI2c>false</VirtualI2c><StaticDesktopReencodeFrameCount>0</StaticDesktopReencodeFrameCount></iddcx>
</vdd_settings>
"
    )
}

/// For the device that starts next: a monitor that says `what` and offers `modes`.
fn write_settings(what: Says, modes: &[Spec]) -> Result<()> {
    for (name, data) in [("user_edid.bin", &edid(what)[..]), ("vdd_settings.xml", settings_xml(modes).as_bytes())] {
        let path = dir().join(name);
        let tmp = dir().join(format!("{name}.tmp"));
        std::fs::write(&tmp, data).with_context(|| format!("写入 {}", tmp.display()))?;
        std::fs::rename(&tmp, &path).with_context(|| format!("写入 {}", path.display()))?;
    }
    Ok(())
}

// ---- devices ------------------------------------------------------------------------

/// A device information set (destroyed on drop).
struct DevSet(HDEVINFO);

impl Drop for DevSet {
    fn drop(&mut self) {
        unsafe {
            let _ = SetupDiDestroyDeviceInfoList(self.0);
        }
    }
}

/// A device with the driver.
struct Device {
    data: SP_DEVINFO_DATA,
    /// Instance ID, `ROOT\UULANVDD\0000`.
    id: String,
}

struct Found {
    ours: Vec<Device>,
    /// Another program's (one that is on, if any is).
    other: Option<Device>,
}

impl Found {
    /// The one to show a monitor with, see the top.
    unsafe fn choose(&self) -> Option<&Device> {
        let other_on = self.other.as_ref().is_some_and(|d| enabled(&d.data));
        match (self.ours.first(), &self.other) {
            (Some(_), Some(o)) if other_on || !path_is_ours() => Some(o),
            (Some(d), _) => Some(d),
            (None, o) => o.as_ref(),
        }
    }

    fn get(&self, id: &str) -> Option<&Device> {
        self.ours.iter().chain(&self.other).find(|d| d.id == id)
    }

    /// Those of ours that are on.
    unsafe fn on(&self) -> Vec<&Device> {
        self.ours.iter().filter(|d| enabled(&d.data)).collect()
    }
}

/// One of our own devices, by its instance ID.
pub fn is_ours(id: &str) -> bool {
    id.to_ascii_uppercase().starts_with(&format!(r"ROOT\{DEVICE}\"))
}

/// The device with this instance ID has the Virtual Display Driver.
pub fn is_driver_of(id: &str) -> bool {
    if id.is_empty() || is_ours(id) {
        return !id.is_empty();
    }
    unsafe {
        let mut node = 0u32;
        if CM_Locate_DevNodeW(&mut node, PCWSTR(wide(id).as_ptr()), CM_LOCATE_DEVNODE_NORMAL) != CR_SUCCESS {
            return false;
        }
        let mut buf = [0u16; 512];
        let mut len = (buf.len() * 2) as u32;
        CM_Get_DevNode_Registry_PropertyW(node, CM_DRP_HARDWAREID, None, Some(buf.as_mut_ptr() as *mut _), &mut len, 0) == CR_SUCCESS
            && is_hwid(&multi_sz(&buf))
    }
}

fn is_hwid(ids: &[String]) -> bool {
    ids.iter().any(|i| HWIDS.iter().any(|h| h.eq_ignore_ascii_case(i)))
}

fn multi_sz(w: &[u16]) -> Vec<String> {
    w.split(|&c| c == 0).take_while(|s| !s.is_empty()).map(String::from_utf16_lossy).collect()
}

unsafe fn instance_id(set: &DevSet, d: &SP_DEVINFO_DATA) -> String {
    let mut buf = [0u16; 512];
    let mut n = 0u32;
    if SetupDiGetDeviceInstanceIdW(set.0, d, Some(&mut buf), Some(&mut n)).is_err() {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(0)])
}

unsafe fn hardware_ids(set: &DevSet, d: &SP_DEVINFO_DATA) -> Vec<String> {
    let mut buf = [0u8; 1024];
    if SetupDiGetDeviceRegistryPropertyW(set.0, d, SPDRP_HARDWAREID, None, Some(&mut buf), None).is_err() {
        return Vec::new();
    }
    let w: Vec<u16> = buf.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
    multi_sz(&w)
}

/// The display-class devices with the driver (of others', not the ones that are no longer there).
unsafe fn find() -> Result<(DevSet, Found)> {
    let set = DevSet(SetupDiGetClassDevsW(Some(&GUID_DEVCLASS_DISPLAY), PCWSTR::null(), HWND::default(), SETUP_DI_GET_CLASS_DEVS_FLAGS(0))?);
    let mut found = Found { ours: Vec::new(), other: None };
    for i in 0.. {
        let mut d = SP_DEVINFO_DATA { cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32, ..Default::default() };
        if let Err(e) = SetupDiEnumDeviceInfo(set.0, i, &mut d) {
            if e.code() == ERROR_NO_MORE_ITEMS.to_hresult() {
                break;
            }
            continue;
        }
        if !is_hwid(&hardware_ids(&set, &d)) {
            continue;
        }
        let dev = Device { id: instance_id(&set, &d).to_ascii_uppercase(), data: d };
        if is_ours(&dev.id) {
            found.ours.push(dev);
        } else if node_status(&d).is_some() && (found.other.is_none() || enabled(&d)) {
            found.other = Some(dev);
        }
    }
    Ok((set, found))
}

unsafe fn set_state(set: &DevSet, d: &SP_DEVINFO_DATA, enable: bool) -> Result<()> {
    let p = SP_PROPCHANGE_PARAMS {
        ClassInstallHeader: SP_CLASSINSTALL_HEADER {
            cbSize: std::mem::size_of::<SP_CLASSINSTALL_HEADER>() as u32,
            InstallFunction: DIF_PROPERTYCHANGE,
        },
        StateChange: if enable { DICS_ENABLE } else { DICS_DISABLE },
        Scope: DICS_FLAG_GLOBAL,
        HwProfile: 0,
    };
    SetupDiSetClassInstallParamsW(set.0, Some(d), Some(&p.ClassInstallHeader), std::mem::size_of::<SP_PROPCHANGE_PARAMS>() as u32)?;
    SetupDiCallClassInstaller(DIF_PROPERTYCHANGE, set.0, Some(d))
        .with_context(|| if enable { "启用虚拟显示器" } else { "停用虚拟显示器" })?;
    Ok(())
}

/// None: the device is not there (Windows only remembers it).
unsafe fn node_status(d: &SP_DEVINFO_DATA) -> Option<(CM_DEVNODE_STATUS_FLAGS, CM_PROB)> {
    let (mut status, mut problem) = (CM_DEVNODE_STATUS_FLAGS(0), CM_PROB(0));
    (CM_Get_DevNode_Status(&mut status, &mut problem, d.DevInst, 0) == CR_SUCCESS).then_some((status, problem))
}

/// Started, i.e. not disabled (and driver installed).
unsafe fn enabled(d: &SP_DEVINFO_DATA) -> bool {
    node_status(d).is_some_and(|(status, _)| status.0 & DN_STARTED.0 != 0)
}

// ---- install ------------------------------------------------------------------------

fn read_vddpath() -> Option<String> {
    unsafe {
        let mut key = HKEY::default();
        RegOpenKeyExW(HKEY_LOCAL_MACHINE, PCWSTR(wide(REG_KEY).as_ptr()), 0, KEY_READ, &mut key).ok().ok()?;
        let mut buf = [0u16; 520];
        let mut len = (buf.len() * 2) as u32;
        let r = RegQueryValueExW(key, PCWSTR(wide("VDDPATH").as_ptr()), None, None, Some(buf.as_mut_ptr() as *mut u8), Some(&mut len));
        let _ = RegCloseKey(key);
        r.ok().ok()?;
        Some(String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(0)]))
    }
}

fn same_dir(a: &str, b: &Path) -> bool {
    a.trim_end_matches('\\').eq_ignore_ascii_case(b.display().to_string().trim_end_matches('\\'))
}

fn path_is_ours() -> bool {
    read_vddpath().is_some_and(|p| same_dir(&p, &dir()))
}

fn set_vddpath(path: Option<&Path>) -> Result<()> {
    unsafe {
        let mut key = HKEY::default();
        RegCreateKeyExW(HKEY_LOCAL_MACHINE, PCWSTR(wide(REG_KEY).as_ptr()), 0, PCWSTR::null(), REG_OPTION_NON_VOLATILE, KEY_ALL_ACCESS, None, &mut key, None)
            .ok()?;
        let name = wide("VDDPATH");
        let r = match path {
            Some(p) => {
                let v = wide(&p.display().to_string());
                RegSetValueExW(key, PCWSTR(name.as_ptr()), 0, REG_SZ, Some(std::slice::from_raw_parts(v.as_ptr() as *const u8, v.len() * 2)))
            }
            None => RegDeleteValueW(key, PCWSTR(name.as_ptr())),
        };
        let _ = RegCloseKey(key);
        r.ok()?;
        Ok(())
    }
}

/// HKLM\Software\uulan: the driver package's name in the driver store (oemNN.inf), for uninstall.
const VDD_INF: &str = "VddInf";
/// There too: why the driver could not be installed, for 本机 and the viewer.
const VDD_ERROR: &str = "VddError";
/// There too: the settings path another program left behind when its driver went, for uninstall.
const VDD_PATH_BEFORE: &str = "VddPathBefore";
/// There too, while another program's device is borrowed: `on` / `off`, its instance ID and the mode it
/// had ("on ROOT\DISPLAY\0000 1920 1080 60"), for the next host if this one dies.
const VDD_BORROWED: &str = "VddBorrowed";

fn remember(name: &str, text: Option<&str>) {
    unsafe {
        let mut key = HKEY::default();
        if RegCreateKeyExW(HKEY_LOCAL_MACHINE, windows::core::w!(r"Software\uulan"), 0, PCWSTR::null(), REG_OPTION_NON_VOLATILE, KEY_ALL_ACCESS, None, &mut key, None).is_err() {
            return;
        }
        let name = wide(name);
        let name = PCWSTR(name.as_ptr());
        let _ = match text {
            Some(t) => {
                let v = wide(t);
                RegSetValueExW(key, name, 0, REG_SZ, Some(std::slice::from_raw_parts(v.as_ptr() as *const u8, v.len() * 2)))
            }
            None => RegDeleteValueW(key, name),
        };
        let _ = RegCloseKey(key);
    }
}

fn remembered(name: &str) -> Option<String> {
    unsafe {
        let mut key = HKEY::default();
        RegOpenKeyExW(HKEY_LOCAL_MACHINE, windows::core::w!(r"Software\uulan"), 0, KEY_READ, &mut key).ok().ok()?;
        let mut buf = [0u16; 1024];
        let mut len = (buf.len() * 2) as u32;
        let name = wide(name);
        let r = RegQueryValueExW(key, PCWSTR(name.as_ptr()), None, None, Some(buf.as_mut_ptr() as *mut u8), Some(&mut len));
        let _ = RegCloseKey(key);
        r.ok().ok()?;
        Some(String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(0)])).filter(|s| !s.is_empty())
    }
}

/// How `install` went.
pub fn remember_install(r: &Result<()>) {
    let why = r.as_ref().err().map(|e| format!("{e:#}").chars().take(300).collect::<String>());
    remember(VDD_ERROR, why.as_deref());
}

/// Whether this PC can show a virtual monitor, as far as can be told without trying (also without
/// administrator rights).
#[derive(Clone, Debug)]
pub enum Status {
    Ready,
    /// With another program's Virtual Display Driver.
    Borrowed,
    /// 熄屏, 超级屏 and sessions without a monitor won't work, and why.
    Missing(String),
}

/// `status`, looked up every few seconds at most: the UI asks whenever it draws, viewers whenever
/// they look for devices.
pub fn status_lately() -> Status {
    static LAST: Mutex<Option<(Instant, Status)>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap();
    if let Some((_, s)) = last.as_ref().filter(|(at, _)| at.elapsed() < Duration::from_secs(3)) {
        return s.clone();
    }
    last.insert((Instant::now(), status())).1.clone()
}

pub fn status() -> Status {
    unsafe {
        let Ok((_set, found)) = find() else { return Status::Missing("查不到这台电脑的显示设备".into()) };
        let Some(d) = found.choose() else { return Status::Missing(not_installed()) };
        match problem_code(&d.data) {
            Some(code) => Status::Missing(format!("虚拟显示器驱动有问题（设备管理器里的代码 {code}）")),
            None if is_ours(&d.id) => Status::Ready,
            None => Status::Borrowed,
        }
    }
}

fn not_installed() -> String {
    match remembered(VDD_ERROR) {
        _ if super::service::state().is_none() => "没有装 uulan 系统服务，虚拟显示器驱动随它一起装".into(),
        Some(e) => format!("虚拟显示器驱动没有装上：{e}"),
        None => "虚拟显示器驱动没有装上".into(),
    }
}

/// Device Manager's code for what is wrong with the device, if anything (disabled is how it should be).
unsafe fn problem_code(d: &SP_DEVINFO_DATA) -> Option<u32> {
    let (status, problem) = node_status(d)?;
    (status.0 & DN_HAS_PROBLEM.0 != 0 && problem != CM_PROB_DISABLED).then_some(problem.0)
}

/// --install-service, as administrator: the driver package from `src` (next to the exe being
/// installed) into vdd next to the installed exe, into the driver store (where Windows asks whether
/// to trust its publisher, unless it already does), and onto our devices, which are then disabled
/// until a session needs one. `previous`: the vdd folder of the copy the service ran so far (uulan
/// moved): the driver's settings may point there, and that is ours too.
pub fn install(src: &Path, previous: Option<&Path>) -> Result<()> {
    let dst = dir();
    if !FILES.iter().all(|f| src.join(f).exists() || dst.join(f).exists()) {
        bail!("安装包里没有虚拟显示器驱动（{}）", src.display());
    }
    std::fs::create_dir_all(&dst)?;
    if src.canonicalize().ok() != dst.canonicalize().ok() {
        for f in FILES {
            if src.join(f).exists() {
                std::fs::copy(src.join(f), dst.join(f)).with_context(|| format!("复制 {f}"))?;
            }
        }
    }
    unsafe {
        let (_set, found) = find()?;
        if found.other.is_some() {
            // Installing the driver would also replace theirs.
            crate::setup::log_line(false, "电脑上已经有别的程序装的 Virtual Display Driver：熄屏和超级屏借用它，不再装一份");
            return Ok(());
        }
    }
    // Left behind by a program whose driver is gone.
    if let Some(p) = read_vddpath().filter(|p| !same_dir(p, &dst) && !previous.is_some_and(|o| same_dir(p, o))) {
        remember(VDD_PATH_BEFORE, Some(&p));
    }
    set_vddpath(Some(&dst))?;
    let usual = Spec { width: 1920, height: 1080, hz: 60 };
    write_settings(says(usual, usual, None), &offered(usual, usual, usual))?;
    let inf = dst.join("MttVDD.inf");
    let inf_w = wide(&inf.display().to_string());
    unsafe {
        // Into the driver store (the publisher prompt, if any, is here).
        let mut oem = [0u16; 260];
        let mut comp = PWSTR::null();
        SetupCopyOEMInfW(PCWSTR(inf_w.as_ptr()), PCWSTR::null(), SPOST_PATH, SP_COPY_STYLE(0), Some(&mut oem), None, Some(&mut comp))
            .context("把虚拟显示器驱动放进驱动库（没有信任它的发布者？）")?;
        if !comp.is_null() {
            remember(VDD_INF, Some(&comp.to_string().unwrap_or_default()));
        }
        // Installing it once more would turn every one of them on and off again, monitors and all, for ten
        // seconds: enough for NVIDIA's background programs to crash.
        let version = std::fs::read(&inf).ok().and_then(|b| inf_version(&b));
        let (set, found) = find()?;
        let there = found.ours.len();
        if version.is_some() && there >= DEVICES && found.ours.iter().all(|d| problem_code(&d.data).is_none() && driver_version(&set, &d.data) == version) {
            for d in found.on() {
                set_state(&set, &d.data, false)?;
            }
            return Ok(());
        }
        for _ in there..DEVICES {
            let list = DevSet(SetupDiCreateDeviceInfoList(Some(&GUID_DEVCLASS_DISPLAY), HWND::default())?);
            let mut d = SP_DEVINFO_DATA { cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32, ..Default::default() };
            SetupDiCreateDeviceInfoW(
                list.0,
                PCWSTR(wide(DEVICE).as_ptr()),
                &GUID_DEVCLASS_DISPLAY,
                PCWSTR(wide("uulan 虚拟显示器").as_ptr()),
                HWND::default(),
                DICD_GENERATE_ID,
                Some(&mut d),
            )?;
            let ids: Vec<u8> = wide(HWID).into_iter().chain(Some(0)).flat_map(|c| c.to_le_bytes()).collect();
            SetupDiSetDeviceRegistryPropertyW(list.0, &mut d, SPDRP_HARDWAREID, Some(&ids))?;
            SetupDiCallClassInstaller(DIF_REGISTERDEVICE, list.0, Some(&d)).context("创建虚拟显示器设备")?;
        }
        let mut reboot = windows::Win32::Foundation::BOOL(0);
        if let Err(e) = UpdateDriverForPlugAndPlayDevicesW(HWND::default(), PCWSTR(wide(HWID).as_ptr()), PCWSTR(inf_w.as_ptr()), UPDATEDRIVERFORPLUGANDPLAYDEVICES_FLAGS(0), Some(&mut reboot)) {
            // ERROR_NO_MORE_ITEMS: the devices already have this driver.
            if e.code() != ERROR_NO_MORE_ITEMS.to_hresult() {
                if there == 0 {
                    let _ = remove_devices();
                }
                return Err(anyhow!(e).context("给虚拟显示器设备装驱动"));
            }
        }
        // Not until a session needs it.
        let (set, found) = find()?;
        if found.ours.is_empty() {
            bail!("虚拟显示器设备没有建好");
        }
        for d in &found.ours {
            set_state(&set, &d.data, false)?;
        }
    }
    Ok(())
}

/// The version in a driver package's INF (`DriverVer = 12/03/2026,26.12.3.103`).
fn inf_version(inf: &[u8]) -> Option<String> {
    let text = match inf {
        [0xff, 0xfe, rest @ ..] => String::from_utf16_lossy(&rest.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>()),
        _ => String::from_utf8_lossy(inf).into_owned(),
    };
    let value = text.lines().filter_map(|l| l.split_once('=')).find(|(k, _)| k.trim().eq_ignore_ascii_case("DriverVer"))?.1;
    let version = value.split(';').next()?.split_once(',')?.1.trim();
    (!version.is_empty()).then(|| version.into())
}

/// The version of the driver installed on a device. None: there is none.
unsafe fn driver_version(set: &DevSet, d: &SP_DEVINFO_DATA) -> Option<String> {
    let key = SetupDiOpenDevRegKey(set.0, d, DICS_FLAG_GLOBAL.0, 0, DIREG_DRV, KEY_READ.0).ok()?;
    let mut buf = [0u16; 64];
    let mut len = (buf.len() * 2) as u32;
    let r = RegQueryValueExW(key, windows::core::w!("DriverVersion"), None, None, Some(buf.as_mut_ptr() as *mut u8), Some(&mut len));
    let _ = RegCloseKey(key);
    r.ok().ok()?;
    Some(String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(0)]))
}

unsafe fn remove_devices() -> Result<()> {
    let (set, found) = find()?;
    let p = SP_REMOVEDEVICE_PARAMS {
        ClassInstallHeader: SP_CLASSINSTALL_HEADER {
            cbSize: std::mem::size_of::<SP_CLASSINSTALL_HEADER>() as u32,
            InstallFunction: DIF_REMOVE,
        },
        Scope: DI_REMOVEDEVICE_GLOBAL,
        HwProfile: 0,
    };
    for d in &found.ours {
        SetupDiSetClassInstallParamsW(set.0, Some(&d.data), Some(&p.ClassInstallHeader), std::mem::size_of::<SP_REMOVEDEVICE_PARAMS>() as u32)?;
        SetupDiCallClassInstaller(DIF_REMOVE, set.0, Some(&d.data))?;
    }
    Ok(())
}

/// --uninstall-service: our devices, the driver package (unless another device uses it) and the
/// settings path.
pub fn uninstall(previous: Option<&Path>) {
    unsafe {
        if let Err(e) = remove_devices() {
            crate::setup::log_line(true, &format!("虚拟显示器设备没有删掉：{e:#}"));
        }
        let others = find().map(|(_, f)| f.other.is_some()).unwrap_or(true);
        if !others {
            if let Some(inf) = remembered(VDD_INF) {
                let _ = SetupUninstallOEMInfW(PCWSTR(wide(&inf).as_ptr()), 0, None);
            }
        }
    }
    remember(VDD_INF, None);
    remember(VDD_ERROR, None);
    let before = remembered(VDD_PATH_BEFORE);
    if read_vddpath().is_some_and(|p| same_dir(&p, &dir()) || previous.is_some_and(|o| same_dir(&p, o))) {
        let _ = set_vddpath(before.as_deref().map(Path::new));
    }
    remember(VDD_PATH_BEFORE, None);
}

// ---- sessions -----------------------------------------------------------------------

/// UULAN_VIRTUAL_DISPLAY=always: sessions stream the virtual monitor even with real ones
/// around (it extends the desktop). For testing it, and the multi-monitor work it's meant for.
pub fn forced() -> bool {
    std::env::var("UULAN_VIRTUAL_DISPLAY").is_ok_and(|v| v == "always")
}

struct State {
    users: usize,
    /// What is on for us (None: nothing, as far as we know).
    on: Option<On>,
    /// Bumped by every acquire and release: a pending disable only runs if it's still current.
    gen: u64,
}

/// Devices, by their instance IDs.
enum On {
    /// Ours, for a viewer whose screen is `own`, each with what its monitor says.
    Ours { own: Spec, devices: Vec<(String, Says)> },
    /// Another program's. `before`: it was on already, so it stays on, and this is the layout to go back
    /// to.
    Other { id: String, before: Option<Layout> },
}

static STATE: Mutex<State> = Mutex::new(State { users: 0, on: None, gen: 0 });

/// The target of the monitor the session streams. (Not in STATE, which is locked for as long as one
/// takes to come.)
static TARGET: Mutex<Target> = Mutex::new((0, 0));

/// How long Windows may take to list a new monitor.
const APPEAR: Duration = Duration::from_secs(10);

/// The monitor of device `id`, if it is on the desktop.
fn monitor_of(id: &str) -> Option<Monitor> {
    displays::active()?.into_iter().find(|m| m.adapter_id == id && !m.gone)
}

impl State {
    /// The monitor for `spec`, plugged in if it isn't yet, on the desktop or not. `all`: with it, those
    /// for the other sizes a session may change to. `screen`: it is that device's second screen.
    fn monitor(&mut self, spec: Spec, own: Spec, screen: Option<DeviceScreen>, all: bool) -> Result<Target> {
        connected(&unsafe { self.device(spec, own, screen, all)? })
    }

    /// Its device.
    unsafe fn device(&mut self, spec: Spec, own: Spec, screen: Option<DeviceScreen>, all: bool) -> Result<String> {
        let (set, found) = find()?;
        let is_on = |id: &str| found.get(id).is_some_and(|d| enabled(&d.data));
        match &mut self.on {
            Some(On::Other { id, .. }) if is_on(id) => return Ok(id.clone()),
            // Someone may have turned one off in Device Manager.
            Some(On::Ours { devices, .. }) => devices.retain(|(id, _)| is_on(id)),
            _ => self.on = None,
        }
        if !matches!(&self.on, Some(On::Ours { devices, .. }) if !devices.is_empty()) {
            let Some(d) = found.choose() else {
                let fix = if super::service::state().is_some() { "；在那台电脑的 uulan「本机」页点「重新安装」" } else { "" };
                bail!("{}{fix}", not_installed());
            };
            // Left on by an earlier host. (Installing the driver for another program's turned them on as
            // well: not monitors anyone wants.)
            let left = found.on().len();
            unplug()?;
            if !is_ours(&d.id) {
                let end = Instant::now() + Duration::from_secs(3);
                while left > 0 && Instant::now() < end && found.ours.iter().any(|o| monitor_of(&o.id).is_some()) {
                    std::thread::sleep(Duration::from_millis(100));
                }
                return self.borrow(&set, d);
            }
            if !path_is_ours() {
                set_vddpath(Some(&dir()))?;
            }
            self.on = Some(On::Ours { own, devices: Vec::new() });
        }
        let Some(On::Ours { own: was, devices }) = &mut self.on else { bail!("虚拟显示器不见了") };
        let what = says(spec, own, screen);
        let there = devices.iter().any(|d| d.1 == what);
        // (A second screen's is only ever its own.)
        let same_viewer = (was.width, was.height) == (own.width, own.height) && devices.iter().all(|d| d.1.serial == what.serial);
        if !same_viewer || !there && (screen.is_some() || devices.len() == found.ours.len()) {
            // For another screen, or there is no device left for this one: off, and on again.
            unplug()?;
            devices.clear();
            *was = own;
        }
        for (i, s) in monitors(spec, own).into_iter().take(if all { DEVICES } else { 1 }).enumerate() {
            let what = says(s, own, screen);
            if devices.iter().any(|d| d.1 == what) {
                continue;
            }
            let Some(d) = found.ours.iter().find(|d| !devices.iter().any(|(id, _)| *id == d.id)) else { break };
            match plug_in(&set, d, what, &offered(s, spec, own)) {
                Ok(()) => devices.push((d.id.clone(), what)),
                Err(e) if i == 0 => return Err(e),
                // It does without: the change to that size takes longer.
                Err(e) => log(format!("virtual monitor for {}x{}: {e:#}", s.width, s.height)),
            }
        }
        let d = devices.iter().find(|d| d.1 == what).ok_or_else(|| anyhow!("虚拟显示器不见了"))?;
        Ok(d.0.clone())
    }

    /// Another program's device, turned on if it isn't.
    unsafe fn borrow(&mut self, set: &DevSet, d: &Device) -> Result<String> {
        let on = enabled(&d.data);
        let before = if on { Some(display_off::query(QDC_ONLY_ACTIVE_PATHS)?) } else { None };
        let mode = monitor_of(&d.id).and_then(|m| current_mode(&m.device));
        let mode = mode.map_or(String::new(), |m| format!(" {} {} {}", m.width, m.height, m.hz));
        remember(VDD_BORROWED, Some(&format!("{} {}{mode}", if on { "on" } else { "off" }, d.id)));
        if !on {
            set_state(set, &d.data, true).inspect_err(|_| remember(VDD_BORROWED, None))?;
        }
        self.on = Some(On::Other { id: d.id.clone(), before });
        Ok(d.id.clone())
    }

    /// Ours off again, or another program's the way it was. If that fails it is still `on`.
    fn let_go(&mut self) -> Result<()> {
        match &self.on {
            None => {}
            Some(On::Ours { .. }) => {
                super::desktop::follow();
                let _ = display_off::real_only().inspect_err(|e| log(format!("virtual monitor: {e:#}")));
                unsafe { unplug()? }
            }
            Some(On::Other { id, before }) => {
                match before {
                    Some(l) => {
                        super::desktop::follow();
                        // As the layout Windows keeps, which it was.
                        display_off::apply(Some(l), SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES | SDC_SAVE_TO_DATABASE)?;
                    }
                    None => unsafe { turn_off(id)? },
                }
                remember(VDD_BORROWED, None);
            }
        }
        self.on = None;
        Ok(())
    }
}

/// Turns on our device `d` with a monitor that says `what` and offers `modes`. Returns when that is there:
/// until then the driver may still read its settings, and would get the next device's.
unsafe fn plug_in(set: &DevSet, d: &Device, what: Says, modes: &[Spec]) -> Result<()> {
    if enabled(&d.data) {
        turn_off(&d.id)?;
    }
    write_settings(what, modes)?;
    set_state(set, &d.data, true)?;
    let t = connected(&d.id);
    if t.is_err() {
        let _ = set_state(set, &d.data, false);
    }
    t.map(drop)
}

/// The monitor of device `id`, once it is plugged in.
fn connected(id: &str) -> Result<Target> {
    let end = Instant::now() + APPEAR;
    loop {
        if let Some(t) = displays::connected(id) {
            return Ok(t);
        }
        if Instant::now() >= end {
            let code = unsafe { find().ok().and_then(|(_set, f)| problem_code(&f.get(id)?.data)) };
            bail!("虚拟显示器 10 秒内没有出现{}", code.map_or(String::new(), |c| format!("，设备管理器里的代码 {c}")));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Every device of ours off, all at the same time: one by one, Windows would put the ones that are left
/// on the desktop.
unsafe fn unplug() -> Result<()> {
    let (_set, found) = find()?;
    std::thread::scope(|s| {
        let off: Vec<_> = found.on().into_iter().map(|d| s.spawn(|| turn_off(&d.id))).collect();
        off.into_iter().map(|t| t.join().unwrap_or_else(|_| Err(anyhow!("停用虚拟显示器时出错了")))).collect()
    })
}

/// Windows can refuse to turn the monitor off (a program is using it): tried again this often, for
/// about a minute.
const RETRY: Duration = Duration::from_secs(2);
const TRIES: usize = 30;

/// The monitor goes `wait` from now, unless a session has it again by then (`gen` moved on).
fn let_go_in(wait: Duration, gen: u64) {
    let _ = std::thread::Builder::new().name("vdisplay-linger".into()).spawn(move || {
        std::thread::sleep(wait);
        for left in (0..TRIES).rev() {
            let mut st = STATE.lock().unwrap();
            if st.gen != gen || st.users > 0 {
                return;
            }
            match st.let_go() {
                Ok(()) => return log("virtual monitor let go (no session)"),
                Err(e) if left + 1 == TRIES => log(format!("virtual monitor: {e:#}; trying again")),
                Err(e) if left == 0 => log(format!("virtual monitor: {e:#}; it stays on until the next session ends")),
                Err(_) => {}
            }
            drop(st);
            std::thread::sleep(RETRY);
        }
    });
}

/// Held by a session streaming the virtual monitor; dropping it lets the monitor go (after
/// LINGER, unless another session takes it).
pub struct Hold {
    stays: bool,
    /// With the monitors for all sizes, see `acquire`.
    all: bool,
    screen: Option<DeviceScreen>,
}

impl Drop for Hold {
    fn drop(&mut self) {
        let mut st = STATE.lock().unwrap();
        st.users = st.users.saturating_sub(1);
        if st.users > 0 {
            return;
        }
        st.gen += 1;
        let_go_in(LINGER, st.gen);
    }
}

impl Hold {
    /// Which monitor it is: another one after `change`, whoever asked for that.
    pub fn target(&self) -> Target {
        *TARGET.lock().unwrap()
    }

    /// It is another program's, and was on before: it stays when this goes, the way it was.
    pub fn stays(&self) -> bool {
        self.stays
    }

    /// Lets the monitor go right away instead of after LINGER (it is on the desktop next to real ones:
    /// the pointer shouldn't wander off onto a screen nobody sees).
    pub fn release_now(self) {
        std::mem::forget(self);
        let mut st = STATE.lock().unwrap();
        st.users = st.users.saturating_sub(1);
        if st.users > 0 {
            return;
        }
        st.gen += 1;
        match st.let_go() {
            Ok(()) => log("virtual monitor let go"),
            Err(e) => {
                log(format!("virtual monitor: {e:#}"));
                let_go_in(RETRY, st.gen);
            }
        }
    }

    /// Another size or rate, for `fit`. It may be for another monitor: that is the `target` now, plugged
    /// in, but not on the desktop yet. An error: it is as it was, or gone.
    pub fn change(&self, spec: Spec, own: Spec) -> Result<()> {
        super::desktop::follow();
        let t = STATE.lock().unwrap().monitor(spec, own, self.screen, self.all)?;
        *TARGET.lock().unwrap() = t;
        Ok(())
    }

    /// Waits until Windows has it on the desktop, beside the others: a moment after it is plugged in. Not
    /// at all if it keeps a layout without it (a monitor turned off in Settings, 仅电脑屏幕): then it is
    /// added.
    pub fn appear(&self) -> Result<()> {
        let target = self.target();
        let start = Instant::now();
        let mut added = false;
        while start.elapsed() < APPEAR {
            if displays::active().is_some_and(|v| v.iter().any(|m| m.target == target && !m.gone)) {
                return Ok(());
            }
            if !added && start.elapsed() >= Duration::from_secs(1) {
                added = true;
                // Beside the monitors that are on: Windows' own "extend" turns on those that are off, too.
                let r = display_off::add(target).or_else(|e| {
                    log(format!("virtual monitor: {e:#}; extending the desktop to all monitors"));
                    display_off::apply(None, SDC_APPLY | SDC_TOPOLOGY_EXTEND)
                });
                log(format!("virtual monitor: connected but not on the desktop, adding it: {r:?}"));
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        bail!("虚拟显示器 10 秒内没有出现在桌面上")
    }

    /// The mode it can have for `spec`: another program's offers what it offers.
    pub fn mode(&self, spec: Spec) -> Spec {
        let target = self.target();
        let m = displays::active().and_then(|v| v.into_iter().find(|m| m.target == target && !is_ours(&m.adapter_id)));
        m.and_then(|m| closest(&modes(&m.device), spec)).unwrap_or(spec)
    }

    /// The monitor in the mode for `spec`, as Windows then lists it. `keep`: Windows remembers the mode
    /// for this monitor.
    pub fn fit(&self, spec: Spec, keep: bool) -> Result<Display> {
        super::desktop::follow();
        let find = || displays::all().into_iter().find(|m| m.target == self.target() && !m.gone).ok_or_else(|| anyhow!("虚拟显示器不见了"));
        let (m, want) = (find()?, self.mode(spec));
        let ours = is_ours(&m.adapter_id);
        let is = current_mode(&m.device);
        let from = Instant::now();
        // (The rate as well: a 1080p viewer may ask for 120/144 Hz.)
        let set = if is == Some(want) { Ok(want.hz) } else { set_mode(&m.device, want, keep && ours) };
        // Until DXGI has the new size.
        let there = |d: &Display| (d.width(), d.height()) == (want.width, want.height);
        let m = loop {
            let m = find()?;
            if set.is_err() || there(&m) || from.elapsed() >= Duration::from_secs(3) {
                break m;
            }
            std::thread::sleep(Duration::from_millis(30));
        };
        let whose = if ours { "" } else { ", borrowed from another program" };
        let how = match set {
            Ok(hz) => format!("{}x{} @{hz}Hz after {} ms", want.width, want.height, from.elapsed().as_millis()),
            Err(e) => format!("stays {}x{}: {e:#}", m.width(), m.height()),
        };
        log(format!("virtual monitor {} (wanted {}x{} @{}Hz{whose}): {how}", m.device, spec.width, spec.height, spec.hz));
        Ok(m)
    }
}

/// Disables device `id`, if it is (still) there and on. Windows may refuse that after 5 s (dwm still has
/// a monitor open that is on the desktop), and then do it at once when asked again.
unsafe fn turn_off(id: &str) -> Result<()> {
    let mut again = false;
    loop {
        let (set, found) = find()?;
        let Some(d) = found.get(id).filter(|d| enabled(&d.data)) else { return Ok(()) };
        let r = set_state(&set, &d.data, false);
        if !enabled(&d.data) {
            return Ok(());
        }
        if std::mem::replace(&mut again, true) {
            return r.and_then(|()| Err(anyhow!("虚拟显示器关不掉，有程序正在用它")));
        }
        log(format!("virtual monitor {id}: Windows won't turn it off yet ({r:?}), asking again"));
    }
}

/// The system host starting, or the setup program about to replace the driver's files: no session
/// holds the monitor. Takes down what a host that died left on, and with it what 熄屏 left dark.
pub fn cleanup() {
    let mut st = STATE.lock().unwrap();
    st.gen += 1;
    st.on = None;
    let ours: Vec<String> = unsafe { find().map(|(_set, f)| f.on().iter().map(|d| d.id.clone()).collect()) }.unwrap_or_default();
    let borrowed = remembered(VDD_BORROWED);
    let borrowed = borrowed.as_deref().and_then(borrowed_from);
    if ours.is_empty() && borrowed.is_none() {
        return;
    }
    for id in ours.iter().map(String::as_str).chain(borrowed.filter(|b| !b.was_on).map(|b| b.id)) {
        match unsafe { turn_off(id) } {
            Ok(()) => log(format!("virtual monitor {id}: left on by an earlier host, turned off")),
            Err(e) => {
                log(format!("virtual monitor {id}: {e:#}"));
                return;
            }
        }
    }
    match borrowed.filter(|b| b.was_on) {
        // Only Windows knows how the layout was: the one it keeps.
        Some(b) => {
            display_off::restore_kept();
            let m = displays::all().into_iter().find(|m| m.adapter_id == b.id);
            if let (Some(m), Some(mode)) = (m, b.mode) {
                let _ = set_mode(&m.device, mode, false).inspect_err(|e| log(format!("virtual monitor {}: {e:#}", b.id)));
            }
        }
        None => display_off::recover(),
    }
    remember(VDD_BORROWED, None);
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct BorrowedFrom<'a> {
    was_on: bool,
    id: &'a str,
    mode: Option<Spec>,
}

/// Reads what VDD_BORROWED says.
fn borrowed_from(s: &str) -> Option<BorrowedFrom<'_>> {
    let mut words = s.split(' ');
    let was_on = words.next()? == "on";
    let id = words.next()?;
    let mut num = || words.next()?.parse().ok();
    let mode = (|| Some(Spec { width: num()?, height: num()?, hz: num()? }))();
    Some(BorrowedFrom { was_on, id, mode })
}

/// What viewers and this PC's UI call our monitor.
pub fn name() -> String {
    // (Not waiting for one being turned on: that asks for the list of monitors meanwhile.)
    let screen = STATE.try_lock().is_ok_and(|st| matches!(&st.on, Some(On::Ours { devices, .. }) if devices.iter().any(|d| d.1.serial.is_some())));
    if screen { "副屏" } else { "uulan 虚拟显示器" }.into()
}

/// Another program's virtual monitor is on, not for us: a PC without a real one has that.
pub fn other_is_on() -> bool {
    let st = STATE.lock().unwrap();
    st.on.is_none() && unsafe { find() }.is_ok_and(|(_set, f)| f.other.is_some_and(|d| unsafe { enabled(&d.data) }))
}

/// The virtual monitor for `spec` (`Hold::fit` then sets its mode), held until the Hold is dropped. It is
/// plugged in: Windows puts it on the desktop by itself (`Hold::appear`), or `display_off::only` does.
/// `all`: so are the ones for the other sizes `Hold::change` may be asked for later. `own`: the viewer's
/// screen.
pub fn acquire(spec: Spec, own: Spec, all: bool) -> Result<Hold> {
    hold(spec, own, None, all)
}

/// The same for a device that is this PC's second screen.
pub fn acquire_for(spec: Spec, screen: DeviceScreen) -> Result<Hold> {
    hold(spec, spec, Some(screen), false)
}

fn hold(spec: Spec, own: Spec, screen: Option<DeviceScreen>, all: bool) -> Result<Hold> {
    super::desktop::follow();
    let mut st = STATE.lock().unwrap();
    st.gen += 1;
    let t = st.monitor(spec, own, screen, all).inspect_err(|_| {
        if st.users == 0 {
            let _ = st.let_go().inspect_err(|e| log(format!("virtual monitor: {e:#}")));
        }
    })?;
    *TARGET.lock().unwrap() = t;
    st.users += 1;
    Ok(Hold { stays: matches!(&st.on, Some(On::Other { before: Some(_), .. })), all, screen })
}

/// The sizes and rates monitor `device` offers.
fn modes(device: &str) -> Vec<Spec> {
    use windows::Win32::Graphics::Gdi::*;
    let name = wide(device);
    let mut dm = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
    let mut v = Vec::new();
    while unsafe { EnumDisplaySettingsW(PCWSTR(name.as_ptr()), ENUM_DISPLAY_SETTINGS_MODE(v.len() as u32), &mut dm) }.as_bool() {
        v.push(Spec { width: dm.dmPelsWidth, height: dm.dmPelsHeight, hz: dm.dmDisplayFrequency });
    }
    v
}

/// The mode that shows the most on a screen of `want`'s size, scaled to fit: the smallest of those
/// that are about as good, at the wanted rate, else the next higher one.
fn closest(modes: &[Spec], want: Spec) -> Option<Spec> {
    let pixels = |m: &Spec| {
        let fit = (want.width as f64 / m.width as f64).min(want.height as f64 / m.height as f64).min(1.0);
        m.width as f64 * m.height as f64 * fit * fit
    };
    let best = modes.iter().map(pixels).fold(0.0, f64::max);
    let area = |m: &Spec| m.width * m.height;
    let size = modes.iter().filter(|m| pixels(m) >= best * 0.98).min_by_key(|m| area(m))?;
    let same = modes.iter().filter(|m| (m.width, m.height) == (size.width, size.height));
    same.copied().min_by_key(|m| (m.hz < want.hz, m.hz.abs_diff(want.hz)))
}

fn current_mode(device: &str) -> Option<Spec> {
    use windows::Win32::Graphics::Gdi::*;
    let name = wide(device);
    let mut dm = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
    unsafe { EnumDisplaySettingsW(PCWSTR(name.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm).as_bool() }
        .then_some(Spec { width: dm.dmPelsWidth, height: dm.dmPelsHeight, hz: dm.dmDisplayFrequency })
}

/// Switches monitor `device` (\\.\DISPLAYn) to `s`, trying s.hz then 120 Hz then 60 Hz. Returns the
/// rate. `keep`: Windows remembers it for this monitor.
fn set_mode(device: &str, s: Spec, keep: bool) -> Result<u32> {
    use windows::Win32::Graphics::Gdi::*;
    let flags = if keep { CDS_UPDATEREGISTRY | CDS_GLOBAL } else { CDS_TYPE(0) };
    let name = wide(device);
    let mut rates = vec![s.hz];
    for r in [120u32, 60] {
        if !rates.contains(&r) {
            rates.push(r);
        }
    }
    let mut last = DISP_CHANGE_SUCCESSFUL;
    for hz in rates {
        let dm = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            dmFields: DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYFREQUENCY,
            dmPelsWidth: s.width,
            dmPelsHeight: s.height,
            dmDisplayFrequency: hz,
            ..Default::default()
        };
        last = unsafe { ChangeDisplaySettingsExW(PCWSTR(name.as_ptr()), Some(&dm), HWND::default(), flags, None) };
        if last == DISP_CHANGE_SUCCESSFUL {
            return Ok(hz);
        }
    }
    bail!("ChangeDisplaySettingsEx {}", last.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_matches_screen_req_and_refresh() {
        // The viewer's screen, also when it asked for a smaller stream.
        for req in [(0, 0), (2560, 1440)] {
            let s = Spec::new(Some((3840, 2160, 200)), req, 144);
            assert_eq!(s, Spec { width: 3840, height: 2160, hz: 144 });
        }
        // A Mac whose 4K screen "looks like 2304 x 1296".
        let s = Spec::new(Some((4608, 2592, 200)), (3840, 2160), 60);
        assert_eq!(s, Spec { width: 4608, height: 2592, hz: 60 });
        // An older viewer doesn't say.
        let s = Spec::new(None, (2560, 1440), 120);
        assert_eq!(s, Spec { width: 2560, height: 1440, hz: 120 });
        // 1080p viewer asking for 60 fps.
        let s = Spec::new(Some((1920, 1080, 100)), (2560, 1440), 60);
        assert_eq!(s, Spec { width: 1920, height: 1080, hz: 60 });
    }

    #[test]
    fn the_sizes_it_can_change_to() {
        let m = |width, height, hz| Spec { width, height, hz };
        // A phone's screen, on a PC without a monitor.
        let own = m(2556, 1178, 60);
        let modes = offered(own, own, own);
        assert_eq!(modes[..3], [own, m(2556, 1178, 144), m(2556, 1178, 120)]);
        assert_eq!(modes.len(), 5 * 3);
        // 超级屏 first, then the viewer's screen: 5120 x 1440 is in the menu, too.
        let modes = offered(m(5120, 1440, 144), m(5120, 1440, 144), own);
        assert_eq!(modes[..4], [m(5120, 1440, 144), m(5120, 1440, 120), m(5120, 1440, 60), m(2556, 1178, 144)]);
        assert_eq!(modes.len(), 5 * 3);
        for (w, h) in [(2560, 1440), (3440, 1440), (3840, 2160)] {
            assert!([144, 120, 60].iter().all(|&hz| modes.contains(&m(w, h, hz))), "{w}x{h}");
        }
        // All monitors have the same: the driver keeps only the list it read last.
        let s = m(1600, 1000, 60);
        let lists = monitors(s, own).into_iter().map(|first| {
            let mut v = offered(first, s, own);
            assert_eq!(v[0], first);
            v.sort_by_key(|m| (m.width, m.height, m.hz));
            v
        });
        let lists: Vec<_> = lists.collect();
        assert!(lists.len() == 4 && lists.iter().all(|l| *l == lists[0] && l.contains(&s)));
        let xml = settings_xml(&modes);
        assert_eq!(xml.matches("<resolution>").count(), modes.len());
        assert!(xml.contains("<width>5120</width><height>1440</height><refresh_rate>144</refresh_rate>"));
    }

    /// What Windows scales alike is one monitor, that only changes its mode.
    #[test]
    fn one_monitor_for_the_sizes_scaled_alike() {
        let m = |width, height| Spec { width, height, hz: 60 };
        let super_screens = [m(2560, 1440), m(3440, 1440), m(5120, 1440), m(3840, 2160)];
        let sizes = |own: Spec| (size_for(own, own).0, super_screens.map(|s| size_for(s, own).0));
        // A MacBook's: its own, one for the three with 1440 lines, one for 4K.
        assert_eq!(sizes(m(3456, 2234)), (519, [0, 0, 0, 597]));
        // 4K and 16:9 are alike; the viewer's own screen has the size it always had.
        assert_eq!(sizes(m(3840, 2160)), (597, [0, 0, 0, 597]));
        assert_eq!(sizes(m(2560, 1440)), (597, [597, 0, 0, 597]));
        assert_eq!(sizes(m(5120, 1440)), (1194, [0, 0, 1194, 597]));
        // A phone, held upright and not.
        assert_eq!(sizes(m(2556, 1178)).0, 729);
        assert_eq!(sizes(m(1178, 2556)).0, 154);

        // All of them are plugged in at once, the one that is needed first.
        let own = m(3456, 2234);
        assert_eq!(monitors(own, own), [own, m(2560, 1440), m(3840, 2160)]);
        assert_eq!(monitors(m(5120, 1440), own), [m(5120, 1440), own, m(3840, 2160)]);
        assert_eq!(monitors(m(3840, 2160), m(1920, 1080)), [m(3840, 2160), m(2560, 1440)]);
        for own in [own, m(1920, 1080), m(2560, 1440), m(5120, 1440), m(1178, 2556)] {
            for s in super_screens.into_iter().chain([own]) {
                let v = monitors(s, own);
                assert_eq!(v[0], s);
                assert!(v.len() <= DEVICES && super_screens.iter().all(|s| v.iter().any(|m| size_for(*m, own) == size_for(*s, own))));
            }
        }
    }

    #[test]
    fn the_closest_size_a_borrowed_monitor_offers() {
        let m = |width, height, hz| Spec { width, height, hz };
        let mut modes = Vec::new();
        for (w, h) in [(800, 600), (1024, 768), (1280, 720), (1920, 1080), (2560, 1440), (3840, 2160)] {
            modes.extend([60, 90, 120, 144, 165, 240].map(|hz| m(w, h, hz)));
        }
        for (want, got) in [
            (m(2560, 1440, 144), m(2560, 1440, 144)),
            (m(3840, 2160, 60), m(3840, 2160, 60)),
            // A Mac's 16:10 screen: 4K loses less than a size smaller than the screen.
            (m(3456, 2234, 120), m(3840, 2160, 120)),
            // Ultrawide: 4K shown as high as the screen has no more pixels than 1440 lines.
            (m(3440, 1440, 60), m(2560, 1440, 60)),
            (m(5120, 2880, 60), m(3840, 2160, 60)),
        ] {
            assert_eq!(closest(&modes, want), Some(got), "{want:?}");
        }
        // Not the wanted rate: the next higher, else the highest.
        assert_eq!(closest(&[m(1920, 1080, 30), m(1920, 1080, 90), m(1920, 1080, 240)], m(1920, 1080, 60)), Some(m(1920, 1080, 90)));
        assert_eq!(closest(&[m(1920, 1080, 30), m(1920, 1080, 50)], m(1920, 1080, 60)), Some(m(1920, 1080, 50)));
        assert_eq!(closest(&[], m(1920, 1080, 60)), None);
    }

    #[test]
    fn the_drivers_version_in_its_package() {
        let inf = "; MttVDD.inf\r\n[Version]\r\nCatalogFile=MttVDD.cat\r\nDriverVer = 12/03/2026,26.12.3.103 ; stamped\r\n";
        let wide: Vec<u8> = [0xff, 0xfe].into_iter().chain(inf.encode_utf16().flat_map(u16::to_le_bytes)).collect();
        assert_eq!(inf_version(&wide).as_deref(), Some("26.12.3.103"));
        assert_eq!(inf_version(inf.as_bytes()).as_deref(), Some("26.12.3.103"));
        assert_eq!(inf_version(b"DriverVer=12/03/2026\r\n"), None);
    }

    #[test]
    fn devices_by_id() {
        assert!(is_ours(r"ROOT\UULANVDD\0000") && is_ours(r"Root\UulanVdd\0001"));
        assert!(!is_ours(r"ROOT\DISPLAY\0000") && !is_ours(""));
        let ids: Vec<u16> = "root\\mttvdd\0other\0\0junk".encode_utf16().collect();
        assert_eq!(multi_sz(&ids), [r"root\mttvdd", "other"]);
        assert!(is_hwid(&multi_sz(&ids)) && !is_hwid(&["PCI\\VEN_10DE".into()]));
        let mode = Some(Spec { width: 1920, height: 1080, hz: 60 });
        let id = r"ROOT\DISPLAY\0002";
        assert_eq!(borrowed_from(r"on ROOT\DISPLAY\0002 1920 1080 60"), Some(BorrowedFrom { was_on: true, id, mode }));
        assert_eq!(borrowed_from(r"off ROOT\DISPLAY\0002"), Some(BorrowedFrom { was_on: false, id, mode: None }));
    }

    #[test]
    fn the_edid_is_a_desktop_monitors() {
        let mm = |e: &[u8; 256]| (e[66] as u32 | (e[68] as u32 >> 4) << 8, e[67] as u32 | (e[68] as u32 & 15) << 8);
        for want in [(597, 336), (1194, 336), (154, 336), (0, 0)] {
            let e = edid(Says { size: want, serial: None });
            assert_eq!(mm(&e), want);
            assert_eq!((e[21] as u32, e[22] as u32), (want.0 / 10, want.1 / 10));
            // Still the monitor displays::virtual_target knows (MTT 1337), and valid.
            assert_eq!(e[..12], EDID[..12]);
            assert!(e.chunks(128).all(|b| b.iter().fold(0u8, |s, x| s.wrapping_add(*x)) == 0));
        }
    }

    #[test]
    fn a_devices_monitor_is_as_dense_as_its_screen() {
        let of = |w, h, scale, id| {
            let screen = Some((w, h, scale));
            let spec = Spec::new(screen, (0, 0), 60);
            says(spec, spec, Some(DeviceScreen::new(screen, id)))
        };
        // An iPad (2x), a phone, a 1080p laptop at 100 %.
        for (w, h, scale) in [(2360, 1640, 200), (2556, 1178, 164), (1920, 1080, 100)] {
            let e = edid(of(w, h, scale, "a device"));
            let mm = e[67] as u32 | (e[68] as u32 & 15) << 8;
            let ppi = h as f64 / (mm as f64 / 25.4);
            assert!((ppi / 110.0 * 100.0 - scale as f64).abs() < 3.0, "{w}x{h}: {ppi} ppi");
            assert_eq!(e[8..12], EDID[8..12]);
            assert_eq!(&e[113..126], b"uulan screen\n");
            assert!(e.chunks(128).all(|b| b.iter().fold(0u8, |s, x| s.wrapping_add(*x)) == 0));
        }
        let serial = |s: Says| s.serial.unwrap();
        assert_eq!(serial(of(2360, 1640, 200, "a")), serial(of(2360, 1640, 200, "a")));
        assert_ne!(serial(of(2360, 1640, 200, "a")), serial(of(2360, 1640, 200, "b")));
        assert_ne!(serial(of(2360, 1640, 200, "a")), serial(of(2360, 1640, 160, "a")));
        // Not taken for the monitor that stands in for one of this PC's.
        let hd = Spec::new(Some((1920, 1080, 100)), (0, 0), 60);
        assert_ne!(of(1920, 1080, 100, "a"), says(hd, hd, None));
    }
}
