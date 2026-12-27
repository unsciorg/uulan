//! The engine with fake adapters, against the real viewer (uulan_core::net) over loopback: what
//! any platform gets by implementing the adapters.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use uulan_core::net::{self, Event, Params, ScreenDevice};
use uulan_core::placement::Rect;
use uulan_core::proto::*;
use uulan_core::second_screen::{self, Side};
use uulan_host_core::stream::{base_size, window_size};
use uulan_host_core::*;

const NATIVE: (u32, u32) = (2560, 1440);

type Hotkey = Box<dyn Fn() + Send + Sync>;

#[derive(Default)]
struct Seen {
    keys: Vec<(u16, bool)>,
    moves: Vec<(u16, u16)>,
    scrolls: Vec<(i16, i16, ScrollKind)>,
    rates: Vec<(u32, u32)>,
    resizes: Vec<(u32, u32)>,
    privacy: Vec<&'static str>,
    hotkey: Option<Hotkey>,
    texts: Vec<String>,
    stopped: bool,
    /// What each session asked to open, and the second screens' places and ends.
    opened: Vec<DisplayRequest>,
    at: Option<(i32, i32)>,
    left: u32,
    /// How long a session takes to let go of its display, and that one is at it.
    lets_go_in: Duration,
    letting_go: bool,
    /// Sessions that hold a display, and how many did when another was opened.
    held: u32,
    held_before: Vec<u32>,
}

#[derive(Default)]
struct FakeHost {
    seen: Arc<Mutex<Seen>>,
    /// More than the ones below.
    caps: u32,
    /// None: the session stays on one display.
    desk: Option<Arc<Desk>>,
    /// How long the system takes over an injected move.
    move_takes: Duration,
}

/// The fake host's only monitor, and where the picture comes from.
struct Desk {
    plugged_in: AtomicBool,
    on: Mutex<Place>,
}

/// The size of the virtual display standing in for it.
const STAND_IN: (u32, u32) = (1920, 1200);

impl Host for FakeHost {
    fn os(&self) -> u8 {
        OS_MAC
    }
    fn caps(&self) -> u32 {
        self.caps | CAP_PRIVACY_COVER | CAP_SMALL_PACKETS | CAP_STREAM_RESIZE
    }
    fn name(&self) -> String {
        "fake".into()
    }
    fn displays(&self) -> Vec<DisplayInfo> {
        vec![DisplayInfo { id: 1, width: NATIVE.0 as u16, height: NATIVE.1 as u16, main: true, name: "Fake".into() }]
    }
    fn open(&self, req: &DisplayRequest, link: Arc<SessionLink>, kept: Option<Kept>) -> Result<Box<dyn HostSession>, Refusal> {
        let mut s = self.seen.lock().unwrap();
        s.privacy.push("open");
        s.opened.push(req.clone());
        let held = s.held;
        s.held_before.push(held);
        s.held += 1;
        drop(s);
        let kept = Mutex::new(kept.map(|k| k.downcast::<FakeKept>().unwrap()));
        Ok(Box::new(FakeSession { seen: self.seen.clone(), link, desk: self.desk.clone(), video: Mutex::new(None), kept, move_takes: self.move_takes }))
    }
}

struct FakeSession {
    seen: Arc<Mutex<Seen>>,
    link: Arc<SessionLink>,
    desk: Option<Arc<Desk>>,
    video: Mutex<Option<Arc<FakeVideo>>>,
    kept: Mutex<Option<Box<FakeKept>>>,
    move_takes: Duration,
}

impl HostSession for FakeSession {
    fn displays(&self) -> Vec<DisplayInfo> {
        FakeHost::default().displays()
    }
    fn display(&self) -> (u32, String) {
        (1, "Fake".into())
    }
    fn start_video(&self, spec: VideoSpec, out: FrameOut) -> anyhow::Result<Arc<dyn Video>> {
        let base = base_size(NATIVE, spec.req, spec.hevc, false);
        let size = window_size(base, spec.viewport, 0);
        let (fps, _) = (spec.rates)(base, size);
        let v = Arc::new(FakeVideo {
            info: Mutex::new(VideoInfo {
                native: NATIVE,
                base,
                size,
                hevc: spec.hevc,
                chroma_444: spec.chroma_444,
                regions: spec.regions != 0,
                encoder: "fake".into(),
                ..Default::default()
            }),
            fps: AtomicU32::new(fps),
            next_id: AtomicU32::new(1),
            key: AtomicBool::new(true),
            stop: AtomicBool::new(false),
            encoded: AtomicU32::new(0),
            seen: self.seen.clone(),
        });
        *self.video.lock().unwrap() = Some(v.clone());
        let (v2, link) = (v.clone(), self.link.clone());
        std::thread::spawn(move || {
            while !v2.stop.load(Relaxed) && !link.stopped() {
                let id = v2.next_id.fetch_add(1, Relaxed);
                let key = v2.key.swap(false, Relaxed) || id == 1;
                // A frame whose bytes say which frame it is (and big enough to span packets).
                let mut data = vec![(id % 251) as u8; 3000 + (id as usize % 7) * 1000];
                data[..4].copy_from_slice(&id.to_le_bytes());
                let t = net::now_us();
                out.send_frame(data, key, t, t, id);
                v2.encoded.fetch_add(1, Relaxed);
                std::thread::sleep(Duration::from_millis(1000 / v2.fps.load(Relaxed).max(1) as u64));
            }
        });
        Ok(v)
    }
    fn input(&self) -> Option<Arc<dyn Input>> {
        Some(Arc::new(FakeInput(self.seen.clone(), self.move_takes)))
    }
    fn start_clipboard(&self, _files: bool) -> Option<Arc<dyn Clipboard>> {
        Some(Arc::new(FakeClipboard(self.seen.clone())))
    }
    fn privacy(&self) -> Option<Box<dyn Privacy>> {
        Some(Box::new(FakePrivacy { seen: self.seen.clone(), kept: self.kept.lock().unwrap().take() }))
    }
    fn look(&self) -> Option<uulan_host_core::Seen> {
        let desk = self.desk.as_ref()?;
        let (there, on) = (desk.plugged_in.load(Relaxed), *desk.on.lock().unwrap());
        Some(uulan_host_core::Seen { on: (there || on == Place::Virtual).then_some(on), home: there, real: there })
    }
    fn go_to(&self, to: Place) -> anyhow::Result<()> {
        *self.desk.as_ref().unwrap().on.lock().unwrap() = to;
        let v = self.video.lock().unwrap().clone().unwrap();
        let size = if to == Place::Virtual { STAND_IN } else { NATIVE };
        let info = VideoInfo { native: size, base: size, size, ..v.info() };
        *v.info.lock().unwrap() = info.clone();
        self.link.video_switched(info, v.next_id.load(Relaxed), false);
        Ok(())
    }
    fn desk(&self) -> Option<second_screen::Desk> {
        let (x, y) = self.seen.lock().unwrap().at.unwrap_or((5000, 0));
        Some(second_screen::Desk { main: Rect::new(0, 0, 1920, 1080), others: vec![], screen: Rect::new(x, y, x + 1280, y + 720) })
    }
    fn place(&self, at: (i32, i32)) -> anyhow::Result<()> {
        self.seen.lock().unwrap().at = Some(at);
        Ok(())
    }
    fn leave(&self) {
        self.seen.lock().unwrap().left += 1;
    }
    fn stop(&self) {
        let time = {
            let mut s = self.seen.lock().unwrap();
            s.letting_go = true;
            s.lets_go_in
        };
        std::thread::sleep(time);
        let mut s = self.seen.lock().unwrap();
        s.stopped = true;
        s.held -= 1;
    }
}

struct FakeVideo {
    info: Mutex<VideoInfo>,
    fps: AtomicU32,
    next_id: AtomicU32,
    key: AtomicBool,
    stop: AtomicBool,
    encoded: AtomicU32,
    seen: Arc<Mutex<Seen>>,
}

impl Video for FakeVideo {
    fn info(&self) -> VideoInfo {
        self.info.lock().unwrap().clone()
    }
    fn set_rate(&self, fps: u32, kbps: u32) {
        self.fps.store(fps, Relaxed);
        self.seen.lock().unwrap().rates.push((fps, kbps));
    }
    fn resize(&self, size: (u32, u32), fps: u32, _kbps: u32, announce: Box<dyn FnOnce(u32, bool) + Send>) -> anyhow::Result<()> {
        self.info.lock().unwrap().size = size;
        self.fps.store(fps, Relaxed);
        announce(self.next_id.load(Relaxed), false);
        self.key.store(true, Relaxed);
        self.seen.lock().unwrap().resizes.push(size);
        Ok(())
    }
    fn request_keyframe(&self) {
        self.key.store(true, Relaxed);
    }
    fn take_stats(&self) -> VideoStats {
        let n = self.encoded.swap(0, Relaxed);
        VideoStats { captured: n, encoded: n, ..Default::default() }
    }
    fn stop(&self) {
        self.stop.store(true, Relaxed);
    }
}

struct FakeInput(Arc<Mutex<Seen>>, Duration);

impl Input for FakeInput {
    fn key(&self, sc: u16, down: bool, _repeat: bool) {
        self.0.lock().unwrap().keys.push((sc, down));
    }
    fn button(&self, _: u8, _: bool, _: u16, _: u16, _: bool) {}
    fn scroll(&self, dx: i16, dy: i16, kind: ScrollKind) {
        self.0.lock().unwrap().scrolls.push((dx, dy, kind));
    }
    fn mouse_move(&self, x: u16, y: u16) {
        std::thread::sleep(self.1);
        self.0.lock().unwrap().moves.push((x, y));
    }
    fn mouse_rel(&self, _: i16, _: i16) {}
    fn release_all(&self) {}
}

struct FakeClipboard(Arc<Mutex<Seen>>);

impl Clipboard for FakeClipboard {
    fn apply_text(&self, text: String) {
        self.0.lock().unwrap().texts.push(text);
    }
    fn offer_files(&self, _: uulan_core::files::ClipFiles, _: LinkSource) {}
    fn withdraw_files(&self) {}
    fn begin_image(&self) -> u64 {
        0
    }
    fn apply_image(&self, _: u64, _: Vec<u8>) {}
    fn paste_files(&self, _: Vec<std::path::PathBuf>, _: Box<dyn FnOnce() + Send>) {}
    fn stop(&self) {}
}

struct FakePrivacy {
    seen: Arc<Mutex<Seen>>,
    kept: Option<Box<FakeKept>>,
}

/// The cover, up between two sessions.
struct FakeKept(Arc<Mutex<Seen>>);

impl Drop for FakeKept {
    fn drop(&mut self) {
        self.0.lock().unwrap().privacy.push("uncover");
    }
}

impl Privacy for FakePrivacy {
    fn cover(&mut self, _: Option<Vec<u8>>, hotkey: Hotkey) -> anyhow::Result<String> {
        self.kept = Some(Box::new(FakeKept(self.seen.clone())));
        let mut s = self.seen.lock().unwrap();
        s.privacy.push("cover");
        s.hotkey = Some(hotkey);
        Ok("fake".into())
    }
    fn uncover(&mut self) {
        self.kept = None;
    }
    fn keep(&mut self) -> Option<Kept> {
        Some(self.kept.take()?)
    }
    fn on(&self) -> (bool, bool) {
        (self.kept.is_some(), false)
    }
    fn set_image(&mut self, _: Option<Vec<u8>>) {}
    fn displays_off(&mut self, _: Option<(u16, u16, u16)>) -> anyhow::Result<()> {
        anyhow::bail!("没有虚拟显示器")
    }
    fn displays_on(&mut self) {}
}

fn params(password: &str) -> Params {
    Params {
        width: 0,
        height: 0,
        fps: 60,
        bitrate_kbps: 50_000,
        hevc: true,
        prefer_hevc: false,
        chroma_444: false,
        cursor_in_video: true,
        audio: false,
        clipboard: true,
        display_id: 0,
        password: password.into(),
        keys: uulan_core::keymap::KeyMap::DIRECT,
        viewport: None,
        screen: None,
        video_transport: uulan_core::config::VideoTransport::Auto,
        regions: false,
            sharp_pointer: false,
            resume_privacy: false,
            second_screen: None,
    }
}

fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed() < Duration::from_secs(5), "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn viewer_and_engine_over_loopback() {
    let seen = Arc::new(Mutex::new(Seen::default()));
    let host = Arc::new(FakeHost { seen: seen.clone(), ..Default::default() });
    let tlog = std::env::temp_dir().join(format!("uulan-loopback-{}.jsonl", std::process::id()));
    let _ = std::fs::remove_file(&tlog);
    let opts = Options { port: 0, password: "pw".into(), discovery: false, telemetry_log: Some(tlog.clone()), ..Default::default() };
    let server = Server::start(host, opts).unwrap();
    let statuses = Arc::new(Mutex::new(Vec::new()));
    {
        let st = statuses.clone();
        server.set_on_status(move |s| st.lock().unwrap().push(s));
    }

    // Wrong password: refused with status 1.
    let err = net::connect("127.0.0.1", server.port(), &params("nope")).err().unwrap();
    assert!(!format!("{err:#}").is_empty());

    let client = net::connect("127.0.0.1", server.port(), &params("pw")).unwrap();
    assert_eq!((client.info.width, client.info.height), NATIVE);
    assert_eq!(client.info.host_os, OS_MAC);
    // Known by its device id, not the address it has today.
    assert_eq!(client.info.host_id, uulan_core::device::id());
    assert_eq!(client.info.caps, CAP_PRIVACY_COVER | CAP_SMALL_PACKETS | CAP_STREAM_RESIZE);
    assert!(client.info.telemetry && client.info.clipboard);
    client.signal_video_ready();

    // Frames arrive whole and in order.
    let mut got = Vec::new();
    let t = Instant::now();
    while got.len() < 20 && t.elapsed() < Duration::from_secs(5) {
        if let Ok(f) = client.frames.recv_timeout(Duration::from_millis(200)) {
            assert_eq!(u32::from_le_bytes(f.data[..4].try_into().unwrap()), f.id);
            assert_eq!(f.data.len(), 3000 + (f.id as usize % 7) * 1000);
            got.push(f.id);
        }
    }
    assert!(got.len() >= 20, "frames: {got:?}");
    assert!(got.windows(2).all(|w| w[0] < w[1]));

    // Input: keys over TCP, pointer over UDP.
    client.input.key(0x1E, true);
    client.input.key(0x1E, false);
    client.input.mouse_move(100, 200);
    client.input.clipboard("hello from the viewer");
    // A wheel notch, trackpad pixels, what it coasts on with: the host is told which is which.
    let scrolls = [(0, 120, ScrollKind::Wheel), (-3, 7, ScrollKind::Fingers), (0, 5, ScrollKind::Coasting)];
    for (dx, dy, kind) in scrolls {
        client.input.scroll(dx, dy, kind);
    }
    wait_for("input", || {
        let s = seen.lock().unwrap();
        s.keys.len() >= 2 && !s.moves.is_empty() && !s.texts.is_empty() && s.scrolls.len() >= 3
    });
    assert_eq!(seen.lock().unwrap().keys[..2], [(0x1E, true), (0x1E, false)]);
    assert_eq!(seen.lock().unwrap().scrolls[..3], scrolls);
    assert_eq!(seen.lock().unwrap().texts[0], "hello from the viewer");

    // The window shrinks: the stream follows, announced before its first frame.
    client.input.viewport(1280, 800);
    wait_for("resize", || !seen.lock().unwrap().resizes.is_empty());
    assert_eq!(seen.lock().unwrap().resizes[0], (1280, 720));
    wait_for("stream size", || client.stats.pending_size.load(Relaxed) >> 32 == (1280u64 << 16 | 720));

    // Minimized: 10 fps.
    client.input.set_visible(false);
    wait_for("hidden rate", || seen.lock().unwrap().rates.iter().any(|r| r.0 == HIDDEN_FPS));

    // Privacy screen: cover up, dark displays (which this host has not: it says why), then down.
    for (mode, why) in [(PRIVACY_MODE_COVER, ""), (PRIVACY_MODE_DISPLAYS_OFF, "没有虚拟显示器")] {
        client.input.privacy(mode, None);
        let mut answer = None;
        let t = Instant::now();
        while answer.is_none() && t.elapsed() < Duration::from_secs(5) {
            if let Ok(Event::Privacy(state, why)) = client.events.recv_timeout(Duration::from_millis(100)) {
                answer = Some((state, why));
            }
        }
        assert_eq!(answer, Some((PRIVACY_ON, why.to_string())));
    }
    client.input.privacy(PRIVACY_MODE_OFF, None);
    wait_for("cover down", || seen.lock().unwrap().privacy.contains(&"uncover"));

    // A status for the host's UI.
    let st = statuses.lock().unwrap().iter().flatten().next().cloned().unwrap();
    assert_eq!((st.peer.as_str(), st.display.as_str()), ("127.0.0.1", "Fake"));

    // At least one control tick (500 ms) for the telemetry log.
    std::thread::sleep(Duration::from_millis(600));

    // The host ends it: the viewer is told, the platform lets go.
    server.disconnect();
    let mut bye = None;
    let t = Instant::now();
    while bye.is_none() && t.elapsed() < Duration::from_secs(5) {
        match client.events.recv_timeout(Duration::from_millis(100)) {
            Ok(Event::Bye(b)) => bye = Some(b),
            Ok(_) | Err(_) => {}
        }
    }
    assert_eq!(bye, Some(BYE_CLOSED_ON_HOST));
    wait_for("platform stop", || seen.lock().unwrap().stopped);
    wait_for("status cleared", || statuses.lock().unwrap().last() == Some(&None));

    // The telemetry log has the session, its intervals and its end.
    server.flush_telemetry();
    let events: Vec<String> = std::fs::read_to_string(&tlog)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap()["event"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(events.first().map(String::as_str), Some("session_start"));
    assert_eq!(events.last().map(String::as_str), Some("session_end"));
    assert!(events.iter().any(|e| e == "interval"), "{events:?}");
    assert!(events.iter().any(|e| e == "stream_resize"), "{events:?}");
    let _ = std::fs::remove_file(&tlog);
}

#[test]
fn tcp_video_over_loopback() {
    let seen = Arc::new(Mutex::new(Seen::default()));
    let host = Arc::new(FakeHost { seen: seen.clone(), ..Default::default() });
    let opts = Options { port: 0, password: "pw".into(), discovery: false, telemetry_log: None, ..Default::default() };
    let server = Server::start(host, opts).unwrap();

    let mut p = params("pw");
    p.video_transport = uulan_core::config::VideoTransport::Tcp;
    let client = net::connect("127.0.0.1", server.port(), &p).unwrap();
    assert!(client.info.video_tcp);
    client.signal_video_ready();

    let mut got = Vec::new();
    let t = Instant::now();
    while got.len() < 10 && t.elapsed() < Duration::from_secs(5) {
        if let Ok(f) = client.frames.recv_timeout(Duration::from_millis(200)) {
            assert_eq!(u32::from_le_bytes(f.data[..4].try_into().unwrap()), f.id);
            assert_eq!(f.data.len(), 3000 + (f.id as usize % 7) * 1000);
            got.push(f.id);
        }
    }
    assert!(got.len() >= 10, "frames: {got:?}");
    assert!(got.windows(2).all(|w| w[0] < w[1]));
    assert!(client.stats.video_tcp_active.load(Relaxed));

    server.disconnect();
    wait_for("platform stop", || seen.lock().unwrap().stopped);
}
/// The system takes longer over each move than the mouse sends them apart (issue #34): the pointer
/// is where the viewer put it all the same, and nothing else waits behind the old moves.
#[test]
fn a_slow_system_does_not_hold_up_the_session() {
    let seen = Arc::new(Mutex::new(Seen::default()));
    let host = FakeHost { seen: seen.clone(), move_takes: Duration::from_millis(5), ..Default::default() };
    let opts = Options { port: 0, password: "pw".into(), discovery: false, ..Default::default() };
    let server = Server::start(Arc::new(host), opts).unwrap();
    let client = net::connect("127.0.0.1", server.port(), &params("pw")).unwrap();
    client.signal_video_ready();
    // A mouse at 1000 Hz, for a second and a half: 7.5 s of work, one by one.
    let mut worst_rtt = 0;
    for n in 1..=1500u16 {
        client.input.mouse_move(n, n);
        std::thread::sleep(Duration::from_millis(1));
        if n > 500 {
            worst_rtt = worst_rtt.max(client.stats.rtt_us.load(Relaxed));
        }
    }
    client.input.key(0x1E, true);
    let t = Instant::now();
    wait_for("the last move and the key", || {
        let s = seen.lock().unwrap();
        s.moves.last() == Some(&(1500, 1500)) && !s.keys.is_empty()
    });
    assert!(t.elapsed() < Duration::from_millis(500), "{:?} behind", t.elapsed());
    assert!((1..200_000).contains(&worst_rtt), "round trip {worst_rtt} µs");
    server.disconnect();
}

/// The host's only monitor is unplugged mid-session: the stream goes on with a virtual display (the
/// viewer hears of its size before the first frame), and back once the monitor is.
#[test]
fn the_picture_follows_the_displays() {
    let desk = Arc::new(Desk { plugged_in: AtomicBool::new(true), on: Mutex::new(Place::Home) });
    let opts = Options { port: 0, password: "pw".into(), discovery: false, ..Default::default() };
    let server = Server::start(Arc::new(FakeHost { desk: Some(desk.clone()), ..Default::default() }), opts).unwrap();
    let client = net::connect("127.0.0.1", server.port(), &params("pw")).unwrap();
    client.signal_video_ready();
    for (plugged_in, on, size) in [(false, Place::Virtual, STAND_IN), (true, Place::Home, NATIVE)] {
        desk.plugged_in.store(plugged_in, Relaxed);
        wait_for("the picture to move", || *desk.on.lock().unwrap() == on);
        wait_for("the viewer to hear", || client.stats.pending_size.load(Relaxed) >> 32 == ((size.0 as u64) << 16 | size.1 as u64));
        let first = client.stats.pending_size.load(Relaxed) as u32;
        wait_for("a frame of it", || client.frames.try_iter().any(|f| f.id >= first));
    }
}

/// A viewer that connects again (new settings, a broken network) finds its privacy screen as it
/// was: the displays don't show in between. Everybody else finds them as they were before it.
#[test]
fn the_privacy_screen_waits_for_a_viewer_that_comes_back() {
    let seen = Arc::new(Mutex::new(Seen::default()));
    let opts = Options { port: 0, password: "pw".into(), discovery: false, ..Default::default() };
    let server = Server::start(Arc::new(FakeHost { seen: seen.clone(), ..Default::default() }), opts).unwrap();
    let connect = |resume_privacy| net::connect("127.0.0.1", server.port(), &Params { resume_privacy, ..params("pw") }).unwrap();
    let privacy = |c: &net::Client| {
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(5) {
            if let Ok(Event::Privacy(state, _)) = c.events.recv_timeout(Duration::from_millis(100)) {
                return state;
            }
        }
        panic!("the viewer hears nothing of its privacy screen");
    };
    // What happened since the last look.
    let new = || std::mem::take(&mut seen.lock().unwrap().privacy);
    let covered = |resume| {
        let c = connect(resume);
        c.input.privacy(PRIVACY_MODE_COVER, None);
        assert_eq!(privacy(&c), PRIVACY_ON);
        c
    };

    // It says that it is coming back.
    let c = covered(false);
    c.closer.coming_back();
    let c = connect(true);
    assert_eq!(privacy(&c), PRIVACY_ON, "told without asking");
    assert_eq!(new(), ["open", "cover", "open"]);
    // Its old connection was not even closed (a broken network, which only the viewer noticed).
    let c2 = connect(true);
    assert_eq!(privacy(&c2), PRIVACY_ON);
    drop(c);
    c2.input.privacy(PRIVACY_MODE_OFF, None);
    assert_eq!(privacy(&c2), PRIVACY_OFF);
    assert_eq!(new(), ["open", "uncover"]);
    drop(c2);

    // Just closed: at once, whoever comes next.
    drop(covered(false));
    wait_for("the cover to come down", || seen.lock().unwrap().privacy.contains(&"uncover"));
    new();
    // Coming back, but another one is first: the displays are back before it looks at them.
    covered(false).closer.coming_back();
    drop(connect(false));
    assert_eq!(new(), ["open", "cover", "uncover", "open"]);
    // One takes over from a viewer that stays connected.
    let c = covered(false);
    drop(connect(false));
    drop(c);
    assert_eq!(new(), ["open", "cover", "uncover", "open"]);

    // Not back yet, and the person at the host has enough of it: the shortcut, or the host's window.
    for by_shortcut in [true, false] {
        covered(false).closer.coming_back();
        wait_for("the session to end", || seen.lock().unwrap().stopped);
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(new(), ["open", "cover"]);
        if by_shortcut {
            seen.lock().unwrap().hotkey.take().unwrap()();
        } else {
            server.disconnect();
        }
        wait_for("the cover to come down", || new() == ["uncover"]);
        seen.lock().unwrap().stopped = false;
    }
}

#[test]
fn region_updates_and_full_chroma_are_agreed_on_together() {
    for caps in [0, CAP_HEVC_REGIONS, CAP_HEVC_REGIONS | CAP_REGIONS_ANY_CODEC] {
        let opts = Options { port: 0, password: "pw".into(), discovery: false, ..Default::default() };
        let server = Server::start(Arc::new(FakeHost { caps, ..Default::default() }), opts).unwrap();
        for (hevc, regions, chroma_444) in
            [true, false].into_iter().flat_map(|c| [(c, false, true), (c, true, false), (c, true, true)])
        {
            let client = net::connect("127.0.0.1", server.port(), &Params { hevc, regions, chroma_444, ..params("pw") }).unwrap();
            let granted = regions && sends_regions(caps, hevc);
            // Full chroma comes with region updates of any codec, else with HEVC only.
            let full = chroma_444 && (granted || hevc);
            let i = &client.info;
            assert_eq!((i.hevc, i.regions, i.dual_atlas, i.chroma_444), (hevc, granted, granted, full), "{caps} {regions}");
            // The device id comes after the stream trailer, with it or without.
            assert_eq!(i.host_id, uulan_core::device::id());
        }
    }
}

fn side_told(client: &net::Client) -> Option<Side> {
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(5) {
        if let Ok(Event::SecondScreen(side)) = client.events.recv_timeout(Duration::from_millis(100)) {
            return side;
        }
    }
    panic!("the host didn't say where the second screen is");
}

#[test]
fn a_second_screen_over_loopback() {
    let seen = Arc::new(Mutex::new(Seen::default()));
    let host = Arc::new(FakeHost { seen: seen.clone(), caps: CAP_SECOND_SCREEN, ..Default::default() });
    let dir = std::env::temp_dir().join(format!("uulan-second-screen-{}", std::process::id()));
    let opts = Options {
        port: 0,
        password: "pw".into(),
        discovery: false,
        second_screens: Some(dir.join("second-screens.json")),
        ..Default::default()
    };
    let server = Server::start(host, opts).unwrap();
    let statuses = Arc::new(Mutex::new(Vec::<Option<Status>>::new()));
    {
        let st = statuses.clone();
        server.set_on_status(move |s| st.lock().unwrap().push(s));
    }
    let shown = || statuses.lock().unwrap().iter().flatten().last().and_then(|s| s.second_screen.clone());
    let screen = |id: &str| Params {
        clipboard: false,
        screen: Some((1280, 720, 100)),
        second_screen: Some(ScreenDevice { name: "iPad".into(), id: id.into() }),
        ..params("pw")
    };

    let client = net::connect("127.0.0.1", server.port(), &screen("ipad")).unwrap();
    assert_eq!(seen.lock().unwrap().opened[0].second_screen, Some(ScreenDevice { name: "iPad".into(), id: "ipad".into() }));
    assert_eq!(client.info.displays.len(), 1);
    client.signal_video_ready();
    // A new device's goes to the right, level with the main display's middle.
    assert_eq!(side_told(&client), Some(Side::Right));
    assert_eq!(seen.lock().unwrap().at, Some((1920, 180)));
    let s = shown().expect("the computer's own UI knows it has a second screen");
    assert_eq!((s.name.as_str(), s.side, s.width), ("iPad", Some(Side::Right), NATIVE.0));

    // Nothing done here reaches the computer until the person turns that on.
    assert!(!client.input.input_on());
    client.input.key(0x1E, true);
    client.input.mouse_move(1, 1);
    client.input.set_input_on(true);
    client.input.key(0x30, true);
    client.input.mouse_move(7, 8);
    wait_for("input", || !seen.lock().unwrap().keys.is_empty() && !seen.lock().unwrap().moves.is_empty());
    assert_eq!(seen.lock().unwrap().keys, [(0x30, true)]);
    assert_eq!(seen.lock().unwrap().moves, [(7, 8)]);

    // Moved from here, and from the computer.
    client.input.move_second_screen(Side::Left);
    assert_eq!(side_told(&client), Some(Side::Left));
    assert_eq!(seen.lock().unwrap().at, Some((-1280, 180)));
    server.move_second_screen(Side::Above);
    assert_eq!(side_told(&client), Some(Side::Above));
    wait_for("status", || shown().is_some_and(|s| s.side == Some(Side::Above)));
    // Its real displays are none of a second screen's business.
    client.input.privacy(PRIVACY_MODE_COVER, None);

    // The connection drops: the display is kept for it, and it is where it was.
    seen.lock().unwrap().at = Some((-1280, 300));
    drop(client);
    wait_for("the end", || seen.lock().unwrap().stopped);
    {
        let mut s = seen.lock().unwrap();
        assert_eq!((s.left, &s.privacy[..]), (0, &["open"][..]));
        s.at = None;
    }
    let client = net::connect("127.0.0.1", server.port(), &screen("ipad")).unwrap();
    assert_eq!(side_told(&client), Some(Side::Left), "where the person dragged it");
    assert_eq!(seen.lock().unwrap().at, Some((-1280, 300)));

    // Another device takes over: a display of its own.
    seen.lock().unwrap().at = None;
    let other = net::connect("127.0.0.1", server.port(), &screen("phone")).unwrap();
    assert_eq!(seen.lock().unwrap().left, 1);
    assert_eq!(side_told(&other), Some(Side::Right));
    // Ended at the device: nothing to keep.
    seen.lock().unwrap().stopped = false;
    other.input.end_second_screen();
    wait_for("the end", || seen.lock().unwrap().stopped);
    assert_eq!(seen.lock().unwrap().left, 2);
    // Ended at the computer.
    let last = net::connect("127.0.0.1", server.port(), &screen("phone")).unwrap();
    assert_eq!(side_told(&last), Some(Side::Right));
    server.disconnect();
    assert_eq!(seen.lock().unwrap().left, 3);
    let _ = std::fs::remove_dir_all(dir);
}

/// Turned upright, a device comes back at once and wants a display of another shape, while the
/// session it left is still letting go of the old one.
#[test]
fn a_second_screen_of_another_shape_waits_for_the_old_display() {
    let seen = Arc::new(Mutex::new(Seen { lets_go_in: Duration::from_millis(400), ..Default::default() }));
    let host = Arc::new(FakeHost { seen: seen.clone(), caps: CAP_SECOND_SCREEN, ..Default::default() });
    let opts = Options { port: 0, password: "pw".into(), discovery: false, ..Default::default() };
    let server = Server::start(host, opts).unwrap();
    let screen = |size: (u16, u16)| Params {
        screen: Some((size.0, size.1, 100)),
        second_screen: Some(ScreenDevice { name: "iPhone".into(), id: "phone".into() }),
        ..params("pw")
    };
    let client = net::connect("127.0.0.1", server.port(), &screen((1280, 720))).unwrap();
    drop(client);
    wait_for("the old session's end", || seen.lock().unwrap().letting_go);
    let _client = net::connect("127.0.0.1", server.port(), &screen((720, 1280))).unwrap();
    assert_eq!(seen.lock().unwrap().held_before, [0, 0]);
}

#[test]
fn a_host_from_before_second_screens_is_not_controlled_instead() {
    let host = Arc::new(FakeHost::default());
    let opts = Options { port: 0, password: "pw".into(), discovery: false, ..Default::default() };
    let server = Server::start(host, opts).unwrap();
    let p = Params { second_screen: Some(ScreenDevice { name: "iPad".into(), id: "ipad".into() }), ..params("pw") };
    let err = format!("{:#}", net::connect("127.0.0.1", server.port(), &p).err().unwrap());
    assert!(err.contains("副屏"), "{err}");
}
