//! The privacy screen's state machine, written once: requests are done in order on a thread of
//! the session's own (熄屏 takes seconds, and the viewer's input must not wait), the newest only
//! when several are waiting, each answered with the state it left. The picture for the cover
//! arrives in chunks (T_PRIVACY_IMAGE).

use crate::log;
use crate::platform::Privacy;
use crate::session::SessionLink;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::mpsc::{channel, SendError, Sender};
use std::sync::{Arc, Mutex, Weak};
use uulan_core::config::{picture_kind, PRIVACY_IMAGE_MAX};
use uulan_core::proto::*;

/// A request: PRIVACY_MODE_*, or `OFF_AT_HOST`, with the viewer's screen for 熄屏 (超级屏).
type Req = (u8, Option<(u16, u16, u16)>);

/// The shortcut typed at the host (the viewer is told PRIVACY_OFF_AT_HOST).
const OFF_AT_HOST: u8 = 0x80;

/// Ends the screen after the request being done, then runs `then`; says when that is over.
type Ending = (Arc<PrivacyCtl>, Box<dyn FnOnce() + Send>, Sender<()>);

enum Msg {
    Req(Req),
    /// The session ended while a request was being done (always the last message).
    End(Ending),
}

#[derive(Default)]
struct State {
    adapter: Option<Box<dyn Privacy>>,
    covered: bool,
    /// 熄屏 is on, for this screen.
    dark: Option<Option<(u16, u16, u16)>>,
    image: Option<Vec<u8>>,
    image_rx: Option<(usize, Vec<u8>)>,
    ended: bool,
}

pub(crate) struct PrivacyCtl {
    state: Mutex<State>,
    tx: Mutex<Option<Sender<Msg>>>,
    /// The privacy thread is doing a request (holding `state`, maybe for seconds).
    busy: AtomicBool,
    /// The session is ending: no request is started any more.
    ending: AtomicBool,
    link: Weak<SessionLink>,
}

impl PrivacyCtl {
    pub fn new(adapter: Option<Box<dyn Privacy>>, link: &Arc<SessionLink>) -> Arc<Self> {
        Arc::new(PrivacyCtl {
            state: Mutex::new(State { adapter, ..Default::default() }),
            tx: Mutex::new(None),
            busy: AtomicBool::new(false),
            ending: AtomicBool::new(false),
            link: Arc::downgrade(link),
        })
    }

    pub fn is_dark(&self) -> bool {
        self.state.lock().unwrap().dark.is_some()
    }

    /// T_PRIVACY from the viewer.
    pub fn request(self: &Arc<Self>, mode: u8, screen: Option<(u16, u16, u16)>) {
        let mut tx = self.tx.lock().unwrap();
        if self.ending.load(SeqCst) {
            return;
        }
        if tx.is_none() {
            let (t, rx) = channel::<Msg>();
            let weak = Arc::downgrade(self);
            let spawned = std::thread::Builder::new().name("host-privacy-ctl".into()).spawn(move || {
                while let Ok(mut msg) = rx.recv() {
                    // The newest only (an ending is always the last).
                    while let Ok(m) = rx.try_recv() {
                        msg = m;
                    }
                    let req = match msg {
                        Msg::Req(req) => req,
                        Msg::End((me, then, done)) => {
                            me.finish();
                            then();
                            let _ = done.send(());
                            break;
                        }
                    };
                    let Some(me) = weak.upgrade() else { break };
                    me.busy.store(true, SeqCst);
                    // Read after `busy` is set, as end() reads `busy` after setting `ending`:
                    // either this sees the ending, or end() sees this busy and leaves it to us.
                    let state = if me.ending.load(SeqCst) { None } else { me.apply(req) };
                    me.busy.store(false, SeqCst);
                    if let (Some(state), Some(l)) = (state, me.link.upgrade()) {
                        l.send(T_PRIVACY, &[state]);
                    }
                }
            });
            if let Err(e) = spawned {
                return log(format!("privacy screen: no thread: {e}"));
            }
            *tx = Some(t);
        }
        if let Some(t) = tx.as_ref() {
            let _ = t.send(Msg::Req((mode, screen)));
        }
    }

    /// The state to tell the viewer (None: the session has ended).
    fn apply(self: &Arc<Self>, (req, screen): Req) -> Option<u8> {
        let mut st = self.state.lock().unwrap();
        if st.ended {
            return None;
        }
        let st = &mut *st;
        let Some(p) = st.adapter.as_mut() else {
            return Some(if req == PRIVACY_MODE_OFF || req == OFF_AT_HOST { PRIVACY_OFF } else { PRIVACY_UNSUPPORTED });
        };
        // Another size: the real displays come back in between (there must always be one).
        let mut was_dark = false;
        if req != PRIVACY_MODE_DISPLAYS_OFF || st.dark.is_some_and(|d| d != screen) {
            if st.dark.take().is_some() {
                p.displays_on();
                was_dark = true;
            }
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
            let weak = Arc::downgrade(self);
            let hotkey = Box::new(move || {
                if let Some(me) = weak.upgrade() {
                    me.request(OFF_AT_HOST, None);
                }
            });
            match p.cover(st.image.clone(), hotkey) {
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
        if req == PRIVACY_MODE_COVER || st.dark.is_some() {
            return Some(if st.dark.is_some() { PRIVACY_DISPLAYS_OFF } else { PRIVACY_ON });
        }
        match p.displays_off(screen) {
            Ok(()) => {
                st.dark = Some(screen);
                Some(PRIVACY_DISPLAYS_OFF)
            }
            Err(e) => {
                // The cover only (the viewer says it fell back).
                log(format!("displays off unavailable: {e:#}"));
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
        if let Some(img) = done {
            st.image = img.clone();
            if st.covered {
                if let Some(p) = st.adapter.as_mut() {
                    p.set_image(img);
                }
            }
        }
    }

    /// The session ended: displays back on, cover down, then `then` (which lets the platform's
    /// session go: the cover and 熄屏 need it until they are down). While the privacy thread is
    /// doing a request (putting the cover up can take seconds, and on a Mac the main thread, which
    /// this may be called on), that thread does all this when the request is done; `wait`: wait
    /// for it here (not on a thread the request may need).
    pub fn end(self: &Arc<Self>, wait: bool, then: Box<dyn FnOnce() + Send>) {
        self.ending.store(true, SeqCst);
        let tx = self.tx.lock().unwrap().take();
        let mut then = then;
        if let Some(tx) = tx.filter(|_| self.busy.load(SeqCst)) {
            let (done, over) = channel();
            match tx.send(Msg::End((self.clone(), then, done))) {
                Ok(()) => {
                    if wait {
                        let _ = over.recv();
                    }
                    return;
                }
                // The thread is gone: here, then.
                Err(SendError(Msg::End((_, t, _)))) => then = t,
                Err(SendError(Msg::Req(_))) => unreachable!(),
            }
        }
        self.finish();
        then();
    }

    fn finish(&self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.ended {
            return;
        }
        st.ended = true;
        let (dark, covered) = (st.dark.take().is_some(), std::mem::take(&mut st.covered));
        if let Some(p) = st.adapter.as_mut() {
            if dark {
                p.displays_on();
            }
            if covered || dark {
                p.uncover();
                log("privacy screen off (session ended)");
            }
        }
        st.adapter = None;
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
        SessionLink::new(c, 1)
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
        let p = PrivacyCtl::new(Some(Box::new(Gated { gate, seen: seen.clone() })), &link);
        p.request(PRIVACY_MODE_COVER, None);
        wait_for(&seen, "cover going up");
        // Ended on a thread the cover needs: returns at once, the rest comes after the cover.
        let s = seen.clone();
        p.end(false, Box::new(move || s.lock().unwrap().push("let go")));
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
        let p = PrivacyCtl::new(Some(Box::new(Gated { gate, seen: seen.clone() })), &link);
        p.request(PRIVACY_MODE_COVER, None);
        wait_for(&seen, "cover going up");
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            open.send(()).unwrap();
        });
        let s = seen.clone();
        p.end(true, Box::new(move || s.lock().unwrap().push("let go")));
        assert_eq!(*seen.lock().unwrap(), ["cover going up", "cover", "uncover", "let go"]);
    }

    #[test]
    fn ending_when_idle_is_done_at_once() {
        let (open, gate) = channel();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let link = link();
        let p = PrivacyCtl::new(Some(Box::new(Gated { gate, seen: seen.clone() })), &link);
        open.send(()).unwrap();
        p.request(PRIVACY_MODE_COVER, None);
        wait_for(&seen, "cover");
        while p.busy.load(SeqCst) {
            std::thread::sleep(Duration::from_millis(1));
        }
        let s = seen.clone();
        p.end(false, Box::new(move || s.lock().unwrap().push("let go")));
        assert_eq!(*seen.lock().unwrap(), ["cover going up", "cover", "uncover", "let go"]);
    }
}
