//! This PC's monitors, as the DXGI outputs Desktop Duplication captures.

use crate::proto::DisplayInfo;
use uulan_host_core::{Place, Seen};
use windows::core::PCWSTR;
use windows::Win32::Devices::Display::DISPLAYCONFIG_PATH_INFO;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Dxgi::*;

#[derive(Clone, Debug)]
pub struct Display {
    /// N of `\\.\DISPLAYN`: stable while the monitor stays plugged in.
    pub id: u32,
    pub name: String,
    /// GDI device name, `\\.\DISPLAYN`.
    pub device: String,
    /// Desktop coordinates in physical pixels.
    pub rect: RECT,
    pub main: bool,
    pub vendor: u32,
    pub adapter: String,
    /// A Virtual Display Driver monitor (vdisplay.rs), ours or another program's: no screen anyone
    /// looks at here.
    pub virt: bool,
    pub target: Target,
    /// The device its adapter is: `ROOT\UULANVDD\0000`, `PCI\VEN_10DE&DEV_...`.
    pub adapter_id: String,
    /// Its own device path, see [`Monitor`].
    pub path: String,
    /// Unplugged, though Windows still has it on the desktop, see [`Monitor`].
    pub gone: bool,
}

/// A monitor in the display config, whichever `\\.\DISPLAYN` it is: the adapter's LUID, the target id.
pub type Target = (i64, u32);

impl Display {
    pub fn width(&self) -> u32 {
        (self.rect.right - self.rect.left).max(0) as u32
    }
    pub fn height(&self) -> u32 {
        (self.rect.bottom - self.rect.top).max(0) as u32
    }
    /// The same monitor, whatever its number is now.
    pub fn is(&self, other: &Display) -> bool {
        same((&self.path, &self.device), (&other.path, &other.device))
    }
}

/// Whether two monitors (device path, `\\.\DISPLAYN`) are one.
fn same(a: (&str, &str), b: (&str, &str)) -> bool {
    if a.0.is_empty() || b.0.is_empty() {
        a.1 == b.1
    } else {
        a.0 == b.0
    }
}

fn wide(s: &[u16]) -> String {
    let n = s.iter().position(|&c| c == 0).unwrap_or(s.len());
    String::from_utf16_lossy(&s[..n])
}

/// Every attached output of every hardware adapter, sorted by id.
pub fn all() -> Vec<Display> {
    let monitors = active().unwrap_or_default();
    let mut out = Vec::new();
    unsafe {
        let Ok(f) = CreateDXGIFactory1::<IDXGIFactory1>() else { return out };
        for a in 0.. {
            let Ok(ad) = f.EnumAdapters1(a) else { break };
            let Ok(desc) = ad.GetDesc1() else { continue };
            if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                continue;
            }
            for o in 0.. {
                let Ok(output) = ad.EnumOutputs(o) else { break };
                let Ok(d) = output.GetDesc() else { continue };
                if !d.AttachedToDesktop.as_bool() {
                    continue;
                }
                let device = wide(&d.DeviceName);
                let digits: String = device.chars().rev().take_while(|c| c.is_ascii_digit()).collect();
                let id = digits.chars().rev().collect::<String>().parse().unwrap_or(out.len() as u32 + 1);
                let rect = d.DesktopCoordinates;
                // Two that show the same: the one that is still there.
                let m = monitors.iter().filter(|m| m.device == device).min_by_key(|m| m.gone).cloned();
                out.push(Display {
                    id,
                    name: match &m {
                        Some(m) if super::vdisplay::is_ours(&m.adapter_id) => super::vdisplay::name(),
                        Some(m) if !m.name.is_empty() => m.name.clone(),
                        Some(m) if m.virt => "虚拟显示器".into(),
                        _ => format!("显示器 {id}"),
                    },
                    virt: m.as_ref().is_some_and(|m| m.virt),
                    gone: m.as_ref().is_some_and(|m| m.gone),
                    target: m.as_ref().map(|m| m.target).unwrap_or_default(),
                    path: m.as_ref().map(|m| m.path.clone()).unwrap_or_default(),
                    adapter_id: m.map(|m| m.adapter_id).unwrap_or_default(),
                    device,
                    rect,
                    main: rect.left == 0 && rect.top == 0,
                    vendor: desc.VendorId,
                    adapter: wide(&desc.Description),
                });
            }
        }
    }
    out.sort_by_key(|d| d.id);
    out
}

pub fn infos(v: &[Display]) -> Vec<DisplayInfo> {
    v.iter()
        .map(|d| DisplayInfo {
            id: d.id,
            width: d.width().min(65535) as u16,
            height: d.height().min(65535) as u16,
            main: d.main,
            name: d.name.clone(),
        })
        .collect()
}

/// The display a viewer asked for, else the main one, else the first; an unplugged one last.
pub fn choose(v: &[Display], id: u32) -> Option<Display> {
    v.iter().min_by_key(|d| (d.gone, d.id != id, !d.main)).cloned()
}

/// Where monitor `device` (`\\.\DISPLAYN`) is on the desktop, in physical pixels.
pub fn rect_of(device: &str) -> Option<RECT> {
    use windows::Win32::Graphics::Gdi::{EnumDisplaySettingsW, DEVMODEW, ENUM_CURRENT_SETTINGS};
    let name: Vec<u16> = device.encode_utf16().chain(Some(0)).collect();
    let mut dm = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
    unsafe {
        if !EnumDisplaySettingsW(PCWSTR(name.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm).as_bool() || dm.dmPelsWidth == 0 {
            return None;
        }
        let at = dm.Anonymous1.Anonymous2.dmPosition;
        Some(RECT { left: at.x, top: at.y, right: at.x + dm.dmPelsWidth as i32, bottom: at.y + dm.dmPelsHeight as i32 })
    }
}

/// Finds the adapter and output of `device` (`\\.\DISPLAYN`) again (COM objects stay on the thread
/// that uses them).
pub fn open(device: &str) -> Option<(IDXGIAdapter1, IDXGIOutput1)> {
    unsafe {
        let f = CreateDXGIFactory1::<IDXGIFactory1>().ok()?;
        for a in 0.. {
            let ad = f.EnumAdapters1(a).ok()?;
            for o in 0.. {
                let Ok(output) = ad.EnumOutputs(o) else { break };
                let Ok(desc) = output.GetDesc() else { continue };
                if wide(&desc.DeviceName) == device {
                    return Some((ad, windows::core::Interface::cast(&output).ok()?));
                }
            }
        }
        None
    }
}

/// A monitor on the desktop as the display config has it: cheap to ask for, unlike `all`.
#[derive(Clone, Debug)]
pub struct Monitor {
    /// GDI device name, `\\.\DISPLAYN`.
    pub device: String,
    /// Its model ("DELL U2723QE").
    name: String,
    pub target: Target,
    pub adapter_id: String,
    pub virt: bool,
    /// Its own device path, `\\?\DISPLAY#XMI27B3#5&17d37f5&0&UID4355#{...}`: the same for the same
    /// monitor on the same connector, whichever `\\.\DISPLAYN` Windows makes it.
    path: String,
    /// It is unplugged. Windows may change nothing when that happens to the last one: it stays on
    /// the desktop, its target counts as available and DXGI lists it, but no new picture ever
    /// comes. What tells is its device: gone, and with it the path. (Found out by Airhand,
    /// github.com/sqlpxc/airhand.)
    pub gone: bool,
}

impl Monitor {
    /// `d` is this monitor, whatever its number is now.
    pub fn is(&self, d: &Display) -> bool {
        same((&self.path, &self.device), (&d.path, &d.device))
    }

    /// Something to look at on this PC: neither `virt`, the virtual one of a session, nor ours, nor
    /// unplugged. Another program's virtual one counts.
    pub fn real(&self, virt: Option<Target>) -> bool {
        !self.gone && Some(self.target) != virt && !super::vdisplay::is_ours(&self.adapter_id)
    }
}

/// What the monitors on the desktop mean for a session that streams `on`, is for `home`, and has
/// the virtual `virt` standing in for a real one. `lost`: `on` gives no picture any more. `spare`:
/// a real monitor is plugged in without being on the desktop.
pub fn seen(monitors: &[Monitor], on: &Display, home: Option<&Display>, virt: Option<Target>, lost: bool, spare: bool) -> Seen {
    let there = |m: &&Monitor| !m.gone;
    // On another output than before, it isn't what the capture has open.
    let here = monitors.iter().filter(there).any(|m| m.is(on) && m.device == on.device);
    let place = match home {
        _ if virt == Some(on.target) => Place::Virtual,
        Some(h) if on.is(h) => Place::Home,
        _ => Place::Other,
    };
    let home = home.is_some_and(|h| monitors.iter().filter(there).any(|m| m.is(h)));
    Seen { on: (here && !lost).then_some(place), home, real: home || spare || monitors.iter().any(|m| m.real(virt)) }
}

/// EDID MTT 1337: \\?\DISPLAY#MTT1337#... (the Virtual Display Driver's own).
fn is_virtual_path(device_path: &str) -> bool {
    device_path.to_ascii_uppercase().contains("#MTT1337#")
}

/// `\\?\ROOT#UULANVDD#0000#{5b45201d-...}` -> `ROOT\UULANVDD\0000`.
fn instance_of(interface: &str) -> String {
    let path = interface.strip_prefix(r"\\?\").unwrap_or(interface);
    path.rsplit_once("#{").map_or(path, |p| p.0).replace('#', r"\").to_ascii_uppercase()
}

/// The monitor with this device path is no longer plugged in, see [`Monitor::gone`].
fn unplugged(path: &str) -> bool {
    use windows::Win32::Devices::DeviceAndDriverInstallation::{CM_Locate_DevNodeW, CM_LOCATE_DEVNODE_NORMAL, CR_NO_SUCH_DEVNODE};
    if path.is_empty() {
        return true;
    }
    let id: Vec<u16> = instance_of(path).encode_utf16().chain(Some(0)).collect();
    let mut node = 0u32;
    unsafe { CM_Locate_DevNodeW(&mut node, PCWSTR(id.as_ptr()), CM_LOCATE_DEVNODE_NORMAL) == CR_NO_SUCH_DEVNODE }
}

pub fn target_of(p: &DISPLAYCONFIG_PATH_INFO) -> Target {
    let a = p.targetInfo.adapterId;
    ((a.HighPart as i64) << 32 | a.LowPart as i64, p.targetInfo.id)
}

/// Instance ID of the device that is adapter `luid`.
unsafe fn adapter_of(luid: windows::Win32::Foundation::LUID) -> String {
    use windows::Win32::Devices::Display::*;
    let mut ad = DISPLAYCONFIG_ADAPTER_NAME::default();
    ad.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_ADAPTER_NAME;
    ad.header.size = std::mem::size_of::<DISPLAYCONFIG_ADAPTER_NAME>() as u32;
    ad.header.adapterId = luid;
    if DisplayConfigGetDeviceInfo(&mut ad.header) != 0 {
        return String::new();
    }
    instance_of(&wide(&ad.adapterDevicePath))
}

/// Which device an adapter is and whether it is a Virtual Display Driver's. An adapter's LUID is its
/// own until the PC restarts, so each is looked up once.
fn adapter_info(luid: windows::Win32::Foundation::LUID) -> (String, bool) {
    static KNOWN: std::sync::Mutex<Vec<(i64, String, bool)>> = std::sync::Mutex::new(Vec::new());
    let key = (luid.HighPart as i64) << 32 | luid.LowPart as i64;
    let mut known = KNOWN.lock().unwrap();
    if let Some((_, id, virt)) = known.iter().find(|k| k.0 == key) {
        return (id.clone(), *virt);
    }
    let id = unsafe { adapter_of(luid) };
    let virt = super::vdisplay::is_driver_of(&id);
    if !id.is_empty() {
        known.push((key, id.clone(), virt));
    }
    (id, virt)
}

/// The monitor on a path's target. None: Windows doesn't say.
unsafe fn target_name(p: &DISPLAYCONFIG_PATH_INFO) -> Option<windows::Win32::Devices::Display::DISPLAYCONFIG_TARGET_DEVICE_NAME> {
    use windows::Win32::Devices::Display::*;
    let mut tgt = DISPLAYCONFIG_TARGET_DEVICE_NAME::default();
    tgt.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME;
    tgt.header.size = std::mem::size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32;
    tgt.header.adapterId = p.targetInfo.adapterId;
    tgt.header.id = p.targetInfo.id;
    (DisplayConfigGetDeviceInfo(&mut tgt.header) == 0).then_some(tgt)
}

/// The device a monitor (by its device path) is of. That is its adapter's too, but on some laptops
/// whose integrated graphics are off, Windows lists a virtual monitor on the graphics card, next to
/// the laptop's own screen. (Found out by Airhand.)
fn owner(path: &str) -> Option<String> {
    use windows::Win32::Devices::DeviceAndDriverInstallation::{CM_Get_Device_IDW, CM_Get_Parent, CM_Locate_DevNodeW, CM_LOCATE_DEVNODE_NORMAL, CR_SUCCESS};
    let id: Vec<u16> = instance_of(path).encode_utf16().chain(Some(0)).collect();
    let (mut node, mut parent) = (0u32, 0u32);
    let mut buf = [0u16; 512];
    unsafe {
        (CM_Locate_DevNodeW(&mut node, PCWSTR(id.as_ptr()), CM_LOCATE_DEVNODE_NORMAL) == CR_SUCCESS
            && CM_Get_Parent(&mut parent, node, 0) == CR_SUCCESS
            && CM_Get_Device_IDW(parent, &mut buf, 0) == CR_SUCCESS)
            .then(|| wide(&buf).to_ascii_uppercase())
    }
}

/// The device a path's monitor is of, and whether it is a virtual one.
fn device_of(p: &DISPLAYCONFIG_PATH_INFO, path: &str) -> (String, bool) {
    let (adapter, virt) = adapter_info(p.targetInfo.adapterId);
    if virt || !is_virtual_path(path) {
        return (adapter, virt);
    }
    (owner(path).filter(|o| super::vdisplay::is_driver_of(o)).unwrap_or(adapter), true)
}

/// The monitor device `adapter_id` has connected, on the desktop or not.
pub fn connected(adapter_id: &str) -> Option<Target> {
    plugged_in().iter().find(|(p, _)| {
        let path = unsafe { target_name(p) }.map(|n| wide(&n.monitorDevicePath)).unwrap_or_default();
        device_of(p, &path).0 == adapter_id
    }).map(|(p, _)| target_of(p))
}

/// A path of every monitor that is plugged in or on the desktop, and whether it is on it.
fn plugged_in() -> Vec<(DISPLAYCONFIG_PATH_INFO, bool)> {
    use windows::Win32::Graphics::Gdi::DISPLAYCONFIG_PATH_ACTIVE;
    let Ok(l) = super::display_off::query(windows::Win32::Devices::Display::QDC_ALL_PATHS) else { return Vec::new() };
    let (on, off): (Vec<_>, Vec<_>) = l.paths.into_iter().partition(|p| p.flags & DISPLAYCONFIG_PATH_ACTIVE != 0);
    let mut all: Vec<_> = on.into_iter().map(|p| (p, true)).collect();
    for p in off.into_iter().filter(|p| p.targetInfo.targetAvailable.as_bool()) {
        // It has a path from every source it could show.
        if !all.iter().any(|(q, _)| target_of(q) == target_of(&p)) {
            all.push((p, false));
        }
    }
    all
}

/// The monitors (no virtual ones) that are plugged in, but not on the desktop.
pub fn left_out() -> Vec<Target> {
    let off = plugged_in().into_iter().filter(|(p, on)| {
        let path = || unsafe { target_name(p) }.map(|n| wide(&n.monitorDevicePath));
        !on && !adapter_info(p.targetInfo.adapterId).1 && path().is_some_and(|p| !is_virtual_path(&p) && !unplugged(&p))
    });
    let mut off: Vec<Target> = off.map(|(p, _)| target_of(&p)).collect();
    off.sort_unstable();
    off
}

/// For 导出日志: every monitor Windows knows of, and what it is taken for.
pub fn describe() -> Vec<String> {
    let all = plugged_in().into_iter().map(|(p, on)| {
        let name = unsafe { target_name(&p) };
        let path = name.map(|n| wide(&n.monitorDevicePath));
        let (adapter, virt) = device_of(&p, path.as_deref().unwrap_or_default());
        format!(
            "{} {}{}，{}，在 {adapter}",
            name.map_or("（查不到）".into(), |n| format!("\"{}\"", wide(&n.monitorFriendlyDeviceName))),
            if on { "在桌面上" } else { "接着，不在桌面上" },
            if path.as_deref().is_some_and(unplugged) {
                "（其实已经拔掉）"
            } else if virt {
                "（虚拟显示器）"
            } else {
                ""
            },
            path.as_deref().map(instance_of).filter(|p| !p.is_empty()).unwrap_or("没有设备路径".into()),
        )
    });
    all.collect()
}

/// The monitors on the desktop (two that show the same are both listed). None: Windows doesn't say.
pub fn active() -> Option<Vec<Monitor>> {
    use windows::Win32::Devices::Display::*;
    let layout = super::display_off::query(QDC_ONLY_ACTIVE_PATHS).ok()?;
    let mut all = Vec::new();
    for p in &layout.paths {
        let mut src = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
        src.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
        src.header.size = std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
        src.header.adapterId = p.sourceInfo.adapterId;
        src.header.id = p.sourceInfo.id;
        if unsafe { DisplayConfigGetDeviceInfo(&mut src.header) } != 0 {
            continue;
        }
        // Windows can't say what it is: a monitor all the same.
        let tgt = unsafe { target_name(p) };
        let path = tgt.map(|t| wide(&t.monitorDevicePath));
        let (adapter_id, virt) = device_of(p, path.as_deref().unwrap_or_default());
        all.push(Monitor {
            device: wide(&src.viewGdiDeviceName),
            name: tgt.map(|t| wide(&t.monitorFriendlyDeviceName)).unwrap_or_default(),
            target: target_of(p),
            adapter_id,
            virt,
            gone: path.as_deref().is_some_and(unplugged),
            path: path.unwrap_or_default(),
        });
    }
    Some(all)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_of_an_adapter_path() {
        let path = r"\\?\Root#UulanVDD#0000#{5b45201d-f2f2-4f3b-85bb-30ff1f953599}";
        assert_eq!(instance_of(path), r"ROOT\UULANVDD\0000");
        assert_eq!(instance_of(r"\\?\PCI#VEN_10DE&DEV_2684#4&1#{5b45201d}"), r"PCI\VEN_10DE&DEV_2684\4&1");
        assert_eq!(
            instance_of(r"\\?\DISPLAY#XMI27B3#5&17d37f5&0&UID4355#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}"),
            r"DISPLAY\XMI27B3\5&17D37F5&0&UID4355"
        );
    }

    /// Monitor `n` of the graphics card on `\\.\DISPLAY{output}`; the virtual one is number 9.
    fn monitor(n: u32, output: u32) -> Monitor {
        let virt = n == 9;
        Monitor {
            device: format!(r"\\.\DISPLAY{output}"),
            name: String::new(),
            target: (if virt { 2 } else { 1 }, n),
            adapter_id: if virt { r"ROOT\UULANVDD\0000".into() } else { r"PCI\VEN_10DE\1".into() },
            virt,
            path: format!(r"\\?\DISPLAY#MON{n}#1#{{}}"),
            gone: false,
        }
    }

    fn display(m: &Monitor) -> Display {
        Display {
            id: 1,
            name: String::new(),
            device: m.device.clone(),
            rect: RECT::default(),
            main: true,
            vendor: 0,
            adapter: String::new(),
            virt: m.virt,
            target: m.target,
            adapter_id: m.adapter_id.clone(),
            path: m.path.clone(),
            gone: m.gone,
        }
    }

    #[test]
    fn where_the_picture_is() {
        let (a, b, v) = (monitor(1, 1), monitor(2, 2), monitor(9, 5));
        let (home, other, virt) = (display(&a), display(&b), display(&v));
        let see = |on: &[&Monitor], from: &Display, stand_in: bool| {
            let all: Vec<Monitor> = on.iter().map(|m| (*m).clone()).collect();
            let s = seen(&all, from, Some(&home), stand_in.then_some(v.target), false, false);
            (s.on, s.home, s.real)
        };
        let at = |p| Some(p);
        assert_eq!(see(&[&a, &b], &home, false), (at(Place::Home), true, true));
        // Unplugged: Windows took it off the desktop, or left it there without its device path.
        assert_eq!(see(&[&b], &home, false), (None, false, true));
        assert_eq!(see(&[], &home, false), (None, false, false));
        let stale = Monitor { path: String::new(), gone: true, ..a.clone() };
        assert_eq!(see(&[&stale], &home, false), (None, false, false));
        // The virtual one stands in, until it is back; ours left on from before is nobody's screen.
        assert_eq!(see(&[&v], &virt, true), (at(Place::Virtual), false, false));
        assert_eq!(see(&[&v, &stale], &virt, true), (at(Place::Virtual), false, false));
        assert_eq!(see(&[&v, &a], &virt, true), (at(Place::Virtual), true, true));
        assert_eq!(see(&[&v], &home, false), (None, false, false));
        // On another one of the PC's.
        assert_eq!(see(&[&b], &other, false), (at(Place::Other), false, true));
        assert_eq!(see(&[&a, &b], &other, false), (at(Place::Other), true, true));
        // Back on another output: the capture has the old one open.
        assert_eq!(see(&[&monitor(1, 3), &b], &home, false), (None, true, true));
        // The other of two that showed the same is still on that output, but it is not this one.
        assert_eq!(see(&[&monitor(2, 1)], &home, false), (None, false, true));
        // Another program's virtual one is as good as a real one.
        let parsec = Monitor { adapter_id: r"ROOT\DISPLAY\0001".into(), ..monitor(3, 7) };
        assert_eq!(see(&[&parsec], &home, false), (None, false, true));
    }

    #[test]
    fn a_picture_that_stands_still_and_a_monitor_off_the_desktop() {
        let (a, v) = (monitor(1, 1), monitor(9, 5));
        let (home, virt) = (display(&a), display(&v));
        let s = seen(&[a], &home, Some(&home), None, true, false);
        assert_eq!(s, Seen { on: None, home: true, real: true });
        // Began without a monitor: no `home`, and one that is plugged in counts.
        let all = [v];
        for spare in [false, true] {
            let s = seen(&all, &virt, None, Some(all[0].target), false, spare);
            assert_eq!(s, Seen { on: Some(Place::Virtual), home: false, real: spare });
        }
        // What is only tested (UULAN_VIRTUAL_DISPLAY=always) is what the session is for.
        let s = seen(&all, &virt, Some(&virt), None, false, false);
        assert_eq!((s.on, s.home), (Some(Place::Home), true));
    }

    /// Not a test: what this PC's monitors look like, and what the looks at them cost.
    #[test]
    #[ignore]
    fn look_around() {
        let time = |what: &str, f: &dyn Fn() -> String| {
            let t = std::time::Instant::now();
            let first = f();
            let one = t.elapsed();
            (0..20).for_each(|_| drop(f()));
            println!("{what}: {first}\n    first {one:?}, then {:?}", (t.elapsed() - one) / 20);
        };
        time("active", &|| format!("{:#?}", active()));
        time("left_out", &|| format!("{:?}", left_out()));
        time("rect_of", &|| format!("{:?}", all().first().map(|d| rect_of(&d.device))));
        time("all", &|| format!("{:#?}", all()));
        println!("{}", describe().join("\n"));
    }

    #[test]
    fn the_monitor_to_stream() {
        let (mut a, mut b) = (display(&monitor(1, 1)), display(&monitor(2, 2)));
        (b.id, b.main) = (2, false);
        let id = |v: &[Display], id| choose(v, id).map(|d| d.id);
        let both = [a.clone(), b.clone()];
        assert_eq!((id(&both, 2), id(&both, 7), id(&[b.clone()], 7), id(&[], 1)), (Some(2), Some(1), Some(2), None));
        // Not an unplugged one, unless there is nothing else.
        a.gone = true;
        assert_eq!((id(&[a.clone(), b], 1), id(&[a], 2)), (Some(2), Some(1)));
    }
}
