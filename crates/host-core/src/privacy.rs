//! The session's displays, written once, on a thread of its own: the privacy screen, and the
//! picture following the displays that come and go (screens.rs). One thing at a time, as each moves
//! the picture and takes seconds, which the viewer's input must not wait for.
//!
//! Privacy screen requests are done in order, the newest only when several are waiting, each
//! answered with the state it left. The picture for the cover arrives in chunks (T_PRIVACY_IMAGE).
//!
//! When a viewer closes its connection only to make the next one, what is on stays as it is
//! (`Left`): the server holds it for the session that comes (server.rs), so the displays don't
//! light up in between.

use crate::log;
use crate::platform::{HostSession, Kept, Privacy};
use crate::screens::{Place, Watch};
use crate::session::SessionLink;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, SendError, Sender};
use std::sync::{Arc, Mutex, Weak};
use std::time::Instant;
use uulan_core::config::{picture_kind, PRIVACY_IMAGE_MAX};
use uulan_core::proto::*;

/// A request: PRIVACY_MODE_*, or `OFF_AT_HOST`, with the viewer's screen for 熄屏 (超级屏).
type Req = (u8, Option<(u16, u16, u16)>);

/// The shortcut typed at the host (the viewer is told PRIVACY_OFF_AT_HOST).
const OFF_AT_HOST: u8 = 0x80;

/// What runs once the session's privacy screen is down, or given away.
type Then = Box<dyn FnOnce(Option<Left>) + Send>;

/// Ends the screen after the request being done (true: gives it away if it can), then runs `then`;
/// says when that is over.
type Ending = (Arc<PrivacyCtl>, bool, Then, Sender<()>);

enum Msg {
    Req(Req),
    /// Something changed about the displays: look now.
    Look,
    /// The session ended while a request was being done (always the last message).
    End(Ending),
}

/// What went wrong, for the viewer's note (the sentences for when a session ends don't fit in it).
fn reason(e: &anyhow::Error) -> String {
    let parts: Vec<String> = e.chain().filter(|c| !c.is::<crate::ForViewer>()).map(|c| c.to_string()).collect();
    if parts.is_empty() { e.to_string() } else { parts.join("：") }
}

/// The privacy screen as a session left it, for the next one.
pub(crate) struct Left {
    /// For `Host::open`.
    pub kept: Kept,
    /// For `PrivacyCtl::new`.
    pub on: On,
}

pub(crate) struct On {
    dark: Option<Option<(u16, u16, u16)>>,
    image: Option<Vec<u8>>,
    pub shortcut: Arc<Shortcut>,
}

/// The shortcut typed at the host, from when the cover goes up until it is down: whoever has the
/// cover hears of it.
#[derive(Default)]
pub(crate) struct Shortcut(Mutex<To>);

#[derive(Default)]
pub(crate) enum To {
    #[default]
    Nobody,
    Session(Weak<PrivacyCtl>),
    /// Between two sessions. Must not wait: this is the thread the cover lives on.
    Holder(Box<dyn Fn() + Send>),
    /// Typed while nobody could do anything: the next one does.
    Typed,
}

impl Shortcut {
    fn typed(&self) {
        let mut to = self.0.lock().unwrap();
        let heard = match &*to {
            To::Session(ctl) => ctl.upgrade().is_some_and(|c| c.request(OFF_AT_HOST, None)),
            To::Holder(let_go) => {
                let_go();
                true
            }
            To::Nobody | To::Typed => false,
        };
        if !heard {
            *to = To::Typed;
        }
    }

    pub fn hand_to(&self, to: To) {
        let was = std::mem::replace(&mut *self.0.lock().unwrap(), to);
        if matches!(was, To::Typed) {
            self.typed();
        }
    }
}

#[derive(Default)]
struct State {
    adapter: Option<Box<dyn Privacy>>,
    /// The session whose displays are looked after.
    platform: Option<Arc<dyn HostSession>>,
    covered: bool,
    /// 熄屏 is on, for this screen.
    dark: Option<Option<(u16, u16, u16)>>,
    image: Option<Vec<u8>>,
    image_rx: Option<(usize, Vec<u8>)>,
    ended: bool,
}

impl State {
    /// PRIVACY_*, while the cover is up.
    fn on(&self) -> u8 {
        if self.dark.is_some() { PRIVACY_DISPLAYS_OFF } else { PRIVACY_ON }
    }
}

pub(crate) struct PrivacyCtl {
    state: Mutex<State>,
    shortcut: Arc<Shortcut>,
    tx: Mutex<Option<Sender<Msg>>>,
    /// The thread is doing something with the displays (maybe for seconds; holding `state` if it
    /// is a request).
    busy: AtomicBool,
    /// The session is ending: nothing is started any more.
    ending: AtomicBool,
    link: Weak<SessionLink>,
}

impl PrivacyCtl {
    /// `on`: what the session before left, as far as `adapter` took it over.
    pub fn new(adapter: Option<Box<dyn Privacy>>, on: Option<On>, link: &Arc<SessionLink>) -> Arc<Self> {
        let mut state = State { adapter, ..Default::default() };
        let mut shortcut = None;
        if let (Some(on), Some((true, dark))) = (on, state.adapter.as_ref().map(|p| p.on())) {
            state.covered = true;
            state.dark = on.dark.filter(|_| dark);
            state.image = on.image;
            shortcut = Some(on.shortcut);
        }
        Arc::new(PrivacyCtl {
            state: Mutex::new(state),
            shortcut: shortcut.unwrap_or_default(),
            tx: Mutex::new(None),
            busy: AtomicBool::new(false),
            ending: AtomicBool::new(false),
            link: Arc::downgrade(link),
        })
    }

    /// The session has started: tells its viewer what is on already, then takes requests.
    /// `platform`: the session, whose displays are looked after from now on.
    pub fn begin(self: &Arc<Self>, platform: Option<Arc<dyn HostSession>>) {
        let on = {
            let mut st = self.state.lock().unwrap();
            if st.ended {
                return;
            }
            st.platform = platform;
            st.covered.then(|| st.on())
        };
        if let (Some(on), Some(l)) = (on, self.link.upgrade()) {
            log(if on == PRIVACY_DISPLAYS_OFF { "displays still off: the viewer is back" } else { "privacy screen still on: the viewer is back" });
            l.send(T_PRIVACY, &[on]);
        }
        {
            let mut tx = self.tx.lock().unwrap();
            if self.ending.load(SeqCst) {
                return;
            }
            let (t, rx) = channel();
            let weak = Arc::downgrade(self);
            match std::thread::Builder::new().name("host-displays".into()).spawn(move || Self::run(weak, rx)) {
                Ok(_) => *tx = Some(t),
                Err(e) => return log(format!("privacy screen: no thread: {e}")),
            }
        }
        self.shortcut.hand_to(To::Session(Arc::downgrade(self)));
    }

    /// T_PRIVACY from the viewer (or the shortcut). False: too late, the session is ending.
    pub fn request(&self, mode: u8, screen: Option<(u16, u16, u16)>) -> bool {
        let tx = self.tx.lock().unwrap();
        !self.ending.load(SeqCst) && tx.as_ref().is_some_and(|t| t.send(Msg::Req((mode, screen))).is_ok())
    }

    /// The displays changed: looks at them now rather than at the next second.
    pub fn look_now(&self) {
        if let Some(t) = self.tx.lock().unwrap().as_ref() {
            let _ = t.send(Msg::Look);
        }
    }

    fn run(weak: Weak<Self>, rx: Receiver<Msg>) {
        let mut watch = Watch::default();
        loop {
            let first = match rx.recv_timeout(watch.every()) {
                Ok(m) => Some(m),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            };
            // The newest request only (an ending is always the last).
            let mut req = None;
            for m in first.into_iter().chain(rx.try_iter()) {
                match m {
                    Msg::Look => {}
                    Msg::Req(r) => req = Some(r),
                    Msg::End((me, keep, then, done)) => {
                        me.too_late(req);
                        then(me.finish(keep));
                        let _ = done.send(());
                        return;
                    }
                }
            }
            let Some(me) = weak.upgrade() else { return };
            me.busy.store(true, SeqCst);
            // Read after `busy` is set, as end() reads `busy` after setting `ending`: either this
            // sees the ending, or end() sees this busy and leaves it to us.
            let state = match req {
                _ if me.ending.load(SeqCst) => {
                    me.too_late(req);
                    None
                }
                Some(req) => me.apply(req),
                None => me.look_after(&mut watch),
            };
            me.busy.store(false, SeqCst);
            if let (Some((state, why)), Some(l)) = (state, me.link.upgrade()) {
                l.send(T_PRIVACY, &[&[state], why.as_bytes()].concat());
            }
        }
    }

    /// The session ends before this request was done. The shortcut must not be lost with it: the
    /// cover may stay up for the next session.
    fn too_late(&self, req: Option<Req>) {
        if req.is_some_and(|(mode, _)| mode == OFF_AT_HOST) {
            self.shortcut.typed();
        }
    }

    /// Between requests: the displays stay dark if they should be, and the picture is on the
    /// display it belongs on. Returns the privacy screen's state if that is another one now.
    fn look_after(&self, watch: &mut Watch) -> Option<(u8, String)> {
        let platform = {
            let mut st = self.state.lock().unwrap();
            let st = &mut *st;
            if let (Some(screen), Some(p)) = (st.dark, st.adapter.as_mut()) {
                if let Err(e) = p.keep_off() {
                    log(format!("displays off: over, only the cover stays: {e:#}"));
                    st.dark = None;
                    p.displays_on();
                    return Some((PRIVACY_ON, reason(&e)));
                }
                // The picture is on the virtual display the windows were gathered on.
                if screen.is_some() || p.dark_gathers_windows() {
                    return None;
                }
            }
            st.platform.clone()?
        };
        let seen = platform.look()?;
        let to = watch.look(seen, Instant::now())?;
        let moved = platform.go_to(to);
        let link = self.link.upgrade().filter(|l| !l.stopped())?;
        let first = watch.moved(to, moved.is_ok(), Instant::now());
        match moved {
            Ok(()) => {
                log(format!("the picture is on {to:?} now ({seen:?})"));
                match (seen.on, to) {
                    // It was there all the time, only the picture stood still.
                    (None, Place::Home) => {}
                    (None, Place::Virtual) => link.notice("对方的显示器断开了，画面改用虚拟显示器"),
                    (None, Place::Other) => link.notice("正在看的显示器断开了，画面换到了对方的另一块显示器"),
                    (Some(_), _) => link.notice("对方的显示器接回来了，画面已换回去"),
                }
            }
            Err(e) => {
                log(format!("the picture can't go to {to:?} ({seen:?}): {e:#}"));
                if first && seen.on.is_none() {
                    let what = if seen.home { "对方的画面停住了" } else { "对方的显示器断开了，画面停住了" };
                    link.notice(&format!("{what}（{}），正在重试", reason(&e)));
                }
            }
        }
        None
    }

    /// The state to tell the viewer (None: the session has ended), and why the displays aren't dark
    /// if they should be.
    fn apply(self: &Arc<Self>, req: Req) -> Option<(u8, String)> {
        let mut why = String::new();
        self.apply_or(req, &mut why).map(|state| (state, why))
    }

    fn apply_or(self: &Arc<Self>, (req, screen): Req, why: &mut String) -> Option<u8> {
        let mut st = self.state.lock().unwrap();
        if st.ended {
            return None;
        }
        let st = &mut *st;
        let Some(p) = st.adapter.as_mut() else {
            return Some(if req == PRIVACY_MODE_OFF || req == OFF_AT_HOST { PRIVACY_OFF } else { PRIVACY_UNSUPPORTED });
        };
        let screen = screen.filter(|&s| s != OWN_SCREEN || !p.dark_gathers_windows());
        let was_dark = st.dark.is_some();
        if req != PRIVACY_MODE_DISPLAYS_OFF && st.dark.take().is_some() {
            p.displays_on();
        }
        if req != PRIVACY_MODE_COVER && req != PRIVACY_MODE_DISPLAYS_OFF {
            let here = req == OFF_AT_HOST;
            if st.covered || was_dark {
                p.uncover();
                st.covered = false;
                log(if here { "privacy screen off (shortcut typed here)" } else { "privacy screen off" });
            }
            return Some(if here { PRIVACY_OFF_AT_HOST } else { PRIVACY_OFF });
        }
        if !st.covered {
            let shortcut = self.shortcut.clone();
            match p.cover(st.image.clone(), Box::new(move || shortcut.typed())) {
                Ok(how) => {
                    log(format!("privacy screen on ({how})"));
                    st.covered = true;
                }
                Err(e) => {
                    log(format!("privacy screen unavailable: {e:#}"));
                    // No displays off without the cover (it holds the shortcut to undo it).
                    return Some(PRIVACY_UNSUPPORTED);
                }
            }
        }
        if req == PRIVACY_MODE_COVER || st.dark == Some(screen) {
            return Some(st.on());
        }
        // (Or from one size to another.)
        match p.displays_off(screen) {
            Ok(()) => {
                st.dark = Some(screen);
                Some(PRIVACY_DISPLAYS_OFF)
            }
            Err(e) => {
                // The cover only (the viewer says it fell back).
                log(format!("displays off unavailable: {e:#}"));
                *why = reason(&e);
                if st.dark.take().is_some() {
                    p.displays_on();
                }
                Some(PRIVACY_ON)
            }
        }
    }

    /// A T_PRIVACY_IMAGE chunk: u32 total, u32 offset, bytes (total 0: no picture).
    pub fn image_chunk(&self, r: &mut Reader) {
        let (Some(total), Some(offset)) = (r.u32(), r.u32()) else { return };
        let chunk = r.rest();
        let mut st = self.state.lock().unwrap();
        let done: Option<Option<Vec<u8>>> = if total == 0 {
            st.image_rx = None;
            Some(None)
        } else if total as u64 > PRIVACY_IMAGE_MAX || offset as usize + chunk.len() > total as usize {
            st.image_rx = None;
            None
        } else {
            if offset == 0 {
                st.image_rx = Some((total as usize, Vec::with_capacity((total as usize).min(4 << 20))));
            }
            match st.image_rx.as_mut() {
                Some((want, buf)) if *want == total as usize && buf.len() == offset as usize => {
                    buf.extend_from_slice(chunk);
                    if buf.len() < *want {
                        None
                    } else {
                        let img = st.image_rx.take().unwrap().1;
                        if picture_kind(&img).is_some() {
                            Some(Some(img))
                        } else {
                            log("privacy screen: the viewer sent a picture format this host can't show");
                            None
                        }
                    }
                }
                _ => {
                    st.image_rx = None;
                    None
                }
            }
        };
        if let Some(img) = done.filter(|img| *img != st.image) {
            st.image = img.clone();
            if st.covered {
                if let Some(p) = st.adapter.as_mut() {
                    p.set_image(img);
                }
            }
        }
    }

    /// The session ended: displays back on, cover down, then `then` (which lets the platform's
    /// session go: the cover and 熄屏 need it until they are down). `keep`: the viewer is coming
    /// back, `then` gets what is on instead. While the thread is doing something (putting the cover
    /// up can take seconds, and on a Mac the main thread, which this may be called on), it does all
    /// this when that is done; `wait`: wait for it here (not on a thread that may be needed for it).
    pub fn end(self: &Arc<Self>, wait: bool, keep: bool, then: Then) {
        self.ending.store(true, SeqCst);
        let tx = self.tx.lock().unwrap().take();
        let mut then = then;
        if let Some(tx) = tx.filter(|_| self.busy.load(SeqCst)) {
            let (done, over) = channel();
            match tx.send(Msg::End((self.clone(), keep, then, done))) {
                Ok(()) => {
                    if wait {
                        let _ = over.recv();
                    }
                    return;
                }
                // The thread is gone: here, then.
                Err(SendError(Msg::End((_, _, t, _)))) => then = t,
                Err(_) => unreachable!(),
            }
        }
        then(self.finish(keep));
    }

    fn finish(&self, keep: bool) -> Option<Left> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let st = &mut *st;
        if st.ended {
            return None;
        }
        st.ended = true;
        st.platform = None;
        let (dark, covered) = (st.dark.take(), std::mem::take(&mut st.covered));
        let mut p = st.adapter.take()?;
        if let Some(kept) = if keep && covered { p.keep() } else { None } {
            log("the privacy screen stays for a moment: the viewer may come back");
            return Some(Left { kept, on: On { dark, image: st.image.take(), shortcut: self.shortcut.clone() } });
        }
        if dark.is_some() {
            p.displays_on();
        }
        if covered || dark.is_some() {
            p.uncover();
            log("privacy screen off (session ended)");
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::Receiver;
    use std::time::Duration;

    /// Puts the cover up only when the test lets it (a Mac's cover waits for the main thread).
    struct Gated {
        gate: Receiver<()>,
        seen: Arc<Mutex<Vec<&'static str>>>,
    }

    impl Privacy for Gated {
        fn cover(&mut self, _: Option<Vec<u8>>, _: Box<dyn Fn() + Send + Sync>) -> anyhow::Result<String> {
            self.seen.lock().unwrap().push("cover going up");
            self.gate.recv()?;
            self.seen.lock().unwrap().push("cover");
            Ok("test".into())
        }
        fn uncover(&mut self) {
            self.seen.lock().unwrap().push("uncover");
        }
        fn set_image(&mut self, _: Option<Vec<u8>>) {}
        fn displays_off(&mut self, _: Option<(u16, u16, u16)>) -> anyhow::Result<()> {
            Ok(())
        }
        fn displays_on(&mut self) {}
    }

    fn link() -> Arc<SessionLink> {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let c = std::net::TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let _peer = l.accept().unwrap();
        SessionLink::new(c, 1, None)
    }

    fn start(adapter: Option<Box<dyn Privacy>>, link: &Arc<SessionLink>) -> Arc<PrivacyCtl> {
        let p = PrivacyCtl::new(adapter, None, link);
        p.begin(None);
        p
    }

    fn wait_for(seen: &Mutex<Vec<&'static str>>, what: &str) {
        for _ in 0..500 {
            if seen.lock().unwrap().iter().any(|s| *s == what) {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("no {what}: {:?}", seen.lock().unwrap());
    }

    #[test]
    fn ending_while_the_cover_goes_up_does_not_wait_where_it_may_not() {
        let (open, gate) = channel();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let link = link();
        let p = start(Some(Box::new(Gated { gate, seen: seen.clone() })), &link);
        p.request(PRIVACY_MODE_COVER, None);
        wait_for(&seen, "cover going up");
        // Ended on a thread the cover needs: returns at once, the rest comes after the cover.
        let s = seen.clone();
        p.end(false, false, Box::new(move |_| s.lock().unwrap().push("let go")));
        assert_eq!(*seen.lock().unwrap(), ["cover going up"]);
        open.send(()).unwrap();
        wait_for(&seen, "let go");
        assert_eq!(*seen.lock().unwrap(), ["cover going up", "cover", "uncover", "let go"]);
        // Nothing more after the end.
        p.request(PRIVACY_MODE_COVER, None);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(seen.lock().unwrap().len(), 4);
    }

    #[test]
    fn ending_while_the_cover_goes_up_waits_where_it_may() {
        let (open, gate) = channel();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let link = link();
        let p = start(Some(Box::new(Gated { gate, seen: seen.clone() })), &link);
        p.request(PRIVACY_MODE_COVER, None);
        wait_for(&seen, "cover going up");
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            open.send(()).unwrap();
        });
        let s = seen.clone();
        p.end(true, false, Box::new(move |_| s.lock().unwrap().push("let go")));
        assert_eq!(*seen.lock().unwrap(), ["cover going up", "cover", "uncover", "let go"]);
    }

    #[test]
    fn says_why_the_displays_stay_on() {
        struct Cover;
        impl Privacy for Cover {
            fn cover(&mut self, _: Option<Vec<u8>>, _: Box<dyn Fn() + Send + Sync>) -> anyhow::Result<String> {
                Ok("test".into())
            }
            fn uncover(&mut self) {}
            fn set_image(&mut self, _: Option<Vec<u8>>) {}
            fn displays_off(&mut self, _: Option<(u16, u16, u16)>) -> anyhow::Result<()> {
                Err(anyhow::Error::new(crate::ForViewer("对方电脑出错了".into())).context("拒绝访问").context("启用虚拟显示器"))
            }
            fn displays_on(&mut self) {}
        }
        let p = start(Some(Box::new(Cover)), &link());
        assert_eq!(p.apply((PRIVACY_MODE_DISPLAYS_OFF, None)), Some((PRIVACY_ON, "启用虚拟显示器：拒绝访问".into())));
        assert_eq!(p.apply((PRIVACY_MODE_COVER, None)), Some((PRIVACY_ON, String::new())));
    }

    /// Where 熄屏 gathers the windows on a virtual display itself (Windows), 超级屏 of the viewer's
    /// own size is the same thing and changes nothing; elsewhere (Mac) it is another. From one size to
    /// another the displays don't come on in between, unless that fails.
    #[test]
    fn super_screen_after_dark_and_at_another_size() {
        const TOO_BIG: (u16, u16, u16) = (60_000, 60_000, 100);
        struct Dark {
            gathers: bool,
            seen: Arc<Mutex<Vec<String>>>,
        }
        impl Privacy for Dark {
            fn cover(&mut self, _: Option<Vec<u8>>, _: Box<dyn Fn() + Send + Sync>) -> anyhow::Result<String> {
                Ok("test".into())
            }
            fn uncover(&mut self) {}
            fn set_image(&mut self, _: Option<Vec<u8>>) {}
            fn dark_gathers_windows(&self) -> bool {
                self.gathers
            }
            fn displays_off(&mut self, screen: Option<(u16, u16, u16)>) -> anyhow::Result<()> {
                self.seen.lock().unwrap().push(screen.map_or("dark".into(), |s| format!("{}x{}", s.0, s.1)));
                anyhow::ensure!(screen != Some(TOO_BIG), "太大了");
                Ok(())
            }
            fn displays_on(&mut self) {
                self.seen.lock().unwrap().push("on".into());
            }
        }
        for (gathers, want) in [(true, &["dark", "3440x1440"][..]), (false, &["dark", "0x0", "3440x1440"])] {
            let seen = Arc::new(Mutex::new(Vec::new()));
            let p = start(Some(Box::new(Dark { gathers, seen: seen.clone() })), &link());
            for screen in [None, Some(OWN_SCREEN), Some((3440, 1440, 100))] {
                assert_eq!(p.apply((PRIVACY_MODE_DISPLAYS_OFF, screen)), Some((PRIVACY_DISPLAYS_OFF, String::new())));
            }
            assert_eq!(*seen.lock().unwrap(), want);
            assert_eq!(p.apply((PRIVACY_MODE_DISPLAYS_OFF, Some(TOO_BIG))), Some((PRIVACY_ON, "太大了".into())));
            // Lit now: only the next one that works darkens them.
            assert_eq!(p.apply((PRIVACY_MODE_DISPLAYS_OFF, Some(TOO_BIG))), Some((PRIVACY_ON, "太大了".into())));
            assert_eq!(p.apply((PRIVACY_MODE_DISPLAYS_OFF, None)), Some((PRIVACY_DISPLAYS_OFF, String::new())));
            assert_eq!(p.apply((PRIVACY_MODE_COVER, None)), Some((PRIVACY_ON, String::new())));
            assert_eq!(seen.lock().unwrap()[want.len()..], ["60000x60000", "on", "60000x60000", "dark", "on"]);
        }
    }

    /// The displays can't stay dark (their virtual one is gone): back on, and the viewer hears it.
    #[test]
    fn displays_that_cannot_stay_off_come_back_on() {
        struct Failing {
            seen: Arc<Mutex<Vec<&'static str>>>,
            left: u32,
        }
        impl Privacy for Failing {
            fn cover(&mut self, _: Option<Vec<u8>>, _: Box<dyn Fn() + Send + Sync>) -> anyhow::Result<String> {
                Ok("test".into())
            }
            fn uncover(&mut self) {}
            fn set_image(&mut self, _: Option<Vec<u8>>) {}
            fn displays_off(&mut self, _: Option<(u16, u16, u16)>) -> anyhow::Result<()> {
                self.seen.lock().unwrap().push("off");
                Ok(())
            }
            fn keep_off(&mut self) -> anyhow::Result<()> {
                self.seen.lock().unwrap().push("look");
                self.left -= 1;
                if self.left == 0 {
                    anyhow::bail!("虚拟显示器不见了");
                }
                Ok(())
            }
            fn displays_on(&mut self) {
                self.seen.lock().unwrap().push("on");
            }
        }
        let seen = Arc::new(Mutex::new(Vec::new()));
        // (A link kept: without it the thread's answers go nowhere.)
        let link = link();
        let p = start(Some(Box::new(Failing { seen: seen.clone(), left: 2 })), &link);
        assert_eq!(p.apply((PRIVACY_MODE_DISPLAYS_OFF, None)), Some((PRIVACY_DISPLAYS_OFF, String::new())));
        let mut watch = Watch::default();
        assert_eq!(p.look_after(&mut watch), None);
        assert_eq!(p.state.lock().unwrap().dark, Some(None));
        assert_eq!(p.look_after(&mut watch), Some((PRIVACY_ON, "虚拟显示器不见了".into())));
        assert_eq!(p.state.lock().unwrap().dark, None);
        // The cover stays, and nothing is looked at any more.
        assert_eq!(p.look_after(&mut watch), None);
        assert_eq!(p.apply((PRIVACY_MODE_COVER, None)), Some((PRIVACY_ON, String::new())));
        assert_eq!(*seen.lock().unwrap(), ["off", "look", "look", "on"]);
    }

    /// Looks and requests waiting together: the newest request is done, whatever comes after it.
    #[test]
    fn a_look_does_not_displace_a_request() {
        let (open, gate) = channel();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let link = link();
        let p = start(Some(Box::new(Gated { gate, seen: seen.clone() })), &link);
        p.request(PRIVACY_MODE_COVER, None);
        wait_for(&seen, "cover going up");
        p.look_now();
        p.request(PRIVACY_MODE_COVER, None);
        p.request(PRIVACY_MODE_OFF, None);
        p.look_now();
        open.send(()).unwrap();
        wait_for(&seen, "uncover");
        assert_eq!(*seen.lock().unwrap(), ["cover going up", "cover", "uncover"]);
    }

    #[test]
    fn ending_when_idle_is_done_at_once() {
        let (open, gate) = channel();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let link = link();
        let p = start(Some(Box::new(Gated { gate, seen: seen.clone() })), &link);
        open.send(()).unwrap();
        p.request(PRIVACY_MODE_COVER, None);
        wait_for(&seen, "cover");
        while p.busy.load(SeqCst) {
            std::thread::sleep(Duration::from_millis(1));
        }
        let s = seen.clone();
        p.end(false, false, Box::new(move |_| s.lock().unwrap().push("let go")));
        assert_eq!(*seen.lock().unwrap(), ["cover going up", "cover", "uncover", "let go"]);
    }

    /// Hands what is on to the next one.
    struct Lasting {
        seen: Arc<Mutex<Vec<&'static str>>>,
        on: (bool, bool),
        hotkey: Arc<Mutex<Option<Box<dyn Fn() + Send + Sync>>>>,
    }

    impl Privacy for Lasting {
        fn cover(&mut self, _: Option<Vec<u8>>, hotkey: Box<dyn Fn() + Send + Sync>) -> anyhow::Result<String> {
            self.seen.lock().unwrap().push("cover");
            *self.hotkey.lock().unwrap() = Some(hotkey);
            Ok("test".into())
        }
        fn uncover(&mut self) {
            self.seen.lock().unwrap().push("uncover");
        }
        fn set_image(&mut self, _: Option<Vec<u8>>) {
            self.seen.lock().unwrap().push("picture");
        }
        fn displays_off(&mut self, _: Option<(u16, u16, u16)>) -> anyhow::Result<()> {
            self.seen.lock().unwrap().push("off");
            Ok(())
        }
        fn displays_on(&mut self) {
            self.seen.lock().unwrap().push("on");
        }
        fn keep(&mut self) -> Option<Kept> {
            Some(Box::new(()))
        }
        fn on(&self) -> (bool, bool) {
            self.on
        }
    }

    /// Ends `p` for a viewer that is coming back.
    fn left(p: &Arc<PrivacyCtl>) -> Option<Left> {
        let (tx, rx) = channel();
        p.end(true, true, Box::new(move |left| tx.send(left).unwrap()));
        rx.recv().unwrap()
    }

    #[test]
    fn what_is_on_goes_to_the_next_session() {
        let (seen, hotkey) = (Arc::new(Mutex::new(Vec::new())), Arc::default());
        let adapter = |on| Some(Box::new(Lasting { seen: seen.clone(), on, hotkey: Arc::clone(&hotkey) }) as Box<dyn Privacy>);
        let (link, wide) = (link(), Some((3440, 1440, 100)));
        // Nothing on: nothing to keep.
        assert!(left(&start(adapter((false, false)), &link)).is_none());
        let p = start(adapter((false, false)), &link);
        let picture = [&1000u32.to_le_bytes()[..], &0u32.to_le_bytes(), b"\x89PNG\r\n\x1a\n", &[0; 992]].concat();
        p.image_chunk(&mut Reader::new(&picture));
        assert_eq!(p.apply((PRIVACY_MODE_DISPLAYS_OFF, wide)), Some((PRIVACY_DISPLAYS_OFF, String::new())));
        // The next one goes on with it: the same picture and mode asked for again change nothing.
        let p = PrivacyCtl::new(adapter((true, true)), Some(left(&p).unwrap().on), &link);
        p.begin(None);
        p.image_chunk(&mut Reader::new(&picture));
        assert_eq!(p.apply((PRIVACY_MODE_DISPLAYS_OFF, wide)), Some((PRIVACY_DISPLAYS_OFF, String::new())));
        assert_eq!(*seen.lock().unwrap(), ["cover", "off"]);
        // The dark displays could not be taken over: dark again when asked, under the same cover.
        let p = PrivacyCtl::new(adapter((true, false)), Some(left(&p).unwrap().on), &link);
        p.begin(None);
        assert_eq!(p.apply((PRIVACY_MODE_DISPLAYS_OFF, wide)), Some((PRIVACY_DISPLAYS_OFF, String::new())));
        assert_eq!(*seen.lock().unwrap(), ["cover", "off", "off"]);
        // The last one takes it all down.
        let (tx, rx) = channel();
        p.end(true, false, Box::new(move |left| tx.send(left.is_none()).unwrap()));
        assert!(rx.recv().unwrap());
        assert_eq!(*seen.lock().unwrap(), ["cover", "off", "off", "on", "uncover"]);
    }

    /// The person at the host can always take the cover down, also between two sessions.
    #[test]
    fn the_shortcut_reaches_whoever_has_the_cover() {
        let (seen, hotkey) = (Arc::new(Mutex::new(Vec::new())), Arc::<Mutex<Option<Box<dyn Fn() + Send + Sync>>>>::default());
        let adapter = |on| Some(Box::new(Lasting { seen: seen.clone(), on, hotkey: hotkey.clone() }) as Box<dyn Privacy>);
        let typed = || hotkey.lock().unwrap().as_ref().unwrap()();
        let link = link();
        let p = start(adapter((false, false)), &link);
        p.request(PRIVACY_MODE_COVER, None);
        wait_for(&seen, "cover");
        // Held by the server.
        let on = left(&p).unwrap().on;
        let holder = Arc::new(AtomicBool::new(false));
        let h = holder.clone();
        on.shortcut.hand_to(To::Holder(Box::new(move || h.store(true, SeqCst))));
        typed();
        assert!(holder.load(SeqCst));
        // On its way to the next session: that one does it as soon as it has started.
        on.shortcut.hand_to(To::Nobody);
        typed();
        let p = PrivacyCtl::new(adapter((true, false)), Some(on), &link);
        assert_eq!(*seen.lock().unwrap(), ["cover"]);
        p.begin(None);
        wait_for(&seen, "uncover");
        // Typed after a session ended, before anyone holds what it left.
        let p = start(adapter((true, false)), &link);
        p.request(PRIVACY_MODE_COVER, None);
        while p.state.lock().unwrap().on() != PRIVACY_ON || !p.state.lock().unwrap().covered {
            std::thread::sleep(Duration::from_millis(1));
        }
        let on = left(&p).unwrap().on;
        typed();
        holder.store(false, SeqCst);
        let h = holder.clone();
        on.shortcut.hand_to(To::Holder(Box::new(move || h.store(true, SeqCst))));
        assert!(holder.load(SeqCst));
    }
}
