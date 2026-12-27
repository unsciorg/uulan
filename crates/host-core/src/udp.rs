//! The host's UDP side, written once: video/audio out (paced, with a NACK history), mouse, NACK,
//! ping and telemetry in. Only packets carrying the current session token *and* coming from the
//! TCP-authenticated peer IP are accepted.

use crate::log;
use crate::stats::{StageSampler, StageSummary};
use crate::telemetry::ClientTelemetry;
use anyhow::{Context, Result};
use uulan_core::net::now_us;
use uulan_core::proto::*;
use std::collections::{HashMap, VecDeque};
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::rc::Rc;
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::{Duration, Instant};

const VIDEO_HEADER: usize = 24;
const HISTORY: usize = 32;
/// Sound packets kept for the viewer to ask for again: about half a second.
const SOUND_HISTORY: usize = 100;
pub const DEFAULT_PACE_MBPS: u64 = 750;
/// The Mac encoders hold new captures while more than this waits to be sent ([`Udp::backlog_us`];
/// `VideoEncoder.backlogLimitUs` in Swift): a slow link gets the freshest capture once it drains.
pub const BACKLOG_HOLD_US: u64 = 25_000;

/// Per-session callbacks for input that arrives over UDP. They run on the receiving thread, which
/// pings, reports and NACKs wait for too: none may take long.
pub struct Handlers {
    pub mouse_move: Box<dyn Fn(u16, u16) + Send + Sync>,
    pub mouse_rel: Box<dyn Fn(i16, i16) + Send + Sync>,
    /// The client's UDP endpoint is known (first UdpHello, or it changed): it needs a keyframe.
    pub ready: Box<dyn Fn() + Send + Sync>,
    /// A telemetry report (sessions that granted F_TELEMETRY).
    pub telemetry: Box<dyn Fn(ClientTelemetry) + Send + Sync>,
}

#[derive(Default)]
struct Peer {
    token: u32,
    allowed: Option<Ipv4Addr>,
    addr: Option<SocketAddr>,
    telemetry: bool,
    last_mouse_seq: u32,
    /// When the last packet of this session arrived (now_us).
    last_rx_us: u64,
    handlers: Option<Arc<Handlers>>,
}

struct VideoJob {
    data: Vec<u8>,
    /// VIDEO_F_KEY, VIDEO_F_REGION.
    flags: u8,
    capture_us: u64,
    encode_done_us: u64,
    frame_id: u32,
    token: u32,
}

#[derive(Default)]
struct Queues {
    nacks: Vec<(u32, Vec<u16>, u32)>,
    /// Packets with their sequence number, for this session.
    audio: Vec<(u32, Vec<u8>, u32)>,
    audio_nacks: Vec<(u32, u32)>,
    video: VecDeque<VideoJob>,
    gen: u64,
    wake: bool,
}

impl Queues {
    /// Something to send before video.
    fn has_high(&self) -> bool {
        !self.nacks.is_empty() || !self.audio.is_empty() || !self.audio_nacks.is_empty()
    }
}

/// Cumulative counters (for logs and tests).
#[derive(Default)]
pub struct Stats {
    pub frames: AtomicU64,
    pub bytes: AtomicU64,
    pub retransmits: AtomicU64,
    /// NACKed fragments not resent because they just went out (RTX_DEDUPE_US, RTX_DEDUPE_MAX_US).
    pub retx_deduped: AtomicU64,
    pub send_errors: AtomicU64,
    pub cap_to_tx_sum_us: AtomicU64,
}

/// What the sender did since the last `take_interval` (the metrics tick).
#[derive(Clone, Copy, Debug, Default)]
pub struct IntervalStats {
    pub frames: u64,
    pub bytes: u64,
    pub retransmits: u64,
    pub send_errors: u64,
    /// Encoder done -> first packet out.
    pub send_queue: StageSummary,
    /// First packet -> last packet of a frame (pacing).
    pub tx_pace: StageSummary,
    /// Capture -> first packet out.
    pub cap_to_tx: StageSummary,
}

#[derive(Default)]
struct Samplers {
    send_queue: StageSampler,
    tx_pace: StageSampler,
    cap_to_tx: StageSampler,
    base: [u64; 4],
}

pub struct Udp {
    sock: UdpSocket,
    pub port: u16,
    peer: RwLock<Peer>,
    q: Mutex<Queues>,
    cv: Condvar,
    backlog: AtomicI64,
    pace_mbps: AtomicU64,
    /// The smallest round trip in the viewer's last report (0: none yet).
    rtt_us: AtomicU64,
    audio_seq: AtomicU64,
    /// The session's viewer asked for small video packets (T_SMALL_PACKETS).
    small: AtomicBool,
    /// `close`d: the threads end (tests; a real host keeps its socket for the process).
    closed: AtomicBool,
    pub stats: Stats,
    samplers: Mutex<Samplers>,
}

/// A NACK for a fragment resent less than this long ago is a duplicate (several NACKs queued in
/// the viewer's Wi-Fi radio during a stall arrive together): don't send it again.
const RTX_DEDUPE_US: u64 = 5_000;
/// The same within the round trip the viewer reports, up to this: the resent fragment can't have
/// arrived yet. On a full link that takes a quarter of a second, and the viewer asks again every
/// 60 ms meanwhile: answering each time put several times the video's own traffic into the queue,
/// which then never drained.
const RTX_DEDUPE_MAX_US: u64 = 300_000;

/// SO_EXCLUSIVEADDRUSE: nobody else gets this port while we have it, not even with SO_REUSEADDR
/// (which uulan up to 0.5.0 sets). On Windows SO_REUSEADDR lets two sockets hold the same UDP
/// port, and all packets then go to one of them (the older): a second host must fail to bind,
/// not stream into nothing.
#[cfg(windows)]
fn exclusive(s: &socket2::Socket) {
    use std::os::windows::io::AsRawSocket;
    use windows::Win32::Networking::WinSock::{setsockopt, SOCKET, SOL_SOCKET, SO_EXCLUSIVEADDRUSE};
    let on = 1i32.to_ne_bytes();
    if unsafe { setsockopt(SOCKET(s.as_raw_socket() as usize), SOL_SOCKET, SO_EXCLUSIVEADDRUSE, Some(&on)) } != 0 {
        log(format!("udp: SO_EXCLUSIVEADDRUSE: {}", std::io::Error::last_os_error()));
    }
}

/// Elsewhere SO_REUSEADDR only lets a restarted host bind again at once.
#[cfg(not(windows))]
fn exclusive(s: &socket2::Socket) {
    let _ = s.set_reuse_address(true);
}

impl Udp {
    pub fn bind(port: u16) -> Result<Arc<Udp>> {
        let s = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::DGRAM, Some(socket2::Protocol::UDP))?;
        exclusive(&s);
        let _ = s.set_send_buffer_size(4 << 20);
        let _ = s.set_recv_buffer_size(1 << 20);
        let _ = s.set_tos(0xB8);
        s.bind(&SocketAddr::from(([0, 0, 0, 0], port)).into())
            .with_context(|| format!("UDP 端口 {port} 已被占用：另一个 uulan（或别的程序）正在用它，退出它后再打开「允许被控」"))?;
        let sock: UdpSocket = s.into();
        let port = sock.local_addr().map(|a| a.port()).unwrap_or(port);
        Ok(Arc::new(Udp {
            sock,
            port,
            peer: RwLock::new(Peer::default()),
            q: Mutex::new(Queues::default()),
            cv: Condvar::new(),
            backlog: AtomicI64::new(0),
            pace_mbps: AtomicU64::new(DEFAULT_PACE_MBPS),
            rtt_us: AtomicU64::new(0),
            audio_seq: AtomicU64::new(0),
            small: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            stats: Stats::default(),
            samplers: Mutex::new(Samplers::default()),
        }))
    }

    pub fn start(self: &Arc<Self>) {
        let me = self.clone();
        std::thread::Builder::new()
            .name("host-udp-rx".into())
            .spawn(move || {
                #[cfg(target_os = "macos")]
                raise_priority();
                me.recv_loop()
            })
            .unwrap();
        let me = self.clone();
        std::thread::Builder::new()
            .name("host-udp-tx".into())
            .spawn(move || {
                raise_priority();
                Sender::new(me).run()
            })
            .unwrap();
    }

    /// Ends the receive and send threads.
    pub fn close(&self) {
        self.closed.store(true, Relaxed);
        self.wake();
        // Unblock recv_from with a datagram to ourselves.
        if let Ok(s) = UdpSocket::bind(("127.0.0.1", 0)) {
            let _ = s.send_to(&[0], ("127.0.0.1", self.port));
        }
    }

    pub fn begin_session(&self, token: u32, ip: Ipv4Addr, telemetry: bool, h: Handlers) {
        {
            let mut p = self.peer.write().unwrap();
            *p = Peer {
                token,
                allowed: Some(ip),
                addr: None,
                telemetry,
                last_mouse_seq: 0,
                last_rx_us: now_us(),
                handlers: Some(Arc::new(h)),
            };
        }
        self.small.store(false, Relaxed);
        self.rtt_us.store(0, Relaxed);
        self.reset_queues();
    }

    /// T_SMALL_PACKETS of session `token`: for the frames from here on (one already sent keeps
    /// its fragments, so it can still be repaired).
    pub fn set_small_packets(&self, token: u32, on: bool) {
        if self.peer.read().unwrap().token == token {
            self.small.store(on, Relaxed);
        }
    }

    pub fn end_session(&self, token: u32) {
        {
            let mut p = self.peer.write().unwrap();
            if p.token != token {
                return;
            }
            *p = Peer::default();
        }
        self.reset_queues();
    }

    /// How long the viewer of session `token` has sent nothing (None: not the current session).
    pub fn client_silence_us(&self, token: u32) -> Option<u64> {
        let p = self.peer.read().unwrap();
        (p.token == token && token != 0).then(|| now_us().saturating_sub(p.last_rx_us))
    }

    /// Sender statistics since the last call.
    pub fn take_interval(&self) -> IntervalStats {
        let mut s = self.samplers.lock().unwrap();
        let now = [
            self.stats.frames.load(Relaxed),
            self.stats.bytes.load(Relaxed),
            self.stats.retransmits.load(Relaxed),
            self.stats.send_errors.load(Relaxed),
        ];
        let d: Vec<u64> = now.iter().zip(s.base.iter()).map(|(a, b)| a.wrapping_sub(*b)).collect();
        s.base = now;
        IntervalStats {
            frames: d[0],
            bytes: d[1],
            retransmits: d[2],
            send_errors: d[3],
            send_queue: s.send_queue.take(),
            tx_pace: s.tx_pace.take(),
            cap_to_tx: s.cap_to_tx.take(),
        }
    }

    fn reset_queues(&self) {
        let mut q = self.q.lock().unwrap();
        q.nacks.clear();
        q.audio.clear();
        q.audio_nacks.clear();
        q.video.clear();
        q.gen += 1;
        q.wake = true;
        self.backlog.store(0, Relaxed);
        self.cv.notify_one();
    }

    pub fn pace_mbps(&self) -> u64 {
        self.pace_mbps.load(Relaxed)
    }

    pub fn set_pace_mbps(&self, mbps: u64) {
        self.pace_mbps.store(mbps.clamp(20, 2000), Relaxed);
    }

    /// How long the video bytes still waiting to be sent take at the current pacing rate. The Mac
    /// encoders hold new captures while it is over [`BACKLOG_HOLD_US`].
    pub fn backlog_us(&self) -> u64 {
        let b = self.backlog.load(Relaxed).max(0) as u64;
        b * 8 / self.pace_mbps.load(Relaxed).max(20)
    }

    /// One encoded access unit; `token` is captured by the caller so frames never leak across sessions.
    /// `encode_done_us`: when the encoder finished it (0: unknown).
    /// `flags`: VIDEO_F_KEY, VIDEO_F_REGION.
    pub fn send_frame(&self, data: Vec<u8>, flags: u8, capture_us: u64, encode_done_us: u64, frame_id: u32, token: u32) {
        self.backlog.fetch_add(data.len() as i64, Relaxed);
        let mut q = self.q.lock().unwrap();
        let flags = flags & (VIDEO_F_KEY | VIDEO_F_REGION);
        q.video.push_back(VideoJob { data, flags, capture_us, encode_done_us, frame_id, token });
        q.wake = true;
        self.cv.notify_one();
    }

    /// Interleaved s16 PCM, sent ahead of video, and again when the viewer asks (U_AUDIO_NACK).
    pub fn send_audio(&self, pcm: &[i16], channels: u8, rate: u32, capture_us: u64, token: u32) {
        if channels == 0 || token == 0 {
            return;
        }
        let seq = self.audio_seq.fetch_add(1, Relaxed) as u32 + 1;
        let mut w = Writer::with_capacity(32 + pcm.len() * 2);
        w.udp_header(U_AUDIO, 0, token)
            .u32(seq)
            .u64(capture_us)
            .u32(rate)
            .u8(channels)
            .u16((pcm.len() / channels as usize) as u16);
        for &v in pcm {
            w.i16(v);
        }
        let mut q = self.q.lock().unwrap();
        q.audio.push((seq, w.0, token));
        q.wake = true;
        self.cv.notify_one();
    }

    fn recv_loop(&self) {
        let mut buf = [0u8; 2048];
        loop {
            // Windows reports ICMP "port unreachable" from an earlier send as an error here: ignore.
            let Ok((n, from)) = self.sock.recv_from(&mut buf) else {
                if self.closed.load(Relaxed) {
                    return;
                }
                continue;
            };
            if self.closed.load(Relaxed) {
                return;
            }
            let recv_us = now_us();
            if n >= 8 {
                self.handle(&buf[..n], from, recv_us);
            }
        }
    }

    fn handle(&self, p: &[u8], from: SocketAddr, recv_us: u64) {
        let mut r = Reader::new(p);
        let (Some(MAGIC), Some(ty), Some(_), Some(tok)) = (r.u16(), r.u8(), r.u8(), r.u32()) else { return };
        let SocketAddr::V4(from4) = from else { return };
        let (cur, telem, handlers) = {
            let mut pr = self.peer.write().unwrap();
            if pr.token == 0 || tok != pr.token || pr.allowed != Some(*from4.ip()) {
                return;
            }
            pr.last_rx_us = recv_us;
            (pr.token, pr.telemetry, pr.handlers.clone())
        };
        match ty {
            U_HELLO => {
                let is_new = {
                    let mut pr = self.peer.write().unwrap();
                    let new = pr.addr != Some(from);
                    pr.addr = Some(from);
                    new
                };
                if is_new {
                    log(format!("client UDP endpoint {from}"));
                    if let Some(h) = handlers {
                        (h.ready)();
                    }
                }
                self.wake();
            }
            U_MOUSE_MOVE => {
                let (Some(seq), Some(x), Some(y)) = (r.u32(), r.u16(), r.u16()) else { return };
                {
                    let mut pr = self.peer.write().unwrap();
                    // Drop reordered (older) moves; tolerate wrap-around.
                    if seq.wrapping_sub(pr.last_mouse_seq) > 1 << 31 || seq == pr.last_mouse_seq {
                        return;
                    }
                    pr.last_mouse_seq = seq;
                }
                if let Some(h) = handlers {
                    (h.mouse_move)(x, y);
                }
            }
            U_MOUSE_REL => {
                // Deltas add up: never drop these as "old".
                let (Some(_), Some(dx), Some(dy)) = (r.u32(), r.u16(), r.u16()) else { return };
                if let Some(h) = handlers {
                    (h.mouse_rel)(dx as i16, dy as i16);
                }
            }
            U_NACK => {
                let (Some(fid), Some(n)) = (r.u32(), r.u16()) else { return };
                let mut idx = Vec::with_capacity(n as usize);
                for _ in 0..n {
                    let Some(i) = r.u16() else { return };
                    idx.push(i);
                }
                let mut q = self.q.lock().unwrap();
                q.nacks.push((fid, idx, cur));
                q.wake = true;
                self.cv.notify_one();
            }
            U_AUDIO_NACK => {
                let mut q = self.q.lock().unwrap();
                while let Some(seq) = r.u32() {
                    q.audio_nacks.push((seq, cur));
                }
                q.wake = true;
                self.cv.notify_one();
            }
            U_PING => {
                let Some(t0) = r.u64() else { return };
                let mut w = Writer::with_capacity(32);
                w.udp_header(U_PONG, 0, cur).u64(t0);
                if telem {
                    w.u64(recv_us);
                }
                w.u64(now_us());
                let _ = self.sock.send_to(&w.0, from);
            }
            U_TELEMETRY if telem => {
                if let (Some(t), Some(h)) = (ClientTelemetry::parse(&p[8..]), handlers) {
                    if t.rtt_min_us > 0 {
                        self.rtt_us.store(t.rtt_min_us as u64, Relaxed);
                    }
                    (h.telemetry)(t);
                }
            }
            _ => {}
        }
    }

    fn wake(&self) {
        let mut q = self.q.lock().unwrap();
        q.wake = true;
        self.cv.notify_one();
    }

    fn target(&self) -> (Option<SocketAddr>, u32) {
        let p = self.peer.read().unwrap();
        (p.addr, p.token)
    }

    fn send_raw(&self, pkt: &[u8], to: SocketAddr) {
        for attempt in 0..4 {
            match self.sock.send_to(pkt, to) {
                Ok(_) => return,
                Err(e) if attempt < 3 && send_buffer_full(&e) => std::thread::sleep(Duration::from_micros(50)),
                Err(_) => break,
            }
        }
        self.stats.send_errors.fetch_add(1, Relaxed);
    }
}

/// The socket's send buffer is full for now (macOS says ENOBUFS when Wi-Fi is busy): worth a
/// few short retries rather than a lost packet that reads as loss.
fn send_buffer_full(e: &std::io::Error) -> bool {
    #[cfg(unix)]
    if e.raw_os_error() == Some(libc::ENOBUFS) {
        return true;
    }
    e.kind() == std::io::ErrorKind::WouldBlock
}

/// The send thread paces sub-millisecond: it must not wait behind encoder or UI threads.
#[cfg(windows)]
pub fn raise_priority() {
    unsafe {
        use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST};
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }
}

/// macOS: the user-interactive QoS class, as the host's UDP threads always had there.
#[cfg(target_os = "macos")]
pub fn raise_priority() {
    unsafe {
        let _ = libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE, 0);
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn raise_priority() {}

/// An access unit kept for NACK retransmits.
struct Entry {
    data: Vec<u8>,
    flags: u8,
    capture_us: u64,
    frame_id: u32,
    token: u32,
    count: usize,
    /// Bytes per fragment: MAX_PAYLOAD or SMALL_PAYLOAD.
    unit: usize,
    sent: Cell<usize>,
    /// When each fragment was last retransmitted (now_us, 0 = never).
    rtx_at: Vec<Cell<u64>>,
}

/// State owned by the send thread.
struct Sender {
    udp: Arc<Udp>,
    gen: u64,
    history: HashMap<u32, Rc<Entry>>,
    order: VecDeque<u32>,
    /// The last sound packets, with their sequence numbers.
    sound: VecDeque<(u32, Vec<u8>)>,
    last_frame_id: u32,
    last_send: Option<Instant>,
    pace_next: Option<Instant>,
    mbps: u64,
    scratch: Vec<u8>,
}

impl Sender {
    fn new(udp: Arc<Udp>) -> Self {
        Sender {
            udp,
            gen: 0,
            history: HashMap::new(),
            order: VecDeque::new(),
            sound: VecDeque::new(),
            last_frame_id: 0,
            last_send: None,
            pace_next: None,
            mbps: DEFAULT_PACE_MBPS,
            scratch: vec![0u8; VIDEO_HEADER + MAX_PAYLOAD],
        }
    }

    fn run(mut self) {
        while !self.udp.closed.load(Relaxed) {
            let mut video = None;
            let mut has_high;
            {
                let mut q = self.udp.q.lock().unwrap();
                if q.gen != self.gen {
                    self.gen = q.gen;
                    self.history.clear();
                    self.order.clear();
                    self.sound.clear();
                    self.last_frame_id = 0;
                    self.last_send = None;
                    self.pace_next = None;
                }
                has_high = q.has_high();
                if !has_high {
                    video = q.video.pop_front();
                }
                if !has_high && video.is_none() {
                    // Idle: wait for work or the next heartbeat.
                    let wait = match self.last_send {
                        Some(t) if self.last_frame_id != 0 => {
                            Duration::from_millis(20).saturating_sub(t.elapsed()).max(Duration::from_millis(1))
                        }
                        _ => Duration::from_millis(50),
                    };
                    if !q.wake {
                        q = self.udp.cv.wait_timeout(q, wait).unwrap().0;
                    }
                    q.wake = false;
                    has_high = false;
                }
            }
            self.mbps = self.udp.pace_mbps.load(Relaxed).max(20);
            if has_high {
                self.drain_high();
            }
            if let Some(job) = video {
                self.process_video(job);
            }
            if self.last_frame_id != 0 && self.last_send.is_some_and(|t| t.elapsed() >= Duration::from_millis(20)) {
                self.heartbeat();
            }
        }
    }

    /// Absolute byte-based schedule with 16 KB of burst credit. Windows spins for short waits (its
    /// sleeps are too coarse for sub-millisecond pacing); macOS sleeps up to 2 ms, its timers are
    /// fine enough and a spin costs a core.
    fn charge(&mut self, wire: usize, allow_wait: bool) {
        let now = Instant::now();
        let burst = Duration::from_nanos(16_384 * 8_000 / self.mbps);
        let floor = now.checked_sub(burst).unwrap_or(now);
        let next = match self.pace_next {
            Some(t) if t >= floor => t,
            _ => floor,
        };
        let next = next + Duration::from_nanos(wire as u64 * 8_000 / self.mbps);
        self.pace_next = Some(next);
        if !allow_wait || next <= now {
            return;
        }
        let wait = next - now;
        if wait >= Duration::from_micros(80) {
            #[cfg(windows)]
            {
                if wait > Duration::from_millis(2) {
                    std::thread::sleep(wait - Duration::from_millis(1));
                }
                while Instant::now() < next {
                    std::hint::spin_loop();
                }
            }
            #[cfg(not(windows))]
            std::thread::sleep(wait.min(Duration::from_millis(2)));
        }
    }

    fn send_fragment(&mut self, e: &Entry, idx: usize, to: SocketAddr) -> usize {
        let start = idx * e.unit;
        let end = (start + e.unit).min(e.data.len());
        let n = end.saturating_sub(start);
        let s = &mut self.scratch;
        s[0..2].copy_from_slice(&MAGIC.to_le_bytes());
        s[2] = U_VIDEO;
        s[3] = e.flags | if e.unit == SMALL_PAYLOAD { VIDEO_F_SMALL } else { 0 };
        s[4..8].copy_from_slice(&e.token.to_le_bytes());
        s[8..12].copy_from_slice(&e.frame_id.to_le_bytes());
        s[12..14].copy_from_slice(&(idx as u16).to_le_bytes());
        s[14..16].copy_from_slice(&(e.count as u16).to_le_bytes());
        s[16..24].copy_from_slice(&e.capture_us.to_le_bytes());
        s[VIDEO_HEADER..VIDEO_HEADER + n].copy_from_slice(&e.data[start..end]);
        let len = VIDEO_HEADER + n;
        let pkt = std::mem::take(&mut self.scratch);
        self.udp.send_raw(&pkt[..len], to);
        self.scratch = pkt;
        len
    }

    fn drain_high(&mut self) {
        let (nacks, audio, audio_nacks) = {
            let mut q = self.udp.q.lock().unwrap();
            (std::mem::take(&mut q.nacks), std::mem::take(&mut q.audio), std::mem::take(&mut q.audio_nacks))
        };
        let (Some(to), cur) = self.udp.target() else { return };
        if cur == 0 {
            return;
        }
        for (seq, tok) in audio_nacks {
            if let Some((_, pkt)) = self.sound.iter().find(|(s, _)| *s == seq && tok == cur) {
                self.udp.send_raw(pkt, to);
            }
        }
        for (seq, pkt, tok) in audio {
            if tok == cur {
                self.udp.send_raw(&pkt, to);
                if self.sound.len() == SOUND_HISTORY {
                    self.sound.pop_front();
                }
                self.sound.push_back((seq, pkt));
            }
        }
        let mut retrans = 0u64;
        let mut deduped = 0u64;
        let now = now_us();
        let dedupe = self.udp.rtt_us.load(Relaxed).clamp(RTX_DEDUPE_US, RTX_DEDUPE_MAX_US);
        let fresh = |e: &Entry, i: usize, deduped: &mut u64| {
            let t = e.rtx_at[i].get();
            if t != 0 && now.saturating_sub(t) < dedupe {
                *deduped += 1;
                return false;
            }
            e.rtx_at[i].set(now);
            true
        };
        for (fid, idx, tok) in nacks {
            if tok != cur {
                continue;
            }
            let Some(e) = self.history.get(&fid).cloned() else { continue };
            if e.token != cur {
                continue;
            }
            let limit = e.sent.get();
            if limit == 0 {
                continue;
            }
            if idx.is_empty() {
                for i in 0..limit {
                    if !fresh(&e, i, &mut deduped) {
                        continue;
                    }
                    let len = self.send_fragment(&e, i, to);
                    retrans += 1;
                    self.charge(len + 42, limit > 4);
                }
            } else {
                let pace = idx.len() > 4;
                for i in idx {
                    if (i as usize) < limit && fresh(&e, i as usize, &mut deduped) {
                        let len = self.send_fragment(&e, i as usize, to);
                        retrans += 1;
                        self.charge(len + 42, pace);
                    }
                }
            }
        }
        if retrans > 0 {
            self.udp.stats.retransmits.fetch_add(retrans, Relaxed);
        }
        if deduped > 0 {
            self.udp.stats.retx_deduped.fetch_add(deduped, Relaxed);
        }
    }

    fn process_video(&mut self, job: VideoJob) {
        let total = job.data.len() as i64;
        let (to, cur) = self.udp.target();
        let (Some(to), true) = (to, cur != 0 && job.token == cur) else {
            self.udp.backlog.fetch_sub(total, Relaxed);
            return;
        };
        let unit = if self.udp.small.load(Relaxed) { SMALL_PAYLOAD } else { MAX_PAYLOAD };
        let count = job.data.len().div_ceil(unit).max(1);
        if count > u16::MAX as usize {
            self.udp.backlog.fetch_sub(total, Relaxed);
            return;
        }
        let tx_start = now_us();
        let encode_done_us = job.encode_done_us;
        let e = Rc::new(Entry {
            data: job.data,
            flags: job.flags,
            capture_us: job.capture_us,
            frame_id: job.frame_id,
            token: job.token,
            count,
            unit,
            sent: Cell::new(0),
            rtx_at: vec![Cell::new(0); count],
        });
        // In the history before packet 0, so mid-frame NACKs for sent fragments are served.
        self.history.insert(e.frame_id, e.clone());
        self.order.push_back(e.frame_id);
        if self.order.len() > HISTORY {
            if let Some(old) = self.order.pop_front() {
                self.history.remove(&old);
            }
        }
        let paced = count > 16;
        let mut unsent = total;
        for i in 0..count {
            let len = self.send_fragment(&e, i, to);
            e.sent.set(i + 1);
            let payload = (len - VIDEO_HEADER) as i64;
            unsent -= payload;
            self.udp.backlog.fetch_sub(payload, Relaxed);
            if paced {
                if (i + 1) % 4 == 0 && i + 1 < count {
                    let has_high = {
                        let q = self.udp.q.lock().unwrap();
                        q.has_high()
                    };
                    if has_high {
                        self.drain_high();
                    }
                }
                self.charge(len + 42, i + 1 < count);
            } else {
                self.charge(len + 42, false);
            }
        }
        if unsent != 0 {
            self.udp.backlog.fetch_sub(unsent, Relaxed);
        }
        self.last_frame_id = e.frame_id;
        // The viewer then knows the whole frame is sent and NACKs a lost last fragment at once,
        // not a frame interval later when the next frame shows up.
        self.heartbeat();
        let tx_done = now_us();
        {
            let mut sm = self.udp.samplers.lock().unwrap();
            if encode_done_us != 0 {
                sm.send_queue.record(tx_start.saturating_sub(encode_done_us));
            }
            sm.tx_pace.record(tx_done.saturating_sub(tx_start));
            sm.cap_to_tx.record(tx_start.saturating_sub(e.capture_us));
        }
        let s = &self.udp.stats;
        s.frames.fetch_add(1, Relaxed);
        s.bytes.fetch_add(total as u64, Relaxed);
        s.cap_to_tx_sum_us.fetch_add(tx_start.saturating_sub(e.capture_us), Relaxed);
    }

    /// U_HEARTBEAT with the last frame sent: right after each frame, and every 20 ms when idle.
    fn heartbeat(&mut self) {
        self.last_send = Some(Instant::now());
        let (Some(to), cur) = self.udp.target() else { return };
        if cur == 0 {
            return;
        }
        let mut w = Writer::with_capacity(12);
        w.udp_header(U_HEARTBEAT, 0, cur).u32(self.last_frame_id);
        self.udp.send_raw(&w.0, to);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: u32 = 7;

    fn session() -> (Arc<Udp>, UdpSocket) {
        let udp = Udp::bind(0).unwrap();
        udp.start();
        let handlers = Handlers {
            ready: Box::new(|| {}),
            mouse_move: Box::new(|_, _| {}),
            mouse_rel: Box::new(|_, _| {}),
            telemetry: Box::new(|_| {}),
        };
        udp.begin_session(TOKEN, Ipv4Addr::LOCALHOST, true, handlers);
        let viewer = UdpSocket::bind(("127.0.0.1", 0)).unwrap();
        viewer.connect(("127.0.0.1", udp.port)).unwrap();
        (udp, viewer)
    }

    fn send(viewer: &UdpSocket, ty: u8, body: &[u8]) {
        let mut w = Writer::with_capacity(8 + body.len());
        w.udp_header(ty, 0, TOKEN);
        viewer.send(&[&w.0[..], body].concat()).unwrap();
    }

    fn hello(udp: &Udp, viewer: &UdpSocket) {
        send(viewer, U_HELLO, &[]);
        let t = Instant::now();
        while udp.target().0.is_none() {
            assert!(t.elapsed() < Duration::from_secs(5), "no hello");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn lost_sound_is_sent_again() {
        let (udp, viewer) = session();
        hello(&udp, &viewer);
        viewer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let next = || {
            let mut buf = [0u8; 2048];
            loop {
                let n = viewer.recv(&mut buf).expect("sound");
                if buf[2] == U_AUDIO {
                    return (u32::from_le_bytes(buf[8..12].try_into().unwrap()), buf[..n].to_vec());
                }
            }
        };
        let sent: Vec<_> = (0..120i16)
            .map(|i| {
                udp.send_audio(&[i; 512], 2, 48_000, i as u64, TOKEN);
                next()
            })
            .collect();
        assert_eq!(sent.iter().map(|(seq, _)| *seq).collect::<Vec<_>>(), (1..=120).collect::<Vec<_>>());
        // Too old, recent, never sent, the last one.
        let ask: Vec<u8> = [1u32, 100, 500, 120].iter().flat_map(|s| s.to_le_bytes()).collect();
        send(&viewer, U_AUDIO_NACK, &ask);
        assert_eq!([next(), next()], [sent[99].clone(), sent[119].clone()]);
        udp.close();
    }

    /// A viewer on a full link asks for the same fragment again and again before the first copy
    /// can have arrived: one copy per round trip.
    #[test]
    fn a_fragment_is_resent_once_per_round_trip() {
        let (udp, viewer) = session();
        let send = |ty: u8, body: &[u8]| send(&viewer, ty, body);
        // Copies of the video packet that arrive within `ms`.
        let copies = |ms: u64| {
            let (end, mut n, mut buf) = (Instant::now() + Duration::from_millis(ms), 0, [0u8; 2048]);
            while let Some(left) = end.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()) {
                viewer.set_read_timeout(Some(left)).unwrap();
                if viewer.recv(&mut buf).is_ok_and(|len| len > 2 && buf[2] == U_VIDEO) {
                    n += 1;
                }
            }
            n
        };
        // Asks for fragment 0 of frame 1 five times, 20 ms apart.
        let ask = || (0..5).map(|_| { send(U_NACK, &[1, 0, 0, 0, 1, 0, 0, 0]); copies(20) }).sum::<u32>();
        let report = |rtt_us: u32| {
            let mut b = vec![0u8; 112];
            b[0] = 2;
            b[12..16].copy_from_slice(&rtt_us.to_le_bytes());
            send(U_TELEMETRY, &b);
        };

        hello(&udp, &viewer);
        udp.send_frame(vec![1; 500], VIDEO_F_KEY, now_us(), 0, 1, TOKEN);
        assert_eq!(copies(100), 1);

        report(3_000);
        assert_eq!(ask(), 5, "a fast link: every request is for a copy that was lost");
        std::thread::sleep(Duration::from_millis(10));
        report(250_000);
        std::thread::sleep(Duration::from_millis(260));
        assert_eq!(ask(), 1, "a full link: the first copy is still on its way");
        std::thread::sleep(Duration::from_millis(260));
        assert_eq!(ask(), 1, "a round trip later it is lost");
        udp.close();
    }
}
