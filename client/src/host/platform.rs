//! The Windows host's adapters for the shared engine (crates/host-core): Desktop Duplication +
//! Media Foundation / NVENC for video, SendInput, the cursor and audio threads, the clipboard
//! window, the privacy overlay and 熄屏 (displays off), virtual displays and keep-awake. No
//! protocol and no policy here: what to do when is written once in host-core.

use super::capture::{self, Capture, SecureDesktop};
use super::clipboard::{self, Clipboard};
use super::display_off::Dark;
use super::displays::{self, Display, Target};
use super::encoder::{EncStats, Encoded, Encoder, Output};
use super::input::Injector;
use super::vdisplay::{Hold, Spec};
use super::{log, reason, second_screen};
use crate::files::{Browse, ClipFiles};
use crate::net::now_us;
use crate::proto::*;
use crate::session::Screen;
use anyhow::{anyhow, bail, Result};
use std::any::Any;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use uulan_host_core::stats::StageSampler;
use uulan_host_core::stream::{base_size, effective_kbps, window_size};
use uulan_host_core::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_AYUV;

pub struct WinHost {
    pub name: String,
}

impl Host for WinHost {
    fn os(&self) -> u8 {
        OS_WINDOWS
    }

    fn caps(&self) -> u32 {
        legacy_caps(OS_WINDOWS) | if second_screen::possible() { CAP_SECOND_SCREEN } else { 0 }
    }

    fn name(&self) -> String {
        self.name.clone()
    }

    fn displays(&self) -> Vec<DisplayInfo> {
        displays::infos(&displays::all())
    }

    fn files(&self) -> Option<Arc<dyn Files>> {
        Some(Arc::new(WinFiles))
    }

    fn explain(&self, e: &anyhow::Error, when: &str) -> String {
        reason::for_viewer(e, when)
    }

    fn open(&self, req: &DisplayRequest, link: Arc<SessionLink>, kept: Option<Kept>) -> Result<Box<dyn HostSession>, Refusal> {
        let want = Spec::new(req.screen, req.req, req.fps);
        // Monitors that idle turned off come back on, and stay on while the session runs
        // (power.rs): one in deep standby may have dropped off the desktop, leaving nothing.
        let awake = super::power::Awake::hold();
        super::power::wake_monitors();
        let WinKept { dark, overlay, .. } = kept.and_then(|k| k.downcast().ok()).map_or_else(WinKept::default, |k| *k);
        let start = match dark.and_then(|d| d.go_on(want, req.display_id)) {
            Some(s) => s,
            None if req.second_screen.is_some() => Start::second_screen(want, req)?,
            None => Start::new(want, req.display_id)?,
        };
        let l = link.clone();
        let input = Arc::new(Injector::new(start.on.rect, Box::new(move |app: Option<&str>| l.input_blocked(app))));
        Ok(Box::new(WinSession {
            stream: Arc::new(Stream {
                input,
                video: Mutex::new(None),
                want,
                asked: req.display_id,
                all: start.all,
                home: start.home,
                on: Mutex::new(start.on),
                stand_in: Mutex::new(start.stand_in),
                plugged: Mutex::new(None),
                refused: Mutex::new(Vec::new()),
            }),
            link,
            kept: Mutex::new((start.dark, overlay)),
            awake: Mutex::new(awake),
            pointer: Mutex::new(Some(super::mouse::Pointer::hold())),
            second_screen: req.second_screen.is_some(),
            leaving: AtomicBool::new(false),
        }))
    }
}

/// 熄屏, and the size picked for it (超级屏; None: the viewer's screen).
type DarkAt = (Dark, Option<Screen>);

/// What a session starts with.
struct Start {
    all: Vec<Display>,
    home: Option<Display>,
    on: Display,
    stand_in: Option<Hold>,
    dark: Option<DarkAt>,
}

impl Start {
    /// 副屏: one more monitor, for that device; nothing else will do.
    fn second_screen(want: Spec, req: &DisplayRequest) -> Result<Start, Refusal> {
        let id = req.second_screen.as_ref().map_or("", |d| &d.id);
        match second_screen::open(want, super::vdisplay::DeviceScreen::new(req.screen, id)) {
            Ok((hold, on)) => Ok(Start { all: displays::all(), home: Some(on.clone()), on, stand_in: Some(hold), dark: None }),
            Err(e) => {
                log(format!("second screen: no virtual monitor: {e:#}"));
                Err(Refusal { status: 3, why: format!("对方电脑没能给副屏建出虚拟显示器：{e:#}") })
            }
        }
    }

    /// The monitor the viewer asked for, or a virtual one if there is none.
    fn new(want: Spec, asked: u32) -> Result<Start, Refusal> {
        let a_real_one = |all: &[Display]| all.iter().any(|d| !d.virt && !d.gone);
        let mut all = displays::all();
        if !a_real_one(&all) {
            match super::power::wait_for_monitor(|| a_real_one(&displays::all())) {
                Some(t) => {
                    log(format!("a monitor came on {} ms after waking", t.as_millis()));
                    all = displays::all();
                }
                None => log("no monitor came on after waking"),
            }
        }
        // No monitor of its own (off and dropped off, or unplugged): a virtual one the size of
        // the viewer's screen (vdisplay.rs), unless another program keeps one for that.
        let none = !a_real_one(&all) && (all.iter().all(|d| !d.virt) || !super::vdisplay::other_is_on());
        if none || super::vdisplay::forced() {
            match virtual_one(want) {
                Ok((hold, on)) => {
                    // It only stands in for a monitor to come, unless it is what's tested.
                    let home = super::vdisplay::forced().then(|| on.clone());
                    return Ok(Start { all: displays::all(), home, on, stand_in: Some(hold), dark: None });
                }
                Err(e) => log(format!("no monitor, and no virtual one: {e:#}")),
            }
        }
        let Some(on) = displays::choose(&all, asked) else {
            log("no display to capture");
            return Err(Refusal { status: 3, why: reason::NO_DISPLAY.into() });
        };
        Ok(Start { all, home: Some(on.clone()), on, stand_in: None, dark: None })
    }
}

/// The privacy screen between two sessions (`Privacy::keep`). Dropped: the monitors come back on
/// first, then the cover goes.
#[derive(Default)]
struct WinKept {
    dark: Option<KeptDark>,
    overlay: Option<super::privacy::Overlay>,
    /// Keeps the monitors and the PC on meanwhile.
    _awake: Option<super::power::Awake>,
}

/// 熄屏 between two sessions.
struct KeptDark {
    dark: DarkAt,
    /// `Stream`'s, for after it.
    stand_in: Option<Hold>,
    all: Vec<Display>,
    home: Option<Display>,
}

impl KeptDark {
    /// The next session streams the virtual monitor, at the size it wants. If that can't be, the
    /// real ones come back on.
    fn go_on(self, want: Spec, asked: u32) -> Option<Start> {
        let (mut dark, screen) = self.dark;
        let on = dark.change(dark_spec(screen, want), want);
        let on = on.inspect_err(|e| log(format!("displays off, but not for the next session: {e:#}"))).ok()?;
        // For after it, the viewer may have picked another monitor (of those it knows of).
        let home = self.home.map(|h| self.all.iter().find(|d| d.id == asked).cloned().unwrap_or(h));
        Some(Start { all: self.all, home, on, stand_in: self.stand_in, dark: Some((dark, screen)) })
    }
}

/// The virtual monitor for 熄屏: `screen` in size (超级屏), or the viewer's own.
fn dark_spec(screen: Option<Screen>, want: Spec) -> Spec {
    screen.map_or(want, |s| Spec::new(Some(s), (0, 0), want.hz))
}

/// The virtual monitor, `want` in size, in place of real ones that aren't there.
fn virtual_one(want: Spec) -> Result<(Hold, Display)> {
    let hold = super::vdisplay::acquire(want, want, false)?;
    let d = stand_in(&hold, want)?;
    Ok((hold, d))
}

/// Puts that monitor on the desktop. What is on it instead goes: unplugged ones that Windows left there,
/// or ours for 超级屏; the windows on them come over.
fn stand_in(hold: &Hold, want: Spec) -> Result<Display> {
    super::desktop::follow();
    let (on, target) = (displays::active().unwrap_or_default(), hold.target());
    let instead = on.iter().any(|m| m.target != target) && !on.iter().any(|m| m.real(Some(target)));
    let alone = instead && super::display_off::only(target, hold.mode(want)).inspect_err(|e| log(format!("virtual monitor: {e:#}"))).is_ok();
    if !alone {
        hold.appear()?;
    }
    hold.fit(want, true)
}

/// Where a session's picture and input are, for what moves them: monitors that come and go
/// (`go_to`) and 熄屏 (WinPrivacy). The engine does one at a time.
struct Stream {
    input: Arc<Injector>,
    video: Mutex<Option<Arc<VideoCtl>>>,
    /// The virtual monitor this viewer wants (its screen).
    want: Spec,
    /// The monitor's number the viewer asked for.
    asked: u32,
    /// The monitors when it began (before 熄屏, if that was on already).
    all: Vec<Display>,
    /// The monitor the session is for. None: there was none, only the virtual one.
    home: Option<Display>,
    /// The one it streams.
    on: Mutex<Display>,
    /// The virtual one while there is no real one, let go when the session stops.
    stand_in: Mutex<Option<Hold>>,
    /// Those 熄屏 had, after it: plugged in, but off the desktop, until the session stops (vdisplay.rs).
    plugged: Mutex<Option<Hold>>,
    /// Real ones that are plugged in but don't come onto the desktop, tried once.
    refused: Mutex<Vec<Target>>,
}

/// How long a capture may be cut off (a mode change, a game going full screen) before the monitor is
/// opened anew.
const LOST: Duration = Duration::from_secs(4);

impl Stream {
    /// The session goes on with monitor `d`: input lands on it, the video thread captures it.
    fn switch(&self, d: Display) {
        self.input.set_rect(d.rect);
        *self.on.lock().unwrap() = d.clone();
        if let Some(v) = &*self.video.lock().unwrap() {
            v.switch(d);
        }
    }

    /// `switch`, and returns once the stream shows it.
    fn move_to(&self, d: Display) -> Result<()> {
        let name = d.name.clone();
        self.switch(d);
        let Some(v) = self.video.lock().unwrap().clone() else { return Ok(()) };
        let end = Instant::now() + Duration::from_secs(8);
        while v.switching.load(Relaxed) {
            if v.stopped() {
                bail!("the session is over");
            }
            if Instant::now() >= end {
                bail!("{name}没有画面");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    }

    /// The monitor may have moved on the desktop or changed its mode: input goes where it is now,
    /// and in another size the stream starts anew, or it would show it stretched.
    fn place(&self) {
        let mut on = self.on.lock().unwrap();
        let Some(r) = displays::rect_of(&on.device).filter(|r| *r != on.rect) else { return };
        let was = (on.width(), on.height());
        on.rect = r;
        self.input.set_rect(r);
        let size = (on.width(), on.height());
        if size != was {
            log(format!("{} is {}x{} now, was {}x{}", on.name, size.0, size.1, was.0, was.1));
            if let Some(v) = &*self.video.lock().unwrap() {
                v.switch(on.clone());
            }
        }
    }

    /// The virtual one that stands in for a real one (not the one that is only tested, which is
    /// what the session is for).
    fn virt(&self) -> Option<Target> {
        let t = self.stand_in.lock().unwrap().as_ref()?.target();
        (!super::vdisplay::forced()).then_some(t)
    }

    /// The monitor the session is for, see `home`.
    fn home(&self) -> Option<Display> {
        if super::vdisplay::forced() { Some(self.on.lock().unwrap().clone()) } else { self.home.clone() }
    }

    fn look(&self) -> Option<Seen> {
        // The system host: which monitors there are is only told on the input desktop.
        super::desktop::follow();
        let monitors = displays::active()?;
        // On the desktop after all, with another monitor plugged in, or by Win+P: they go.
        if self.stand_in.lock().unwrap().is_none() && monitors.iter().any(|m| super::vdisplay::is_ours(&m.adapter_id)) {
            if let Some(h) = self.plugged.lock().unwrap().take() {
                std::thread::spawn(move || h.release_now());
            }
        }
        let (on, virt) = (self.on.lock().unwrap().clone(), self.virt());
        let video = self.video.lock().unwrap().clone();
        let lost = video.as_ref().is_some_and(|v| v.lost_for() >= LOST);
        // With a real one on the desktop, whether another could be doesn't matter.
        let spare = virt.is_some() && !monitors.iter().any(|m| m.real(virt)) && !self.spare().is_empty();
        let seen = displays::seen(&monitors, &on, self.home().as_ref(), virt, lost, spare);
        if seen.on.is_some() {
            self.place();
        }
        Some(seen)
    }

    /// Real monitors that are plugged in, but not on the desktop.
    fn spare(&self) -> Vec<Target> {
        let mut out = displays::left_out();
        let mut refused = self.refused.lock().unwrap();
        refused.retain(|t| out.contains(t));
        out.retain(|t| !refused.contains(t));
        out
    }

    fn let_go(&self) {
        for hold in [&self.plugged, &self.stand_in] {
            let hold = hold.lock().unwrap().take();
            if let Some(h) = hold {
                h.release_now();
            }
        }
    }

    fn go_to(&self, to: Place) -> Result<()> {
        super::desktop::follow();
        if to == Place::Virtual {
            let (hold, d) = virtual_one(self.want)?;
            let before = self.stand_in.lock().unwrap().replace(hold);
            drop(before);
            return self.move_to(d);
        }
        let virt = self.virt();
        // On the desktop, and not as a copy of the virtual one.
        let find = || {
            let on = displays::active()?;
            let copy = |d: &Display| on.iter().any(|m| Some(m.target) == virt && m.device == d.device);
            let mut all: Vec<Display> = displays::all().into_iter().filter(|d| !d.gone && !copy(d)).collect();
            if let (Place::Home, Some(h)) = (to, &self.home()) {
                return all.into_iter().find(|d| d.is(h));
            }
            all.retain(|d| on.iter().any(|m| m.is(d) && m.real(virt)));
            displays::choose(&all, self.asked)
        };
        let d = match find() {
            Some(d) => d,
            None => {
                let copy = displays::active().and_then(|on| {
                    let device = on.iter().find(|m| Some(m.target) == virt)?.device.clone();
                    on.iter().find(|m| m.device == device && m.real(virt)).map(|m| m.target)
                });
                let t = copy.or_else(|| self.spare().first().copied()).ok_or_else(|| anyhow!("显示器又断开了"))?;
                log("a monitor is plugged in without a place on the desktop, adding it");
                let end = Instant::now() + Duration::from_secs(5);
                let r = super::display_off::add(t).and_then(|()| loop {
                    if let Some(d) = find() {
                        break Ok(d);
                    }
                    if Instant::now() >= end {
                        bail!("显示器没有接进桌面");
                    }
                    std::thread::sleep(Duration::from_millis(100));
                });
                r.inspect_err(|_| self.refused.lock().unwrap().push(t))?
            }
        };
        let before = self.on.lock().unwrap().clone();
        if let Err(e) = self.move_to(d) {
            // Rather the virtual one than no picture.
            if virt.is_some() {
                self.switch(before);
            }
            return Err(e);
        }
        if virt.is_some() {
            self.let_go();
            self.place();
        }
        Ok(())
    }
}

struct WinFiles;

impl Files for WinFiles {
    fn save_dir(&self) -> PathBuf {
        super::user_save_dir()
    }
    fn stage_dir(&self) -> PathBuf {
        super::user_stage()
    }
    fn browse(&self) -> Arc<Browse> {
        super::browse()
    }
    fn reveal(&self, p: &Path) {
        super::reveal(p)
    }
    fn as_user(&self) -> Box<dyn Any> {
        Box::new(super::as_user())
    }
}

struct WinSession {
    link: Arc<SessionLink>,
    stream: Arc<Stream>,
    /// What it goes on with of the session before, for `privacy`.
    kept: Mutex<(Option<DarkAt>, Option<super::privacy::Overlay>)>,
    /// Keeps the monitors and the PC on, let go when it stops.
    awake: Mutex<Option<super::power::Awake>>,
    /// Keeps a PC without a mouse showing its pointer, let go when it stops.
    pointer: Mutex<Option<super::mouse::Pointer>>,
    second_screen: bool,
    /// 副屏, ended by a person: its monitor needn't wait for a reconnect.
    leaving: AtomicBool,
}

impl HostSession for WinSession {
    fn displays(&self) -> Vec<DisplayInfo> {
        displays::infos(&self.stream.all)
    }

    fn display(&self) -> (u32, String) {
        let d = self.stream.home.clone().unwrap_or_else(|| self.stream.on.lock().unwrap().clone());
        (d.id, d.name)
    }

    fn look(&self) -> Option<Seen> {
        if self.second_screen {
            // Its picture never goes anywhere else; the person may have dragged it in Windows' settings.
            super::desktop::follow();
            self.stream.place();
            return None;
        }
        self.stream.look()
    }

    fn go_to(&self, to: Place) -> Result<()> {
        self.stream.go_to(to)
    }

    fn start_video(&self, spec: VideoSpec, out: FrameOut) -> Result<Arc<dyn Video>> {
        let ctl = Arc::new(VideoCtl {
            link: self.link.clone(),
            stop: AtomicBool::new(false),
            keyframe: AtomicBool::new(false),
            fps: AtomicU32::new(30),
            kbps: AtomicU32::new(10_000),
            rate_changed: AtomicBool::new(false),
            resize: Mutex::new(None),
            switch_to: Mutex::new(None),
            switching: AtomicBool::new(false),
            lost_since: AtomicU64::new(0),
            info: Mutex::new(VideoInfo::default()),
            enc_stats: Arc::new(EncStats::default()),
            captured: AtomicU64::new(0),
            superseded: AtomicU64::new(0),
            desktop: AtomicU64::new(0),
            enc_queue: Mutex::new(StageSampler::new(256)),
            base: Mutex::new([0; 6]),
        });
        let (tx, rx) = sync_channel(1);
        {
            let (ctl, display) = (ctl.clone(), self.stream.on.lock().unwrap().clone());
            std::thread::Builder::new()
                .name("host-video".into())
                .spawn(move || video_main(ctl, display, spec, out, tx))?;
        }
        rx.recv().unwrap_or_else(|_| Err(reason::err(reason::VIDEO_THREAD_DIED))).map_err(|e| {
            if e.is::<SecureDesktop>() {
                anyhow::Error::new(NeedsService)
            } else {
                e
            }
        })?;
        *self.stream.video.lock().unwrap() = Some(ctl.clone());
        Ok(Arc::new(WinVideo(ctl)))
    }

    fn input(&self) -> Option<Arc<dyn Input>> {
        Some(Arc::new(WinInput(self.stream.input.clone())))
    }

    fn start_cursor(&self) -> Option<Box<dyn Cursor>> {
        let c = WinCursor { stop: Arc::new(AtomicBool::new(false)), scale: Arc::new(AtomicU32::new(1f32.to_bits())) };
        let (stop, scale, link) = (c.stop.clone(), c.scale.clone(), self.link.clone());
        std::thread::Builder::new()
            .name("host-cursor".into())
            .spawn(move || {
                super::cursor::run(&stop, &scale, |t, p| {
                    link.send(t, &p);
                })
            })
            .ok()?;
        Some(Box::new(c))
    }

    fn start_audio(&self, out: FrameOut) -> Option<Box<dyn Service>> {
        let stop = Arc::new(AtomicBool::new(false));
        let s = stop.clone();
        std::thread::Builder::new()
            .name("host-audio".into())
            .spawn(move || super::audio::run(&s, |pcm, us| out.send_audio(pcm, 2, 48_000, us)))
            .ok()?;
        Some(Box::new(StopFlag(stop)))
    }

    fn start_clipboard(&self, files: bool) -> Option<Arc<dyn uulan_host_core::Clipboard>> {
        let link = self.link.clone();
        Some(Arc::new(WinClipboard(clipboard::start(files, move |c| link.copied(c)))))
    }

    fn privacy(&self) -> Option<Box<dyn Privacy>> {
        let (dark, overlay) = std::mem::take(&mut *self.kept.lock().unwrap());
        Some(Box::new(WinPrivacy { overlay, dark, stream: self.stream.clone() }))
    }

    fn desk(&self) -> Option<uulan_core::second_screen::Desk> {
        second_screen::desk(self.stream.on.lock().unwrap().target)
    }

    fn place(&self, at: (i32, i32)) -> Result<()> {
        let on = self.stream.on.lock().unwrap().clone();
        // Another program's monitor goes back to where that has it.
        second_screen::place(on.target, at, super::vdisplay::is_ours(&on.adapter_id))?;
        self.stream.place();
        Ok(())
    }

    fn leave(&self) {
        self.leaving.store(true, Relaxed);
    }

    fn copied_files(&self) -> Result<Vec<PathBuf>, String> {
        super::copied_files()
    }

    fn stop(&self) {
        if let Some(v) = self.stream.video.lock().unwrap().as_ref() {
            v.stop.store(true, Relaxed);
        }
        drop(self.stream.plugged.lock().unwrap().take());
        let hold = self.stream.stand_in.lock().unwrap().take();
        match hold {
            Some(h) if self.leaving.load(Relaxed) => h.release_now(),
            h => drop(h),
        }
        drop(self.awake.lock().unwrap().take());
        drop(self.pointer.lock().unwrap().take());
    }
}

struct WinInput(Arc<Injector>);

impl Input for WinInput {
    fn key(&self, scancode: u16, down: bool, _repeat: bool) {
        self.0.key(scancode, down);
    }
    fn button(&self, b: u8, down: bool, x: u16, y: u16, at_current: bool) {
        self.0.button(b, down, x, y, at_current);
    }
    fn scroll(&self, dx: i16, dy: i16, kind: ScrollKind) {
        self.0.scroll(dx, dy, kind);
    }
    fn mouse_move(&self, x: u16, y: u16) {
        self.0.mouse_move(x, y);
    }
    fn mouse_rel(&self, dx: i16, dy: i16) {
        self.0.mouse_rel(dx, dy);
    }
    fn release_all(&self) {
        self.0.release_all();
    }
    fn paste(&self) {
        self.0.paste();
    }
}

struct WinCursor {
    stop: Arc<AtomicBool>,
    scale: Arc<AtomicU32>,
}

impl Cursor for WinCursor {
    fn set_scale(&self, s: f32) {
        self.scale.store(s.to_bits(), Relaxed);
    }
    fn stop(&self) {
        self.stop.store(true, Relaxed);
    }
}

struct StopFlag(Arc<AtomicBool>);

impl Service for StopFlag {
    fn stop(&self) {
        self.0.store(true, Relaxed);
    }
}

struct WinClipboard(Arc<Clipboard>);

impl uulan_host_core::Clipboard for WinClipboard {
    fn apply_text(&self, text: String) {
        self.0.apply(text);
    }
    fn offer_files(&self, clip: ClipFiles, link: LinkSource) {
        self.0.offer_files(clip, crate::win::clipfiles::ClipLink::Dynamic(link));
    }
    fn withdraw_files(&self) {
        self.0.withdraw_files();
    }
    fn begin_image(&self) -> u64 {
        self.0.begin_image()
    }
    fn apply_image(&self, gen: u64, png: Vec<u8>) {
        self.0.apply_image(gen, png);
    }
    fn paste_files(&self, items: Vec<PathBuf>, then: Box<dyn FnOnce() + Send>) {
        self.0.paste_files(items, then);
    }
    fn stop(&self) {
        self.0.stop();
    }
}

/// The privacy overlay (windows Desktop Duplication leaves out) and 熄屏: the monitors' outputs
/// off, the session moved to a virtual monitor (display_off.rs).
struct WinPrivacy {
    overlay: Option<super::privacy::Overlay>,
    dark: Option<DarkAt>,
    stream: Arc<Stream>,
}

impl Privacy for WinPrivacy {
    fn cover(&mut self, image: Option<Vec<u8>>, on_hotkey: Box<dyn Fn() + Send + Sync>) -> Result<String> {
        if self.overlay.is_none() {
            self.overlay = Some(super::privacy::Overlay::start(super::privacy::Options { image, on_hotkey })?);
        }
        Ok(self.overlay.as_ref().map(|o| o.how()).unwrap_or_default())
    }

    fn uncover(&mut self) {
        self.overlay = None;
    }

    fn set_image(&mut self, image: Option<Vec<u8>>) {
        if let Some(o) = &self.overlay {
            o.set_image(image);
        }
    }

    fn dark_gathers_windows(&self) -> bool {
        true
    }

    fn displays_off(&mut self, screen: Option<Screen>) -> Result<()> {
        let want = self.stream.want;
        let spec = dark_spec(screen, want);
        if let Some((d, now)) = &mut self.dark {
            let same = d.spec == spec;
            match d.change(spec, want) {
                Ok(virt) => {
                    *now = screen;
                    return if same { Ok(()) } else { self.stream.move_to(virt) };
                }
                Err(e) => log(format!("displays off: a new start for {}x{}: {e:#}", spec.width, spec.height)),
            }
        }
        self.displays_on();
        let (d, virt) = Dark::start(spec, want)?;
        self.dark = Some((d, screen));
        // Nothing to see there: the monitors rather come back on.
        self.stream.move_to(virt).inspect_err(|_| self.displays_on())
    }

    fn keep_off(&mut self) -> Result<()> {
        let Some((d, _)) = &mut self.dark else { return Ok(()) };
        super::desktop::follow();
        d.keep()?;
        self.stream.place();
        Ok(())
    }

    fn displays_on(&mut self) {
        let Some((d, _)) = self.dark.take() else { return };
        let (back, hold) = d.end(self.stream.home().as_ref());
        if let Some(h) = hold {
            let mut stand_in = self.stream.stand_in.lock().unwrap();
            // No monitor came back: the virtual one stands in for it now.
            let to = if back.is_none() && stand_in.is_none() { &mut *stand_in } else { &mut *self.stream.plugged.lock().unwrap() };
            *to = Some(h);
        }
        // After 超级屏 that one is the viewer's size again.
        let want = self.stream.want;
        let virt = self.stream.stand_in.lock().unwrap().as_ref().map(|h| h.change(want, want).and_then(|()| stand_in(h, want)));
        let to = match virt {
            None => back,
            // (From one that stands in, the picture goes to a real one with `go_to` only.)
            Some(d) => d.inspect_err(|e| log(format!("virtual monitor: {e:#}"))).ok().filter(|d| d.target != self.stream.on.lock().unwrap().target),
        };
        if let Some(d) = to {
            self.stream.switch(d);
        }
        self.stream.place();
    }

    fn keep(&mut self) -> Option<Kept> {
        let overlay = Some(self.overlay.take()?);
        let s = &self.stream;
        let dark = self.dark.take().map(|dark| KeptDark {
            dark,
            stand_in: s.stand_in.lock().unwrap().take(),
            all: s.all.clone(),
            home: s.home.clone(),
        });
        Some(Box::new(WinKept { dark, overlay, _awake: super::power::Awake::hold() }))
    }

    fn on(&self) -> (bool, bool) {
        (self.overlay.is_some(), self.dark.is_some())
    }
}

/// One capture -> encode pipeline at a time. Switching displays replaces the session, and the
/// new one's video thread waits here until the old one has closed its encoder and released
/// Desktop Duplication: NVENC crashed when one encoder was torn down while the next was being
/// created, and two duplications of the same monitor can fail.
static PIPELINE_BUSY: Mutex<bool> = Mutex::new(false);
static PIPELINE_FREE: Condvar = Condvar::new();

struct PipelineGate;

impl PipelineGate {
    /// Waits for the previous pipeline (at most `d`; a wedged one must not block every new
    /// session). Returns the gate and how long it waited.
    fn acquire(d: Duration) -> (PipelineGate, Duration) {
        let t0 = Instant::now();
        let busy = PIPELINE_BUSY.lock().unwrap();
        let (mut busy, timeout) = PIPELINE_FREE.wait_timeout_while(busy, d, |b| *b).unwrap();
        if timeout.timed_out() {
            log("previous video pipeline still closing after 3 s; starting anyway");
        }
        *busy = true;
        (PipelineGate, t0.elapsed())
    }
}

impl Drop for PipelineGate {
    fn drop(&mut self) {
        *PIPELINE_BUSY.lock().unwrap() = false;
        PIPELINE_FREE.notify_all();
    }
}

struct Resize {
    size: (u32, u32),
    fps: u32,
    kbps: u32,
    announce: Box<dyn FnOnce(u32, bool) + Send>,
    done: SyncSender<Result<()>>,
}

/// Shared by the engine (WinVideo) and the video thread.
struct VideoCtl {
    link: Arc<SessionLink>,
    stop: AtomicBool,
    keyframe: AtomicBool,
    fps: AtomicU32,
    kbps: AtomicU32,
    rate_changed: AtomicBool,
    resize: Mutex<Option<Resize>>,
    /// The session goes on with this monitor (another one, or in another mode): the video thread
    /// rebuilds its pipeline on it.
    switch_to: Mutex<Option<Display>>,
    /// And hasn't got it yet.
    switching: AtomicBool,
    /// The capture is cut off since then (now_us; 0: it isn't, or only by the lock screen).
    lost_since: AtomicU64,
    info: Mutex<VideoInfo>,
    enc_stats: Arc<EncStats>,
    /// Pictures offered to the encoder at the stream's frame rate: the ones it took, and the
    /// superseded ones. Desktop Duplication isn't paced to that rate (a 144 Hz display gives up
    /// to 144 a second), so the pictures the frame-rate limit skips count as neither.
    captured: AtomicU64,
    /// Pictures that were due but replaced by a newer one while the encoder had no room.
    superseded: AtomicU64,
    /// Times the desktop changed (Desktop Duplication's accumulated frames): whether a low frame
    /// rate is the screen not changing or the pipeline not keeping up.
    desktop: AtomicU64,
    enc_queue: Mutex<StageSampler>,
    /// Counters at the last take_stats: captured, superseded, encoded, keyframes, encode µs, desktop.
    base: Mutex<[u64; 6]>,
}

impl VideoCtl {
    fn stopped(&self) -> bool {
        self.stop.load(Relaxed) || self.link.stopped()
    }

    fn switch(&self, d: Display) {
        let mut to = self.switch_to.lock().unwrap();
        self.switching.store(true, Relaxed);
        *to = Some(d);
    }

    /// The pipeline is on the monitor it was last sent to, unless it was sent on meanwhile.
    fn switched(&self) {
        let to = self.switch_to.lock().unwrap();
        self.switching.store(to.is_some(), Relaxed);
    }

    fn lost_for(&self) -> Duration {
        match self.lost_since.load(Relaxed) {
            0 => Duration::ZERO,
            t => Duration::from_micros(now_us().saturating_sub(t)),
        }
    }
}

struct WinVideo(Arc<VideoCtl>);

impl Video for WinVideo {
    fn info(&self) -> VideoInfo {
        self.0.info.lock().unwrap().clone()
    }

    fn set_rate(&self, fps: u32, kbps: u32) {
        self.0.fps.store(fps.max(1), Relaxed);
        self.0.kbps.store(kbps, Relaxed);
        self.0.rate_changed.store(true, Relaxed);
    }

    fn resize(&self, size: (u32, u32), fps: u32, kbps: u32, announce: Box<dyn FnOnce(u32, bool) + Send>) -> Result<()> {
        let (done, rx) = sync_channel(1);
        *self.0.resize.lock().unwrap() = Some(Resize { size, fps, kbps, announce, done });
        rx.recv_timeout(Duration::from_secs(10)).unwrap_or_else(|_| Err(anyhow::anyhow!("the video thread did not answer")))
    }

    fn request_keyframe(&self) {
        self.0.keyframe.store(true, Relaxed);
    }

    fn take_stats(&self) -> VideoStats {
        let c = &self.0;
        let s = &c.enc_stats;
        let now = [
            c.captured.load(Relaxed),
            c.superseded.load(Relaxed),
            s.frames.load(Relaxed),
            s.keyframes.load(Relaxed),
            s.encode_us_sum.load(Relaxed),
            c.desktop.load(Relaxed),
        ];
        let mut base = c.base.lock().unwrap();
        let d: Vec<u64> = now.iter().zip(base.iter()).map(|(a, b)| a.wrapping_sub(*b)).collect();
        *base = now;
        drop(base);
        // The encoder keeps a running sum of its time: an average per tick, no percentile.
        let enc_sum = d[4];
        VideoStats {
            captured: d[0] as u32,
            superseded: d[1] as u32,
            encoded: d[2] as u32,
            keyframes: d[3] as u32,
            whole: None,
            dropped: 0,
            desktop: Some(d[5] as u32),
            enc_queue: c.enc_queue.lock().unwrap().take(),
            encode: uulan_host_core::stats::StageSummary::from_sum(d[2], enc_sum, 0),
            capture_delay: Default::default(),
        }
    }

    fn stop(&self) {
        self.0.stop.store(true, Relaxed);
    }
}

/// The capture, the encoder, the session and stream sizes, and how long each took to open.
type Pipeline = (Capture, Encoder, (u32, u32), (u32, u32), [u128; 2]);

struct Setup<'a> {
    ctl: &'a VideoCtl,
    spec: &'a VideoSpec,
    next_id: Arc<AtomicU32>,
    out: Output,
}

impl Setup<'_> {
    /// Opens capture and an encoder for `display`, at most at the resolution the viewer asked for;
    /// the virtual monitor, made for the viewer's screen, at its own size. `rate`: frame rate and bitrate to use, None
    /// for the session's starting ones.
    fn open(&self, display: &Display, viewport: Option<(u32, u32)>, rate: Option<(u32, u32)>) -> Result<Pipeline> {
        let t0 = Instant::now();
        let mut cap = Capture::new(display)?;
        cap.cursor_in_video = self.spec.cursor_in_video;
        let t1 = Instant::now();
        let mut software = cap.software;
        let req = if display.virt { (0, 0) } else { self.spec.req };
        let hevc = self.spec.hevc && !(self.spec.hevc_optional && super::encoder::slow_hevc(&cap.device, cap.vendor));
        if hevc != self.spec.hevc {
            log("automatic codec: H.264, this Intel GPU encodes HEVC on the units that draw the desktop");
        }
        loop {
            let base = base_size(cap.native, req, hevc, software);
            let size = window_size(base, viewport, 0);
            let (fps, kbps) = match rate {
                Some((fps, kbps)) => (fps, effective_kbps(kbps, base, size)),
                None => (self.spec.rates)(base, size),
            };
            let mut want_444 = hevc && self.spec.chroma_444;
            if want_444 && !cap.can_output(DXGI_FORMAT_AYUV, size) {
                log("4:4:4: the GPU can't convert the desktop to AYUV, streaming 4:2:0");
                want_444 = false;
            }
            let enc = Encoder::new(
                &cap.device,
                cap.vendor,
                size.0,
                size.1,
                fps,
                kbps,
                hevc,
                want_444,
                software,
                self.next_id.clone(),
                self.out.clone(),
                self.ctl.enc_stats.clone(),
            )?;
            // No hardware encoder opened and the CPU took over: at about 1080p, not the full size.
            if enc.software && !software && base_size(cap.native, req, hevc, true) != base {
                drop(enc);
                software = true;
                continue;
            }
            self.ctl.fps.store(fps, Relaxed);
            self.ctl.kbps.store(kbps, Relaxed);
            return Ok((cap, enc, base, size, [(t1 - t0).as_millis(), t1.elapsed().as_millis()]));
        }
    }
}

fn info_of(cap: &Capture, enc: &Encoder, base: (u32, u32), size: (u32, u32)) -> VideoInfo {
    VideoInfo {
        native: cap.native,
        base,
        size,
        hevc: enc.hevc,
        chroma_444: enc.chroma_444,
        regions: false,
        encoder: enc.name.clone(),
        adapter: cap.adapter.clone(),
    }
}

fn video_main(ctl: Arc<VideoCtl>, display: Display, spec: VideoSpec, frames: FrameOut, init: SyncSender<Result<()>>) {
    // Declared first, so it is released last: after the encoder and the capture below.
    let (_gate, waited) = PipelineGate::acquire(Duration::from_secs(3));
    let _com = crate::win::ComGuard::init();
    let _mf = match crate::win::MfGuard::startup() {
        Ok(m) => m,
        Err(e) => {
            let _ = init.send(Err(e.context(reason::ForViewer(reason::NO_MEDIA_FEATURES.into()))));
            return;
        }
    };
    if ctl.stopped() {
        let _ = init.send(Err(reason::err(reason::REPLACED_WHILE_STARTING)));
        return;
    }
    uulan_host_core::udp::raise_priority();
    let next_id = Arc::new(AtomicU32::new(1));
    let out: Output = Arc::new(move |e: Encoded| frames.send_frame(e.data, e.key, e.capture_us, now_us(), e.id));
    let setup = Setup { ctl: &ctl, spec: &spec, next_id: next_id.clone(), out };
    let (cap, enc, base, cur, ms) = match setup.open(&display, spec.viewport, None) {
        Ok(x) => x,
        Err(e) => {
            let _ = init.send(Err(e));
            return;
        }
    };
    log(format!(
        "pipeline ready: waited {} ms for the previous one, capture {} ms ({}), encoder {} ms",
        waited.as_millis(),
        ms[0],
        cap.setup,
        ms[1]
    ));
    *ctl.info.lock().unwrap() = info_of(&cap, &enc, base, cur);
    let _ = init.send(Ok(()));
    let mut cap = Some(cap);
    let mut enc = Some(enc);
    let mut cur = cur;
    let mut current = display;
    let mut cold = COLD;
    loop {
        let mut to = match video_loop(&ctl, cap.as_mut().unwrap(), &mut enc, &mut cur, &setup, cold) {
            Ok(None) => break,
            Ok(Some(d)) => d,
            Err(e) => {
                log(format!("video pipeline stopped: {e:#}"));
                ctl.link.fail(format!("video pipeline: {e:#}"), reason::for_viewer(&e, "推流中途"));
                break;
            }
        };
        // The same monitor in the same mode: the capture picks it up again, unless it just doesn't.
        let native = ctl.info.lock().unwrap().native;
        let same = to.target == current.target && to.device == current.device && (to.width(), to.height()) == native;
        if same && ctl.lost_for() < Duration::from_secs(1) {
            ctl.switched();
            continue;
        }
        // Close the old pipeline first, then open one for the new monitor, frame ids going on. Right
        // after a display topology change, Desktop Duplication can briefly return E_ACCESSDENIED
        // while DWM finishes switching modes, and a monitor that was just plugged in or unplugged
        // takes longer: retry.
        cold = if ctl.lost_for().is_zero() { COLD } else { COLD_AFTER_CHANGE };
        let prev_444 = enc.as_ref().is_some_and(|e| e.chroma_444);
        enc = None;
        cap = None;
        let rate = Some((ctl.fps.load(Relaxed), ctl.kbps.load(Relaxed)));
        let from = Instant::now();
        let mut deadline = from + REOPEN;
        let mut told = false;
        let switched = loop {
            let e = match setup.open(&to, None, rate) {
                Ok(x) => break Ok(x),
                Err(e) => e,
            };
            // The lock screen is up: not until it goes.
            let locked = e.is::<SecureDesktop>();
            ctl.link.secure_desktop(locked);
            if ctl.stopped() || (Instant::now() >= deadline && !locked) {
                break Err(e);
            }
            if !std::mem::replace(&mut told, true) {
                log(format!("video pipeline for {} waiting for display ({e:#})", to.name));
            }
            std::thread::sleep(capture::retry_after(from));
            if let Some(newer) = ctl.switch_to.lock().unwrap().take() {
                if newer.target != to.target {
                    deadline = Instant::now() + REOPEN;
                }
                to = newer;
            }
        };
        current = to.clone();
        if ctl.stopped() {
            break;
        }
        match switched {
            Ok((c, e, b, s, _)) => {
                let info = info_of(&c, &e, b, s);
                *ctl.info.lock().unwrap() = info.clone();
                let changed = e.chroma_444 != prev_444;
                cap = Some(c);
                enc = Some(e);
                cur = s;
                log(format!("streaming {} now", to.name));
                ctl.lost_since.store(0, Relaxed);
                ctl.link.video_switched(info, next_id.load(Relaxed), changed);
                ctl.switched();
            }
            Err(e) => {
                log(format!("video pipeline for {} failed: {e:#}", to.name));
                ctl.link.fail(format!("video pipeline: {e:#}"), reason::for_viewer(&e, "切换显示器时"));
                break;
            }
        }
    }
    // A resize waiting for this thread gets its answer now: no pipeline any more.
    drop(ctl.resize.lock().unwrap().take());
    let t = Instant::now();
    drop(enc);
    drop(cap);
    if t.elapsed() > Duration::from_millis(100) {
        log(format!("video pipeline closed in {} ms", t.elapsed().as_millis()));
    }
}

/// How long a monitor may take to give a picture before the session ends with the reason.
const REOPEN: Duration = Duration::from_secs(60);

/// How long a new capture may take to give a picture before a GDI snapshot is sent instead: it gives
/// one within 25 ms on a still desktop.
const COLD: Duration = Duration::from_millis(300);
/// The same after the monitors changed. That can take 2 s, and a snapshot then holds the video up for as
/// long as Windows is busy with them (0.1 to 6.6 s measured).
const COLD_AFTER_CHANGE: Duration = Duration::from_secs(4);

/// Captures and encodes until stopped (None) or until the session moves (the display).
fn video_loop(
    ctl: &VideoCtl,
    cap: &mut Capture,
    enc_slot: &mut Option<Encoder>,
    cur: &mut (u32, u32),
    setup: &Setup,
    cold: Duration,
) -> Result<Option<Display>> {
    let mut pending: Option<u64> = None;
    // The pending picture was due, but the encoder had no room for it.
    let mut pending_blocked = false;
    let mut next_due = Instant::now();
    let opened = Instant::now();
    let mut cold_snapshot_tried = false;
    while !ctl.stopped() {
        if let Some(d) = ctl.switch_to.lock().unwrap().take() {
            return Ok(Some(d));
        }
        let (hevc, software) = enc_slot.as_ref().map_or((false, cap.software), |e| (e.hevc, e.software || cap.software));
        // The engine resized the stream: re-create the encoder at the new size, frame ids going on.
        let resize = ctl.resize.lock().unwrap().take();
        if let Some(r) = resize {
            let chroma_444 = enc_slot.as_ref().is_some_and(|e| e.chroma_444);
            *enc_slot = None; // drained and shut down: no more ids from the old size
            let first = setup.next_id.load(Relaxed);
            let want_444 = chroma_444 && cap.can_output(DXGI_FORMAT_AYUV, r.size);
            if chroma_444 && !want_444 {
                log("4:4:4: the GPU can't convert the desktop to AYUV at this size, switching to 4:2:0");
            }
            let made = Encoder::new(
                &cap.device,
                cap.vendor,
                r.size.0,
                r.size.1,
                r.fps,
                r.kbps,
                hevc,
                want_444,
                software,
                setup.next_id.clone(),
                setup.out.clone(),
                ctl.enc_stats.clone(),
            );
            match made {
                Ok(e) => {
                    // The engine tells the viewer the size and, if it changed, the chroma.
                    (r.announce)(first, e.chroma_444);
                    ctl.fps.store(r.fps.max(1), Relaxed);
                    ctl.kbps.store(r.kbps, Relaxed);
                    ctl.info.lock().unwrap().size = r.size;
                    ctl.info.lock().unwrap().chroma_444 = e.chroma_444;
                    *cur = r.size;
                    *enc_slot = Some(e);
                    let _ = r.done.send(Ok(()));
                    if cap.has_image() {
                        pending = Some(now_us());
                        pending_blocked = false;
                    }
                }
                Err(e) => {
                    let _ = r.done.send(Err(e));
                    return Ok(None);
                }
            }
        }
        let enc = enc_slot.as_ref().unwrap();
        let fps = ctl.fps.load(Relaxed).max(1);
        if ctl.rate_changed.swap(false, Relaxed) {
            enc.set_rate(fps, ctl.kbps.load(Relaxed));
        }
        let interval = Duration::from_secs_f64(1.0 / fps as f64);
        let timeout = match pending {
            Some(_) => {
                let rem = next_due.saturating_duration_since(Instant::now());
                if rem.is_zero() {
                    0
                } else {
                    rem.as_micros().div_ceil(1000).min(16) as u32
                }
            }
            None => 16,
        };
        let got = cap.acquire(timeout)?;
        ctl.desktop.fetch_add(std::mem::take(&mut cap.updates), Relaxed);
        ctl.link.secure_desktop(cap.secure_desktop);
        // Cut off, or back: the monitors may have changed.
        let lost = cap.lost() && !cap.secure_desktop;
        if lost != (ctl.lost_since.load(Relaxed) != 0) {
            ctl.lost_since.store(if lost { now_us().max(1) } else { 0 }, Relaxed);
            ctl.link.displays_changed();
        }
        if let Some(t) = got {
            // Only a picture the encoder had no room for is superseded. One replaced before it
            // was due is the frame-rate limit thinning a display that refreshes faster than the
            // stream: counting those read as encoder trouble and walked the frame rate down.
            if pending.is_some() && pending_blocked {
                ctl.superseded.fetch_add(1, Relaxed);
                ctl.captured.fetch_add(1, Relaxed);
            }
            pending = Some(t);
            pending_blocked = false;
        } else if !cap.has_image() && !cold_snapshot_tried && opened.elapsed() >= cold {
            cold_snapshot_tried = true;
            // GDI reads this thread's desktop: be on the input one (the lock screen, a UAC
            // prompt) so the first picture is what the screen shows.
            super::desktop::follow();
            match cap.snapshot() {
                Ok(Some(t)) => {
                    pending = Some(t);
                    log("capture: cold-start GDI snapshot captured");
                }
                Ok(None) => {}
                Err(e) => log(format!("capture: cold-start GDI snapshot skipped: {e:#}")),
            }
        }
        // The pointer moved over a still desktop: a new picture with it in its new place.
        if pending.is_none() && cap.pointer_moved() {
            pending = Some(now_us());
        }
        if ctl.keyframe.swap(false, Relaxed) {
            enc.request_keyframe();
            // A still screen produces no new frames: re-send the last picture as the keyframe.
            if pending.is_none() && cap.has_image() {
                pending = Some(now_us());
            }
        }
        if let Some(t) = pending.filter(|_| Instant::now() >= next_due) {
            if !enc.wait_ready(Duration::from_millis(2)) {
                pending_blocked = true;
            } else {
                let started = Instant::now();
                // No GPU video processor or encoder: the CPU converts, the software MFT encodes.
                let converted = if enc.software { None } else { Some(cap.convert(cur.0, cur.1, enc.chroma_444)) };
                let tex = match converted {
                    None => None,
                    Some(Ok(tex)) => Some(tex),
                    // 4:4:4 conversion failed after all: carry on in 4:2:0 (the viewer follows the
                    // SPS of the next keyframe) rather than ending the session.
                    Some(Err(e)) if enc.chroma_444 => {
                        log(format!("4:4:4: conversion failed ({e:#}), switching to 4:2:0"));
                        *enc_slot = None;
                        *enc_slot = Some(Encoder::new(
                            &cap.device,
                            cap.vendor,
                            cur.0,
                            cur.1,
                            fps,
                            ctl.kbps.load(Relaxed),
                            hevc,
                            false,
                            software,
                            setup.next_id.clone(),
                            setup.out.clone(),
                            ctl.enc_stats.clone(),
                        )?);
                        ctl.info.lock().unwrap().chroma_444 = false;
                        ctl.link.chroma(false);
                        continue;
                    }
                    Some(Err(e)) => return Err(e),
                };
                ctl.enc_queue.lock().unwrap().record(now_us().saturating_sub(t));
                match tex {
                    Some(tex) => {
                        if let Err(e) = enc.submit(&tex, t) {
                            if !enc.falls_back() {
                                return Err(e);
                            }
                            // Quick Sync or NVENC failed mid-stream: the MFT takes over in the same
                            // codec, 4:2:0 (its first picture is a keyframe), this picture goes again.
                            log(format!("{}: 编码出错（{e:#}），改用 Media Foundation MFT", enc.name));
                            enc.give_up();
                            if enc.chroma_444 {
                                ctl.info.lock().unwrap().chroma_444 = false;
                                ctl.link.chroma(false);
                            }
                            *enc_slot = None;
                            *enc_slot = Some(Encoder::new(
                                &cap.device,
                                cap.vendor,
                                cur.0,
                                cur.1,
                                fps,
                                ctl.kbps.load(Relaxed),
                                hevc,
                                false,
                                software,
                                setup.next_id.clone(),
                                setup.out.clone(),
                                ctl.enc_stats.clone(),
                            )?);
                            continue;
                        }
                    }
                    None => enc.submit_nv12(cap.convert_cpu(cur.0, cur.1)?, t)?,
                }
                ctl.captured.fetch_add(1, Relaxed);
                pending = None;
                pending_blocked = false;
                // Counted from the start of this picture: from its end, an encoder that works on
                // this thread (the software one) added its own time to every interval, and the
                // stream ran well below both the target rate and what the encoder could do.
                let slack = (interval / 8).min(Duration::from_millis(2));
                next_due = started + interval - slack;
            }
        }
    }
    Ok(None)
}
