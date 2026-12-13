//! One viewer session on the Windows host: Hello/HelloAck, the capture -> encode pipeline,
//! input, cursor, audio and clipboard. Mirrors Session in host/Sources/UulanMac/Control.swift.

use super::adapt::{self, RateControl};
use super::capture::Capture;
use super::clipboard::{self, Clipboard, Copied};
use super::displays::{self, Display};
use super::encoder::{EncStats, Encoded, Encoder, Output};
use super::input::Injector;
use super::tcp_video::{TcpVideo, TcpVideoSlot};
use super::udp::{Handlers, Udp};
use super::{log, Server};
use crate::files::{Dir, EventFn, FileEvent, FileLink, Purpose, Shelf};
use crate::net::{now_us, read_msg, write_msg};
use crate::proto::*;
use anyhow::Result;
use std::net::{IpAddr, Ipv4Addr, Shutdown, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

const HIDDEN_FPS: u32 = 10;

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

/// State shared by the session's threads.
pub struct Ctl {
    pub stop: AtomicBool,
    hello_sent: AtomicBool,
    tcp: Mutex<TcpStream>,
    keyframe: AtomicBool,
    last_keyframe_us: AtomicU64,
    pub hidden: AtomicBool,
    pub fps: AtomicU32,
    /// Current bitrate target (the rate control's when the viewer sends telemetry).
    pub kbps: AtomicU32,
    /// The viewer's requested bitrate: the rate control's ceiling.
    ceiling_kbps: u32,
    adaptive: bool,
    /// Set when TCP video attaches so the video loop clamps the starting bitrate to 30 Mbps.
    tcp_clamp_pending: AtomicBool,
    viewport: Mutex<Option<(u32, u32)>>,
    viewport_changed: AtomicBool,
    pub cursor_scale: AtomicU32,
    enc_stats: Arc<EncStats>,
    cap_frames: AtomicU64,
    fail: Mutex<Option<String>>,
    /// 熄屏 moved the session to another monitor (the virtual one, or back): the video thread
    /// rebuilds its pipeline on it.
    switch_to: Mutex<Option<Display>>,
}

impl Ctl {
    pub fn send(&self, ty: u8, payload: &[u8]) -> bool {
        let mut s = self.tcp.lock().unwrap();
        write_msg(&mut s, ty, payload).is_ok()
    }

    /// A keyframe for the viewer; at most one forced keyframe per 400 ms (they are large).
    pub fn request_keyframe(&self) {
        let now = now_us();
        let last = self.last_keyframe_us.load(Relaxed);
        if last != 0 && now.saturating_sub(last) < 400_000 {
            return;
        }
        self.last_keyframe_us.store(now, Relaxed);
        self.keyframe.store(true, Relaxed);
    }

    /// Ends the session from a worker thread: the viewer is told why (T_HOST_ERROR, worth a
    /// reconnect), then the control thread sees the socket close.
    fn fail(&self, why: String, for_viewer: String) {
        *self.fail.lock().unwrap() = Some(why);
        if self.hello_sent.load(Relaxed) {
            let mut b = vec![HOST_ERROR_RETRY];
            b.extend_from_slice(for_viewer.as_bytes());
            self.send(T_HOST_ERROR, &b);
        }
        let _ = self.tcp.lock().unwrap().shutdown(Shutdown::Both);
    }
}

pub struct Session {
    pub ctl: Arc<Ctl>,
    token: u32,
    /// The viewer's address: a file connection must come from it too.
    ip: Ipv4Addr,
    files: Mutex<Option<FileLink>>,
    files_cv: Condvar,
    /// Files copied here, for the viewer to paste.
    shelf: Arc<Shelf>,
    file_clip_bidir: bool,
    udp: Arc<Udp>,
    tcp_video: Arc<TcpVideoSlot>,
    input: Mutex<Option<Arc<Injector>>>,
    clipboard: Mutex<Option<Arc<Clipboard>>>,
    privacy: Mutex<Privacy>,
    /// Picture sent by the viewer for this session's privacy screen (T_PRIVACY_IMAGE).
    privacy_image: Mutex<PrivacyImageState>,
    /// Requests for the privacy thread (privacy_request), once there was one.
    privacy_tx: Mutex<Option<std::sync::mpsc::Sender<PrivacyReq>>>,
    /// The monitor picked at Hello, streamed again when 熄屏 ends.
    home: Display,
    /// The virtual monitor 熄屏 streams: the viewer's screen.
    dark_spec: super::vdisplay::Spec,
    /// The virtual monitor this session streams (vdisplay.rs), let go when it stops.
    virtual_display: Mutex<Option<super::vdisplay::Hold>>,
    /// Keeps the monitors and the PC on (power.rs), let go when it stops.
    awake: Mutex<Option<super::power::Awake>>,
    started: AtomicBool,
    stopped: AtomicBool,
}

impl Session {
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
            let (ng, res) = self.files_cv.wait_timeout(g, rem).unwrap();
            g = ng;
            if res.timed_out() {
                return g.as_ref().filter(|l| !l.is_closed()).cloned();
            }
        }
    }

    pub fn needs_release_for(&self, want: super::vdisplay::Spec) -> bool {
        self.privacy.lock().unwrap().dark.is_some()
            || (self.virtual_display.lock().unwrap().is_some() && self.dark_spec != want)
    }

    pub fn stop(&self, reason: &str, bye: u8) {
        if self.stopped.swap(true, Relaxed) {
            return;
        }
        self.ctl.stop.store(true, Relaxed);
        self.files_cv.notify_all();
        self.shelf.clear();
        self.tcp_video.close();
        self.udp.end_session(self.token);
        if let Some(i) = self.input.lock().unwrap().take() {
            i.release_all();
        }
        // The monitors' outputs come back on here if they were off (熄屏).
        let p = std::mem::take(&mut *self.privacy.lock().unwrap());
        if p.overlay.is_some() || p.dark.is_some() {
            log("privacy screen off (session ended)");
        }
        drop(p);
        if let Some(f) = self.files.lock().unwrap().take() {
            f.close();
        }
        if let Some(c) = self.clipboard.lock().unwrap().take() {
            c.stop();
        }
        drop(self.virtual_display.lock().unwrap().take());
        drop(self.awake.lock().unwrap().take());
        let started = self.started.load(Relaxed);
        if bye != 0 && started {
            self.ctl.send(T_BYE, &[bye]);
        }
        let _ = self.ctl.tcp.lock().unwrap().shutdown(Shutdown::Both);
        if started {
            log(format!("session ended ({reason})"));
        }
    }
}

/// A refused HelloAck: the status, then why in words (older viewers read only the status).
fn ack_error(tcp: &mut TcpStream, status: u8, why: &str) {
    let mut b = vec![status];
    b.extend_from_slice(why.as_bytes());
    let _ = write_msg(tcp, T_HELLO_ACK, &b);
}

/// A connection while the host takes none (允许被控 is off, or the app isn't running): read the
/// viewer's Hello, then say why.
pub fn refuse_off(mut stream: TcpStream, why: &str) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    if let Ok((T_HELLO, _)) = read_msg(&mut stream) {
        ack_error(&mut stream, 3, why);
    }
}

pub(super) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

/// Stream size for a requested size: fits the display's aspect ratio, never upscales; 0x0 = native.
fn fit(native: (u32, u32), req: (u32, u32)) -> (u32, u32) {
    let (pw, ph) = (native.0.max(2) as f64, native.1.max(2) as f64);
    let (w, h) = if req.0 > 0 && req.1 > 0 {
        let s = (req.0 as f64 / pw).min(req.1 as f64 / ph).min(1.0);
        ((pw * s) as u32, (ph * s) as u32)
    } else {
        (native.0, native.1)
    };
    (w.max(2) & !1, h.max(2) & !1)
}

/// Shrinks the stream to the viewer's window (same math as the Mac host, so it lands 1:1).
fn window_size(native: (u32, u32), base: (u32, u32), viewport: Option<(u32, u32)>) -> (u32, u32) {
    let (pw, ph) = (native.0.max(2) as f64, native.1.max(2) as f64);
    let mut s = base.0 as f64 / pw;
    if let Some((vw, vh)) = viewport.filter(|v| v.0 > 0 && v.1 > 0) {
        s = s.min(vw as f64 / pw).min(vh as f64 / ph);
    }
    s = s.max(640.0 / pw);
    let w = ((pw * s).floor() as u32) & !1;
    let h = ((w as f64 * ph / pw).floor() as u32) & !1;
    (w.min(base.0), h.min(base.1))
}

/// Hardware H.264 encoders and decoders stop at 4096 pixels a side (HEVC: 8192).
const H264_MAX_SIDE: u32 = 4096;

/// At most about 1920×1080 worth of pixels, same shape (for `fit`): what the CPU path can keep up with.
fn software_cap(size: (u32, u32)) -> (u32, u32) {
    let (area, max) = (size.0 as f64 * size.1 as f64, 1920.0 * 1080.0);
    if area <= max {
        return size;
    }
    let k = (max / area).sqrt();
    ((size.0 as f64 * k) as u32, (size.1 as f64 * k) as u32)
}

/// The controller's bitrate is for the full session size; a smaller stream needs less
/// (sqrt: smaller pictures get more bits per pixel, so text stays crisp).
fn effective_kbps(kbps: u32, base: (u32, u32), cur: (u32, u32)) -> u32 {
    let ratio = (cur.0 as f64 * cur.1 as f64) / (base.0 as f64 * base.1 as f64).max(1.0);
    ((kbps as f64 * ratio.sqrt().clamp(0.5, 1.0)) as u32).max(2_000)
}

pub fn run(server: Arc<Server>, stream: TcpStream) {
    let peer = match stream.peer_addr() {
        Ok(a) => a,
        Err(_) => return,
    };
    let IpAddr::V4(ip) = peer.ip() else { return };
    let _ = stream.set_nodelay(true);
    log(format!("TCP connection from {peer}"));
    let mut rd = match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    };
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
    let mut r = Reader::new(&body);
    let Some(version) = r.u16() else { return ack_error(&mut rd, 3, super::reason::BAD_HELLO) };
    if version != VERSION {
        log(format!("client protocol v{version}, host v{VERSION}: rejected"));
        return ack_error(&mut rd, 2, &super::reason::version_mismatch(version));
    }
    let (Some(req_w), Some(req_h), Some(req_fps), Some(req_kbps), Some(codec), Some(flags), Some(display_id), Some(pw_len)) =
        (r.u16(), r.u16(), r.u16(), r.u32(), r.u8(), r.u8(), r.u32(), r.u16())
    else {
        log("malformed Hello: rejected");
        return ack_error(&mut rd, 3, super::reason::BAD_HELLO);
    };
    let Some(pw) = r.bytes(pw_len as usize) else {
        log("malformed Hello: rejected");
        return ack_error(&mut rd, 3, super::reason::BAD_HELLO);
    };
    // Optional trailer (newer viewers, on an in-place reconnect): the window's video area, so the
    // stream starts at the window's size instead of being re-created at it right after.
    let hello_viewport = match (r.u16(), r.u16()) {
        (Some(w), Some(h)) if w > 0 && h > 0 => Some((w as u32, h as u32)),
        _ => None,
    };
    // Then the screen the viewer shows the session on (pixels, scale in percent).
    let hello_screen = match (r.u16(), r.u16(), r.u16()) {
        (Some(w), Some(h), Some(s)) if w > 0 && h > 0 => Some((w, h, s)),
        _ => None,
    };
    if !server.password_matches(pw) {
        log(format!("wrong password from {ip}"));
        return ack_error(&mut rd, 1, "");
    }
    let fps = (req_fps as u32).clamp(10, server.opts.max_fps);
    let want_spec = super::vdisplay::Spec::new(hello_screen, (req_w as u32, req_h as u32), fps);
    // If the outgoing session has 熄屏 on, or holds a virtual monitor with a different size, end
    // it first so the new session sees the real monitors or can remake the virtual one at its size.
    server.release_before_display_setup(want_spec);

    let kbps = req_kbps.clamp(2_000, server.opts.max_kbps);
    // Desktop Duplication frames have no cursor: the viewer draws it from the shapes we send,
    // unless it asked for the cursor in the video, which capture.rs then draws into the picture.
    let mut granted = flags & (F_CURSOR_IN_VIDEO | F_AUDIO | F_CLIPBOARD | F_TELEMETRY);
    let cursor_in_video = granted & F_CURSOR_IN_VIDEO != 0;
    if granted & F_CLIPBOARD != 0 {
        granted |= flags & F_FILE_CLIP;
        if granted & F_FILE_CLIP != 0 {
            granted |= flags & F_FILE_CLIP_BIDIR;
        }
    }
    granted |= flags & F_FILE_BROWSE;
    let want_444 = (flags & F_CHROMA_444 != 0) && codec == 1;
    let file_clip_bidir = granted & F_FILE_CLIP_BIDIR != 0;
    let telemetry = granted & F_TELEMETRY != 0;
    // Monitors that idle turned off come back on, and stay on while the session runs (power.rs):
    // one in deep standby may have dropped off the desktop, leaving nothing to capture.
    let awake = super::power::Awake::hold();
    super::power::wake_monitors();
    let mut all = displays::all();
    if all.iter().all(|d| d.virt) {
        match super::power::wait_for_monitor(|| displays::all().iter().any(|d| !d.virt)) {
            Some(t) => {
                log(format!("a monitor came on {} ms after waking", t.as_millis()));
                all = displays::all();
            }
            None => log("no monitor came on after waking"),
        }
    }
    // No monitor of its own (off and dropped off, or unplugged): a virtual one the size of the
    // viewer's screen (vdisplay.rs).
    let mut virtual_display = None;
    if all.iter().all(|d| d.virt) || super::vdisplay::forced() {
        match super::vdisplay::acquire(want_spec) {
            Ok(h) => {
                virtual_display = Some(h);
                all = displays::all();
            }
            Err(e) => log(format!("no monitor, and no virtual one: {e:#}")),
        }
    }
    let chosen = match &virtual_display {
        Some(_) => all.iter().find(|d| d.virt).cloned(),
        None => None,
    }
    .or_else(|| displays::choose(&all, display_id));
    let Some(display) = chosen else {
        log("no display to capture");
        return ack_error(&mut rd, 3, super::reason::NO_DISPLAY);
    };

    let token = {
        use std::hash::{BuildHasher, Hasher};
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u64(now_us());
        (h.finish() as u32).max(1)
    };
    let ctl = Arc::new(Ctl {
        stop: AtomicBool::new(false),
        hello_sent: AtomicBool::new(false),
        tcp: Mutex::new(stream),
        keyframe: AtomicBool::new(false),
        last_keyframe_us: AtomicU64::new(0),
        hidden: AtomicBool::new(false),
        fps: AtomicU32::new(fps),
        // With telemetry, start moderate and ramp up while the link stays clean (a 4K keyframe
        // at 400 Mbit/s floods a Wi-Fi link before the first report could cut it).
        kbps: AtomicU32::new(if telemetry { kbps.min(adapt::START_KBPS) } else { kbps }),
        ceiling_kbps: kbps,
        adaptive: telemetry,
        tcp_clamp_pending: AtomicBool::new(false),
        viewport: Mutex::new(hello_viewport),
        viewport_changed: AtomicBool::new(false),
        cursor_scale: AtomicU32::new(1f32.to_bits()),
        enc_stats: Arc::new(EncStats::default()),
        cap_frames: AtomicU64::new(0),
        fail: Mutex::new(None),
        switch_to: Mutex::new(None),
    });
    let tcp_video = Arc::new(TcpVideoSlot::default());
    let session = Arc::new(Session {
        ctl: ctl.clone(),
        token,
        ip,
        files: Mutex::new(None),
        files_cv: Condvar::new(),
        shelf: Arc::new(Shelf::default()),
        file_clip_bidir,
        udp: server.udp.clone(),
        tcp_video: tcp_video.clone(),
        input: Mutex::new(None),
        clipboard: Mutex::new(None),
        privacy: Mutex::new(Privacy::default()),
        privacy_image: Mutex::new(PrivacyImageState::default()),
        privacy_tx: Mutex::new(None),
        home: display.clone(),
        dark_spec: want_spec,
        virtual_display: Mutex::new(virtual_display),
        awake: Mutex::new(awake),
        started: AtomicBool::new(false),
        stopped: AtomicBool::new(false),
    });
    server.activate(&session);

    let inj = Arc::new(Injector::new(
        display.rect,
        Box::new({
            let ctl = ctl.clone();
            move |app: Option<&str>| {
                let mut b = vec![app.is_some() as u8];
                b.extend_from_slice(app.unwrap_or("").as_bytes());
                ctl.send(T_INPUT_BLOCKED, &b);
            }
        }),
    ));
    *session.input.lock().unwrap() = Some(inj.clone());
    {
        let (i1, i2, c) = (inj.clone(), inj.clone(), ctl.clone());
        server.udp.begin_session(
            token,
            ip,
            telemetry,
            Handlers {
                mouse_move: Box::new(move |x, y| i1.mouse_move(x, y)),
                mouse_rel: Box::new(move |dx, dy| i2.mouse_rel(dx, dy)),
                ready: Box::new(move || c.request_keyframe()),
            },
        );
    }

    let (tx, rx) = sync_channel(1);
    {
        let (ctl, udp, tcp_video, display) = (ctl.clone(), server.udp.clone(), tcp_video.clone(), display.clone());
        let req = (req_w as u32, req_h as u32);
        let _ = std::thread::Builder::new()
            .name("host-video".into())
            .spawn(move || video_main(ctl, udp, tcp_video, display, req, codec == 1, want_444, cursor_in_video, token, tx));
    }
    let init = rx.recv().unwrap_or_else(|_| Err(super::reason::err(super::reason::VIDEO_THREAD_DIED)));
    let init = match init {
        Ok(i) => i,
        Err(e) => {
            log(format!("failed to start: {e:#}"));
            // 4: the viewer says how to fix it (install the system service).
            if e.is::<super::capture::SecureDesktop>() {
                ack_error(&mut rd, 4, "");
            } else {
                ack_error(&mut rd, 3, &super::reason::for_viewer(&e, "开始推流时"));
            }
            session.stop("start failed", 0);
            server.finished(&session);
            return;
        }
    };
    if init.chroma_444 {
        granted |= F_CHROMA_444;
    }

    let mut w = Writer::with_capacity(256);
    w.u8(0)
        .u32(token)
        .u16(server.udp.port)
        .u16(init.size.0 as u16)
        .u16(init.size.1 as u16)
        .u16(fps as u16)
        .u32(kbps)
        .u8(init.hevc as u8)
        .u8(granted)
        .u32(display.id);
    write_displays(&mut w, &displays::infos(&all));
    w.str8(&server.name).u8(OS_WINDOWS);
    ctl.send(T_HELLO_ACK, &w.0);
    if telemetry {
        let mut t = Writer::with_capacity(12);
        t.u8(STREAM_TARGETS_SCHEMA).u8(0).u16(fps as u16).u32(ctl.kbps.load(Relaxed)).u32(1);
        ctl.send(T_STREAM_TARGETS, &t.0);
    }
    ctl.hello_sent.store(true, Relaxed);
    session.started.store(true, Relaxed);
    log(format!(
        "session started for {ip}: {} {}x{}@{fps} {kbps} kbps {} c444={} via {} on {} audio={} clipboard={} file_clip={} bidir={} cursor_in_video={cursor_in_video}",
        display.name,
        init.size.0,
        init.size.1,
        if init.hevc { "HEVC" } else { "H.264" },
        init.chroma_444,
        init.encoder,
        init.adapter,
        granted & F_AUDIO != 0,
        granted & F_CLIPBOARD != 0,
        granted & F_FILE_CLIP != 0,
        file_clip_bidir
    ));
    server.status(Some(format!("{ip} · {}×{} · {}", init.size.0, init.size.1, display.name)));

    if !cursor_in_video {
        let c = ctl.clone();
        let _ = std::thread::Builder::new().name("host-cursor".into()).spawn(move || {
            super::cursor::run(&c.stop, &c.cursor_scale, |t, p| {
                c.send(t, &p);
            })
        });
    }
    if granted & F_AUDIO != 0 {
        let (c, udp) = (ctl.clone(), server.udp.clone());
        let _ = std::thread::Builder::new().name("host-audio".into()).spawn(move || {
            super::audio::run(&c.stop, |pcm, us| udp.send_audio(pcm, 2, 48_000, us, token))
        });
    }
    if granted & F_CLIPBOARD != 0 {
        let (c, shelf) = (ctl.clone(), session.shelf.clone());
        let cb = clipboard::start(granted & F_FILE_CLIP != 0, move |copied| match copied {
            Copied::Text(text) => {
                let mut w = Writer::with_capacity(text.len() + 1);
                w.u8(CLIP_TEXT).bytes(text.as_bytes());
                c.send(T_CLIPBOARD, &w.0);
            }
            Copied::Files(paths) => {
                let clip = {
                    // Counted as the user who copied them (the files are sent that way too).
                    let _user = super::as_user();
                    shelf.offer(paths)
                };
                log(format!("copied here: {} ({:?} files, {:?} bytes), clip {}", clip.label(), clip.files, clip.total, clip.id));
                c.send(T_CLIPBOARD, &clip.encode());
            }
            Copied::Image(png) => match shelf.offer_image(&png) {
                Some(clip) => {
                    log(format!("copied here: a picture ({} bytes), clip {}", png.len(), clip.id));
                    c.send(T_CLIPBOARD, &clip.encode());
                }
                None => {
                    c.send(T_CLIPBOARD, &crate::files::ClipFiles::empty().encode());
                }
            },
            Copied::ClearFiles => {
                c.send(T_CLIPBOARD, &crate::files::ClipFiles::empty().encode());
            }
        });
        *session.clipboard.lock().unwrap() = Some(cb);
    }

    while let Ok((ty, body)) = read_msg(&mut rd) {
        dispatch(&session, &inj, ty, &body);
    }
    let reason = ctl.fail.lock().unwrap().take().unwrap_or_else(|| "connection closed".into());
    session.stop(&reason, 0);
    server.finished(&session);
}

/// The viewer's optional TCP video connection (VIDEO_HELLO with the current session's token).
fn video_connect(server: &Server, stream: TcpStream, ip: Ipv4Addr, body: &[u8]) {
    let token = TcpVideo::hello_token(body);
    let cur = server.current.lock().unwrap().clone();
    let Some(s) = cur.filter(|s| Some(s.token) == token && s.ip == ip && s.started.load(Relaxed) && !s.stopped.load(Relaxed))
    else {
        log(format!("TCP video connection from {ip} refused: no such session"));
        return TcpVideo::reject(stream);
    };
    let ctl_ready = s.ctl.clone();
    let ctl_kf = s.ctl.clone();
    match TcpVideo::accept(
        stream,
        Box::new(move || {
            log("TCP video channel ready");
            ctl_ready.tcp_clamp_pending.store(true, Relaxed);
            ctl_ready.request_keyframe();
        }),
        Box::new(move || ctl_kf.request_keyframe()),
    ) {
        Ok(tv) => {
            log(format!("TCP video connection from {ip}"));
            s.tcp_video.attach(tv);
            if s.stopped.load(Relaxed) {
                s.tcp_video.close();
            }
        }
        Err(e) => log(format!("TCP video connection from {ip}: {e:#}")),
    }
}

/// The viewer's file connection (FILE_HELLO with the current session's token, from its address).
fn files_connect(server: &Server, stream: TcpStream, ip: Ipv4Addr, body: &[u8]) {
    let token = FileLink::hello_token(body);
    let cur = server.current.lock().unwrap().clone();
    let Some(s) = cur.filter(|s| Some(s.token) == token && s.ip == ip && s.started.load(Relaxed) && !s.stopped.load(Relaxed))
    else {
        log(format!("file connection from {ip} refused: no such session"));
        return FileLink::reject(stream);
    };
    let weak = Arc::downgrade(&s);
    let ev: EventFn = Arc::new(move |e: FileEvent| {
        if let Some(line) = e.log_line() {
            log(line);
        }
        match e {
            FileEvent::Done { dir: Dir::Recv, purpose: Purpose::Save, items, .. } => {
                if let Some(p) = items.first() {
                    super::reveal(p);
                }
            }
            // Files the viewer pasted: onto the clipboard, then Ctrl+V where the focus is.
            FileEvent::Paste(items) => {
                let Some(s) = weak.upgrade() else { return };
                let (cb, inj) = (s.clipboard.lock().unwrap().clone(), s.input.lock().unwrap().clone());
                match (cb, inj) {
                    (Some(cb), Some(inj)) => cb.paste_files(items, Box::new(move || inj.paste())),
                    _ => log("paste: clipboard sync is off"),
                }
            }
            _ => {}
        }
    });
    let dest: crate::files::DestFn = Arc::new(|p| match p {
        Purpose::Save => super::user_save_dir(),
        _ => super::user_stage(),
    });
    match FileLink::accept(stream, dest, ev) {
        Ok(link) => {
            log(format!("file connection from {ip}"));
            link.set_shelf(s.shelf.clone());
            link.set_browse(super::browse());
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

fn dispatch(s: &Arc<Session>, inj: &Injector, ty: u8, body: &[u8]) {
    let mut r = Reader::new(body);
    match ty {
        T_KEY => {
            if let (Some(sc), Some(f)) = (r.u16(), r.u8()) {
                inj.key(sc, f & 1 != 0);
            }
        }
        T_MOUSE_BUTTON => {
            if let (Some(b), Some(f), Some(x), Some(y)) = (r.u8(), r.u8(), r.u16(), r.u16()) {
                inj.button(b, f & 1 != 0, x, y, f & 2 != 0);
            }
        }
        T_SCROLL => {
            if let (Some(dx), Some(dy)) = (r.u16(), r.u16()) {
                inj.scroll(dx as i16, dy as i16);
            }
        }
        T_REQUEST_KEYFRAME => s.ctl.request_keyframe(),
        T_SMALL_PACKETS => {
            let on = r.u8() == Some(1);
            log(format!("viewer asked for {} video packets", if on { "small" } else { "full-size" }));
            s.udp.set_small_packets(s.token, on);
            s.ctl.request_keyframe();
        }
        T_VIEWPORT => {
            if let (Some(w), Some(h)) = (r.u16(), r.u16()) {
                *s.ctl.viewport.lock().unwrap() = Some((w as u32, h as u32));
                s.ctl.viewport_changed.store(true, Relaxed);
            }
        }
        T_VISIBILITY => {
            if let Some(v) = r.u8() {
                s.ctl.hidden.store(v == 0, Relaxed);
            }
        }
        T_RELEASE_ALL => inj.release_all(),
        T_FILE_PULL => {
            // Off this thread: it injects input, and the clipboard may be busy for a moment. The
            // viewer asks as soon as its file connection is answered, which can be just before
            // `files_connect` has put it in place: the request was dropped then, without a word.
            let weak = Arc::downgrade(s);
            let _ = std::thread::Builder::new().name("host-file-pull".into()).spawn(move || {
                let Some(link) = weak.upgrade().and_then(|s| s.wait_file_link(Duration::from_secs(5))) else {
                    return log("file pull without a file connection");
                };
                match super::copied_files() {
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
                (Some(w), Some(h), Some(scale)) if w > 0 && h > 0 => {
                    Some(super::vdisplay::Spec::new(Some((w, h, scale)), (0, 0), s.dark_spec.hz))
                }
                _ => None,
            };
            privacy_request(s, (mode, screen));
        }
        T_PRIVACY_IMAGE => privacy_image_chunk(s, &mut r),
        T_CLIPBOARD => match r.u8() {
            Some(CLIP_TEXT) => {
                if let (Ok(text), Some(cb)) = (String::from_utf8(r.rest().to_vec()), s.clipboard.lock().unwrap().clone()) {
                    cb.apply(text);
                }
            }
            Some(CLIP_FILES) if s.file_clip_bidir => {
                if let (Some(clip), Some(cb)) = (crate::files::ClipFiles::decode(r.rest()), s.clipboard.lock().unwrap().clone()) {
                    if clip.tops.is_empty() {
                        cb.withdraw_files();
                    } else {
                        let weak = Arc::downgrade(s);
                        let link = crate::win::clipfiles::ClipLink::Dynamic(Arc::new(move |timeout| {
                            weak.upgrade().and_then(|s| s.wait_file_link(timeout))
                        }));
                        cb.offer_files(clip, link);
                    }
                }
            }
            Some(f @ CLIP_IMAGE) if s.file_clip_bidir => {
                let Some(clip) = crate::files::ClipFiles::decode_msg(&[&[f][..], r.rest()].concat()) else { return };
                let Some(cb) = s.clipboard.lock().unwrap().clone() else { return };
                let gen = cb.begin_image();
                let weak = Arc::downgrade(s);
                let _ = std::thread::Builder::new().name("host-clip-image".into()).spawn(move || {
                    let png = weak
                        .upgrade()
                        .and_then(|s| s.wait_file_link(std::time::Duration::from_secs(5)))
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
        },
        _ => {}
    }
}

/// The privacy screen of a session (T_PRIVACY): the windows over the monitors, and their
/// outputs turned off (熄屏).
#[derive(Default)]
struct Privacy {
    overlay: Option<super::privacy::Overlay>,
    dark: Option<super::display_off::Dark>,
    /// The virtual monitor `dark` asked for.
    dark_spec: Option<super::vdisplay::Spec>,
}

/// A privacy mode, with the virtual monitor for 熄屏 if the viewer chose one (超级屏).
type PrivacyReq = (u8, Option<super::vdisplay::Spec>);

/// privacy_request: Ctrl+Alt+P typed at this PC (the viewer is told PRIVACY_OFF_AT_HOST).
const PRIVACY_REQ_OFF_AT_HOST: u8 = 0x80;

/// A privacy mode asked for (PRIVACY_MODE_*, or PRIVACY_REQ_OFF_AT_HOST), done on a thread of the
/// session's own: 熄屏 takes seconds, and the viewer's input must not wait for it. Done in order,
/// the newest only when several are waiting; each answered with the state it left.
fn privacy_request(s: &Arc<Session>, req: PrivacyReq) {
    let mut tx = s.privacy_tx.lock().unwrap();
    if tx.is_none() {
        let (t, rx) = std::sync::mpsc::channel::<PrivacyReq>();
        let weak = Arc::downgrade(s);
        let spawned = std::thread::Builder::new().name("host-privacy-ctl".into()).spawn(move || {
            while let Ok(mut req) = rx.recv() {
                while let Ok(r) = rx.try_recv() {
                    req = r;
                }
                let Some(s) = weak.upgrade() else { break };
                if let Some(state) = privacy_apply(&s, req) {
                    s.ctl.send(T_PRIVACY, &[state]);
                }
            }
        });
        if let Err(e) = spawned {
            return log(format!("privacy screen: no thread: {e}"));
        }
        *tx = Some(t);
    }
    if let Some(t) = tx.as_ref() {
        let _ = t.send(req);
    }
}

#[derive(Default)]
struct PrivacyImageState {
    rx: Option<(usize, Vec<u8>)>,
    image: Option<Vec<u8>>,
}

/// Reassembles a T_PRIVACY_IMAGE chunk from the viewer and live-updates the overlay if shown.
fn privacy_image_chunk(s: &Session, r: &mut Reader) {
    let (Some(total), Some(offset)) = (r.u32(), r.u32()) else { return };
    let chunk = r.rest();
    let updated: Option<Option<Vec<u8>>> = {
        let mut st = s.privacy_image.lock().unwrap();
        if total == 0 {
            st.rx = None;
            st.image = None;
            Some(None)
        } else if total as u64 > crate::config::PRIVACY_IMAGE_MAX || offset as usize + chunk.len() > total as usize {
            st.rx = None;
            None
        } else {
            if offset == 0 {
                st.rx = Some((total as usize, Vec::with_capacity((total as usize).min(4 << 20))));
            }
            if let Some((want, buf)) = st.rx.as_mut() {
                if *want == total as usize && buf.len() == offset as usize {
                    buf.extend_from_slice(chunk);
                    if buf.len() == *want {
                        let done = st.rx.take().unwrap().1;
                        if crate::config::picture_kind(&done).is_some() {
                            st.image = Some(done.clone());
                            Some(Some(done))
                        } else {
                            log("privacy screen: viewer sent an unsupported image format, ignoring");
                            None
                        }
                    } else {
                        None
                    }
                } else {
                    st.rx = None;
                    None
                }
            } else {
                None
            }
        }
    };
    if let Some(img) = updated {
        if let Some(o) = s.privacy.lock().unwrap().overlay.as_ref() {
            o.set_image(img);
        }
    }
}

/// Puts the privacy screen in the state `req` asks for. The state to tell the viewer (None: the
/// session has ended).
fn privacy_apply(s: &Arc<Session>, (req, screen): PrivacyReq) -> Option<u8> {
    let image = s.privacy_image.lock().unwrap().image.clone();
    let mut p = s.privacy.lock().unwrap();
    if s.stopped.load(Relaxed) {
        return None;
    }
    let mut was_dark = false;
    let spec = screen.unwrap_or(s.dark_spec);
    // Another size: the real monitors come back in between (there must always be one).
    if req != PRIVACY_MODE_DISPLAYS_OFF || p.dark_spec.is_some_and(|d| d != spec) {
        was_dark = end_dark(s, &mut p);
    }
    if req != PRIVACY_MODE_COVER && req != PRIVACY_MODE_DISPLAYS_OFF {
        let here = req == PRIVACY_REQ_OFF_AT_HOST;
        if p.overlay.take().is_some() || was_dark {
            log(if here { "privacy screen off (Ctrl+Alt+P typed here)" } else { "privacy screen off" });
        }
        return Some(if here { PRIVACY_OFF_AT_HOST } else { PRIVACY_OFF });
    }
    if p.overlay.is_none() {
        let weak = Arc::downgrade(s);
        let opts = super::privacy::Options {
            image,
            on_hotkey: Box::new(move || {
                if let Some(s) = weak.upgrade() {
                    privacy_request(&s, (PRIVACY_REQ_OFF_AT_HOST, None));
                }
            }),
        };
        match super::privacy::Overlay::start(opts) {
            Ok(o) => {
                log(format!("privacy screen on ({})", o.how()));
                p.overlay = Some(o);
            }
            Err(e) => {
                log(format!("privacy screen unavailable: {e:#}"));
                // Don't turn displays off without the overlay (its thread holds the Ctrl+Alt+P hook).
                return Some(PRIVACY_UNSUPPORTED);
            }
        }
    }
    if req == PRIVACY_MODE_COVER || p.dark.is_some() {
        return Some(if p.dark.is_some() { PRIVACY_DISPLAYS_OFF } else { PRIVACY_ON });
    }
    match super::display_off::Dark::start(spec) {
        Ok((d, virt)) => {
            if s.stopped.load(Relaxed) {
                drop(d);
                return None;
            }
            p.dark = Some(d);
            p.dark_spec = Some(spec);
            switch_display(s, virt);
            Some(PRIVACY_DISPLAYS_OFF)
        }
        Err(e) => {
            // Black windows instead (the viewer says it fell back).
            log(format!("displays off unavailable: {e:#}"));
            Some(PRIVACY_ON)
        }
    }
}

/// 熄屏 off: the real monitors back, and the session on the one it started on.
fn end_dark(s: &Session, p: &mut Privacy) -> bool {
    p.dark_spec = None;
    if let Some(d) = p.dark.take() {
        if let Some(back) = d.end(&s.home) {
            switch_display(s, back);
        }
        return true;
    }
    false
}

/// The session goes on with monitor `d`: input lands on it, the video thread captures it.
fn switch_display(s: &Session, d: Display) {
    if let Some(i) = s.input.lock().unwrap().as_ref() {
        i.set_rect(d.rect);
    }
    *s.ctl.switch_to.lock().unwrap() = Some(d);
}

struct VideoInit {
    size: (u32, u32),
    hevc: bool,
    chroma_444: bool,
    encoder: String,
    adapter: String,
}

fn raise_priority() {
    unsafe {
        use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST};
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }
}

#[allow(clippy::too_many_arguments)]
fn video_main(
    ctl: Arc<Ctl>,
    udp: Arc<Udp>,
    tcp_video: Arc<TcpVideoSlot>,
    display: Display,
    req: (u32, u32),
    hevc: bool,
    want_444: bool,
    cursor_in_video: bool,
    token: u32,
    init_tx: SyncSender<Result<VideoInit>>,
) {
    // Declared first, so it is released last: after the encoder and the capture below.
    let (_gate, waited) = PipelineGate::acquire(Duration::from_secs(3));
    let _com = crate::win::ComGuard::init();
    let _mf = match crate::win::MfGuard::startup() {
        Ok(m) => m,
        Err(e) => {
            let _ = init_tx.send(Err(e.context(super::reason::ForViewer(super::reason::NO_MEDIA_FEATURES.into()))));
            return;
        }
    };
    if ctl.stop.load(Relaxed) {
        let _ = init_tx.send(Err(super::reason::err(super::reason::REPLACED_WHILE_STARTING)));
        return;
    }
    raise_priority();
    let next_id = Arc::new(AtomicU32::new(1));
    let out: Output = {
        let udp = udp.clone();
        let tcp_video = tcp_video.clone();
        Arc::new(move |e: Encoded| {
            if let Some(tv) = tcp_video.get() {
                tv.send_frame(e.data, e.key, e.capture_us, e.id);
            } else {
                udp.send_frame(e.data, e.key, e.capture_us, e.id, token);
            }
        })
    };
    // The capture, the encoder, the session and stream sizes, and how long each took to open.
    type Pipeline = (Capture, Encoder, (u32, u32), (u32, u32), [u128; 2]);
    let setup = |display: &Display| -> Result<Pipeline> {
        let t0 = Instant::now();
        let mut cap = Capture::new(display)?;
        cap.cursor_in_video = cursor_in_video;
        let t1 = Instant::now();
        let mut software = cap.software;
        loop {
            let mut base = fit(cap.native, req);
            if !hevc && base.0.max(base.1) > H264_MAX_SIDE {
                // An ultrawide (超级屏 may become one in mid-session, with the codec settled).
                base = fit(cap.native, (base.0.min(H264_MAX_SIDE), base.1.min(H264_MAX_SIDE)));
            }
            if software {
                // The CPU converts and encodes every picture: keep it to about 1080p.
                base = fit(cap.native, software_cap(base));
            }
            // The viewer's window if it told us in Hello, else the full session size.
            let vp = *ctl.viewport.lock().unwrap();
            let size = if vp.is_some() { window_size(cap.native, base, vp) } else { base };
            let (fps, kbps) = (ctl.fps.load(Relaxed), ctl.kbps.load(Relaxed));
            let mut want_444 = hevc && want_444;
            if want_444 && !cap.can_output(windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_AYUV, size) {
                log("4:4:4: the GPU can't convert the desktop to AYUV, streaming 4:2:0");
                want_444 = false;
            }
            let enc = Encoder::new(
                &cap.device,
                cap.vendor,
                size.0,
                size.1,
                fps,
                effective_kbps(kbps, base, size),
                hevc,
                want_444,
                software,
                next_id.clone(),
                out.clone(),
                ctl.enc_stats.clone(),
            )?;
            // No hardware encoder opened and the CPU took over: at about 1080p, not the full size.
            if enc.software && !software && fit(cap.native, software_cap(base)) != base {
                drop(enc);
                software = true;
                continue;
            }
            return Ok((cap, enc, base, size, [(t1 - t0).as_millis(), t1.elapsed().as_millis()]));
        }
    };
    let (cap, enc, mut base, mut cur, ms) = match setup(&display) {
        Ok(x) => x,
        Err(e) => {
            let _ = init_tx.send(Err(e));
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
    let _ = init_tx.send(Ok(VideoInit {
        size: cur,
        hevc: enc.hevc,
        chroma_444: enc.chroma_444,
        encoder: enc.name.clone(),
        adapter: cap.adapter.clone(),
    }));
    ctl.cursor_scale.store((cur.0 as f32 / cap.native.0.max(1) as f32).to_bits(), Relaxed);
    let mut cap = Some(cap);
    let mut enc = Some(enc);
    let mut current = (display.device.clone(), display.virt);
    loop {
        let c = cap.as_mut().unwrap();
        let mut to = match video_loop(&ctl, &udp, &tcp_video, c, &mut enc, base, &mut cur, &next_id, &out, token) {
            Ok(None) => break,
            Ok(Some(d)) => d,
            Err(e) => {
                log(format!("video pipeline stopped: {e:#}"));
                ctl.fail(format!("video pipeline: {e:#}"), super::reason::for_viewer(&e, "推流中途"));
                break;
            }
        };
        // The same monitor (same GDI name, virtual flag and size): capture picks it up again.
        if to.device == current.0 && to.virt == current.1 && (to.width(), to.height()) == c.native {
            continue;
        }
        current = (to.device.clone(), to.virt);
        // 熄屏 moved the session to another monitor: close the old pipeline first, then open one
        // for the new monitor, frame ids going on. Right after a display topology change, Desktop
        // Duplication can briefly return E_ACCESSDENIED while DWM finishes switching modes: retry.
        let prev_444 = enc.as_ref().is_some_and(|e| e.chroma_444);
        enc = None;
        cap = None;
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut tries = 0u32;
        let switched = loop {
            tries += 1;
            match setup(&to) {
                Ok(x) => break Ok(x),
                Err(e) if !ctl.stop.load(Relaxed) && Instant::now() < deadline => {
                    if tries == 1 {
                        log(format!("video pipeline for {} waiting for display ({e:#})", to.name));
                    }
                    std::thread::sleep(Duration::from_millis(250));
                    if let Some(newer) = ctl.switch_to.lock().unwrap().take() {
                        to = newer;
                        current = (to.device.clone(), to.virt);
                    }
                }
                Err(e) => break Err(e),
            }
        };
        if ctl.stop.load(Relaxed) {
            break;
        }
        match switched {
            Ok((c, e, b, s, _)) => {
                ctl.cursor_scale.store((s.0 as f32 / c.native.0.max(1) as f32).to_bits(), Relaxed);
                let new_444 = e.chroma_444;
                cap = Some(c);
                enc = Some(e);
                (base, cur) = (b, s);
                let mut w = Writer::with_capacity(8);
                w.u16(cur.0 as u16).u16(cur.1 as u16).u32(next_id.load(Relaxed));
                ctl.send(T_STREAM_SIZE, &w.0);
                if new_444 != prev_444 {
                    ctl.send(T_CHROMA, &[new_444 as u8]);
                }
                ctl.request_keyframe();
                log(format!("streaming {} now, {}x{}", to.name, cur.0, cur.1));
            }
            Err(e) => {
                log(format!("video pipeline for {} failed: {e:#}", to.name));
                ctl.fail(format!("video pipeline: {e:#}"), super::reason::for_viewer(&e, "切换显示器时"));
                break;
            }
        }
    }
    let t = Instant::now();
    drop(enc);
    drop(cap);
    if t.elapsed() > Duration::from_millis(100) {
        log(format!("video pipeline closed in {} ms", t.elapsed().as_millis()));
    }
}

#[allow(clippy::too_many_arguments)]
fn video_loop(
    ctl: &Ctl,
    udp: &Udp,
    tcp_video: &TcpVideoSlot,
    cap: &mut Capture,
    enc_slot: &mut Option<Encoder>,
    base: (u32, u32),
    cur: &mut (u32, u32),
    next_id: &Arc<AtomicU32>,
    out: &Output,
    token: u32,
) -> Result<Option<Display>> {
    let mut rate = ctl.adaptive.then(|| RateControl::new(ctl.ceiling_kbps, ctl.kbps.load(Relaxed), Instant::now()));
    let mut targets_rev = 1u32;
    let mut pending: Option<u64> = None;
    let mut next_due = Instant::now();
    let mut last_resize: Option<Instant> = None;
    let mut was_hidden = false;
    let mut last_log = Instant::now();
    let mut prev = [0u64; 10];
    let mut cold_snapshot_tried = false;
    let mut secure_desktop = false;
    while !ctl.stop.load(Relaxed) {
        if let Some(d) = ctl.switch_to.lock().unwrap().take() {
            return Ok(Some(d));
        }
        let (hevc, chroma_444, software) =
            enc_slot.as_ref().map_or((false, false, cap.software), |e| (e.hevc, e.chroma_444, e.software || cap.software));
        // Window-sized stream: re-create the encoder at the new size, continuing the frame ids.
        if ctl.viewport_changed.load(Relaxed) && last_resize.map_or(true, |t| t.elapsed() >= Duration::from_secs(1)) {
            ctl.viewport_changed.store(false, Relaxed);
            let vp = *ctl.viewport.lock().unwrap();
            let want = window_size(cap.native, base, vp);
            let tiny = want != base && want.0.abs_diff(cur.0) < (cur.0 / 20).max(32);
            if want != *cur && !tiny {
                *enc_slot = None; // drained and shut down: no more ids from the old size
                let first = next_id.load(Relaxed);
                let fps = if ctl.hidden.load(Relaxed) { HIDDEN_FPS } else { ctl.fps.load(Relaxed) };
                let kbps = effective_kbps(ctl.kbps.load(Relaxed), base, want);
                let want_444 = chroma_444 && cap.can_output(windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_AYUV, want);
                if chroma_444 && !want_444 {
                    log("4:4:4: the GPU can't convert the desktop to AYUV at this size, switching to 4:2:0");
                }
                let e = Encoder::new(
                    &cap.device,
                    cap.vendor,
                    want.0,
                    want.1,
                    fps,
                    kbps,
                    hevc,
                    want_444,
                    software,
                    next_id.clone(),
                    out.clone(),
                    ctl.enc_stats.clone(),
                )?;
                let mut w = Writer::with_capacity(8);
                w.u16(want.0 as u16).u16(want.1 as u16).u32(first);
                ctl.send(T_STREAM_SIZE, &w.0);
                if chroma_444 && !e.chroma_444 {
                    ctl.send(T_CHROMA, &[0]);
                }
                log(format!("stream {}x{} -> {}x{} (window {:?})", cur.0, cur.1, want.0, want.1, vp));
                *cur = want;
                *enc_slot = Some(e);
                was_hidden = false;
                ctl.cursor_scale.store((cur.0 as f32 / cap.native.0.max(1) as f32).to_bits(), Relaxed);
                last_resize = Some(Instant::now());
                if cap.has_image() {
                    pending = Some(now_us());
                }
            }
        }
        let enc = enc_slot.as_ref().unwrap();
        // Minimized viewer: nobody is looking, so a low frame rate.
        let hidden = ctl.hidden.load(Relaxed);
        let fps = if hidden { HIDDEN_FPS } else { ctl.fps.load(Relaxed).max(1) };
        if hidden != was_hidden {
            let kbps = effective_kbps(ctl.kbps.load(Relaxed), base, *cur);
            enc.set_rate(fps, if hidden { (kbps * HIDDEN_FPS / ctl.fps.load(Relaxed).max(1)).max(2_000) } else { kbps });
            log(if hidden { "viewer minimized: 10 fps" } else { "viewer restored" });
            was_hidden = hidden;
        }
        if ctl.tcp_clamp_pending.swap(false, Relaxed) {
            let now = Instant::now();
            let clamped = if let Some(rc) = rate.as_mut() {
                rc.clamp_for_tcp(TCP_VIDEO_START_KBPS, now)
            } else {
                let cur_kbps = ctl.kbps.load(Relaxed);
                (cur_kbps > TCP_VIDEO_START_KBPS).then_some(TCP_VIDEO_START_KBPS)
            };
            if let Some(kbps) = clamped {
                let old = ctl.kbps.swap(kbps, Relaxed);
                if !hidden {
                    enc.set_rate(fps, effective_kbps(kbps, base, *cur));
                }
                log(format!("TCP video start cap: bitrate {} -> {} Mbit/s", old / 1000, kbps / 1000));
                targets_rev += 1;
                let mut t = Writer::with_capacity(12);
                t.u8(STREAM_TARGETS_SCHEMA).u8(3).u16(ctl.fps.load(Relaxed) as u16).u32(kbps).u32(targets_rev);
                ctl.send(T_STREAM_TARGETS, &t.0);
            }
        }
        if let Some(rc) = rate.as_mut() {
            let reports = udp.take_telemetry(token);
            for (idx, rep) in reports.into_iter().enumerate() {
                let tcp_cong = idx == 0 && tcp_video.take_congested();
                let sent_bytes = udp.stats.bytes.load(Relaxed) + tcp_video.bytes();
                let Some((kbps, why)) = rc.on_report(rep, sent_bytes, tcp_cong, Instant::now()) else { continue };
                let old = ctl.kbps.swap(kbps, Relaxed);
                if !hidden {
                    enc.set_rate(fps, effective_kbps(kbps, base, *cur));
                }
                log(format!("bitrate {} -> {} Mbit/s: {why}", old / 1000, kbps / 1000));
                targets_rev += 1;
                let mut t = Writer::with_capacity(12);
                t.u8(STREAM_TARGETS_SCHEMA).u8(3).u16(ctl.fps.load(Relaxed) as u16).u32(kbps).u32(targets_rev);
                ctl.send(T_STREAM_TARGETS, &t.0);
            }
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
        if ctl.hello_sent.load(Relaxed) && cap.secure_desktop != secure_desktop {
            secure_desktop = cap.secure_desktop;
            ctl.send(T_SECURE_DESKTOP, &[secure_desktop as u8]);
            log(if secure_desktop {
                "lock screen / UAC prompt up: the viewer can't see it without the system service"
            } else {
                "back on the desktop"
            });
        }
        if let Some(t) = got {
            pending = Some(t);
            ctl.cap_frames.fetch_add(1, Relaxed);
        } else if !cap.has_image() && !cold_snapshot_tried {
            cold_snapshot_tried = true;
            // GDI reads this thread's desktop: be on the input one (the lock screen, a UAC
            // prompt) so the first picture is what the screen shows.
            super::desktop::follow();
            match cap.snapshot() {
                Ok(Some(t)) => {
                    pending = Some(t);
                    ctl.cap_frames.fetch_add(1, Relaxed);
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
        if let Some(t) = pending {
            if Instant::now() >= next_due && enc.wait_ready(Duration::from_millis(2)) {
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
                        let kbps = effective_kbps(ctl.kbps.load(Relaxed), base, *cur);
                        *enc_slot = Some(Encoder::new(
                            &cap.device,
                            cap.vendor,
                            cur.0,
                            cur.1,
                            fps,
                            kbps,
                            hevc,
                            false,
                            software,
                            next_id.clone(),
                            out.clone(),
                            ctl.enc_stats.clone(),
                        )?);
                        ctl.send(T_CHROMA, &[0]);
                        continue;
                    }
                    Some(Err(e)) => return Err(e),
                };
                match tex {
                    Some(tex) => enc.submit(&tex, t)?,
                    None => enc.submit_nv12(cap.convert_cpu(cur.0, cur.1)?, t)?,
                }
                pending = None;
                let slack = (interval / 8).min(Duration::from_millis(2));
                next_due = Instant::now() + interval - slack;
            }
        }
        if last_log.elapsed() >= Duration::from_secs(5) {
            let dt = last_log.elapsed().as_secs_f64();
            last_log = Instant::now();
            let s = &ctl.enc_stats;
            let u = &udp.stats;
            let now = [
                ctl.cap_frames.load(Relaxed),
                s.frames.load(Relaxed),
                s.encode_us_sum.load(Relaxed),
                s.keyframes.load(Relaxed),
                u.bytes.load(Relaxed) + tcp_video.bytes(),
                u.retransmits.load(Relaxed) + tcp_video.drops(),
                u.cap_to_tx_sum_us.load(Relaxed) + tcp_video.cap_to_tx_sum_us(),
                u.frames.load(Relaxed) + tcp_video.frames(),
                u.retx_deduped.load(Relaxed),
                cap.updates,
            ];
            let d: Vec<u64> = now.iter().zip(prev.iter()).map(|(a, b)| a.wrapping_sub(*b)).collect();
            log(format!(
                "{}x{} desktop {:.0}/s, capture {:.0} fps | encode {:.0} fps avg {:.1} ms (key {}) | capture→send {:.1} ms | send {:.1} Mbit/s, retx {} (dup {}), target {} Mbit/s",
                cur.0,
                cur.1,
                d[9] as f64 / dt,
                d[0] as f64 / dt,
                d[1] as f64 / dt,
                d[2] as f64 / d[1].max(1) as f64 / 1000.0,
                d[3],
                d[6] as f64 / d[7].max(1) as f64 / 1000.0,
                d[4] as f64 * 8.0 / dt / 1e6,
                d[5],
                d[8],
                ctl.kbps.load(Relaxed) / 1000,
            ));
            prev = now;
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sizes() {
        assert_eq!(fit((2560, 1440), (0, 0)), (2560, 1440));
        assert_eq!(fit((2560, 1440), (1920, 1080)), (1920, 1080));
        assert_eq!(fit((2560, 1600), (1920, 1080)), (1728, 1080));
        assert_eq!(window_size((2560, 1440), (2560, 1440), Some((1280, 800))), (1280, 720));
        // The CPU path keeps to about 1080p, same shape.
        assert_eq!(software_cap((1280, 800)), (1280, 800));
        assert_eq!(fit((3840, 2160), software_cap((3840, 2160))), (1920, 1080));
        let (w, h) = fit((2560, 1600), software_cap((2560, 1600)));
        assert!(w * h <= 1920 * 1080 && w.abs_diff(h * 16 / 10) <= 2, "{w}x{h}");
    }
}
