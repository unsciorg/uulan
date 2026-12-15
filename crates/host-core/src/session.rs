//! One viewer's session, written once: Hello/HelloAck, the control messages, the 500 ms control
//! loop (adaptation, window-sized stream, minimized viewer), privacy screen, clipboard and the
//! file connection. The platform only opens capture/encode, injects input and reads/writes its
//! clipboard (platform.rs).

use crate::adapt::{Action, Adaptation, AdaptiveController, HostInterval, PaceController};
use crate::hello::{self, Hello, HelloAck, HelloError};
use crate::platform::*;
use crate::privacy::PrivacyCtl;
use crate::server::{Server, Status};
use crate::stream::{effective_kbps, hidden_kbps, Geometry};
use crate::tcp_video::{TcpIntervalStats, TcpVideo, TcpVideoSlot};
use crate::telemetry::{TelemetryDelta, TelemetryInbox};
use crate::telemetry_log::{self, TelemetryLog};
use serde_json::json;
use crate::udp::{Handlers, Udp};
use crate::{log, reason};
use std::net::{IpAddr, Ipv4Addr, Shutdown, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};
use uulan_core::files::{ClipFiles, Dir, EventFn, FileEvent, FileLink, Purpose, Shelf};
use uulan_core::net::{now_us, read_msg, write_msg};
use uulan_core::proto::*;

/// A viewer that went away without closing the connection (it slept, lost the network) would
/// otherwise keep the session, and the displays awake, forever.
const CLIENT_SILENCE_LIMIT_US: u64 = 20_000_000;
const TICK: Duration = Duration::from_millis(500);

/// Where encoded frames and audio go: UDP by default, or TCP video once attached.
#[derive(Clone)]
pub struct FrameOut {
    udp: Arc<Udp>,
    token: u32,
    tcp_video: Arc<TcpVideoSlot>,
}

impl FrameOut {
    pub fn new(udp: Arc<Udp>, token: u32) -> Self {
        Self::with_tcp(udp, token, Arc::new(TcpVideoSlot::default()))
    }

    pub fn with_tcp(udp: Arc<Udp>, token: u32, tcp_video: Arc<TcpVideoSlot>) -> Self {
        FrameOut { udp, token, tcp_video }
    }

    /// One access unit. `capture_us`/`encode_done_us`: `uulan_core::net::now_us` time (0: unknown).
    pub fn send_frame(&self, data: Vec<u8>, key: bool, capture_us: u64, encode_done_us: u64, frame_id: u32) {
        let flags = if key { VIDEO_F_KEY } else { 0 };
        if let Err(data) = self.tcp_video.send(frame_id, flags, capture_us, data) {
            self.udp.send_frame(data, flags, capture_us, encode_done_us, frame_id, self.token);
        }
    }

    /// A region packet (`regions::RegionCoder::finish`; only once `VideoSpec::regions` is set).
    pub fn send_region(&self, data: Vec<u8>, capture_us: u64, encode_done_us: u64, frame_id: u32) {
        if let Err(data) = self.tcp_video.send(frame_id, VIDEO_F_REGION, capture_us, data) {
            self.udp.send_frame(data, VIDEO_F_REGION, capture_us, encode_done_us, frame_id, self.token);
        }
    }

    /// Interleaved s16 PCM.
    pub fn send_audio(&self, pcm: &[i16], channels: u8, rate: u32, capture_us: u64) {
        self.udp.send_audio(pcm, channels, rate, capture_us, self.token);
    }

    /// How long the video still waiting to be sent takes at the pacing rate (or TCP queue age).
    pub fn backlog_us(&self) -> u64 {
        if self.tcp_video.is_active() {
            self.tcp_video.backlog_us()
        } else {
            self.udp.backlog_us()
        }
    }
}

enum Cmd {
    Viewport(u32, u32),
    Visible(bool),
    Switched(VideoInfo),
    TcpVideoReady,
    Stop,
}

/// The session as the platform's adapters reach it: messages to the viewer and events.
pub struct SessionLink {
    token: u32,
    tcp: Mutex<TcpStream>,
    hello_sent: AtomicBool,
    stopped: AtomicBool,
    last_keyframe_us: AtomicU64,
    video: Mutex<Option<Arc<dyn Video>>>,
    cursor_scale: AtomicU32,
    secure_desktop: AtomicBool,
    fail: Mutex<Option<String>>,
    ctl: Mutex<Option<Sender<Cmd>>>,
    session: OnceLock<Weak<Session>>,
}

impl SessionLink {
    pub(crate) fn new(tcp: TcpStream, token: u32) -> Arc<Self> {
        Arc::new(SessionLink {
            token,
            tcp: Mutex::new(tcp),
            hello_sent: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
            last_keyframe_us: AtomicU64::new(0),
            video: Mutex::new(None),
            cursor_scale: AtomicU32::new(1f32.to_bits()),
            secure_desktop: AtomicBool::new(false),
            fail: Mutex::new(None),
            ctl: Mutex::new(None),
            session: OnceLock::new(),
        })
    }

    pub fn token(&self) -> u32 {
        self.token
    }

    /// The session has ended: adapters stop their threads.
    pub fn stopped(&self) -> bool {
        self.stopped.load(Relaxed)
    }

    /// A message to the viewer on the control connection.
    pub fn send(&self, ty: u8, payload: &[u8]) -> bool {
        let mut s = self.tcp.lock().unwrap();
        write_msg(&mut s, ty, payload).is_ok()
    }

    /// Stream pixels per display pixel (the pointer's size).
    pub fn cursor_scale(&self) -> f32 {
        f32::from_bits(self.cursor_scale.load(Relaxed))
    }

    /// A keyframe for the viewer; at most one forced keyframe per 400 ms (they are large, and
    /// on a lossy link back-to-back ones pile up and make the loss worse).
    pub fn request_keyframe(&self) {
        let now = now_us();
        let last = self.last_keyframe_us.load(Relaxed);
        if last != 0 && now.saturating_sub(last) < 400_000 {
            return;
        }
        self.last_keyframe_us.store(now, Relaxed);
        let v = self.video.lock().unwrap().clone();
        if let Some(v) = v {
            v.request_keyframe();
        }
    }

    /// The lock screen or an elevation prompt is up (or gone): the viewer says it can't be seen.
    pub fn secure_desktop(&self, on: bool) {
        if !self.hello_sent.load(Relaxed) || self.secure_desktop.swap(on, Relaxed) == on {
            return;
        }
        self.send(T_SECURE_DESKTOP, &[on as u8]);
        log(if on { "lock screen / elevation prompt up: the viewer can't see it" } else { "back on the desktop" });
    }

    /// Injected input goes nowhere: `app` (an elevated window) has the focus. None: it works again.
    pub fn input_blocked(&self, app: Option<&str>) {
        let mut b = vec![app.is_some() as u8];
        b.extend_from_slice(app.unwrap_or("").as_bytes());
        self.send(T_INPUT_BLOCKED, &b);
    }

    /// Ends the session from a worker thread: the viewer is told why (worth a reconnect), then
    /// the control thread sees the connection close.
    pub fn fail(&self, why: String, for_viewer: String) {
        self.fail_with(why, for_viewer, true);
    }

    /// `fail`; `retry`: whether the viewer should offer to reconnect (not when the person at the
    /// host stopped the sharing on purpose).
    pub fn fail_with(&self, why: String, for_viewer: String, retry: bool) {
        *self.fail.lock().unwrap() = Some(why);
        if self.hello_sent.load(Relaxed) {
            let mut b = vec![if retry { HOST_ERROR_RETRY } else { 0 }];
            b.extend_from_slice(for_viewer.as_bytes());
            self.send(T_HOST_ERROR, &b);
        }
        let _ = self.tcp.lock().unwrap().shutdown(Shutdown::Both);
    }

    /// The platform moved the stream to another display (熄屏, or back) with `first_id` the
    /// first frame of it. Call before that frame is sent.
    pub fn video_switched(&self, info: VideoInfo, first_id: u32, chroma_changed: bool) {
        self.announce_size(info.size, first_id);
        if chroma_changed {
            self.send(T_CHROMA, &[info.chroma_444 as u8]);
        }
        log(format!("streaming another display now, {}x{}", info.size.0, info.size.1));
        if let Some(tx) = self.ctl.lock().unwrap().as_ref() {
            let _ = tx.send(Cmd::Switched(info));
        }
        self.last_keyframe_us.store(0, Relaxed);
        self.request_keyframe();
    }

    /// The encoder fell back to 4:2:0 (or got 4:4:4) mid-stream.
    pub fn chroma(&self, on: bool) {
        self.send(T_CHROMA, &[on as u8]);
    }

    /// The viewer's address.
    pub fn peer(&self) -> Option<std::net::SocketAddr> {
        self.tcp.lock().unwrap().peer_addr().ok()
    }

    /// The control connection's socket (for the platform to look at its interface).
    #[cfg(unix)]
    pub fn raw_fd(&self) -> i32 {
        use std::os::fd::AsRawFd;
        self.tcp.lock().unwrap().as_raw_fd()
    }

    /// The session's file connection, waiting up to `timeout` for the viewer to open it.
    pub fn file_link(&self, timeout: Duration) -> Option<FileLink> {
        self.session.get().and_then(Weak::upgrade)?.wait_file_link(timeout)
    }

    /// A message the viewer shows as a toast (over the file connection; dropped without one).
    pub fn notice(&self, text: &str) {
        if let Some(l) = self.file_link(Duration::ZERO) {
            l.notice(text);
        }
    }

    /// Something was copied on the host.
    pub fn copied(&self, c: Copied) {
        let Some(s) = self.session.get().and_then(Weak::upgrade) else { return };
        s.copied(c);
    }

    fn announce_size(&self, size: (u32, u32), first_id: u32) {
        let mut w = Writer::with_capacity(8);
        w.u16(size.0 as u16).u16(size.1 as u16).u32(first_id);
        self.send(T_STREAM_SIZE, &w.0);
    }
}

pub struct Session {
    pub link: Arc<SessionLink>,
    pub(crate) ip: Ipv4Addr,
    host: Arc<dyn Host>,
    server: Weak<Server>,
    udp: Arc<Udp>,
    tcp_video: Arc<TcpVideoSlot>,
    platform: OnceLock<Arc<dyn HostSession>>,
    files: Mutex<Option<FileLink>>,
    files_cv: Condvar,
    /// Files copied here, for the viewer to paste.
    shelf: Arc<Shelf>,
    file_clip_bidir: AtomicBool,
    input: Mutex<Option<Arc<dyn Input>>>,
    clipboard: Mutex<Option<Arc<dyn Clipboard>>>,
    cursor: Mutex<Option<Box<dyn Cursor>>>,
    audio: Mutex<Option<Box<dyn Service>>>,
    privacy: OnceLock<Arc<PrivacyCtl>>,
    inbox: Mutex<TelemetryInbox>,
    pub(crate) started: AtomicBool,
    pub(crate) stopped: AtomicBool,
}

/// Runs its function once both parties are done, on the thread of the second.
struct AfterBoth(Mutex<(u8, Option<Box<dyn FnOnce() + Send>>)>);

impl AfterBoth {
    fn new(f: impl FnOnce() + Send + 'static) -> Self {
        AfterBoth(Mutex::new((2, Some(Box::new(f)))))
    }

    fn done(&self) {
        let f = {
            let mut g = self.0.lock().unwrap();
            g.0 = g.0.saturating_sub(1);
            if g.0 == 0 {
                g.1.take()
            } else {
                None
            }
        };
        if let Some(f) = f {
            f();
        }
    }
}

impl Session {
    pub fn token(&self) -> u32 {
        self.link.token
    }

    pub(crate) fn blocks_display_setup(&self, req: &DisplayRequest) -> bool {
        self.privacy.get().is_some_and(|p| p.is_dark()) || self.platform.get().is_some_and(|p| p.blocks_display_setup(req))
    }

    fn wait_file_link(&self, timeout: Duration) -> Option<FileLink> {
        let deadline = Instant::now() + timeout;
        let mut g = self.files.lock().unwrap();
        loop {
            if self.stopped.load(Relaxed) {
                return None;
            }
            if let Some(l) = g.as_ref().filter(|l| !l.is_closed()) {
                return Some(l.clone());
            }
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                return None;
            }
            g = self.files_cv.wait_timeout(g, rem).unwrap().0;
        }
    }

    fn link_source(self: &Arc<Self>) -> LinkSource {
        let weak = Arc::downgrade(self);
        Arc::new(move |t| weak.upgrade().and_then(|s| s.wait_file_link(t)))
    }

    pub fn stop(&self, why: &str, bye: u8) {
        if self.stopped.swap(true, Relaxed) {
            return;
        }
        self.link.stopped.store(true, Relaxed);
        if let Some(tx) = self.link.ctl.lock().unwrap().take() {
            let _ = tx.send(Cmd::Stop);
        }
        self.files_cv.notify_all();
        self.shelf.clear();
        self.tcp_video.close();
        self.udp.end_session(self.link.token);
        if let Some(i) = self.input.lock().unwrap().take() {
            i.release_all();
        }
        // The displays come back on here if they were dark (熄屏), and the cover comes down. If
        // that is still going up on its thread and this thread may not wait for it (a Mac's main
        // thread: the cover needs it), it comes down there after; the platform's session, which
        // it needs till then, goes last either way.
        let platform = self.platform.get().cloned();
        let may_wait = platform.as_ref().is_none_or(|p| p.may_wait_here());
        let let_go = Arc::new(AfterBoth::new(move || {
            if let Some(p) = platform {
                p.stop();
            }
        }));
        let privacy_down = let_go.clone();
        match self.privacy.get() {
            Some(p) => p.end(may_wait, Box::new(move || privacy_down.done())),
            None => privacy_down.done(),
        }
        if let Some(f) = self.files.lock().unwrap().take() {
            f.close();
        }
        if let Some(c) = self.clipboard.lock().unwrap().take() {
            c.stop();
        }
        if let Some(c) = self.cursor.lock().unwrap().take() {
            c.stop();
        }
        if let Some(a) = self.audio.lock().unwrap().take() {
            a.stop();
        }
        if let Some(v) = self.link.video.lock().unwrap().take() {
            v.stop();
        }
        let_go.done();
        let started = self.started.load(Relaxed);
        if bye != 0 && started {
            self.link.send(T_BYE, &[bye]);
        }
        let _ = self.link.tcp.lock().unwrap().shutdown(Shutdown::Both);
        if started {
            log(format!("session ended ({why})"));
            if let Some(t) = self.server.upgrade().and_then(|s| s.tlog.clone()) {
                t.event("session_end", json!({ "reason": why }));
                t.flush();
            }
        }
        // Over now, not when the reader sees the connection close: on Windows a shutdown doesn't
        // wake a blocked recv, so that waits for the viewer to close its end.
        if let Some(s) = self.server.upgrade() {
            s.finished(self);
        }
    }

    /// `stop` ran while the session was starting: stop what was started after it.
    fn stop_late(&self) {
        if let Some(c) = self.clipboard.lock().unwrap().take() {
            c.stop();
        }
        if let Some(c) = self.cursor.lock().unwrap().take() {
            c.stop();
        }
        if let Some(a) = self.audio.lock().unwrap().take() {
            a.stop();
        }
        if let Some(v) = self.link.video.lock().unwrap().take() {
            v.stop();
        }
        // Nothing was asked of it yet (and the platform's session is stopped already).
        if let Some(p) = self.privacy.get() {
            p.end(true, Box::new(|| {}));
        }
        if let Some(tx) = self.link.ctl.lock().unwrap().take() {
            let _ = tx.send(Cmd::Stop);
        }
    }

    fn copied(&self, c: Copied) {
        let send = |b: &[u8]| self.link.send(T_CLIPBOARD, b);
        match c {
            Copied::Text(text) => {
                // The files copied before are not on the clipboard any more: not fetched from now on.
                self.shelf.clear();
                let mut w = Writer::with_capacity(text.len() + 1);
                w.u8(CLIP_TEXT).bytes(text.as_bytes());
                send(&w.0);
            }
            Copied::Files(paths) => {
                let clip = {
                    // Counted as the user who copied them (the files are sent that way too).
                    let _user = self.host.files().map(|f| f.as_user());
                    self.shelf.offer(paths)
                };
                log(format!("copied here: {} ({:?} files, {:?} bytes), clip {}", clip.label(), clip.files, clip.total, clip.id));
                send(&clip.encode());
            }
            Copied::Image(png) => match self.shelf.offer_image(&png) {
                Some(clip) => {
                    log(format!("copied here: a picture ({} bytes), clip {}", png.len(), clip.id));
                    send(&clip.encode());
                }
                None => {
                    send(&ClipFiles::empty().encode());
                }
            },
            Copied::ClearFiles => {
                self.shelf.clear();
                send(&ClipFiles::empty().encode());
            }
        }
    }

    fn dispatch(self: &Arc<Self>, ty: u8, body: &[u8]) {
        let mut r = Reader::new(body);
        let input = || self.input.lock().unwrap().clone();
        let cmd = |c: Cmd| {
            if let Some(tx) = self.link.ctl.lock().unwrap().as_ref() {
                let _ = tx.send(c);
            }
        };
        match ty {
            T_KEY => {
                if let (Some(sc), Some(f), Some(i)) = (r.u16(), r.u8(), input()) {
                    i.key(sc, f & 1 != 0, f & 2 != 0);
                }
            }
            T_MOUSE_BUTTON => {
                if let (Some(b), Some(f), Some(x), Some(y), Some(i)) = (r.u8(), r.u8(), r.u16(), r.u16(), input()) {
                    i.button(b, f & 1 != 0, x, y, f & 2 != 0);
                }
            }
            T_SCROLL => {
                if let (Some(dx), Some(dy), Some(i)) = (r.u16(), r.u16(), input()) {
                    i.scroll(dx as i16, dy as i16);
                }
            }
            T_RELEASE_ALL => {
                if let Some(i) = input() {
                    i.release_all();
                }
            }
            T_REQUEST_KEYFRAME => self.link.request_keyframe(),
            T_SMALL_PACKETS => {
                let on = r.u8() == Some(1);
                log(format!("viewer asked for {} video packets", if on { "small" } else { "full-size" }));
                self.udp.set_small_packets(self.link.token, on);
                self.link.request_keyframe();
            }
            T_VIEWPORT => {
                if let (Some(w), Some(h)) = (r.u16(), r.u16()) {
                    cmd(Cmd::Viewport(w as u32, h as u32));
                }
            }
            T_VISIBILITY => {
                if let Some(v) = r.u8() {
                    cmd(Cmd::Visible(v != 0));
                }
            }
            T_FILE_PULL => {
                // Off this thread: the clipboard may be busy for a moment, and the viewer asks as
                // soon as its file connection is answered, which can be just before it is in place.
                let weak = Arc::downgrade(self);
                let _ = std::thread::Builder::new().name("host-file-pull".into()).spawn(move || {
                    let Some(s) = weak.upgrade() else { return };
                    let Some(link) = s.wait_file_link(Duration::from_secs(5)) else {
                        return log("file pull without a file connection");
                    };
                    let copied = match s.platform.get() {
                        Some(p) => p.copied_files(),
                        None => Err(String::new()),
                    };
                    match copied {
                        Ok(paths) => {
                            log(format!("sending {} copied item(s) to the viewer", paths.len()));
                            link.send(paths);
                        }
                        Err(why) => link.notice(&why),
                    }
                });
            }
            T_PRIVACY => {
                let mode = r.u8().unwrap_or(PRIVACY_MODE_OFF);
                let screen = match (r.u16(), r.u16(), r.u16()) {
                    (Some(w), Some(h), Some(s)) if w > 0 && h > 0 => Some((w, h, s)),
                    _ => None,
                };
                if let Some(p) = self.privacy.get() {
                    p.request(mode, screen);
                }
            }
            T_PRIVACY_IMAGE => {
                if let Some(p) = self.privacy.get() {
                    p.image_chunk(&mut r);
                }
            }
            T_CLIPBOARD => {
                let Some(cb) = self.clipboard.lock().unwrap().clone() else { return };
                let bidir = self.file_clip_bidir.load(Relaxed);
                match r.u8() {
                    Some(CLIP_TEXT) => {
                        if let Ok(text) = String::from_utf8(r.rest().to_vec()) {
                            cb.apply_text(text);
                        }
                    }
                    Some(CLIP_FILES) if bidir => {
                        if let Some(clip) = ClipFiles::decode(r.rest()) {
                            if clip.tops.is_empty() {
                                cb.withdraw_files();
                            } else {
                                cb.offer_files(clip, self.link_source());
                            }
                        }
                    }
                    Some(f @ CLIP_IMAGE) if bidir => {
                        let Some(clip) = ClipFiles::decode_msg(&[&[f][..], r.rest()].concat()) else { return };
                        let gen = cb.begin_image();
                        let source = self.link_source();
                        let _ = std::thread::Builder::new().name("host-clip-image".into()).spawn(move || {
                            let png = source(Duration::from_secs(5))
                                .ok_or_else(|| "no file connection".to_string())
                                .and_then(|link| link.fetch_clip(clip.id).recv().unwrap_or_else(|_| Err("connection closed".into())))
                                .and_then(|paths| {
                                    let p = paths.first().ok_or("nothing came")?;
                                    let b = std::fs::read(p).map_err(|e| e.to_string());
                                    let _ = std::fs::remove_file(p);
                                    b
                                });
                            match png {
                                Ok(png) => cb.apply_image(gen, png),
                                Err(e) => log(format!("picture copied on the viewer: {e}")),
                            }
                        });
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

/// A connection while the host takes none: read the viewer's Hello, then say why.
pub(crate) fn refuse_off(mut stream: TcpStream, why: &str) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    if let Ok((T_HELLO, _)) = read_msg(&mut stream) {
        let _ = write_msg(&mut stream, T_HELLO_ACK, &hello::refusal(3, why));
    }
}

fn codec_name(info: &VideoInfo) -> &'static str {
    match (info.hevc, info.chroma_444, info.regions) {
        (true, _, true) => "HEVC regions",
        (true, true, _) => "HEVC 4:4:4",
        (true, false, _) => "HEVC",
        _ => "H.264",
    }
}

fn codec_id(info: &VideoInfo) -> &'static str {
    match (info.hevc, info.chroma_444, info.regions) {
        (true, _, true) => "HEVC_REGIONS",
        (true, true, _) => "HEVC_444",
        (true, false, _) => "HEVC",
        _ => "H264",
    }
}

fn random_token() -> u32 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u64(now_us());
    (h.finish() as u32).max(1)
}

/// One control connection, from its first message to its end.
pub(crate) fn run(server: Arc<Server>, stream: TcpStream) {
    let Ok(peer) = stream.peer_addr() else { return };
    let IpAddr::V4(ip) = peer.ip() else { return };
    let _ = stream.set_nodelay(true);
    log(format!("TCP connection from {peer}"));
    let Ok(mut rd) = stream.try_clone() else { return };
    let _ = rd.set_read_timeout(Some(Duration::from_secs(10)));
    let Ok((ty, body)) = read_msg(&mut rd) else { return };
    let _ = rd.set_read_timeout(None);
    if ty == FILE_HELLO {
        return files_connect(&server, stream, ip, &body);
    }
    if ty == VIDEO_HELLO {
        return video_connect(&server, stream, ip, &body);
    }
    if ty != T_HELLO {
        return;
    }
    let host = server.host.clone();
    let who = host.who();
    let refuse = |rd: &mut TcpStream, status: u8, why: &str| {
        let _ = write_msg(rd, T_HELLO_ACK, &hello::refusal(status, why));
    };
    let hello = match Hello::parse(&body) {
        Ok(h) => h,
        Err(HelloError::Version(v)) => {
            log(format!("client protocol v{v}, host v{VERSION}: rejected"));
            return refuse(&mut rd, 2, &reason::version_mismatch(who, v));
        }
        Err(HelloError::Malformed) => {
            log("malformed Hello: rejected");
            return refuse(&mut rd, 3, &reason::bad_hello(who));
        }
    };
    if !server.password_matches(&hello.password) {
        log(format!("wrong password from {ip}"));
        return refuse(&mut rd, 1, "");
    }
    // A viewer whose network died must not hold the send lock (and so the disconnect) for long.
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let fps = hello.fps.clamp(10, server.opts.max_fps);
    let kbps = hello.kbps.clamp(2_000, server.opts.max_kbps);
    let req = DisplayRequest { display_id: hello.display_id, req: hello.req, fps, screen: hello.screen };
    // If the outgoing session has its displays dark, or holds a virtual display of another
    // size, end it first so this one sees the real displays or can make its own.
    server.release_before_display_setup(&req);

    let mut granted = hello::grant(hello.flags, host.files().is_some());
    let telemetry = granted & F_TELEMETRY != 0;
    let cursor_in_video = granted & F_CURSOR_IN_VIDEO != 0;
    let token = random_token();
    let link = SessionLink::new(stream, token);
    let session = Arc::new(Session {
        link: link.clone(),
        ip,
        host: host.clone(),
        server: Arc::downgrade(&server),
        udp: server.udp.clone(),
        tcp_video: Arc::new(TcpVideoSlot::default()),
        platform: OnceLock::new(),
        files: Mutex::new(None),
        files_cv: Condvar::new(),
        shelf: Arc::new(Shelf::default()),
        file_clip_bidir: AtomicBool::new(granted & F_FILE_CLIP_BIDIR != 0),
        input: Mutex::new(None),
        clipboard: Mutex::new(None),
        cursor: Mutex::new(None),
        audio: Mutex::new(None),
        privacy: OnceLock::new(),
        inbox: Mutex::new(TelemetryInbox::default()),
        started: AtomicBool::new(false),
        stopped: AtomicBool::new(false),
    });
    let _ = link.session.set(Arc::downgrade(&session));
    server.activate(&session);

    let end = |session: &Arc<Session>, why: &str| {
        session.stop(why, 0);
        server.finished(session);
    };
    let platform: Arc<dyn HostSession> = match host.open(&req, link.clone()) {
        Ok(p) => Arc::from(p),
        Err(r) => {
            log(format!("failed to start: {}", r.why));
            refuse(&mut rd, r.status, &r.why);
            return end(&session, "start failed");
        }
    };
    let _ = session.platform.set(platform.clone());
    if session.stopped.load(Relaxed) {
        platform.stop();
        return refuse(&mut rd, 3, &reason::replaced(who));
    }
    let input = platform.input();
    *session.input.lock().unwrap() = input.clone();
    {
        let (i1, i2) = (input.clone(), input.clone());
        let (l, s) = (Arc::downgrade(&link), Arc::downgrade(&session));
        server.udp.begin_session(
            token,
            ip,
            telemetry,
            Handlers {
                mouse_move: Box::new(move |x, y| {
                    if let Some(i) = &i1 {
                        i.mouse_move(x, y)
                    }
                }),
                mouse_rel: Box::new(move |dx, dy| {
                    if let Some(i) = &i2 {
                        i.mouse_rel(dx, dy)
                    }
                }),
                ready: Box::new(move || {
                    if let Some(l) = l.upgrade() {
                        l.request_keyframe()
                    }
                }),
                telemetry: Box::new(move |t| {
                    if let Some(s) = s.upgrade() {
                        s.inbox.lock().unwrap().push(t, now_us());
                    }
                }),
            },
        );
    }

    let req_fps = hello.fps;
    let stream = hello.grant_stream(host.caps());
    let spec = VideoSpec {
        req: hello.req,
        regions: stream,
        viewport: hello.viewport,
        hevc: hello.hevc,
        chroma_444: hello.hevc && hello.flags & F_CHROMA_444 != 0,
        cursor_in_video,
        audio: granted & F_AUDIO != 0,
        rates: Box::new(move |base, size| {
            let c = AdaptiveController::new(base.0, base.1, req_fps, fps, kbps, 0);
            (c.fps(), effective_kbps(c.kbps(), base, size))
        }),
    };
    let video = match platform.start_video(spec, FrameOut::with_tcp(server.udp.clone(), token, session.tcp_video.clone())) {
        Ok(v) => v,
        Err(e) => {
            log(format!("failed to start: {e:#}"));
            if e.downcast_ref::<NeedsService>().is_some() || e.chain().any(|c| c.is::<NeedsService>()) {
                refuse(&mut rd, 4, "");
            } else {
                refuse(&mut rd, 3, &host.explain(&e, "开始推流时"));
            }
            return end(&session, "start failed");
        }
    };
    if session.stopped.load(Relaxed) {
        video.stop();
        refuse(&mut rd, 3, &reason::replaced(who));
        return end(&session, "replaced while starting");
    }
    *link.video.lock().unwrap() = Some(video.clone());
    let info = video.info();
    if info.chroma_444 {
        granted |= F_CHROMA_444;
    }
    let ctrl = AdaptiveController::new(info.base.0, info.base.1, req_fps, fps, kbps, now_us());
    let (display_id, display_name) = platform.display();
    let ack = HelloAck {
        token,
        udp_port: server.udp.port,
        size: info.size,
        fps: ctrl.fps(),
        kbps: ctrl.kbps(),
        hevc: info.hevc,
        granted,
        display_id,
        displays: platform.displays(),
        name: host.name(),
        os: host.os(),
        caps: host.caps(),
        stream: hello.stream.map(|_| if info.regions { stream } else { 0 }),
    };
    let geometry = Geometry::new(info.native, info.base, info.size, hello.viewport);
    link.cursor_scale.store(geometry.cursor_scale().to_bits(), Relaxed);
    link.send(T_HELLO_ACK, &ack.encode());
    if telemetry {
        link.send(T_STREAM_TARGETS, &hello::stream_targets(REASON_INIT, ctrl.fps(), ctrl.kbps(), ctrl.revision()));
    }
    link.hello_sent.store(true, Relaxed);
    session.started.store(true, Relaxed);
    let status = Status {
        peer: ip.to_string(),
        size: info.size,
        fps: ctrl.fps(),
        kbps: ctrl.kbps(),
        hevc: info.hevc,
        display: display_name.clone(),
        audio: granted & F_AUDIO != 0,
    };
    log(format!(
        "session started for {ip}: {display_name} {}x{}@{} {} kbps (cap {fps} fps, {kbps} kbps) {} via {} on {} audio={} clipboard={} file_clip={} bidir={} cursor_in_video={cursor_in_video} telemetry={telemetry}",
        info.size.0,
        info.size.1,
        ctrl.fps(),
        ctrl.kbps(),
        codec_name(&info),
        info.encoder,
        info.adapter,
        granted & F_AUDIO != 0,
        granted & F_CLIPBOARD != 0,
        granted & F_FILE_CLIP != 0,
        granted & F_FILE_CLIP_BIDIR != 0,
    ));
    server.status(Some(status.clone()));
    if let Some(t) = &server.tlog {
        t.event(
            "session_start",
            json!({
                "peer": ip.to_string(),
                "display": display_name,
                "width": info.size.0,
                "height": info.size.1,
                "codec": codec_id(&info),
                "chroma_444": info.chroma_444,
                "negotiated_fps": fps,
                "negotiated_kbps": kbps,
                "target_fps": ctrl.fps(),
                "target_kbps": ctrl.kbps(),
                "telemetry_enabled": telemetry,
                "host_os": host.os(),
            }),
        );
    }

    // Messages the adapters send (pointer shapes, clipboard) only after HelloAck is on the wire.
    let _ = session.privacy.set(PrivacyCtl::new(platform.privacy(), &link));
    if !cursor_in_video {
        if let Some(c) = platform.start_cursor() {
            c.set_scale(geometry.cursor_scale());
            *session.cursor.lock().unwrap() = Some(c);
        }
    }
    if granted & F_AUDIO != 0 {
        *session.audio.lock().unwrap() = platform.start_audio(FrameOut::new(server.udp.clone(), token));
    }
    if granted & F_CLIPBOARD != 0 {
        *session.clipboard.lock().unwrap() = platform.start_clipboard(granted & F_FILE_CLIP != 0);
    }
    let (tx, rx) = channel();
    *link.ctl.lock().unwrap() = Some(tx);
    {
        let control = Control {
            session: session.clone(),
            video,
            adapt: Adaptation::new(ctrl, PaceController::new(server.opts.pace_max_mbps), telemetry),
            geometry,
            hidden: false,
            resize_due: false,
            telemetry,
            status,
            ticks: 0,
            five: FiveSec::default(),
            tlog: server.tlog.clone(),
        };
        server.udp.set_pace_mbps(control.adapt.pace.mbps() as u64);
        let _ = std::thread::Builder::new().name("host-control".into()).spawn(move || control.run(rx));
    }
    // Stopped while starting (replaced): don't leave the adapters running.
    if session.stopped.load(Relaxed) {
        session.stop_late();
    }

    while let Ok((ty, body)) = read_msg(&mut rd) {
        session.dispatch(ty, &body);
    }
    let why = link.fail.lock().unwrap().take().unwrap_or_else(|| "connection closed".into());
    end(&session, &why);
}

/// The 5 s log line's sums.
#[derive(Default)]
struct FiveSec {
    /// Screen changes, when the platform counts them.
    desktop: Option<u64>,
    cap: u64,
    enc: u64,
    enc_sum_us: u64,
    enc_max_us: u64,
    dropped: u64,
    keys: u64,
    bytes: u64,
    retx: u64,
    errors: u64,
    c2t_sum_us: u64,
    c2t_n: u64,
    e2e_p95: u32,
    dec_p95: u32,
    pres_p95: u32,
    client: bool,
}

/// The session's control loop: owns the adaptation and the stream geometry.
struct Control {
    session: Arc<Session>,
    video: Arc<dyn Video>,
    adapt: Adaptation,
    geometry: Geometry,
    hidden: bool,
    resize_due: bool,
    telemetry: bool,
    status: Status,
    ticks: u64,
    five: FiveSec,
    tlog: Option<Arc<TelemetryLog>>,
}

impl Control {
    fn run(mut self, rx: Receiver<Cmd>) {
        let mut next = Instant::now() + TICK;
        loop {
            match rx.recv_timeout(next.saturating_duration_since(Instant::now())) {
                Ok(Cmd::Stop) | Err(RecvTimeoutError::Disconnected) => return,
                Ok(Cmd::Viewport(w, h)) => {
                    self.geometry.viewport = Some((w, h));
                    self.resize_due = true;
                    self.try_resize("window");
                }
                Ok(Cmd::Visible(v)) => self.set_hidden(!v),
                Ok(Cmd::Switched(info)) => {
                    // The size the stream has now, not the one it opened at: a resize this thread
                    // asked for before it heard of the switch (sized for the old display) may
                    // have been done on the new one since.
                    let size = self.video.info().size;
                    let (vp, congest) = (self.geometry.viewport, self.geometry.congest);
                    self.geometry = Geometry::new(info.native, info.base, size, vp);
                    self.geometry.congest = congest;
                    self.cursor_scale();
                    self.resize_due = true;
                    if self.status.size != size {
                        self.status.size = size;
                        self.publish();
                    }
                }
                Ok(Cmd::TcpVideoReady) => {
                    if let Some(c) = self.adapt.ctrl.clamp_for_tcp(TCP_VIDEO_START_KBPS, now_us()) {
                        self.apply_rate_change(c);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {
                    self.tick();
                    next += TICK;
                    if next < Instant::now() {
                        next = Instant::now() + TICK;
                    }
                }
            }
            if self.session.stopped.load(Relaxed) {
                return;
            }
        }
    }

    fn link(&self) -> &SessionLink {
        &self.session.link
    }

    fn rate_now(&self) -> (u32, u32) {
        let c = &self.adapt.ctrl;
        let kbps = effective_kbps(c.kbps(), self.geometry.base, self.geometry.cur);
        if self.hidden {
            (HIDDEN_FPS, hidden_kbps(kbps, c.fps()))
        } else {
            (c.fps(), kbps)
        }
    }

    /// Minimized viewer: nobody is looking, so a low frame rate.
    fn set_hidden(&mut self, h: bool) {
        if h == self.hidden {
            return;
        }
        self.hidden = h;
        let (fps, kbps) = self.rate_now();
        self.video.set_rate(fps, kbps);
        log(format!("viewer {}: {fps} fps / {kbps} kbps", if h { "minimized" } else { "restored" }));
    }

    fn cursor_scale(&self) {
        let s = self.geometry.cursor_scale();
        self.link().cursor_scale.store(s.to_bits(), Relaxed);
        if let Some(c) = self.session.cursor.lock().unwrap().as_ref() {
            c.set_scale(s);
        }
    }

    fn try_resize(&mut self, why: &str) {
        if !self.resize_due {
            return;
        }
        let now = now_us();
        let size = match self.geometry.wanted(now) {
            Ok(Some(s)) => s,
            Ok(None) => {
                self.resize_due = false;
                return;
            }
            Err(()) => return, // too soon: the next tick tries again
        };
        self.resize_due = false;
        let old = self.geometry.cur;
        self.geometry.cur = size;
        let (fps, kbps) = self.rate_now();
        let link = Arc::downgrade(&self.session.link);
        let was_444 = self.video.info().chroma_444;
        let announce = Box::new(move |first: u32, c444: bool| {
            if let Some(l) = link.upgrade() {
                l.announce_size(size, first);
                // The encoder can't do 4:4:4 at every size: the stream is 4:2:0 from here on.
                if c444 != was_444 {
                    log(format!("4:4:4 {} at {}x{}", if c444 { "back" } else { "not available" }, size.0, size.1));
                    l.chroma(c444);
                }
            }
        });
        match self.video.resize(size, fps, kbps, announce) {
            Ok(()) => {
                self.geometry.resized(size, now_us());
                self.cursor_scale();
                log(format!(
                    "stream {}x{} -> {}x{} ({why}; window {:?}, congestion step {})",
                    old.0, old.1, size.0, size.1, self.geometry.viewport, self.geometry.congest
                ));
                if size != old {
                    self.status.size = size;
                    self.publish();
                }
                if let Some(t) = &self.tlog {
                    let (vw, vh) = self.geometry.viewport.unwrap_or((0, 0));
                    t.event(
                        "stream_resize",
                        json!({ "reason": why, "width": size.0, "height": size.1, "viewport_w": vw, "viewport_h": vh, "congest_level": self.geometry.congest }),
                    );
                }
            }
            Err(e) => {
                self.geometry.cur = old;
                log(format!("resize to {}x{} failed: {e:#}", size.0, size.1));
                let host = self.session.host.clone();
                self.link().fail(format!("encoder restart failed: {e:#}"), host.explain(&e, "推流中途"));
            }
        }
    }

    /// One 500 ms interval for the telemetry log: the host's stages and, if the viewer reported,
    /// its latest report and the counters since the last interval.
    fn interval_json(&self, v: &VideoStats, u: &crate::udp::IntervalStats, tv: &TcpIntervalStats, deltas: &[TelemetryDelta]) -> serde_json::Value {
        let c = &self.adapt.ctrl;
        let send_queue = if tv.active { tv.send_queue } else { u.send_queue };
        let cap_to_tx = if tv.active { tv.cap_to_tx } else { u.cap_to_tx };
        let mut o = json!({
            "target_fps": c.fps(),
            "target_kbps": c.kbps(),
            "width": self.geometry.cur.0,
            "height": self.geometry.cur.1,
            "hidden": self.hidden,
            "congest_level": self.geometry.congest,
            "host": {
                "cap_fps": v.captured as f64 * 2.0,
                "cap_delay_avg_us": v.capture_delay.avg_us,
                "cap_delay_p95_us": v.capture_delay.p95_us,
                "enc_fps": v.encoded as f64 * 2.0,
                "enc_queue_avg_us": v.enc_queue.avg_us,
                "enc_queue_p95_us": v.enc_queue.p95_us,
                "encode_avg_us": v.encode.avg_us,
                "encode_p95_us": v.encode.p95_us,
                "enc_superseded": v.superseded,
                "enc_dropped": v.dropped,
                "keyframes": v.keyframes,
                "send_queue_avg_us": send_queue.avg_us,
                "send_queue_p95_us": send_queue.p95_us,
                "tx_pace_avg_us": u.tx_pace.avg_us,
                "tx_pace_p95_us": u.tx_pace.p95_us,
                "cap_to_tx_avg_us": cap_to_tx.avg_us,
                "cap_to_tx_p95_us": cap_to_tx.p95_us,
                "send_kbps": (u.bytes + tv.bytes) as f64 * 8.0 * 2.0 / 1000.0,
                "retransmits": u.retransmits + tv.drops as u64,
                "send_errors": u.send_errors + tv.send_errors as u64,
                "pace_mbps": self.adapt.pace.mbps(),
                "video_tcp": tv.active,
            },
        });
        if let Some(last) = deltas.last() {
            let r = &last.raw;
            let sum = |f: fn(&TelemetryDelta) -> u32| deltas.iter().map(f).fold(0u32, u32::wrapping_add);
            let (expected, missing) = (sum(|d| d.pkts_expected), sum(|d| d.pkts_missing_orig));
            let clock_valid = r.flags & TELEM_F_CLOCK_VALID != 0;
            o["client"] = json!({
                "seq": r.seq,
                "last_frame_id": r.last_frame_id,
                "interval_ms": r.interval_ms,
                "clock_valid": clock_valid,
                "vsync": r.flags & TELEM_F_VSYNC != 0,
                "tearing": r.flags & TELEM_F_TEARING != 0,
                "rtt_min_us": r.rtt_min_us,
                "rtt_p95_us": r.rtt_p95_us,
                "cap_to_rx_avg_us": r.cap_to_rx_avg_us,
                "cap_to_rx_p95_us": r.cap_to_rx_p95_us,
                "net_transit_est_avg_us": if clock_valid && r.cap_to_rx_avg_us > 0 {
                    (r.cap_to_rx_avg_us as i64 - u.cap_to_tx.avg_us as i64).max(0)
                } else {
                    0
                },
                "reasm_avg_us": r.reasm_avg_us,
                "reasm_p95_us": r.reasm_p95_us,
                "queue_avg_us": r.queue_avg_us,
                "queue_p95_us": r.queue_p95_us,
                "decode_avg_us": r.decode_avg_us,
                "decode_p95_us": r.decode_p95_us,
                "present_avg_us": r.present_avg_us,
                "present_p95_us": r.present_p95_us,
                "e2e_avg_us": r.e2e_avg_us,
                "e2e_p95_us": r.e2e_p95_us,
                "d_frames_rx": sum(|d| d.frames_rx),
                "d_frames_rendered": sum(|d| d.frames_rendered),
                "d_drops_net": sum(|d| d.drops_net),
                "d_drops_decode": sum(|d| d.drops_decode),
                "d_nacks_sent": sum(|d| d.nacks_sent),
                "d_keyframe_reqs": sum(|d| d.keyframe_reqs),
                "d_pkts_expected": expected,
                "d_pkts_missing_orig": missing,
                "d_pkts_expected_big": sum(|d| d.pkts_expected_big),
                "d_pkts_missing_big": sum(|d| d.pkts_missing_big),
                "loss_pct": if expected > 0 { missing as f64 * 100.0 / expected as f64 } else { 0.0 },
                "mft_queued_max": deltas.iter().map(|d| d.raw.mft_queued_max).max().unwrap_or(0),
                "decode_queue_max": deltas.iter().map(|d| d.raw.decode_queue_max).max().unwrap_or(0),
            });
        }
        o
    }

    fn publish(&self) {
        if let Some(s) = self.session.server.upgrade() {
            if s.is_current(&self.session) {
                s.status(Some(self.status.clone()));
            }
        }
    }

    fn apply_rate_change(&mut self, c: crate::adapt::RateChange) {
        if !self.hidden {
            let kbps = effective_kbps(c.new_kbps, self.geometry.base, self.geometry.cur);
            self.video.set_rate(c.new_fps, kbps);
        }
        if self.telemetry {
            self.session.link.send(T_STREAM_TARGETS, &hello::stream_targets(c.reason, c.new_fps, c.new_kbps, c.revision));
        }
        log(format!(
            "adapt [{}] rev={}: {} fps / {} kbps -> {} fps / {} kbps (net cap {} kbps)",
            reason_name(c.reason),
            c.revision,
            c.old_fps,
            c.old_kbps,
            c.new_fps,
            c.new_kbps,
            c.net_cap_kbps
        ));
        if let Some(t) = &self.tlog {
            t.event("rate_change", telemetry_log::rate_change(&c));
        }
        self.status.fps = c.new_fps;
        self.status.kbps = c.new_kbps;
        self.publish();
    }

    fn tick(&mut self) {
        let s = self.session.clone();
        let token = s.link.token;
        if !s.tcp_video.is_active() {
            if let Some(silent) = s.udp.client_silence_us(token).filter(|t| *t > CLIENT_SILENCE_LIMIT_US) {
                let secs = silent / 1_000_000;
                s.link.fail(format!("nothing from the client for {secs} s"), reason::client_silent(s.host.who(), secs));
                return;
            }
        }
        let v = self.video.take_stats();
        let u = s.udp.take_interval();
        let tv = s.tcp_video.take_interval();
        let (deltas, last_rx) = s.inbox.lock().unwrap().take();
        let now = now_us();
        let host = HostInterval {
            cap_frames: v.captured,
            enc_frames: v.encoded,
            enc_superseded: v.superseded,
            enc_queue: v.enc_queue,
            encode: v.encode,
            send_queue: if tv.active { tv.send_queue } else { u.send_queue },
            send_errors: u.send_errors as u32 + tv.send_errors,
            tcp_active: tv.active,
            tcp_drops: tv.drops,
        };
        for act in self.adapt.tick(&host, &deltas, last_rx, self.hidden, now) {
            match act {
                Action::Pace { old, new } => {
                    s.udp.set_pace_mbps(new as u64);
                    log(format!("pace {old} -> {new} Mbit/s (large-frame loss)"));
                    if let Some(t) = &self.tlog {
                        let sum = |f: fn(&TelemetryDelta) -> u32| deltas.iter().map(f).sum::<u32>();
                        t.event(
                            "pace_change",
                            json!({
                                "old_mbps": old, "new_mbps": new,
                                "pkts_expected": sum(|d| d.pkts_expected), "pkts_missing": sum(|d| d.pkts_missing_orig),
                                "pkts_expected_big": sum(|d| d.pkts_expected_big), "pkts_missing_big": sum(|d| d.pkts_missing_big),
                                "drops_net": sum(|d| d.drops_net),
                            }),
                        );
                    }
                }
                Action::Rate(c) => self.apply_rate_change(c),
                Action::Congest { level, reason } => {
                    self.geometry.congest = level;
                    self.resize_due = true;
                    self.try_resize(reason);
                }
            }
        }
        self.try_resize("window");
        if let Some(t) = &self.tlog {
            t.event("interval", self.interval_json(&v, &u, &tv, &deltas));
        }

        let f = &mut self.five;
        if let Some(n) = v.desktop {
            *f.desktop.get_or_insert(0) += n as u64;
        }
        f.cap += v.captured as u64;
        f.enc += v.encoded as u64;
        f.enc_sum_us += v.encode.sum_us;
        f.enc_max_us = f.enc_max_us.max(v.encode.max_us);
        f.dropped += (v.dropped + v.superseded) as u64;
        f.keys += v.keyframes as u64;
        f.bytes += u.bytes + tv.bytes;
        f.retx += u.retransmits + tv.drops as u64;
        f.errors += u.send_errors + tv.send_errors as u64;
        f.c2t_sum_us += u.cap_to_tx.sum_us + tv.cap_to_tx.sum_us;
        f.c2t_n += u.cap_to_tx.count + tv.cap_to_tx.count;
        if let Some(d) = deltas.last() {
            f.client = true;
            f.e2e_p95 = f.e2e_p95.max(d.raw.e2e_p95_us);
            f.dec_p95 = f.dec_p95.max(d.raw.decode_p95_us);
            f.pres_p95 = f.pres_p95.max(d.raw.present_p95_us);
        }
        self.ticks += 1;
        if self.ticks % 10 == 0 {
            let f = std::mem::take(&mut self.five);
            let c = &self.adapt.ctrl;
            let mut line = format!(
                "{}x{} target {} fps / {} kbps | {}capture {:.0} fps | encode {:.0} fps avg {:.1} max {:.1} ms (drop {}, key {}) | capture→send {:.1} ms | send {:.1} Mbit/s, retx {}, err {} | pace {} Mbit/s",
                self.geometry.cur.0,
                self.geometry.cur.1,
                c.fps(),
                c.kbps(),
                f.desktop.map(|n| format!("desktop {:.0}/s, ", n as f64 / 5.0)).unwrap_or_default(),
                f.cap as f64 / 5.0,
                f.enc as f64 / 5.0,
                f.enc_sum_us as f64 / f.enc.max(1) as f64 / 1000.0,
                f.enc_max_us as f64 / 1000.0,
                f.dropped,
                f.keys,
                f.c2t_sum_us as f64 / f.c2t_n.max(1) as f64 / 1000.0,
                f.bytes as f64 * 8.0 / 5.0 / 1e6,
                f.retx,
                f.errors,
                self.adapt.pace.mbps(),
            );
            if f.client {
                line += &format!(
                    " | viewer p95 e2e {:.1} decode {:.1} present {:.1} ms",
                    f.e2e_p95 as f64 / 1000.0,
                    f.dec_p95 as f64 / 1000.0,
                    f.pres_p95 as f64 / 1000.0
                );
            }
            log(line);
        }
    }
}

pub fn reason_name(r: u8) -> &'static str {
    match r {
        REASON_INIT => "init",
        REASON_ENCODE => "encode",
        REASON_DECODE => "decode",
        REASON_NETWORK => "network",
        REASON_PROBE => "probe",
        REASON_ROLLBACK => "rollback",
        _ => "unknown",
    }
}

/// The viewer's file connection (FILE_HELLO with the current session's token, from its address).
fn files_connect(server: &Server, stream: TcpStream, ip: Ipv4Addr, body: &[u8]) {
    let token = FileLink::hello_token(body);
    let (Some(files), Some(s)) = (
        server.host.files(),
        server.current().filter(|s| {
            Some(s.link.token) == token && s.ip == ip && s.started.load(Relaxed) && !s.stopped.load(Relaxed)
        }),
    ) else {
        log(format!("file connection from {ip} refused: no such session"));
        return FileLink::reject(stream);
    };
    let weak = Arc::downgrade(&s);
    let reveal = files.clone();
    let ev: EventFn = Arc::new(move |e: FileEvent| {
        if let Some(line) = e.log_line() {
            log(line);
        }
        match e {
            FileEvent::Done { dir: Dir::Recv, purpose: Purpose::Save, items, .. } => {
                if let Some(p) = items.first() {
                    reveal.reveal(p);
                }
            }
            // Files the viewer pasted: onto the clipboard, then the paste shortcut.
            FileEvent::Paste(items) => {
                let Some(s) = weak.upgrade() else { return };
                let (cb, inj) = (s.clipboard.lock().unwrap().clone(), s.input.lock().unwrap().clone());
                match cb {
                    Some(cb) => cb.paste_files(
                        items,
                        Box::new(move || {
                            if let Some(i) = inj {
                                i.paste()
                            }
                        }),
                    ),
                    None => log("paste: clipboard sync is off"),
                }
            }
            _ => {}
        }
    });
    let dest_files = files.clone();
    let dest: uulan_core::files::DestFn = Arc::new(move |p| match p {
        Purpose::Save => dest_files.save_dir(),
        _ => dest_files.stage_dir(),
    });
    match FileLink::accept(stream, dest, ev) {
        Ok(link) => {
            log(format!("file connection from {ip}"));
            link.set_shelf(s.shelf.clone());
            link.set_browse(files.browse());
            if let Some(old) = s.files.lock().unwrap().replace(link) {
                old.close();
            }
            s.files_cv.notify_all();
            if s.stopped.load(Relaxed) {
                if let Some(l) = s.files.lock().unwrap().take() {
                    l.close();
                }
            }
        }
        Err(e) => log(format!("file connection from {ip}: {e:#}")),
    }
}

/// The viewer's optional TCP video connection (`VIDEO_HELLO` with the current session's token).
fn video_connect(server: &Server, stream: TcpStream, ip: Ipv4Addr, body: &[u8]) {
    let token = TcpVideo::hello_token(body);
    let Some(s) = server.current().filter(|s| {
        Some(s.link.token) == token && s.ip == ip && s.started.load(Relaxed) && !s.stopped.load(Relaxed)
    }) else {
        log(format!("TCP video connection from {ip} refused: no such session"));
        return TcpVideo::reject(stream);
    };
    let link_ready = Arc::downgrade(&s.link);
    let link_kf = Arc::downgrade(&s.link);
    match TcpVideo::accept(
        stream,
        Box::new(move || {
            log("TCP video channel ready");
            if let Some(l) = link_ready.upgrade() {
                if let Some(tx) = l.ctl.lock().unwrap().as_ref() {
                    let _ = tx.send(Cmd::TcpVideoReady);
                }
                l.request_keyframe();
            }
        }),
        Box::new(move || {
            if let Some(l) = link_kf.upgrade() {
                l.request_keyframe();
            }
        }),
    ) {
        Ok(tv) => {
            log(format!("TCP video connection from {ip}"));
            s.tcp_video.replace(tv);
            if s.stopped.load(Relaxed) {
                s.tcp_video.close();
            }
        }
        Err(e) => log(format!("TCP video connection from {ip}: {e:#}")),
    }
}
