//! 熄屏 on the Windows host: this PC's monitors show nothing (their outputs are turned off, the way
//! Win+P's 仅第二屏幕 does it) while the session streams a virtual monitor the size of the viewer's
//! screen instead (vdisplay.rs: needs the system service, which installs its driver). The
//! monitors go into standby with no signal; the privacy screen stays up underneath in case one
//! comes back on its own. Ending it puts the layout back as it was.
//!
//! A host that dies with it on leaves that to the next system host: vdisplay::cleanup takes down
//! the virtual monitor, and `recover` asks Windows for the layout it keeps for the real monitors.

use super::displays::{self, Display, Target};
use super::log;
use super::places::Places;
use super::vdisplay::{self, Spec};
use anyhow::{anyhow, bail, Result};
use std::time::{Duration, Instant};
use windows::Win32::Devices::Display::*;
use windows::Win32::Foundation::POINTL;
use windows::Win32::Graphics::Gdi::{DISPLAYCONFIG_PATH_ACTIVE, DISPLAYCONFIG_PATH_MODE_IDX_INVALID};

#[derive(Clone)]
pub struct Layout {
    pub paths: Vec<DISPLAYCONFIG_PATH_INFO>,
    modes: Vec<DISPLAYCONFIG_MODE_INFO>,
}

impl Layout {
    /// Monitor `target`'s top left corner. false: it isn't active.
    pub fn set_position(&mut self, target: displays::Target, (x, y): (i32, i32)) -> bool {
        let Some(p) = self.paths.iter().find(|p| displays::target_of(p) == target) else { return false };
        let i = unsafe { p.sourceInfo.Anonymous.modeInfoIdx } as usize;
        let Some(m) = self.modes.get_mut(i).filter(|m| m.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE) else { return false };
        m.Anonymous.sourceMode.position = POINTL { x, y };
        true
    }
}

/// The display paths and their modes: `QDC_ONLY_ACTIVE_PATHS`, or `QDC_ALL_PATHS` for every
/// monitor that could be on.
pub fn query(which: QUERY_DISPLAY_CONFIG_FLAGS) -> Result<Layout> {
    unsafe {
        for _ in 0..3 {
            let (mut np, mut nm) = (0u32, 0u32);
            GetDisplayConfigBufferSizes(which, &mut np, &mut nm).ok()?;
            let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
            let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
            let r = QueryDisplayConfig(which, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), None);
            // The layout changed between the two calls: again.
            if r == windows::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER {
                continue;
            }
            r.ok()?;
            paths.truncate(np as usize);
            modes.truncate(nm as usize);
            return Ok(Layout { paths, modes });
        }
        bail!("QueryDisplayConfig: the layout keeps changing")
    }
}

pub fn apply(l: Option<&Layout>, flags: SET_DISPLAY_CONFIG_FLAGS) -> Result<()> {
    let r = unsafe { SetDisplayConfig(l.map(|l| &l.paths[..]), l.map(|l| &l.modes[..]), flags) };
    if r != 0 {
        bail!("SetDisplayConfig: error {r}");
    }
    Ok(())
}

/// Waits up to `d` for `done` to hold for the monitors DXGI lists.
fn wait_for(d: Duration, done: impl Fn(&[Display]) -> bool) -> Option<Vec<Display>> {
    let end = Instant::now() + d;
    loop {
        let all = displays::all();
        if done(&all) {
            return Some(all);
        }
        if Instant::now() >= end {
            return None;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
}

/// One more monitor on the desktop, beside those that are on (Windows' own "extend" would also turn
/// on what is off on purpose). One that shows the same as another gets a picture of its own.
pub fn add(target: Target) -> Result<()> {
    super::desktop::follow();
    let mut l = query(QDC_ALL_PATHS)?;
    let source = |p: &DISPLAYCONFIG_PATH_INFO| (p.sourceInfo.adapterId.HighPart, p.sourceInfo.adapterId.LowPart, p.sourceInfo.id);
    let on = |p: &DISPLAYCONFIG_PATH_INFO| p.flags & DISPLAYCONFIG_PATH_ACTIVE != 0;
    let all = std::mem::take(&mut l.paths);
    l.paths = all.iter().filter(|p| on(p) && displays::target_of(p) != target).copied().collect();
    let free = all.iter().find(|p| {
        displays::target_of(p) == target && p.targetInfo.targetAvailable.as_bool() && !l.paths.iter().any(|q| source(q) == source(p))
    });
    let mut p = *free.ok_or_else(|| anyhow!("显卡没有空着的输出给它"))?;
    p.flags |= DISPLAYCONFIG_PATH_ACTIVE;
    p.sourceInfo.Anonymous.modeInfoIdx = DISPLAYCONFIG_PATH_MODE_IDX_INVALID;
    p.targetInfo.Anonymous.modeInfoIdx = DISPLAYCONFIG_PATH_MODE_IDX_INVALID;
    l.paths.push(p);
    apply(Some(&l), SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES)
}

/// Monitor `target` alone on the desktop, at `mode`: the others are off (it may be one of those that
/// were off so far). Returns how many went off.
pub fn only(target: Target, mode: Spec) -> Result<usize> {
    let all = query(QDC_ALL_PATHS)?;
    let source = |p: &DISPLAYCONFIG_PATH_INFO| (p.sourceInfo.adapterId.HighPart, p.sourceInfo.adapterId.LowPart, p.sourceInfo.id);
    let (on, off): (Vec<_>, Vec<_>) = all.paths.into_iter().partition(|p| p.flags & DISPLAYCONFIG_PATH_ACTIVE != 0);
    let others = on.iter().filter(|p| displays::target_of(p) != target).count();
    let mut p = match on.iter().find(|p| displays::target_of(p) == target) {
        Some(_) if others == 0 => return Ok(0),
        Some(p) => *p,
        None => {
            let there = off.iter().filter(|p| displays::target_of(p) == target && p.targetInfo.targetAvailable.as_bool());
            // Rather not from a source that shows something now.
            *there.min_by_key(|p| on.iter().any(|q| source(q) == source(p))).ok_or_else(|| anyhow!("虚拟显示器没有接上"))?
        }
    };
    p.flags |= DISPLAYCONFIG_PATH_ACTIVE;
    p.sourceInfo.Anonymous.modeInfoIdx = 0;
    p.targetInfo.Anonymous.modeInfoIdx = DISPLAYCONFIG_PATH_MODE_IDX_INVALID;
    p.targetInfo.refreshRate = DISPLAYCONFIG_RATIONAL { Numerator: mode.hz, Denominator: 1 };
    p.targetInfo.scanLineOrdering = DISPLAYCONFIG_SCANLINE_ORDERING_PROGRESSIVE;
    let source = DISPLAYCONFIG_MODE_INFO {
        infoType: DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE,
        id: p.sourceInfo.id,
        adapterId: p.sourceInfo.adapterId,
        Anonymous: DISPLAYCONFIG_MODE_INFO_0 {
            sourceMode: DISPLAYCONFIG_SOURCE_MODE {
                width: mode.width,
                height: mode.height,
                pixelFormat: DISPLAYCONFIG_PIXELFORMAT_32BPP,
                position: POINTL { x: 0, y: 0 },
            },
        },
    };
    // What isn't in the list goes off.
    let flags = SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES;
    let r = apply(Some(&Layout { paths: vec![p], modes: vec![source] }), flags).or_else(|e| {
        log(format!("displays off: {e:#}; again in the mode Windows picks"));
        p.sourceInfo.Anonymous.modeInfoIdx = DISPLAYCONFIG_PATH_MODE_IDX_INVALID;
        p.targetInfo.refreshRate = Default::default();
        p.targetInfo.scanLineOrdering = DISPLAYCONFIG_SCANLINE_ORDERING_UNSPECIFIED;
        apply(Some(&Layout { paths: vec![p], modes: Vec::new() }), flags)
    });
    r.map_err(|e| anyhow!("关不掉实体显示器：{e:#}"))?;
    Ok(others)
}

/// The layout of the real monitors that are on the desktop (`virt` isn't one). None: there are none.
fn real_ones(virt: Option<Target>) -> Option<Layout> {
    let mut l = query(QDC_ONLY_ACTIVE_PATHS).ok()?;
    let real: Vec<Target> = displays::active()?.iter().filter(|m| m.real(virt)).map(|m| m.target).collect();
    l.paths.retain(|p| real.contains(&displays::target_of(p)));
    (!l.paths.is_empty()).then_some(l)
}

/// Ours off the desktop, if a real one is on it. (Unplugged from there, Windows may refuse to let one go
/// that a program still draws on, and takes 6 s for that.)
pub fn real_only() -> Result<()> {
    if !displays::active().is_some_and(|on| on.iter().any(|m| vdisplay::is_ours(&m.adapter_id))) {
        return Ok(());
    }
    real_ones(None).map_or(Ok(()), |l| apply(Some(&l), SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES))
}

/// The real monitors are dark while this lives.
pub struct Dark {
    /// The layout of the real monitors to put back (None: there were none).
    saved: Option<Layout>,
    /// Plugged in, but not on the desktop when it began: they stay off after it, too.
    off: Vec<Target>,
    places: Places,
    /// The virtual monitor, and what it was asked to be.
    hold: Option<vdisplay::Hold>,
    pub spec: Spec,
    /// When a monitor that came on by itself went off again, in the last minute.
    again: Vec<Instant>,
    /// Since when they can't be kept off.
    failing: Option<Instant>,
}

/// How often in a minute monitors that come on by themselves are turned off again, and how long
/// that may fail, before giving up.
const AGAIN: usize = 6;
const FAILING: Duration = Duration::from_secs(3);

impl Dark {
    /// Turns the real monitors' outputs off, leaving the virtual one (at `spec`) on its own.
    /// Returns it, as Windows lists it once it is the only one. `own`: the viewer's screen, for
    /// `change`.
    pub fn start(spec: Spec, own: Spec) -> Result<(Dark, Display)> {
        // The system host: the display layout is set from the input desktop.
        super::desktop::follow();
        // As it is now: for the virtual ones, Windows may move the others, and turn on what is off.
        let (off, saved, places) = (displays::left_out(), real_ones(None), Places::note());
        let hold = vdisplay::acquire(spec, own, true)?;
        // (Another program's that was on already is one of them, but not one to turn off.)
        let saved = saved.filter(|l| l.paths.iter().any(|p| displays::target_of(p) != hold.target()));
        let dark = Dark { saved, off, places, hold: Some(hold), spec, again: Vec::new(), failing: None };
        let on = dark.alone()?;
        dark.places.keep_open();
        if let Some(l) = &dark.saved {
            log(format!("displays off: {} monitor(s), streaming the virtual one", l.paths.len()));
        }
        Ok((dark, on))
    }

    /// The virtual monitor at `spec`, the real ones dark all the while. An error: that takes a new start.
    pub fn change(&mut self, spec: Spec, own: Spec) -> Result<Display> {
        super::desktop::follow();
        if let Some(h) = self.hold.as_ref().filter(|_| spec != self.spec) {
            h.change(spec, own)?;
            self.spec = spec;
        }
        self.alone()
    }

    /// Only the virtual one on the desktop, in its size. Returns it once Windows lists no other.
    fn alone(&self) -> Result<Display> {
        let hold = self.hold.as_ref().ok_or_else(|| anyhow!("虚拟显示器不见了"))?;
        let target = hold.target();
        only(target, hold.mode(self.spec))?;
        wait_for(Duration::from_secs(5), |all| all.iter().all(|d| d.target == target) && !all.is_empty())
            .ok_or_else(|| anyhow!("实体显示器 5 秒内没有关掉"))?;
        hold.fit(self.spec, false)
    }

    /// Looked at about once a second: a monitor that came on by itself (plugged in, or woken up)
    /// goes off again. An error: the virtual one is gone, or they don't stay off.
    pub fn keep(&mut self) -> Result<()> {
        let (Some(h), Some(on)) = (&self.hold, displays::active()) else { return Ok(()) };
        let target = h.target();
        let there = on.iter().any(|m| m.target == target && !m.gone);
        if there && on.iter().all(|m| m.target == target) {
            self.failing = None;
            return Ok(());
        }
        let now = Instant::now();
        let off = if there {
            self.again.retain(|t| now - *t < Duration::from_secs(60));
            if self.again.len() >= AGAIN {
                bail!("对方的显示器自己又亮了，关不住");
            }
            self.again.push(now);
            self.saved = self.saved.take().or_else(|| real_ones(Some(target)));
            only(target, h.mode(self.spec))
        } else {
            Err(anyhow!("虚拟显示器不见了"))
        };
        match off {
            Ok(n) => {
                log(format!("displays off: {n} monitor(s) came on by themselves, off again"));
                self.failing = None;
            }
            Err(e) if now - *self.failing.get_or_insert(now) >= FAILING => return Err(e),
            Err(e) => log(format!("displays off: {e:#}")),
        }
        Ok(())
    }

    /// The real monitors back on, and of those the one to stream again: the session's (`home`) if it is
    /// back, else the main one. None: there is none, and the virtual one is still all there is. That
    /// one comes with it, plugged in as it is (but another program's is the way it was before).
    pub fn end(mut self, home: Option<&Display>) -> (Option<Display>, Option<vdisplay::Hold>) {
        let back = self.lights();
        let mut hold = self.hold.take();
        if let Some(h) = hold.take_if(|h| h.stays()) {
            h.release_now();
        } else if !back {
            return (None, hold);
        }
        let real = |d: &Display| !d.gone && !vdisplay::is_ours(&d.adapter_id);
        let on = displays::active().unwrap_or_default();
        let home = home.filter(|h| on.iter().any(|m| m.is(h)));
        let mut all = wait_for(Duration::from_secs(3), |all| all.iter().any(|d| real(d) && home.is_none_or(|h| d.is(h))))
            .unwrap_or_else(displays::all);
        all.retain(real);
        let back = home.and_then(|h| all.iter().find(|d| d.is(h)).cloned());
        (back.or_else(|| displays::choose(&all, 0)), hold)
    }

    /// The real monitors' outputs back on. False: none is on.
    fn lights(&mut self) -> bool {
        let virt = self.hold.as_ref().map(|h| h.target());
        let real_on = || displays::active().is_some_and(|m| m.iter().any(|m| m.real(virt)));
        let Some(l) = self.saved.take() else { return real_on() };
        super::desktop::follow();
        if !real_on() && displays::left_out().is_empty() {
            log("displays back: none is plugged in any more");
            return false;
        }
        let r = apply(Some(&l), SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES)
            .inspect_err(|e| log(format!("displays back: {e:#}; using the layout Windows keeps")))
            .or_else(|_| apply(None, SDC_APPLY | SDC_USE_DATABASE_CURRENT))
            .inspect_err(|e| log(format!("displays back: {e:#}; extending")))
            .or_else(|_| apply(None, SDC_APPLY | SDC_TOPOLOGY_EXTEND));
        if let Err(e) = r {
            log(format!("displays back: {e:#} (Win+P brings them back)"));
            return false;
        }
        // One was plugged in meanwhile, which that layout doesn't know.
        if displays::left_out().iter().any(|t| !self.off.contains(t)) {
            log("displays back: with one more than before");
            restore_kept();
        }
        // Before the virtual monitor goes: there must always be one left.
        let back = wait_for(Duration::from_secs(5), |_| real_on()).is_some();
        if back {
            self.places.put_back();
        }
        log(if back { "displays back on" } else { "displays back: no real monitor after 5 s" });
        back
    }
}

impl Drop for Dark {
    fn drop(&mut self) {
        self.lights();
        if let Some(h) = self.hold.take() {
            h.release_now();
        }
    }
}

/// The system host starting after one that may have died with 熄屏 on (vdisplay::cleanup just took
/// down the virtual monitor it left): if no real monitor is on, Windows' own layout for them.
pub fn recover() {
    if wait_for(Duration::from_secs(3), |all| all.iter().any(|d| !d.virt)).is_some() {
        return;
    }
    log("displays: no real one is on");
    restore_kept();
}

/// The layout Windows keeps for the monitors that are connected; all of them if it keeps none.
pub fn restore_kept() {
    super::desktop::follow();
    let r = apply(None, SDC_APPLY | SDC_USE_DATABASE_CURRENT)
        .or_else(|_| apply(None, SDC_APPLY | SDC_TOPOLOGY_EXTEND));
    log(match r {
        Ok(()) => "displays: put Windows' layout back".into(),
        Err(e) => format!("displays: {e:#}"),
    });
}
