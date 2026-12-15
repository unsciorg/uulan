//! Cross-platform networking: TCP control, UDP video reassembly + NACK, clock sync, input sending.

use crate::config::VideoTransport;
use crate::proto::*;
use anyhow::{anyhow, bail, Context, Result};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

static START: OnceLock<Instant> = OnceLock::new();

/// Monotonic microseconds since process start (client clock).
/// now_us() at the top of the last udp-rx loop iteration (stall watchdog on Windows).
pub static HB_UDP: AtomicU64 = AtomicU64::new(0);

pub fn now_us() -> u64 {
    START.get_or_init(Instant::now).elapsed().as_micros() as u64
}

#[derive(Clone, Debug)]
pub struct Params {
    /// 0x0 = the display's native resolution.
    pub width: u16,
    pub height: u16,
    pub fps: u16,
    pub bitrate_kbps: u32,
    pub hevc: bool,
    pub chroma_444: bool,
    pub video_transport: VideoTransport,
    pub cursor_in_video: bool,
    pub audio: bool,
    pub clipboard: bool,
    /// 0 = the host's main display.
    pub display_id: u32,
    pub password: String,
    pub swap_ctrl_cmd: bool,
    /// The window's video area in physical pixels, when the window already exists (an in-place
    /// reconnect): sent after the password so the host starts the stream at that size.
    pub viewport: Option<(u16, u16)>,
    /// The screen the session is shown on: physical pixels and scale in percent (100 = 1x). A host
    /// with no display of its own (its monitor is off or unplugged) makes a virtual one this size.
    pub screen: Option<(u16, u16, u16)>,
    /// Ask for HEVC region updates (`regions`; a viewer that composes them: Windows).
    pub regions: bool,
}

#[derive(Clone, Debug)]
pub struct SessionInfo {
    /// The host's control address (the file connection goes here too).
    pub addr: SocketAddr,
    pub token: u32,
    pub udp_port: u16,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub hevc: bool,
    pub chroma_444: bool,
    /// Requested video transport mode (Auto / Udp / Tcp).
    pub video_transport: VideoTransport,
    /// True if TCP video was active at connect time (in Auto mode, check `Stats::video_tcp_active`
    /// for live status after an in-session hot-switch).
    pub video_tcp: bool,
    pub audio: bool,
    pub clipboard: bool,
    /// Files can be copied and pasted between the two computers (F_FILE_CLIP).
    pub file_clip: bool,
    /// Bidirectional virtual file clipboard is supported by both ends (F_FILE_CLIP_BIDIR).
    pub file_clip_bidir: bool,
    /// The host's files can be browsed and downloaded (F_FILE_BROWSE).
    pub file_browse: bool,
    /// The host draws its mouse pointer into the video (F_CURSOR_IN_VIDEO granted), so the viewer
    /// hides its own. Hosts that can't (older Windows hosts) keep sending pointer shapes instead.
    pub cursor_in_video: bool,
    pub telemetry: bool,
    pub display_id: u32,
    pub displays: Vec<DisplayInfo>,
    pub host_name: String,
    /// OS_MAC / OS_WINDOWS (HelloAck trailer).
    pub host_os: u8,
    /// CAP_* bits (HelloAck trailer after the OS; `legacy_caps` for older hosts).
    pub caps: u32,
    /// The host sends HEVC region updates (asked for with `Params::regions`, granted).
    pub regions: bool,
}

impl SessionInfo {
    pub fn display(&self) -> Option<&DisplayInfo> {
        self.displays.iter().find(|d| d.id == self.display_id)
    }
}

pub struct Frame {
    pub id: u32,
    pub key: bool,
    /// A region packet (`regions::Update`), not an access unit.
    pub region: bool,
    pub data: Vec<u8>,
    /// Capture time translated to the client clock (None until clock sync converges).
    pub capture_us: Option<u64>,
    /// Client monotonic time when the first packet of this frame arrived.
    #[allow(dead_code)]
    pub first_pkt_us: u64,
    /// Client monotonic time when this frame finished reassembly and was enqueued.
    #[allow(dead_code)]
    pub assembled_us: u64,
    /// True if any NACK was sent for this frame before completion.
    #[allow(dead_code)]
    pub had_nack: bool,
}

pub enum Event {
    CursorShape { id: u32, hot_x: u16, hot_y: u16, w: u16, h: u16, bgra: Vec<u8> },
    CursorSet(u32),
    Clipboard(String),
    /// Files were copied on the host (F_FILE_CLIP).
    ClipboardFiles(crate::files::ClipFiles),
    StreamTargets {
        #[allow(dead_code)]
        reason: u8,
        #[allow(dead_code)]
        fps: u16,
        #[allow(dead_code)]
        kbps: u32,
        #[allow(dead_code)]
        revision: u32,
    },
    /// The host is about to close the session on purpose (BYE_* reason).
    Bye(u8),
    /// Privacy screen state on the host (PRIVACY_*).
    Privacy(u8),
    /// The host shows its lock screen / a UAC prompt and can't capture it (T_SECURE_DESKTOP).
    SecureDesktop(bool),
    /// Windows drops the viewer's input on the host: the window in front (this exe) runs as
    /// administrator and the host doesn't (T_INPUT_BLOCKED). None: input goes through again.
    InputBlocked(Option<String>),
    /// The host is ending the session because of a problem on its side (T_HOST_ERROR): what to
    /// tell the user, and whether reconnecting may help.
    HostError { retry: bool, text: String },
    /// The host's chroma subsampling changed mid-session (T_CHROMA): false = 4:2:0, true = 4:4:4.
    Chroma(bool),
    /// Something the user should know; the session goes on.
    Notice(String),
    Disconnected(String),
}

/// PCM from the host, waiting to be played. The player pulls; the UDP thread pushes.
#[derive(Default)]
pub struct AudioQueue {
    inner: Mutex<AudioInner>,
    pub packets: AtomicU64,
    pub lost: AtomicU64,
}

#[derive(Default)]
struct AudioInner {
    samples: VecDeque<i16>,
    rate: u32,
    channels: u16,
    last_seq: u32,
    playing: bool,
}

impl AudioQueue {
    /// (sample rate, channels) of the stream, once the first packet arrived.
    pub fn format(&self) -> Option<(u32, u16)> {
        let i = self.inner.lock().unwrap();
        (i.rate != 0).then_some((i.rate, i.channels))
    }

    fn push(&self, seq: u32, rate: u32, channels: u16, pcm: &[u8]) {
        let mut i = self.inner.lock().unwrap();
        if i.rate != rate || i.channels != channels {
            i.samples.clear();
            i.rate = rate;
            i.channels = channels;
        } else if i.last_seq != 0 && seq != i.last_seq.wrapping_add(1) {
            let gap = seq.wrapping_sub(i.last_seq).wrapping_sub(1);
            if gap < 1000 {
                self.lost.fetch_add(gap as u64, Relaxed);
            } else {
                return; // late duplicate / reordered packet
            }
        }
        i.last_seq = seq;
        i.samples.extend(pcm.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])));
        // Never let latency build up: keep at most ~120 ms queued.
        let max = (rate as usize * channels as usize) * 120 / 1000;
        let len = i.samples.len();
        if len > max {
            let target = (rate as usize * channels as usize) * 40 / 1000;
            let drop = len - target;
            i.samples.drain(..drop - drop % channels.max(1) as usize);
        }
        self.packets.fetch_add(1, Relaxed);
    }

    /// Fills `out` (interleaved). Waits for `prebuffer_ms` after an underrun so playback
    /// doesn't stutter; returns how many samples were real audio.
    pub fn pop(&self, out: &mut [i16], prebuffer_ms: u32) -> usize {
        let mut i = self.inner.lock().unwrap();
        let per_ms = (i.rate as usize * i.channels as usize) / 1000;
        if !i.playing {
            if per_ms == 0 || i.samples.len() < per_ms * prebuffer_ms as usize {
                out.fill(0);
                return 0;
            }
            i.playing = true;
        }
        let n = out.len().min(i.samples.len());
        for (o, s) in out.iter_mut().zip(i.samples.drain(..n)) {
            *o = s;
        }
        out[n..].fill(0);
        if n < out.len() {
            i.playing = false; // underrun: rebuffer
        }
        n
    }

    pub fn queued_ms(&self) -> u32 {
        let i = self.inner.lock().unwrap();
        let per_ms = (i.rate as usize * i.channels as usize) / 1000;
        if per_ms == 0 { 0 } else { (i.samples.len() / per_ms) as u32 }
    }
}

/// Closes a connection on drop: stops the UDP/TCP video threads and shuts the TCP sockets so the
/// host ends the session immediately.
pub struct Closer {
    stop: Arc<AtomicBool>,
    tcp: TcpStream,
    video_tcp: Arc<Mutex<Option<TcpStream>>>,
}

impl Drop for Closer {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        let _ = self.tcp.shutdown(std::net::Shutdown::Both);
        if let Some(v) = self.video_tcp.lock().unwrap().as_ref() {
            let _ = v.shutdown(std::net::Shutdown::Both);
        }
    }
}

const MAX_TELEM_SAMPLES: usize = 512;
const KEYFRAME_COOLDOWN_US: u64 = 200_000;
const NACK_TRIES: u8 = u8::MAX;

/// Full-size video packets missing this long, while this many heartbeats arrived: the network
/// drops them for their size, so ask for small ones.
const BIG_LOST_US: u64 = 800_000;
const BIG_LOST_HEARTBEATS: u32 = 15;
/// A host asked for small packets that still sent none after this long doesn't know how.
const SMALL_ANSWER_US: u64 = 3_000_000;

/// Hosts that needed small packets since this process started: asked for right away next time.
static SMALL_PACKET_HOSTS: Mutex<Vec<std::net::IpAddr>> = Mutex::new(Vec::new());

const SMALL_PACKETS_UNSUPPORTED: &str = "收得到对方的小数据包，但画面的大数据包全被网络丢掉了（常见于 VPN、隧道这类 MTU 偏小的线路）。\
     需要改用小包传画面，对方的 uulan 版本较旧还不支持，请把对方更新到最新版";

#[derive(Default)]
struct TelemetrySamples {
    rtt: Vec<u32>,
    cap_to_rx: Vec<u32>,
    reasm: Vec<u32>,
    queue: Vec<u32>,
    decode: Vec<u32>,
    present: Vec<u32>,
    e2e: Vec<u32>,
}

fn push_capped(v: &mut Vec<u32>, us: u64) {
    if v.len() < MAX_TELEM_SAMPLES {
        v.push(us.min(u32::MAX as u64) as u32);
    }
}

fn p95_index(len: usize) -> usize {
    ((len * 95 + 99) / 100).saturating_sub(1).min(len - 1)
}

fn avg_p95(v: &mut [u32]) -> (u32, u32) {
    if v.is_empty() {
        return (0, 0);
    }
    let sum: u64 = v.iter().map(|&x| x as u64).sum();
    let avg = (sum / v.len() as u64).min(u32::MAX as u64) as u32;
    v.sort_unstable();
    let p95 = v[p95_index(v.len())];
    (avg, p95)
}

fn min_p95(v: &mut [u32]) -> (u32, u32) {
    if v.is_empty() {
        return (0, 0);
    }
    v.sort_unstable();
    (v[0], v[p95_index(v.len())])
}

#[derive(Default)]
pub struct Stats {
    // 1 s HUD / console counters (reset by take())
    pub frames: AtomicU64,
    pub bytes: AtomicU64,
    pub nacks: AtomicU64,
    pub dropped: AtomicU64,
    pub keyframe_requests: AtomicU64,
    pub rendered: AtomicU64,
    pub lat_sum: AtomicU64,
    pub lat_n: AtomicU64,
    pub lat_max: AtomicU64,
    pub net_sum: AtomicU64,
    pub net_n: AtomicU64,
    pub queue_sum: AtomicU64,
    pub queue_n: AtomicU64,
    pub decode_sum: AtomicU64,
    pub decode_n: AtomicU64,
    pub present_sum: AtomicU64,
    pub present_n: AtomicU64,
    pub rtt_us: AtomicU64,

    // Live adaptive targets from host (T_STREAM_TARGETS) & display flags
    pub target_fps: AtomicU32,
    pub target_kbps: AtomicU32,
    pub flag_vsync: AtomicBool,
    pub flag_tearing: AtomicBool,
    /// Set true once renderer + decoder (or headless consumer) are ready to receive video.
    pub video_ready: AtomicBool,
    /// True while video frames are arriving over the dedicated TCP video connection.
    pub video_tcp_active: AtomicBool,
    /// Announced stream size change: w << 48 | h << 32 | first frame id (0 = none pending).
    pub pending_size: AtomicU64,

    // Dedicated telemetry cumulative u32 counters (never reset by take())
    telem_frames_rx: AtomicU32,
    telem_frames_rendered: AtomicU32,
    telem_drops_net: AtomicU32,
    telem_drops_decode: AtomicU32,
    telem_nacks_sent: AtomicU32,
    telem_keyframe_reqs: AtomicU32,
    telem_pkts_expected: AtomicU32,
    telem_pkts_missing_orig: AtomicU32,
    /// Same, for large frames only: burst loss hits these, random loss hits all frames alike.
    telem_pkts_expected_big: AtomicU32,
    telem_pkts_missing_big: AtomicU32,

    // Dedicated telemetry 500 ms interval state (drained only by UdpRx::send_telemetry)
    telem_mft_queued_max: AtomicU32,
    telem_decode_queue_max: AtomicU32,
    telem_samples: Mutex<TelemetrySamples>,
}

pub struct StatsSnapshot {
    pub frames: u64,
    pub bytes: u64,
    pub nacks: u64,
    pub dropped: u64,
    pub keyframe_requests: u64,
    pub rendered: u64,
    #[allow(dead_code)]
    pub latency_avg_ms: f64,
    pub latency_max_ms: f64,
    pub net_avg_ms: f64,
    #[allow(dead_code)]
    pub queue_avg_ms: f64,
    #[allow(dead_code)]
    pub decode_avg_ms: f64,
    #[allow(dead_code)]
    pub present_avg_ms: f64,
    pub rtt_ms: f64,
    #[allow(dead_code)]
    pub target_fps: u32,
    #[allow(dead_code)]
    pub target_kbps: u32,
    pub video_tcp: bool,
}

impl Stats {
    pub fn record_rtt(&self, us: u64) {
        self.rtt_us.store(us, Relaxed);
        push_capped(&mut self.telem_samples.lock().unwrap().rtt, us);
    }

    pub fn record_cap_to_rx(&self, us: u64) {
        push_capped(&mut self.telem_samples.lock().unwrap().cap_to_rx, us);
    }

    pub fn record_reasm(&self, us: u64) {
        push_capped(&mut self.telem_samples.lock().unwrap().reasm, us);
    }

    #[allow(dead_code)]
    pub fn record_queue_wait(&self, us: u64) {
        self.queue_sum.fetch_add(us, Relaxed);
        self.queue_n.fetch_add(1, Relaxed);
        push_capped(&mut self.telem_samples.lock().unwrap().queue, us);
    }

    pub fn record_end_to_end(&self, us: u64) {
        self.lat_sum.fetch_add(us, Relaxed);
        self.lat_n.fetch_add(1, Relaxed);
        self.lat_max.fetch_max(us, Relaxed);
        push_capped(&mut self.telem_samples.lock().unwrap().e2e, us);
    }

    #[allow(dead_code)]
    pub fn record_decode(&self, us: u64) {
        self.decode_sum.fetch_add(us, Relaxed);
        self.decode_n.fetch_add(1, Relaxed);
        push_capped(&mut self.telem_samples.lock().unwrap().decode, us);
    }

    #[allow(dead_code)]
    pub fn record_present(&self, us: u64) {
        self.present_sum.fetch_add(us, Relaxed);
        self.present_n.fetch_add(1, Relaxed);
        push_capped(&mut self.telem_samples.lock().unwrap().present, us);
    }

    pub fn record_frame_rx(&self) {
        self.frames.fetch_add(1, Relaxed);
        self.telem_frames_rx.fetch_add(1, Relaxed);
    }

    pub fn record_rendered(&self) {
        self.rendered.fetch_add(1, Relaxed);
        self.telem_frames_rendered.fetch_add(1, Relaxed);
    }

    pub fn record_drop_net(&self, n: u64) {
        if n > 0 {
            self.dropped.fetch_add(n, Relaxed);
            self.telem_drops_net.fetch_add(n as u32, Relaxed);
        }
    }

    #[allow(dead_code)]
    pub fn record_drop_decode(&self, n: u64) {
        if n > 0 {
            self.dropped.fetch_add(n, Relaxed);
            self.telem_drops_decode.fetch_add(n as u32, Relaxed);
        }
    }

    pub fn record_nack_sent(&self) {
        self.nacks.fetch_add(1, Relaxed);
        self.telem_nacks_sent.fetch_add(1, Relaxed);
    }

    pub fn record_keyframe_req(&self) {
        self.keyframe_requests.fetch_add(1, Relaxed);
        self.telem_keyframe_reqs.fetch_add(1, Relaxed);
    }

    pub fn add_pkts_expected(&self, n: u32, big: bool) {
        if n > 0 {
            self.telem_pkts_expected.fetch_add(n, Relaxed);
            if big {
                self.telem_pkts_expected_big.fetch_add(n, Relaxed);
            }
        }
    }

    pub fn add_pkts_missing_orig(&self, n: u32, big: bool) {
        if n > 0 {
            self.telem_pkts_missing_orig.fetch_add(n, Relaxed);
            if big {
                self.telem_pkts_missing_big.fetch_add(n, Relaxed);
            }
        }
    }

    #[allow(dead_code)]
    pub fn record_mft_queued(&self, depth: u32) {
        self.telem_mft_queued_max.fetch_max(depth, Relaxed);
    }

    #[allow(dead_code)]
    pub fn record_decode_queue_len(&self, len: u32) {
        self.telem_decode_queue_max.fetch_max(len, Relaxed);
    }

    fn drain_telemetry_samples(&self) -> (TelemetrySamples, u16, u16) {
        let samples = std::mem::take(&mut *self.telem_samples.lock().unwrap());
        let mft_max = self.telem_mft_queued_max.swap(0, Relaxed).min(u16::MAX as u32) as u16;
        let q_max = self.telem_decode_queue_max.swap(0, Relaxed).min(u16::MAX as u32) as u16;
        (samples, mft_max, q_max)
    }

    pub fn take(&self) -> StatsSnapshot {
        let avg = |s: &AtomicU64, n: &AtomicU64| {
            let s = s.swap(0, Relaxed);
            let n = n.swap(0, Relaxed);
            if n == 0 { 0.0 } else { s as f64 / n as f64 / 1000.0 }
        };
        StatsSnapshot {
            frames: self.frames.swap(0, Relaxed),
            bytes: self.bytes.swap(0, Relaxed),
            nacks: self.nacks.swap(0, Relaxed),
            dropped: self.dropped.swap(0, Relaxed),
            keyframe_requests: self.keyframe_requests.swap(0, Relaxed),
            rendered: self.rendered.swap(0, Relaxed),
            latency_max_ms: self.lat_max.swap(0, Relaxed) as f64 / 1000.0,
            latency_avg_ms: avg(&self.lat_sum, &self.lat_n),
            net_avg_ms: avg(&self.net_sum, &self.net_n),
            queue_avg_ms: avg(&self.queue_sum, &self.queue_n),
            decode_avg_ms: avg(&self.decode_sum, &self.decode_n),
            present_avg_ms: avg(&self.present_sum, &self.present_n),
            rtt_ms: self.rtt_us.load(Relaxed) as f64 / 1000.0,
            target_fps: self.target_fps.load(Relaxed),
            target_kbps: self.target_kbps.load(Relaxed),
            video_tcp: self.video_tcp_active.load(Relaxed),
        }
    }
}

/// NTP-style offset estimate from UDP ping/pong; keeps the lowest-RTT sample.
#[derive(Default)]
pub struct ClockSync {
    offset: AtomicI64,
    valid: AtomicBool,
    samples: Mutex<Vec<(u64, i64)>>,
}

impl ClockSync {
    fn add(&self, rtt: u64, offset: i64) {
        let mut s = self.samples.lock().unwrap();
        s.push((rtt, offset));
        if s.len() > 32 {
            s.remove(0);
        }
        if let Some(best) = s.iter().min_by_key(|(r, _)| *r) {
            self.offset.store(best.1, Relaxed);
            self.valid.store(true, Relaxed);
        }
    }

    pub fn is_valid(&self) -> bool {
        self.valid.load(Relaxed)
    }

    pub fn host_to_local(&self, host_us: u64) -> Option<u64> {
        if !self.valid.load(Relaxed) {
            return None;
        }
        let v = host_us as i64 - self.offset.load(Relaxed);
        (v >= 0).then_some(v as u64)
    }
}

/// One line in client.log (Windows) or stderr.
fn crumb(msg: &str) {
    crate::crumb(msg);
}

pub fn write_msg(s: &mut TcpStream, ty: u8, payload: &[u8]) -> io::Result<()> {
    let mut buf = Vec::with_capacity(payload.len() + 5);
    buf.extend_from_slice(&((payload.len() + 1) as u32).to_le_bytes());
    buf.push(ty);
    buf.extend_from_slice(payload);
    s.write_all(&buf)
}

fn fnv64(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

pub fn read_msg(s: &mut TcpStream) -> io::Result<(u8, Vec<u8>)> {
    let mut len = [0u8; 4];
    s.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len) as usize;
    if len == 0 || len > 1 << 20 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "bad message length"));
    }
    let mut body = vec![0u8; len];
    s.read_exact(&mut body)?;
    let ty = body[0];
    body.remove(0);
    Ok((ty, body))
}

/// Everything the UI thread needs to send input. Mouse moves go over UDP
/// (newest wins), everything that must not be lost goes over TCP.
pub struct InputSender {
    /// Messages for the "tcp-tx" thread. Callers (UDP thread, renderer, UI) never touch the
    /// socket themselves, so a slow or stuck TCP write can't freeze video reception.
    tcp: Mutex<Sender<Vec<u8>>>,
    udp: UdpSocket,
    host_udp: SocketAddr,
    token: u32,
    seq: AtomicU32,
    pressed: Mutex<HashMap<u16, std::time::Instant>>,
    stats: Arc<Stats>,
    last_kf_req_us: AtomicU64,
    /// Ctrl <-> Win swap; switchable during the session.
    pub swap_ctrl_cmd: AtomicBool,
    /// Hash of the privacy-screen picture last sent on this TCP connection (None = not synced yet,
    /// Some(None) = cleared/black, Some(Some(h)) = sent that picture).
    sent_privacy_image: Mutex<Option<Option<u64>>>,
}

impl InputSender {
    fn tcp_send(&self, ty: u8, payload: &[u8]) {
        let mut buf = Vec::with_capacity(payload.len() + 5);
        buf.extend_from_slice(&((payload.len() + 1) as u32).to_le_bytes());
        buf.push(ty);
        buf.extend_from_slice(payload);
        if let Ok(tx) = self.tcp.lock() {
            let _ = tx.send(buf);
        }
    }

    /// T_SMALL_PACKETS.
    fn small_packets(&self) {
        self.tcp_send(T_SMALL_PACKETS, &[1]);
    }

    pub fn mouse_move(&self, x: u16, y: u16) {
        let seq = self.seq.fetch_add(1, Relaxed).wrapping_add(1);
        let mut w = Writer::with_capacity(16);
        w.udp_header(U_MOUSE_MOVE, 0, self.token).u32(seq).u16(x).u16(y);
        let _ = self.udp.send_to(&w.0, self.host_udp);
    }

    pub fn mouse_button(&self, button: u8, down: bool, x: u16, y: u16) {
        let mut w = Writer::with_capacity(6);
        w.u8(button).u8(down as u8).u16(x).u16(y);
        self.tcp_send(T_MOUSE_BUTTON, &w.0);
    }

    /// Game mode: press/release wherever the remote pointer currently is.
    pub fn mouse_button_here(&self, button: u8, down: bool) {
        let mut w = Writer::with_capacity(6);
        w.u8(button).u8(down as u8 | 2).u16(0).u16(0);
        self.tcp_send(T_MOUSE_BUTTON, &w.0);
    }

    /// Game mode: raw mouse deltas.
    pub fn mouse_relative(&self, mut dx: i32, mut dy: i32) {
        while dx != 0 || dy != 0 {
            let sx = dx.clamp(i16::MIN as i32, i16::MAX as i32);
            let sy = dy.clamp(i16::MIN as i32, i16::MAX as i32);
            dx -= sx;
            dy -= sy;
            let seq = self.seq.fetch_add(1, Relaxed).wrapping_add(1);
            let mut w = Writer::with_capacity(16);
            w.udp_header(U_MOUSE_REL, 0, self.token).u32(seq).i16(sx as i16).i16(sy as i16);
            let _ = self.udp.send_to(&w.0, self.host_udp);
        }
    }

    /// Plain text for the remote clipboard.
    pub fn clipboard(&self, text: &str) {
        let mut w = Writer::with_capacity(text.len() + 1);
        w.u8(CLIP_TEXT).bytes(text.as_bytes());
        if w.0.len() < (1 << 20) - 16 {
            self.tcp_send(T_CLIPBOARD, &w.0);
        }
    }

    /// Announce copied files on the viewer's clipboard to the host (T_CLIPBOARD format 1).
    /// Only effective when `SessionInfo::file_clip_bidir` is true.
    pub fn clipboard_files(&self, clip: &crate::files::ClipFiles) {
        let payload = clip.encode();
        if payload.len() < (1 << 20) - 16 {
            self.tcp_send(T_CLIPBOARD, &payload);
        }
    }

    /// Press `keys` in order and release them in reverse, bypassing the Ctrl/Win swap
    /// (scancodes are what the Mac should see: 0xE05B = Command, 0x38 = Option, 0x1D = Control).
    pub fn combo(&self, keys: &[u16]) {
        for &k in keys {
            let mut w = Writer::with_capacity(3);
            w.u16(k).u8(1);
            self.tcp_send(T_KEY, &w.0);
        }
        for &k in keys.iter().rev() {
            let mut w = Writer::with_capacity(3);
            w.u16(k).u8(0);
            self.tcp_send(T_KEY, &w.0);
        }
    }

    /// Units of 1/120 wheel notch; dy > 0 scrolls up.
    pub fn scroll(&self, dx: i16, dy: i16) {
        let mut w = Writer::with_capacity(4);
        w.i16(dx).i16(dy);
        self.tcp_send(T_SCROLL, &w.0);
    }

    fn remap(&self, sc: u16) -> u16 {
        if !self.swap_ctrl_cmd.load(Relaxed) {
            return sc;
        }
        // Ctrl <-> Win so that Ctrl+C/V/Z on Windows become Cmd+C/V/Z on the Mac.
        match sc {
            0x001D => 0xE05B,
            0xE05B => 0x001D,
            0xE01D => 0xE05C,
            0xE05C => 0xE01D,
            x => x,
        }
    }

    /// `scancode`: PC Set-1, extended keys as 0xE0xx.
    pub fn key(&self, scancode: u16, down: bool) {
        let sc = self.remap(scancode);
        let repeat = {
            let mut p = self.pressed.lock().unwrap();
            let now = std::time::Instant::now();
            if down {
                match p.insert(sc, now) {
                    // Auto-repeat comes every <= 0.5 s after <= 1 s delay. An older entry means the
                    // key-up was lost (window switch, swallowed by another hook): lift it first so the
                    // Mac sees a fresh press instead of a "repeat" that input methods ignore.
                    Some(prev) if now.duration_since(prev) > std::time::Duration::from_millis(1100) => {
                        let msg = format!("key heal: sc=0x{sc:x} stuck {} ms", now.duration_since(prev).as_millis());
                        crate::crumb(&msg);
                        let mut w = Writer::with_capacity(3);
                        w.u16(sc).u8(0);
                        self.tcp_send(T_KEY, &w.0);
                        false
                    }
                    Some(_) => true,
                    None => false,
                }
            } else {
                p.remove(&sc);
                false
            }
        };
        let mut w = Writer::with_capacity(3);
        w.u16(sc).u8(down as u8 | (repeat as u8) << 1);
        self.tcp_send(T_KEY, &w.0);
    }

    /// Whether pressing `scancode` now (before the Ctrl/Win swap, as passed to `key`) would be the
    /// paste shortcut on a host running `host_os` (OS_WINDOWS / OS_MAC).
    pub fn is_paste(&self, scancode: u16, host_os: u8) -> bool {
        let held: Vec<u16> = self.pressed.lock().unwrap().keys().copied().collect();
        crate::files::is_paste_combo(&held, self.remap(scancode), host_os)
    }

    /// Lift every key we pressed (focus lost) so nothing sticks on the Mac.
    pub fn release_all(&self) {
        let keys: Vec<u16> = self.pressed.lock().unwrap().drain().map(|(k, _)| k).collect();
        for sc in keys {
            let mut w = Writer::with_capacity(3);
            w.u16(sc).u8(0);
            self.tcp_send(T_KEY, &w.0);
        }
        self.tcp_send(T_RELEASE_ALL, &[]);
    }

    /// The window's video area in physical pixels: the host streams at most that much
    /// (same aspect ratio), so a small window costs less and is shown 1:1 without rescaling.
    pub fn viewport(&self, w: u32, h: u32) {
        let mut wr = Writer::with_capacity(4);
        wr.u16(w.min(65535) as u16).u16(h.min(65535) as u16);
        self.tcp_send(T_VIEWPORT, &wr.0);
    }

    /// Sends (or clears, when `None` or empty) the picture for the host's privacy screen in
    /// chunks over the control TCP stream. Deduplicates unchanged images on the same connection.
    pub fn send_privacy_image(&self, bytes: Option<&[u8]>) {
        let data = bytes.filter(|b| !b.is_empty());
        let tag = data.map(fnv64);
        {
            let mut sent = self.sent_privacy_image.lock().unwrap();
            if *sent == Some(tag) {
                return;
            }
            // Nothing was sent yet and there is no picture: the host already defaults to black.
            if sent.is_none() && tag.is_none() {
                *sent = Some(None);
                return;
            }
            *sent = Some(tag);
        }
        match data {
            None => {
                let mut w = Writer::with_capacity(8);
                w.u32(0).u32(0);
                self.tcp_send(T_PRIVACY_IMAGE, &w.0);
            }
            Some(b) => {
                if b.len() as u64 > crate::config::PRIVACY_IMAGE_MAX || crate::config::picture_kind(b).is_none() {
                    return;
                }
                let total = b.len() as u32;
                let mut offset = 0usize;
                while offset < b.len() {
                    let end = (offset + PRIVACY_IMAGE_CHUNK).min(b.len());
                    let chunk = &b[offset..end];
                    let mut w = Writer::with_capacity(8 + chunk.len());
                    w.u32(total).u32(offset as u32).bytes(chunk);
                    self.tcp_send(T_PRIVACY_IMAGE, &w.0);
                    offset = end;
                }
            }
        }
    }

    /// Syncs the viewer's configured privacy-screen picture (from data_dir()) to the host if it
    /// hasn't been sent (or has changed) on this connection.
    pub fn sync_privacy_image(&self) {
        let bytes = crate::config::privacy_image_bytes();
        self.send_privacy_image(bytes.as_deref());
    }

    /// Privacy screen on the host (PRIVACY_MODE_*): its own displays go black (or show the
    /// viewer's picture) or go dark; the stream doesn't. `screen`: for PRIVACY_MODE_DISPLAYS_OFF,
    /// the virtual monitor a Windows host shows meanwhile (超级屏); None: this viewer's screen.
    pub fn privacy(&self, mode: u8, screen: Option<crate::session::Screen>) {
        if mode != PRIVACY_MODE_OFF {
            self.sync_privacy_image();
        }
        let mut w = Writer::with_capacity(8);
        w.u8(mode);
        if let Some((width, height, scale)) = screen.filter(|_| mode == PRIVACY_MODE_DISPLAYS_OFF) {
            w.u16(width).u16(height).u16(scale);
        }
        self.tcp_send(T_PRIVACY, &w.0);
    }

    /// Ask the host to send the files on its clipboard (over the file connection).
    pub fn file_pull(&self) {
        self.tcp_send(T_FILE_PULL, &[]);
    }

    pub fn set_visible(&self, visible: bool) {
        self.tcp_send(T_VISIBILITY, &[visible as u8]);
    }

    /// Immediate keyframe request (manual refresh or new stream start).
    pub fn request_keyframe(&self) {
        let now = now_us().max(1);
        self.last_kf_req_us.store(now, Relaxed);
        self.tcp_send(T_REQUEST_KEYFRAME, &[]);
        self.stats.record_keyframe_req();
    }

    /// Shared 200 ms rate-limited keyframe request used by both UDP reassembly and decoder.
    pub fn request_keyframe_throttled(&self) -> bool {
        let now = now_us().max(1);
        loop {
            let prev = self.last_kf_req_us.load(Relaxed);
            if prev != 0 && now.saturating_sub(prev) < KEYFRAME_COOLDOWN_US {
                return false;
            }
            if self.last_kf_req_us.compare_exchange_weak(prev, now, Relaxed, Relaxed).is_ok() {
                self.tcp_send(T_REQUEST_KEYFRAME, &[]);
                self.stats.record_keyframe_req();
                return true;
            }
        }
    }
}

/// Called on `udp-rx` with each complete frame, in place of sending it to `Client::frames`.
/// It must not block: it runs between packets, and the NACK timers run on that thread. The Mac
/// viewer only copies the frame and queues it for its display layer; going through the channel
/// to a thread of its own cost it a wake-up per frame, which on a busy Mac now and then took
/// several ms.
pub type FrameSink = Box<dyn FnMut(Frame) + Send>;

/// Where a consumer puts its FrameSink; `udp-rx` takes it with the next frame. Set it before
/// `signal_video_ready`, so no frame goes to the channel first.
#[derive(Clone, Default)]
pub struct FrameSinkSlot(Arc<Mutex<Option<FrameSink>>>);

impl FrameSinkSlot {
    pub fn set(&self, sink: FrameSink) {
        *self.0.lock().unwrap() = Some(sink);
    }
    fn take(&self) -> Option<FrameSink> {
        self.0.lock().unwrap().take()
    }
}

pub struct Client {
    pub info: SessionInfo,
    pub input: Arc<InputSender>,
    pub stats: Arc<Stats>,
    pub audio: Arc<AudioQueue>,
    pub frames: Receiver<Frame>,
    pub frame_sink: FrameSinkSlot,
    pub events: Receiver<Event>,
    pub closer: Closer,
}

impl Client {
    /// Signals `udp-rx` to send `U_HELLO` and start receiving video.
    pub fn signal_video_ready(&self) {
        self.stats.video_ready.store(true, Relaxed);
    }

    /// The control connection's socket (the Mac viewer asks which interface it uses).
    #[cfg(unix)]
    pub fn tcp_fd(&self) -> i32 {
        use std::os::unix::io::AsRawFd;
        self.closer.tcp.as_raw_fd()
    }
}

/// Receive threads must not wait behind the decoder or the UI: the highest priority an app
/// thread gets (Windows: time-critical; macOS: the user-interactive QoS class).
pub fn raise_thread_priority() {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL};
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
    }
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    unsafe {
        extern "C" {
            fn pthread_set_qos_class_self_np(qos: u32, relative_priority: i32) -> i32;
        }
        const QOS_CLASS_USER_INTERACTIVE: u32 = 0x21;
        pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0);
    }
}

/// A HelloAck too short to parse: not a uulan host of a compatible version.
const SHORT_HELLO_ACK: &str = "被控端的回复不完整：它可能不是 uulan，或两边的 uulan 版本不一致，请都更新到最新版";
/// No HelloAck in 15 s.
const HELLO_ACK_TIMEOUT: &str = "等了 15 秒被控端还没有回应：对方电脑可能卡住了或网络很差，请稍后再试";
/// Closed without a HelloAck: hosts before the refusal reasons, or not uulan at all.
const HELLO_ACK_CLOSED: &str = "被控端没有回应就断开了连接：对方的 uulan 可能太旧，请两边都更新到最新版后再试";

/// The Hello message. After the password, optional and in this order (older hosts stop reading
/// early): the window's video area (0×0 = none), then the screen it is shown on.
fn hello(p: &Params) -> Vec<u8> {
    let pw = p.password.as_bytes();
    let flags = if p.cursor_in_video { F_CURSOR_IN_VIDEO } else { 0 }
        | if p.audio { F_AUDIO } else { 0 }
        | if p.clipboard { F_CLIPBOARD | F_FILE_CLIP | F_FILE_CLIP_BIDIR } else { 0 }
        | F_TELEMETRY
        | F_FILE_BROWSE
        | if p.chroma_444 { F_CHROMA_444 } else { 0 };
    let mut w = Writer::default();
    w.u16(VERSION)
        .u16(p.width)
        .u16(p.height)
        .u16(p.fps)
        .u32(p.bitrate_kbps)
        .u8(p.hevc as u8)
        .u8(flags)
        .u32(p.display_id)
        .u16(pw.len() as u16)
        .bytes(pw);
    let viewport = p.viewport.filter(|v| v.0 > 0 && v.1 > 0);
    let screen = p.screen.filter(|s| s.0 > 0 && s.1 > 0);
    if viewport.is_some() || screen.is_some() || p.regions {
        let (vw, vh) = viewport.unwrap_or((0, 0));
        w.u16(vw).u16(vh);
    }
    if screen.is_some() || p.regions {
        let (sw, sh, scale) = screen.unwrap_or((0, 0, 0));
        w.u16(sw).u16(sh).u16(scale);
    }
    // The stream trailer: the HelloAck then ends with what was granted.
    if p.regions {
        w.u32(crate::regions::CAP_REGIONS | crate::regions::CAP_TIERS);
    }
    w.0
}

pub fn connect(host: &str, port: u16, p: &Params) -> Result<Client> {
    let addr = (host, port)
        .to_socket_addrs()
        .ok()
        .and_then(|mut a| a.find(|a| a.is_ipv4()))
        .ok_or_else(|| anyhow!(crate::session::host_not_found(host)))?;
    // Shown to the user as is (every viewer).
    let mut tcp = TcpStream::connect_timeout(&addr, Duration::from_secs(5))
        .map_err(|e| anyhow!(crate::session::connect_failed(addr, &e)))?;
    tcp.set_nodelay(true)?;

    write_msg(&mut tcp, T_HELLO, &hello(p))?;

    let (body, early_events) = read_hello_ack(&mut tcp)?;
    let mut r = Reader::new(&body);
    let status = r.u8().ok_or_else(|| anyhow!(SHORT_HELLO_ACK))?;
    if status != 0 {
        bail!("{}", crate::session::hello_refused(status, r.rest()));
    }
    let parse = || -> Option<SessionInfo> {
        let mut r = Reader::new(&body[1..]);
        Some(SessionInfo {
            addr,
            token: r.u32()?,
            udp_port: r.u16()?,
            width: r.u16()? as u32,
            height: r.u16()? as u32,
            fps: r.u16()? as u32,
            bitrate_kbps: r.u32()?,
            hevc: r.u8()? == 1,
            chroma_444: false,
            video_transport: p.video_transport,
            video_tcp: false,
            audio: false,
            clipboard: false,
            file_clip: false,
            file_clip_bidir: false,
            file_browse: false,
            cursor_in_video: false,
            telemetry: false,
            display_id: 0,
            displays: Vec::new(),
            host_name: String::new(),
            host_os: OS_MAC,
            caps: 0,
            regions: false,
        })
        .and_then(|mut info| {
            let granted = r.u8()?;
            info.audio = granted & F_AUDIO != 0;
            info.clipboard = granted & F_CLIPBOARD != 0;
            info.file_clip = granted & F_FILE_CLIP != 0 && info.clipboard;
            info.file_clip_bidir = granted & F_FILE_CLIP_BIDIR != 0 && info.file_clip;
            info.file_browse = granted & F_FILE_BROWSE != 0;
            info.cursor_in_video = granted & F_CURSOR_IN_VIDEO != 0;
            info.telemetry = granted & F_TELEMETRY != 0;
            info.chroma_444 = granted & F_CHROMA_444 != 0;
            info.display_id = r.u32()?;
            info.displays = read_displays(&mut r)?;
            info.host_name = r.str8()?;
            info.host_os = r.u8().unwrap_or(OS_MAC);
            info.caps = r.u32().unwrap_or_else(|| legacy_caps(info.host_os));
            let stream = if p.regions { r.u32().unwrap_or(0) } else { 0 };
            info.regions = stream & crate::regions::CAP_TIERS != 0 && info.hevc && !info.chroma_444;
            Some(info)
        })
    };
    let mut info = parse().ok_or_else(|| anyhow!(SHORT_HELLO_ACK))?;

    let initial_video_tcp = if p.video_transport == VideoTransport::Tcp {
        match connect_video_tcp(addr, info.token) {
            Ok(s) => {
                info.video_tcp = true;
                Some(s)
            }
            Err(e) => {
                crumb(&format!("TCP video unavailable ({e:#}), falling back to UDP"));
                None
            }
        }
    } else {
        None
    };

    let sock = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::DGRAM, Some(socket2::Protocol::UDP))?;
    // Big enough for a 4K keyframe burst; macOS caps it at kern.ipc.maxsockbuf (8 MB).
    for mb in [16, 8, 6, 4, 2] {
        if sock.set_recv_buffer_size(mb << 20).is_ok() {
            break;
        }
    }
    let _ = sock.set_send_buffer_size(1 << 20);
    let _ = sock.set_tos(0xB8);
    sock.bind(&SocketAddr::from(([0, 0, 0, 0], 0)).into())?;
    let udp: UdpSocket = sock.into();
    udp.set_read_timeout(Some(Duration::from_millis(2)))?;
    let host_udp = SocketAddr::new(addr.ip(), info.udp_port);

    let stats = Arc::new(Stats::default());
    stats.target_fps.store(info.fps.max(1), Relaxed);
    stats.target_kbps.store(info.bitrate_kbps, Relaxed);
    stats.video_tcp_active.store(info.video_tcp, Relaxed);
    let audio = Arc::new(AudioQueue::default());
    let stop = Arc::new(AtomicBool::new(false));
    let closer_video_tcp = Arc::new(Mutex::new(
        initial_video_tcp.as_ref().and_then(|s| s.try_clone().ok()),
    ));
    let closer = Closer {
        stop: stop.clone(),
        tcp: tcp.try_clone()?,
        video_tcp: closer_video_tcp.clone(),
    };
    let (tcp_tx, tcp_rx) = channel::<Vec<u8>>();
    {
        let mut w = tcp.try_clone()?;
        std::thread::Builder::new().name("tcp-tx".into()).spawn(move || {
            while let Ok(msg) = tcp_rx.recv() {
                let t0 = Instant::now();
                if w.write_all(&msg).is_err() {
                    // Wake tcp-rx immediately instead of leaving it blocked on silent link loss.
                    let _ = w.shutdown(std::net::Shutdown::Both);
                    break;
                }
                let ms = t0.elapsed().as_millis();
                if ms >= 50 {
                    crumb(&format!("tcp write of {} bytes took {ms} ms", msg.len()));
                }
            }
        })?;
    }
    let input_bind: SocketAddr = match host_udp {
        SocketAddr::V4(_) => SocketAddr::from(([0, 0, 0, 0], 0)),
        SocketAddr::V6(_) => SocketAddr::from(([0u16; 8], 0)),
    };
    let input_udp = UdpSocket::bind(input_bind).context("bind input UDP socket")?;
    input_udp.set_nonblocking(true)?;
    let input = Arc::new(InputSender {
        tcp: Mutex::new(tcp_tx),
        udp: input_udp,
        host_udp,
        token: info.token,
        seq: AtomicU32::new(0),
        pressed: Mutex::new(HashMap::new()),
        stats: stats.clone(),
        last_kf_req_us: AtomicU64::new(0),
        // Ctrl<->Win only makes Ctrl+C mean Cmd+C on a Mac; a Windows host gets keys as they are.
        swap_ctrl_cmd: AtomicBool::new(p.swap_ctrl_cmd && info.host_os == OS_MAC),
        sent_privacy_image: Mutex::new(None),
    });

    let (ev_tx, ev_rx) = channel();
    for ev in early_events {
        let _ = ev_tx.send(ev);
    }
    let control_tcp_for_video = tcp.try_clone()?;

    let notices = ev_tx.clone();
    {
        let mut tcp = tcp;
        let stop = stop.clone();
        let stats = stats.clone();
        let ev_tx = ev_tx.clone();
        let closer_video_tcp = closer_video_tcp.clone();
        std::thread::Builder::new().name("tcp-rx".into()).spawn(move || {
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            raise_thread_priority();
            let mut last_targets_rev: Option<u32> = None;
            let reason = loop {
                if stop.load(Relaxed) {
                    return; // closed on purpose: no Disconnected event
                }
                match read_msg(&mut tcp) {
                    Ok((ty, body)) => {
                        if ty == T_STREAM_SIZE && body.len() >= 8 {
                            let mut r = Reader::new(&body);
                            if let (Some(w), Some(h), Some(id)) = (r.u16(), r.u16(), r.u32()) {
                                stats.pending_size.store((w as u64) << 48 | (h as u64) << 32 | id as u64, Relaxed);
                            }
                            continue;
                        }
                        if let Some(ev) = parse_event(ty, &body) {
                            if let Event::StreamTargets { fps, kbps, revision, .. } = &ev {
                                let accept = last_targets_rev.map_or(true, |prev| *revision >= prev);
                                if accept {
                                    last_targets_rev = Some(*revision);
                                    if *fps > 0 {
                                        stats.target_fps.store(*fps as u32, Relaxed);
                                    }
                                    if *kbps > 0 {
                                        stats.target_kbps.store(*kbps, Relaxed);
                                    }
                                }
                            }
                            if ev_tx.send(ev).is_err() {
                                break "receiver gone".to_string();
                            }
                        }
                    }
                    Err(e) => break crate::session::connection_broke(&e),
                }
            };
            if stop.swap(true, Relaxed) {
                return;
            }
            if let Some(v) = closer_video_tcp.lock().unwrap().as_ref() {
                let _ = v.shutdown(std::net::Shutdown::Both);
            }
            let _ = ev_tx.send(Event::Disconnected(reason));
        })?;
    }

    let (frame_tx, frame_rx) = channel();
    let frame_sink = FrameSinkSlot::default();
    let frame_out = Arc::new(Mutex::new(FrameOutput {
        tx: frame_tx,
        sink_slot: frame_sink.clone(),
        sink: None,
    }));
    let clock = Arc::new(ClockSync::default());
    let last_delivered = Arc::new(AtomicU32::new(0));

    if let Some(video_sock) = initial_video_tcp {
        let tcp_rx = TcpVideoRx {
            sock: video_sock,
            regions: info.regions,
            frame_out: frame_out.clone(),
            stats: stats.clone(),
            clock: clock.clone(),
            last_delivered: last_delivered.clone(),
            stop: stop.clone(),
            control_tcp: control_tcp_for_video.try_clone()?,
            ev_tx: ev_tx.clone(),
            activate_on_keyframe: false,
        };
        std::thread::Builder::new().name("tcp-video-rx".into()).spawn(move || tcp_rx.run())?;
    }

    let auto_ctx = (p.video_transport == VideoTransport::Auto).then(|| AutoSwitchCtx {
        control_addr: addr,
        token: info.token,
        regions: info.regions,
        frame_out: frame_out.clone(),
        clock: clock.clone(),
        last_delivered: last_delivered.clone(),
        closer_video_tcp,
        control_tcp: control_tcp_for_video,
        ev_tx,
    });

    let mut rx = UdpRx::new_shared(
        udp,
        host_udp,
        info.token,
        info.telemetry,
        input.clone(),
        audio.clone(),
        stop,
        frame_out,
        clock,
        last_delivered,
        auto_ctx,
        notices,
    );
    rx.regions = info.regions;
    if !stats.video_tcp_active.load(Relaxed)
        && (std::env::var_os("UULAN_SMALL_PACKETS").is_some() || SMALL_PACKET_HOSTS.lock().unwrap().contains(&addr.ip()))
    {
        rx.ask_small_packets(now_us());
    }
    std::thread::Builder::new().name("udp-rx".into()).spawn(move || rx.run())?;

    Ok(Client { info, input, stats, audio, frames: frame_rx, frame_sink, events: ev_rx, closer })
}

fn read_hello_ack(tcp: &mut TcpStream) -> Result<(Vec<u8>, Vec<Event>)> {
    // Older Mac hosts (<= v0.4.0) started CursorMonitor before sending T_HELLO_ACK, so
    // T_CURSOR_SHAPE (0x07) / T_CURSOR_SET (0x08) could arrive ahead of T_HELLO_ACK.
    // Buffer a small number of those early cursor messages within the same 15 s deadline.
    const MAX_EARLY: usize = 16;
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut early = Vec::new();
    let mut skipped = 0usize;
    let res = loop {
        let Some(rem) = deadline.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()) else {
            break Err(anyhow!(HELLO_ACK_TIMEOUT));
        };
        tcp.set_read_timeout(Some(rem))?;
        let (ty, body) = match read_msg(tcp) {
            Ok(m) => m,
            Err(e) => {
                break Err(match e.kind() {
                    io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => anyhow!(HELLO_ACK_TIMEOUT),
                    io::ErrorKind::UnexpectedEof => anyhow!(HELLO_ACK_CLOSED),
                    io::ErrorKind::InvalidData => anyhow!(SHORT_HELLO_ACK),
                    _ => anyhow!(crate::session::connection_broke(&e)),
                })
            }
        };
        if ty == T_HELLO_ACK {
            break Ok((body, early));
        }
        if matches!(ty, T_CURSOR_SHAPE | T_CURSOR_SET) && skipped < MAX_EARLY {
            skipped += 1;
            if let Some(ev) = parse_event(ty, &body) {
                early.push(ev);
            }
            continue;
        }
        break Err(anyhow!("被控端的回复无法识别（类型 {ty:#04x}）：它可能不是 uulan，或两边的 uulan 版本不一致，请都更新到最新版"));
    };
    let _ = tcp.set_read_timeout(None);
    res
}

/// Connects a dedicated TCP video socket to the host's control port and completes VIDEO_HELLO.
fn connect_video_tcp(addr: SocketAddr, token: u32) -> Result<TcpStream> {
    let mut sock = TcpStream::connect_timeout(&addr, Duration::from_secs(3))?;
    sock.set_nodelay(true)?;
    let sr = socket2::SockRef::from(&sock);
    for mb in [4, 2, 1] {
        if sr.set_recv_buffer_size(mb << 20).is_ok() {
            break;
        }
    }
    sock.set_write_timeout(Some(Duration::from_secs(3)))?;
    write_msg(&mut sock, VIDEO_HELLO, &token.to_le_bytes())?;
    sock.set_write_timeout(None)?;
    sock.set_read_timeout(Some(Duration::from_secs(3)))?;
    let (ty, body) = read_msg(&mut sock)?;
    sock.set_read_timeout(None)?;
    if ty != VIDEO_HELLO {
        bail!("unexpected VIDEO_HELLO reply type {ty:#x}");
    }
    match body.first().copied() {
        Some(0) => Ok(sock),
        Some(s) => bail!("host rejected VIDEO_HELLO (status {s})"),
        None => bail!("short VIDEO_HELLO reply"),
    }
}

struct FrameOutput {
    tx: Sender<Frame>,
    sink_slot: FrameSinkSlot,
    sink: Option<FrameSink>,
}

impl FrameOutput {
    fn send(&mut self, f: Frame) {
        if self.sink.is_none() {
            self.sink = self.sink_slot.take();
        }
        match &mut self.sink {
            Some(sink) => sink(f),
            None => {
                let _ = self.tx.send(f);
            }
        }
    }
}

struct AutoSwitchCtx {
    control_addr: SocketAddr,
    token: u32,
    regions: bool,
    frame_out: Arc<Mutex<FrameOutput>>,
    clock: Arc<ClockSync>,
    last_delivered: Arc<AtomicU32>,
    closer_video_tcp: Arc<Mutex<Option<TcpStream>>>,
    control_tcp: TcpStream,
    ev_tx: Sender<Event>,
}

/// Detects sustained cross-ISP UDP QoS / UDP blocking on 500 ms telemetry boundaries so `Auto`
/// mode can hot-switch video to TCP without false-triggering on brief Wi-Fi AWDL stalls.
#[derive(Default)]
struct AutoTcpDetector {
    bad_windows: u32,
    severe_windows: u32,
    prev_exp: u32,
    prev_miss: u32,
    prev_drops: u32,
    prev_kf: u32,
    initialized: bool,
}

impl AutoTcpDetector {
    fn check_startup(hello_sent: bool, first_hello_us: u64, first_video_us: u64, now_us: u64) -> Option<&'static str> {
        if hello_sent && first_video_us == 0 && first_hello_us != 0 && now_us.saturating_sub(first_hello_us) >= 2_000_000 {
            Some("no UDP video packets for 2 s")
        } else {
            None
        }
    }

    fn on_window(&mut self, exp: u32, miss: u32, drops: u32, kf: u32) -> Option<&'static str> {
        if !self.initialized {
            self.initialized = true;
            self.prev_exp = exp;
            self.prev_miss = miss;
            self.prev_drops = drops;
            self.prev_kf = kf;
            return None;
        }
        let d_exp = exp.wrapping_sub(self.prev_exp);
        let d_miss = miss.wrapping_sub(self.prev_miss).min(d_exp);
        let d_drops = drops.wrapping_sub(self.prev_drops);
        let d_kf = kf.wrapping_sub(self.prev_kf);
        self.prev_exp = exp;
        self.prev_miss = miss;
        self.prev_drops = drops;
        self.prev_kf = kf;

        if d_exp < 80 {
            return None;
        }
        let loss = d_miss as f64 / d_exp as f64;
        if loss > 0.25 {
            self.severe_windows += 1;
            self.bad_windows += 1;
        } else if loss > 0.10 && (d_drops > 0 || d_kf > 0) {
            self.severe_windows = 0;
            self.bad_windows += 1;
        } else {
            self.severe_windows = 0;
            self.bad_windows = self.bad_windows.saturating_sub(1);
        }
        if self.severe_windows >= 4 {
            Some("sustained severe UDP loss (>25% for 2 s)")
        } else if self.bad_windows >= 6 {
            Some("sustained UDP loss with frame drops (>10% for 3 s)")
        } else {
            None
        }
    }
}

struct TcpVideoRx {
    sock: TcpStream,
    regions: bool,
    frame_out: Arc<Mutex<FrameOutput>>,
    stats: Arc<Stats>,
    clock: Arc<ClockSync>,
    last_delivered: Arc<AtomicU32>,
    stop: Arc<AtomicBool>,
    control_tcp: TcpStream,
    ev_tx: Sender<Event>,
    /// True during an Auto hot-switch: wait for the first TCP keyframe before flipping
    /// `stats.video_tcp_active` so UDP frames keep playing cleanly during the handoff.
    activate_on_keyframe: bool,
}

impl TcpVideoRx {
    fn run(mut self) {
        raise_thread_priority();
        while !self.stats.video_ready.load(Relaxed) {
            if self.stop.load(Relaxed) {
                return;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        if let Err(e) = write_msg(&mut self.sock, VIDEO_READY, &[]) {
            self.on_disconnect(crate::session::connection_broke(&e));
            return;
        }
        let mut got_key = false;
        let mut len_buf = [0u8; 4];
        let mut hdr = [0u8; TCP_VIDEO_FRAME_HEADER];
        loop {
            if self.stop.load(Relaxed) {
                return;
            }
            if let Err(e) = self.sock.read_exact(&mut len_buf) {
                self.on_disconnect(crate::session::connection_broke(&e));
                return;
            }
            let first_pkt_us = now_us();
            let len = u32::from_le_bytes(len_buf) as usize;
            if len < TCP_VIDEO_FRAME_HEADER || len > MAX_VIDEO_FRAME {
                self.on_disconnect(format!("视频数据异常（长度 {len}）"));
                return;
            }
            if let Err(e) = self.sock.read_exact(&mut hdr) {
                self.on_disconnect(crate::session::connection_broke(&e));
                return;
            }
            let ty = hdr[0];
            let flags = hdr[1];
            let fid = u32::from_le_bytes([hdr[2], hdr[3], hdr[4], hdr[5]]);
            let cap = u64::from_le_bytes([hdr[6], hdr[7], hdr[8], hdr[9], hdr[10], hdr[11], hdr[12], hdr[13]]);
            let payload_len = len - TCP_VIDEO_FRAME_HEADER;
            let mut data = vec![0u8; payload_len];
            if let Err(e) = self.sock.read_exact(&mut data) {
                self.on_disconnect(crate::session::connection_broke(&e));
                return;
            }
            if ty != VIDEO_FRAME {
                continue;
            }
            let assembled_us = now_us();
            let key = flags & VIDEO_F_KEY != 0;
            let region = flags & VIDEO_F_REGION != 0;
            if region && (key || !self.regions) {
                continue;
            }
            self.stats.bytes.fetch_add(payload_len as u64, Relaxed);
            if !got_key {
                if !key || region {
                    continue;
                }
                got_key = true;
            }
            let capture_us = self.clock.host_to_local(cap);
            self.stats.record_reasm(assembled_us.saturating_sub(first_pkt_us));
            if let Some(c) = capture_us {
                if first_pkt_us >= c {
                    self.stats.record_cap_to_rx(first_pkt_us - c);
                }
                if assembled_us > c {
                    self.stats.net_sum.fetch_add(assembled_us - c, Relaxed);
                    self.stats.net_n.fetch_add(1, Relaxed);
                }
            }
            self.stats.record_frame_rx();
            self.last_delivered.store(fid, Relaxed);
            let f = Frame {
                id: fid,
                key,
                region,
                data,
                capture_us,
                first_pkt_us,
                assembled_us,
                had_nack: false,
            };
            let mut out = self.frame_out.lock().unwrap();
            if self.activate_on_keyframe {
                self.activate_on_keyframe = false;
                self.stats.video_tcp_active.store(true, Relaxed);
                crumb(&format!("auto video transport switched to TCP at keyframe {fid}"));
            }
            out.send(f);
        }
    }

    fn on_disconnect(&self, reason: String) {
        if self.stop.swap(true, Relaxed) {
            return;
        }
        let _ = self.control_tcp.shutdown(std::net::Shutdown::Both);
        let _ = self.ev_tx.send(Event::Disconnected(reason));
    }
}

fn parse_event(ty: u8, body: &[u8]) -> Option<Event> {
    let mut r = Reader::new(body);
    match ty {
        T_CURSOR_SHAPE => {
            let id = r.u32()?;
            let hot_x = r.u16()?;
            let hot_y = r.u16()?;
            let w = r.u16()?;
            let h = r.u16()?;
            let bgra = r.bytes(w as usize * h as usize * 4)?.to_vec();
            Some(Event::CursorShape { id, hot_x, hot_y, w, h, bgra })
        }
        T_CURSOR_SET => Some(Event::CursorSet(r.u32()?)),
        T_BYE => Some(Event::Bye(r.u8()?)),
        T_STREAM_TARGETS => {
            if body.len() != 12 {
                return None;
            }
            let schema = r.u8()?;
            if schema != STREAM_TARGETS_SCHEMA {
                return None;
            }
            let reason = r.u8()?;
            let fps = r.u16()?;
            let kbps = r.u32()?;
            let revision = r.u32()?;
            Some(Event::StreamTargets { reason, fps, kbps, revision })
        }
        T_CLIPBOARD => match r.u8()? {
            CLIP_TEXT => Some(Event::Clipboard(String::from_utf8_lossy(r.rest()).into_owned())),
            f @ (CLIP_FILES | CLIP_IMAGE) => {
                crate::files::ClipFiles::decode_msg(&[&[f][..], r.rest()].concat()).map(Event::ClipboardFiles)
            }
            _ => None,
        },
        T_PRIVACY => Some(Event::Privacy(r.u8()?)),
        T_SECURE_DESKTOP => Some(Event::SecureDesktop(r.u8()? != 0)),
        T_INPUT_BLOCKED => Some(Event::InputBlocked(match r.u8()? {
            0 => None,
            _ => Some(String::from_utf8_lossy(r.rest()).into_owned()),
        })),
        T_HOST_ERROR => {
            let retry = r.u8()? & HOST_ERROR_RETRY != 0;
            let text = String::from_utf8_lossy(r.rest()).trim().to_string();
            (!text.is_empty()).then_some(Event::HostError { retry, text })
        }
        T_CHROMA => Some(Event::Chroma(r.u8()? != 0)),
        _ => None,
    }
}

/// One frame being reassembled. `count == 0` means "known missing, no packet seen yet".
struct Asm {
    count: u16,
    /// Bytes per fragment (all but the last).
    unit: usize,
    got: u16,
    have: Vec<bool>,
    counted_missing: Vec<bool>,
    whole_frame_missed: bool,
    data: Vec<u8>,
    last_len: usize,
    key: bool,
    region: bool,
    cap: u64,
    first_seen: u64,
    last_nack: u64,
    nacks: u8,
    /// Highest fragment index received + 1 (0 = none yet).
    hi: u16,
    /// `hi` as of the previous tick: a hole below it is a loss, not a packet still on the wire.
    prev_hi: u16,
    /// Link-alive time (UdpRx::alive_now) when the frame was first known / a fragment last arrived.
    first_alive: u64,
    last_rx_alive: u64,
    /// When each fragment was last NACKed, link-alive time (0 = never). `last_nack` too.
    nacked_at: Vec<u64>,
    /// NACKs sent per fragment: the retry interval doubles each time, at most NACK_TRIES.
    nack_tries: Vec<u8>,
}

impl Asm {
    fn placeholder(now: u64, alive: u64) -> Self {
        Asm {
            count: 0,
            unit: MAX_PAYLOAD,
            got: 0,
            have: Vec::new(),
            counted_missing: Vec::new(),
            whole_frame_missed: false,
            data: Vec::new(),
            last_len: 0,
            key: false,
            region: false,
            cap: 0,
            first_seen: now,
            last_nack: 0,
            nacks: 0,
            hi: 0,
            prev_hi: 0,
            first_alive: alive,
            last_rx_alive: 0,
            nacked_at: Vec::new(),
            nack_tries: Vec::new(),
        }
    }
    fn init(&mut self, count: u16, unit: usize, stats: &Stats) {
        self.count = count;
        self.unit = unit;
        self.have = vec![false; count as usize];
        self.counted_missing = vec![self.whole_frame_missed; count as usize];
        self.nacked_at = vec![0; count as usize];
        self.nack_tries = vec![0; count as usize];
        self.data = vec![0; count as usize * unit];
        stats.add_pkts_expected(count as u32, self.big());
        if self.whole_frame_missed {
            stats.add_pkts_missing_orig(count as u32, self.big());
        }
    }
    fn complete(&self) -> bool {
        self.count > 0 && self.got == self.count
    }
    fn big(&self) -> bool {
        self.count > BIG_FRAME_PKTS
    }
    fn count_remaining_missing(&mut self, stats: &Stats) {
        if self.count == 0 {
            return;
        }
        let mut newly = 0u32;
        for i in 0..self.count as usize {
            if !self.have[i] && !self.counted_missing[i] {
                self.counted_missing[i] = true;
                newly += 1;
            }
        }
        stats.add_pkts_missing_orig(newly, self.big());
    }
}

struct UdpRx {
    /// Region packets were granted: others are dropped.
    regions: bool,
    sock: UdpSocket,
    host: SocketAddr,
    token: u32,
    telemetry_enabled: bool,
    telem_seq: u32,
    frames: BTreeMap<u32, Asm>,
    next: Option<u32>,
    max_seen: u32,
    /// Highest frame the host has finished sending (U_HEARTBEAT: hosts send one right after each
    /// frame, and every 20 ms when idle). Whatever of it is still missing was lost, not still on
    /// the wire, so it is NACKed at once instead of when the next frame shows up.
    sent_through: u32,
    /// Run `tick` now rather than at the next 1 ms (a heartbeat reported a frame still missing).
    tick_now: bool,
    waiting_key: bool,
    first_video_us: u64,
    first_activity_us: u64,
    first_hello_us: u64,
    hello_sent: bool,
    last_hello: u64,
    last_ping: u64,
    last_telemetry: u64,
    last_auto_check: u64,
    last_tick: u64,
    last_delivered: Arc<AtomicU32>,
    /// Smallest-recent RTT for the NACK timers (one late pong must not stretch them).
    rtt_us: u64,
    /// Link-alive clock: follows the wall clock while packets keep arriving, but a silence adds
    /// at most ALIVE_GAP_US. A Mac's Wi-Fi radio leaves the AP's channel for ~90 ms every ~0.5 s
    /// (AWDL); nothing arrives then and our NACKs wait in its queue. NACK retries and give-up
    /// timers run on this clock, so a stall doesn't become duplicate NACKs and dropped frames.
    last_rx_us: u64,
    alive_at_rx: u64,
    /// NACK -> repair delay (link-alive µs), following its recent peak: after a stall the AP
    /// sends its backlog first, so repairs take several RTTs and retrying sooner duplicates them.
    repair_us: u64,
    frame_out: Arc<Mutex<FrameOutput>>,
    #[cfg(test)]
    sink_slot: FrameSinkSlot,
    input: Arc<InputSender>,
    stats: Arc<Stats>,
    clock: Arc<ClockSync>,
    audio: Arc<AudioQueue>,
    stop: Arc<AtomicBool>,
    auto_ctx: Option<AutoSwitchCtx>,
    auto_detector: AutoTcpDetector,
    notices: Sender<Event>,
    /// A full-size fragment is missing since then and none has arrived after it (0 = none is), and
    /// the heartbeats received meanwhile.
    big_lost_us: u64,
    big_lost_heartbeats: u32,
    /// When the host was asked for small packets (0 = it wasn't), and whether it sent some.
    small_asked_us: u64,
    small_seen: bool,
    small_told: bool,
    /// Debug: drop this fraction of incoming video packets (UULAN_DROP=percent).
    drop_rate: f64,
    /// Debug: drop video packets that don't fit this MTU (UULAN_MTU=bytes).
    mtu: usize,
    rng: u64,
}

const ALIVE_GAP_US: u64 = 2000;

impl UdpRx {
    #[cfg(test)]
    fn new(
        sock: UdpSocket,
        host: SocketAddr,
        token: u32,
        telemetry_enabled: bool,
        input: Arc<InputSender>,
        audio: Arc<AudioQueue>,
        stop: Arc<AtomicBool>,
        notices: Sender<Event>,
    ) -> (Self, Receiver<Frame>) {
        let (tx, frames) = channel();
        let sink_slot = FrameSinkSlot::default();
        let frame_out = Arc::new(Mutex::new(FrameOutput {
            tx,
            sink_slot: sink_slot.clone(),
            sink: None,
        }));
        let rx = Self::new_shared(
            sock,
            host,
            token,
            telemetry_enabled,
            input,
            audio,
            stop,
            frame_out,
            Arc::new(ClockSync::default()),
            Arc::new(AtomicU32::new(0)),
            None,
            notices,
        );
        (rx, frames)
    }

    #[allow(clippy::too_many_arguments)]
    fn new_shared(
        sock: UdpSocket,
        host: SocketAddr,
        token: u32,
        telemetry_enabled: bool,
        input: Arc<InputSender>,
        audio: Arc<AudioQueue>,
        stop: Arc<AtomicBool>,
        frame_out: Arc<Mutex<FrameOutput>>,
        clock: Arc<ClockSync>,
        last_delivered: Arc<AtomicU32>,
        auto_ctx: Option<AutoSwitchCtx>,
        notices: Sender<Event>,
    ) -> Self {
        #[cfg(test)]
        let sink_slot = frame_out.lock().unwrap().sink_slot.clone();
        UdpRx {
            regions: false,
            sock,
            host,
            token,
            telemetry_enabled,
            telem_seq: 0,
            frames: BTreeMap::new(),
            next: None,
            max_seen: 0,
            sent_through: 0,
            tick_now: false,
            waiting_key: false,
            first_video_us: 0,
            first_activity_us: 0,
            first_hello_us: 0,
            hello_sent: false,
            last_hello: 0,
            last_ping: 0,
            last_telemetry: 0,
            last_auto_check: 0,
            last_tick: 0,
            rtt_us: 0,
            last_rx_us: 0,
            alive_at_rx: 0,
            repair_us: 0,
            last_delivered,
            frame_out,
            #[cfg(test)]
            sink_slot,
            stats: input.stats.clone(),
            input,
            clock,
            audio,
            stop,
            auto_ctx,
            auto_detector: AutoTcpDetector::default(),
            notices,
            big_lost_us: 0,
            big_lost_heartbeats: 0,
            small_asked_us: 0,
            small_seen: false,
            small_told: false,
            mtu: std::env::var("UULAN_MTU").ok().and_then(|v| v.parse().ok()).unwrap_or(usize::MAX),
            drop_rate: std::env::var("UULAN_DROP").ok().and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0) / 100.0,
            rng: 0x9E37_79B9_7F4A_7C15 ^ now_us(),
        }
    }

    fn alive_now(&self, now: u64) -> u64 {
        if self.last_rx_us == 0 {
            now
        } else {
            self.alive_at_rx + now.saturating_sub(self.last_rx_us).min(ALIVE_GAP_US)
        }
    }

    fn note_repair(&mut self, d: u64) {
        let d = d.min(100_000);
        // Peak-hold with a slow decay: one quick repair must not undo a slow one.
        self.repair_us = d.max(self.repair_us - self.repair_us / 16);
    }

    fn simulated_loss(&mut self) -> bool {
        if self.drop_rate <= 0.0 {
            return false;
        }
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        (self.rng % 1_000_000) as f64 / 1_000_000.0 < self.drop_rate
    }

    fn ask_small_packets(&mut self, now: u64) {
        self.small_asked_us = now.max(1);
        self.input.small_packets();
    }

    /// Full-size fragments are known to be missing (NACKed, or frames nothing came of).
    fn note_big_lost(&mut self, now: u64) {
        if self.big_lost_us == 0 {
            self.big_lost_us = now.max(1);
            self.big_lost_heartbeats = 0;
        }
    }

    /// A path with a small MTU (VPN, tunnel) can drop every full-size packet without a word: the
    /// connection is up and small packets arrive, but the picture stays black. Ask for small ones.
    fn check_packet_size(&mut self, now: u64) {
        if self.stats.video_tcp_active.load(Relaxed) || self.big_lost_us == 0 || self.small_seen {
            return;
        }
        if self.small_asked_us == 0 {
            if now.saturating_sub(self.big_lost_us) >= BIG_LOST_US && self.big_lost_heartbeats >= BIG_LOST_HEARTBEATS {
                crumb("full-size video packets never arrive, small ones do: asking for small packets");
                self.ask_small_packets(now);
            }
        } else if !self.small_told && now.saturating_sub(self.small_asked_us.max(self.big_lost_us)) >= SMALL_ANSWER_US {
            self.small_told = true;
            crumb("the host doesn't know small packets");
            let _ = self.notices.send(Event::Notice(SMALL_PACKETS_UNSUPPORTED.into()));
        }
    }

    fn send_hello(&mut self, now: u64) {
        if self.first_hello_us == 0 {
            self.first_hello_us = now;
        }
        self.last_hello = now;
        let mut w = Writer::with_capacity(12);
        w.udp_header(U_HELLO, 0, self.token).u32(self.last_delivered.load(Relaxed));
        self.send(&w.0);
    }

    fn send_ping(&mut self, now: u64) {
        self.last_ping = now;
        let mut w = Writer::with_capacity(16);
        w.udp_header(U_PING, 0, self.token).u64(now);
        self.send(&w.0);
    }

    fn send_telemetry(&mut self, interval_ms: u16) {
        self.telem_seq = self.telem_seq.wrapping_add(1);
        let (mut samples, mft_queued_max, decode_queue_max) = self.stats.drain_telemetry_samples();
        let (rtt_min_us, rtt_p95_us) = min_p95(&mut samples.rtt);
        let (cap_to_rx_avg_us, cap_to_rx_p95_us) = avg_p95(&mut samples.cap_to_rx);
        let (reasm_avg_us, reasm_p95_us) = avg_p95(&mut samples.reasm);
        let (queue_avg_us, queue_p95_us) = avg_p95(&mut samples.queue);
        let (decode_avg_us, decode_p95_us) = avg_p95(&mut samples.decode);
        let (present_avg_us, present_p95_us) = avg_p95(&mut samples.present);
        let (e2e_avg_us, e2e_p95_us) = avg_p95(&mut samples.e2e);

        let mut flags = 0u8;
        if self.clock.is_valid() {
            flags |= TELEM_F_CLOCK_VALID;
        }
        if self.stats.flag_vsync.load(Relaxed) {
            flags |= TELEM_F_VSYNC;
        }
        if self.stats.flag_tearing.load(Relaxed) {
            flags |= TELEM_F_TEARING;
        }

        let mut w = Writer::with_capacity(8 + 112);
        w.udp_header(U_TELEMETRY, 0, self.token)
            .u8(TELEMETRY_SCHEMA)
            .u8(flags)
            .u16(interval_ms)
            .u32(self.telem_seq)
            .u32(self.last_delivered.load(Relaxed))
            .u32(rtt_min_us)
            .u32(rtt_p95_us)
            .u32(cap_to_rx_avg_us)
            .u32(cap_to_rx_p95_us)
            .u32(reasm_avg_us)
            .u32(reasm_p95_us)
            .u32(queue_avg_us)
            .u32(queue_p95_us)
            .u32(decode_avg_us)
            .u32(decode_p95_us)
            .u32(present_avg_us)
            .u32(present_p95_us)
            .u32(e2e_avg_us)
            .u32(e2e_p95_us)
            .u32(self.stats.telem_frames_rx.load(Relaxed))
            .u32(self.stats.telem_frames_rendered.load(Relaxed))
            .u32(self.stats.telem_drops_net.load(Relaxed))
            .u32(self.stats.telem_drops_decode.load(Relaxed))
            .u32(self.stats.telem_nacks_sent.load(Relaxed))
            .u32(self.stats.telem_keyframe_reqs.load(Relaxed))
            .u32(self.stats.telem_pkts_expected.load(Relaxed))
            .u32(self.stats.telem_pkts_missing_orig.load(Relaxed))
            .u16(mft_queued_max)
            .u16(decode_queue_max)
            .u32(self.stats.telem_pkts_expected_big.load(Relaxed))
            .u32(self.stats.telem_pkts_missing_big.load(Relaxed));
        debug_assert_eq!(w.0.len(), 8 + 112);
        self.send(&w.0);
    }

    fn run(mut self) {
        // Little CPU work but must never be starved by decoder/renderer threads.
        raise_thread_priority();

        // Send initial Ping immediately so clock sync converges before video starts;
        // defer U_HELLO until the consumer (renderer+decoder or headless) signals video_ready.
        let start = now_us();
        if self.stats.video_ready.load(Relaxed) {
            self.hello_sent = true;
            self.send_hello(start);
        }
        self.send_ping(start);
        self.last_telemetry = start;
        self.last_auto_check = start;
        self.last_tick = start;

        let mut buf = vec![0u8; 2048];
        // Stall watchdog: the recv timeout is 2 ms, so any longer gap means this thread was
        // blocked or not scheduled. Written to client.log with the step that was running.
        let mut loop_end = now_us();
        let mut stall_logs = 0u32;
        while !self.stop.load(Relaxed) {
            HB_UDP.store(now_us(), Relaxed);
            let r = self.sock.recv_from(&mut buf);
            let t_recv = now_us();
            let mut what = "recv";
            let mut recv_err: Option<(io::ErrorKind, Option<i32>)> = None;
            match r {
                Ok((n, from)) if from.ip() == self.host.ip() => {
                    self.handle(&buf[..n]);
                    what = "handle";
                }
                Ok(_) => {}
                // Timeouts are our tick; Windows also reports ICMP port-unreachable
                // as WSAECONNRESET on UDP sockets, which is harmless here.
                Err(e) => {
                    recv_err = Some((e.kind(), e.raw_os_error()));
                }
            }
            let now = now_us();
            let recv_us = t_recv.saturating_sub(loop_end);
            let mut work_us = now.saturating_sub(t_recv);
            if now.saturating_sub(self.last_tick) >= 1000 || self.tick_now {
                self.tick_now = false;
                self.last_tick = now;
                self.tick(now);
                let t = now_us();
                if t.saturating_sub(now) > work_us {
                    work_us = t.saturating_sub(now);
                    what = "tick";
                }
            }
            loop_end = now_us();
            if (recv_us > 50_000 || work_us > 50_000) && stall_logs < 200 {
                stall_logs += 1;
                crumb(&format!(
                    "udp-rx stall: recv {} ms, {what} {} ms, err={recv_err:?}, frames pending {}, next {:?}, max_seen {}",
                    recv_us / 1000, work_us / 1000, self.frames.len(), self.next, self.max_seen
                ));
            }
        }
    }

    fn send(&self, pkt: &[u8]) {
        let _ = self.sock.send_to(pkt, self.host);
    }

    fn handle(&mut self, p: &[u8]) {
        let mut r = Reader::new(p);
        let (Some(magic), Some(ty), Some(flags), Some(tok)) = (r.u16(), r.u8(), r.u8(), r.u32()) else { return };
        if magic != MAGIC || tok != self.token {
            return;
        }
        let rx_now = now_us();
        self.alive_at_rx = self.alive_now(rx_now);
        self.last_rx_us = rx_now;
        match ty {
            U_VIDEO => {
                if self.stats.video_tcp_active.load(Relaxed) || self.simulated_loss() || p.len() + 28 > self.mtu {
                    return;
                }
                let (Some(fid), Some(idx), Some(count), Some(cap)) = (r.u32(), r.u16(), r.u16(), r.u64()) else { return };
                let payload = r.rest();
                self.on_video(fid, idx, count, flags, cap, payload);
            }
            U_PONG => {
                let (Some(c1), Some(h2)) = (r.u64(), r.u64()) else { return };
                let h3 = r.u64();
                let c4 = now_us();
                let (rtt, offset) = if let Some(h3) = h3 {
                    let host_proc = h3.saturating_sub(h2);
                    let rtt = c4.saturating_sub(c1).saturating_sub(host_proc);
                    let offset = (((h2 as i128) - (c1 as i128)) + ((h3 as i128) - (c4 as i128))) / 2;
                    (rtt, offset as i64)
                } else {
                    let rtt = c4.saturating_sub(c1);
                    let offset = (h2 as i128 - (c1 as i128 + (rtt as i128) / 2)) as i64;
                    (rtt, offset)
                };
                self.clock.add(rtt, offset);
                self.stats.record_rtt(rtt);
                self.rtt_us = if self.rtt_us == 0 { rtt } else { rtt.min((self.rtt_us * 7 + rtt) / 8 + 200) };
            }
            U_AUDIO => {
                let (Some(seq), Some(_cap), Some(rate), Some(ch), Some(frames)) = (r.u32(), r.u64(), r.u32(), r.u8(), r.u16())
                else {
                    return;
                };
                let pcm = r.rest();
                if ch == 0 || pcm.len() != frames as usize * ch as usize * 2 {
                    return;
                }
                self.audio.push(seq, rate, ch as u16, pcm);
            }
            U_HEARTBEAT => {
                if self.stats.video_tcp_active.load(Relaxed) {
                    return;
                }
                self.big_lost_heartbeats = self.big_lost_heartbeats.saturating_add(1);
                if let Some(last) = r.u32() {
                    if last > 0 && self.first_activity_us == 0 {
                        self.first_activity_us = now_us();
                    }
                    self.max_seen = self.max_seen.max(last);
                    if last > self.sent_through {
                        self.sent_through = last;
                        // A frame up to `last` is not delivered yet: some of it was lost.
                        self.tick_now = self.next.is_some_and(|n| n <= last);
                    }
                }
            }
            _ => {}
        }
    }

    fn on_video(&mut self, fid: u32, idx: u16, count: u16, flags: u8, cap: u64, payload: &[u8]) {
        let key = flags & VIDEO_F_KEY != 0;
        let small = flags & VIDEO_F_SMALL != 0;
        let region = flags & VIDEO_F_REGION != 0;
        let unit = if small { SMALL_PAYLOAD } else { MAX_PAYLOAD };
        if count == 0 || idx >= count || payload.len() > unit || (region && (key || !self.regions)) {
            return;
        }
        if small {
            if !self.small_seen {
                self.small_seen = true;
                let mut hosts = SMALL_PACKET_HOSTS.lock().unwrap();
                if !hosts.contains(&self.host.ip()) {
                    hosts.push(self.host.ip());
                }
            }
        } else if payload.len() == MAX_PAYLOAD {
            self.big_lost_us = 0;
        }
        if let Some(n) = self.next {
            if fid < n {
                return; // already delivered or given up
            }
        }
        let now = now_us();
        if self.first_video_us == 0 {
            self.first_video_us = now;
        }
        if self.first_activity_us == 0 {
            self.first_activity_us = now;
        }
        self.max_seen = self.max_seen.max(fid);
        let alive = self.alive_now(now);
        let a = self.frames.entry(fid).or_insert_with(|| Asm::placeholder(now, alive));
        let mut repair = None;
        if a.count == 0 {
            a.init(count, unit, &self.stats);
            // First fragment of a frame we NACKed whole: a repair-delay sample.
            if a.last_nack != 0 {
                repair = Some(alive.saturating_sub(a.last_nack));
            }
        }
        let i = idx as usize;
        if a.count != count || a.unit != unit || a.have[i] || (a.got > 0 && (a.key != key || a.region != region)) {
            return;
        }
        if a.nacked_at[i] != 0 {
            repair = Some(alive.saturating_sub(a.nacked_at[i]));
        }
        a.have[i] = true;
        a.got += 1;
        a.hi = a.hi.max(idx + 1);
        a.last_rx_alive = alive;
        a.key = key;
        a.region = region;
        a.cap = cap;
        let off = i * unit;
        a.data[off..off + payload.len()].copy_from_slice(payload);
        if idx == count - 1 {
            a.last_len = payload.len();
        }
        self.stats.bytes.fetch_add(payload.len() as u64, Relaxed);
        let complete = a.complete();
        if let Some(d) = repair {
            self.note_repair(d);
        }
        if complete {
            self.try_deliver(now);
        }
    }

    fn drop_before(&mut self, id: u32) {
        let keep = self.frames.split_off(&id);
        let dropped = std::mem::replace(&mut self.frames, keep);
        for (_, mut a) in dropped {
            a.count_remaining_missing(&self.stats);
        }
    }

    fn try_deliver(&mut self, now: u64) {
        loop {
            let next = match self.next {
                Some(n) => n,
                None => {
                    // Start at the newest complete keyframe.
                    let first_key = self.frames.iter().rev().find(|(_, a)| a.complete() && a.key).map(|(id, _)| *id);
                    match first_key {
                        Some(id) => {
                            self.drop_before(id);
                            self.next = Some(id);
                            id
                        }
                        None => return,
                    }
                }
            };
            if self.frames.get(&next).is_some_and(|a| a.complete()) {
                let a = self.frames.remove(&next).unwrap();
                self.next = Some(next.wrapping_add(1));
                if self.waiting_key && !a.key {
                    self.stats.record_drop_net(1);
                    continue; // references a frame we gave up on
                }
                self.waiting_key = false;
                self.deliver(next, a, now);
                continue;
            }
            // Always jump to an already-complete newer keyframe even if waiting_key == false.
            let key = self.frames.iter().rev().find(|(id, a)| **id > next && a.complete() && a.key).map(|(id, _)| *id);
            if let Some(kid) = key {
                let skipped = kid.saturating_sub(next) as u64;
                self.stats.record_drop_net(skipped);
                self.drop_before(kid);
                self.next = Some(kid);
                self.waiting_key = false;
                continue;
            }
            break;
        }
    }

    fn deliver(&mut self, id: u32, a: Asm, now: u64) {
        let len = (a.count as usize - 1) * a.unit + a.last_len;
        let mut data = a.data;
        data.truncate(len);
        let first_pkt_us = a.first_seen;
        let assembled_us = now;
        let had_nack = a.nacks > 0;
        let capture_us = self.clock.host_to_local(a.cap);
        self.stats.record_reasm(assembled_us.saturating_sub(first_pkt_us));
        if let Some(c) = capture_us {
            if !had_nack && first_pkt_us >= c {
                self.stats.record_cap_to_rx(first_pkt_us - c);
            }
            if now > c {
                self.stats.net_sum.fetch_add(now - c, Relaxed);
                self.stats.net_n.fetch_add(1, Relaxed);
            }
        }
        self.stats.record_frame_rx();
        self.last_delivered.store(id, Relaxed);
        let f = Frame { id, key: a.key, region: a.region, data, capture_us, first_pkt_us, assembled_us, had_nack };
        let mut out = self.frame_out.lock().unwrap();
        if !self.stats.video_tcp_active.load(Relaxed) {
            out.send(f);
        }
    }

    fn trigger_auto_tcp_switch(&mut self, reason: &'static str) {
        let Some(ctx) = self.auto_ctx.take() else { return };
        crumb(&format!("auto video transport switching to TCP ({reason})"));
        let stats = self.stats.clone();
        let stop = self.stop.clone();
        let _ = std::thread::Builder::new().name("tcp-video-rx".into()).spawn(move || {
            if stop.load(Relaxed) {
                return;
            }
            let sock = match connect_video_tcp(ctx.control_addr, ctx.token) {
                Ok(s) => s,
                Err(e) => {
                    crumb(&format!("auto TCP video switch unavailable ({e:#}), staying on UDP"));
                    return;
                }
            };
            if let Ok(cloned) = sock.try_clone() {
                *ctx.closer_video_tcp.lock().unwrap() = Some(cloned);
                if stop.load(Relaxed) {
                    let _ = sock.shutdown(std::net::Shutdown::Both);
                    return;
                }
            }
            let tcp_rx = TcpVideoRx {
                sock,
                regions: ctx.regions,
                frame_out: ctx.frame_out,
                stats,
                clock: ctx.clock,
                last_delivered: ctx.last_delivered,
                stop,
                control_tcp: ctx.control_tcp,
                ev_tx: ctx.ev_tx,
                activate_on_keyframe: true,
            };
            tcp_rx.run();
        });
    }

    fn tick(&mut self, now: u64) {
        // With telemetry, ping often: the host judges queueing by the smallest RTT of each
        // report, which a periodic Wi-Fi stall can't raise but a standing queue does.
        if now.saturating_sub(self.last_ping) >= if self.telemetry_enabled { 50_000 } else { 200_000 } {
            self.send_ping(now);
        }
        let video_over_tcp = self.stats.video_tcp_active.load(Relaxed);
        if !self.hello_sent {
            if !self.stats.video_ready.load(Relaxed) {
                return;
            }
            self.hello_sent = true;
            self.last_telemetry = now;
            self.last_auto_check = now;
            self.send_hello(now);
        } else {
            let hello_every = if !video_over_tcp && self.first_video_us == 0 { 50_000 } else { 1_000_000 };
            if now.saturating_sub(self.last_hello) >= hello_every {
                self.send_hello(now);
            }
        }
        if self.telemetry_enabled && now.saturating_sub(self.last_telemetry) >= 500_000 {
            let interval_ms = (now.saturating_sub(self.last_telemetry) / 1000).min(u16::MAX as u64) as u16;
            self.last_telemetry = now;
            self.send_telemetry(interval_ms);
        }
        if video_over_tcp {
            if !self.frames.is_empty() {
                self.frames.clear();
            }
            return;
        }
        if self.auto_ctx.is_some() {
            if let Some(reason) = AutoTcpDetector::check_startup(
                self.hello_sent,
                self.first_hello_us,
                self.first_video_us,
                now,
            ) {
                self.trigger_auto_tcp_switch(reason);
            } else if now.saturating_sub(self.last_auto_check) >= 500_000 {
                self.last_auto_check = now;
                if let Some(reason) = self.auto_detector.on_window(
                    self.stats.telem_pkts_expected.load(Relaxed),
                    self.stats.telem_pkts_missing_orig.load(Relaxed),
                    self.stats.telem_drops_net.load(Relaxed),
                    self.stats.telem_keyframe_reqs.load(Relaxed),
                ) {
                    self.trigger_auto_tcp_switch(reason);
                }
            }
        }

        match self.next {
            Some(next) => {
                // Frames we know exist (a newer one arrived / heartbeat) but saw nothing of.
                if self.max_seen >= next {
                    let end = self.max_seen.min(next.saturating_add(64));
                    for id in next..=end {
                        let alive = self.alive_now(now);
                        self.frames.entry(id).or_insert_with(|| Asm::placeholder(now, alive));
                    }
                }
            }
            None => {
                // Recover both partial startup video and static-screen startup where heartbeat
                // reports max_seen > 0 while first_video_us is still 0.
                let stall = if self.first_video_us != 0 {
                    now.saturating_sub(self.first_video_us) > 200_000
                } else {
                    self.max_seen > 0 && now.saturating_sub(self.first_activity_us) > 50_000
                };
                if stall {
                    self.input.request_keyframe_throttled();
                    self.note_big_lost(now);
                }
            }
        }

        // NACK only fragments that are really lost. A big frame is paced over several ms, so
        // "not here yet" means lost only when (a) a later fragment of the same frame arrived at
        // least one tick ago (a hole), (b) the host said it has sent the whole frame or a later
        // frame has started (it sends frames in order), or (c) the frame stopped making
        // progress. NACKing packets still on the wire doubled the traffic of every large frame
        // and made the loss look like 50-80 %. Retries and stalls count link-alive time.
        let alive = self.alive_now(now);
        let rtt = self.rtt_us.max(1000);
        let retry = (2 * rtt).max(4000).max(self.repair_us * 3 / 2).min(60_000);
        let tail_stall = (2 * rtt).max(3000);
        let max_seen = self.max_seen;
        let mut nacks: Vec<(u32, Vec<u16>)> = Vec::new();
        let mut big_lost = false;
        for (id, a) in self.frames.iter_mut() {
            if a.complete() {
                continue;
            }
            // The host said it has sent all of this frame / a newer frame has started.
            let sent = *id <= self.sent_through;
            let newer = *id < max_seen;
            // Either way all its fragments went out, so one still missing that was never NACKed
            // is lost (one NACKed has its own retry timer). Not in a frame NACKed whole: its
            // resent fragments are still arriving behind newer frames, none marked as NACKed.
            let all_out = (sent || newer) && !a.whole_frame_missed;
            if a.count == 0 {
                // Known to exist (a later frame or the heartbeat said so) but nothing arrived.
                if (sent || newer && now.saturating_sub(a.first_seen) >= 3000)
                    && (a.last_nack == 0 || alive.saturating_sub(a.last_nack) >= retry)
                {
                    a.whole_frame_missed = true;
                    a.last_nack = alive;
                    a.nacks = a.nacks.saturating_add(1);
                    nacks.push((*id, Vec::new()));
                }
                continue;
            }
            let stalled = alive.saturating_sub(a.last_rx_alive.max(a.first_alive)) >= tail_stall;
            let limit = if all_out || stalled { a.count } else { a.prev_hi };
            a.prev_hi = a.hi;
            let mut missing = Vec::new();
            let mut newly = 0u32;
            for i in 0..limit as usize {
                if a.have[i] {
                    continue;
                }
                let t = a.nacked_at[i];
                let tries = a.nack_tries[i];
                // Fixed retry interval: backing off or capping tries was tested on a saturated
                // link and only made keyframes take longer (or never) to complete.
                if tries >= NACK_TRIES || (t != 0 && alive.saturating_sub(t) < retry) {
                    continue;
                }
                a.nacked_at[i] = alive;
                a.nack_tries[i] = tries.saturating_add(1);
                if !a.counted_missing[i] {
                    a.counted_missing[i] = true;
                    newly += 1;
                }
                missing.push(i as u16);
                if missing.len() >= 600 {
                    break;
                }
            }
            self.stats.add_pkts_missing_orig(newly, a.big());
            if !missing.is_empty() {
                big_lost |= missing[0] + 1 < a.count;
                a.last_nack = alive;
                a.nacks = a.nacks.saturating_add(1);
                nacks.push((*id, missing));
            }
        }
        if !nacks.is_empty() && big_lost {
            self.note_big_lost(now);
        }
        self.check_packet_size(now);
        for (id, missing) in nacks {
            let mut w = Writer::with_capacity(16 + missing.len() * 2);
            w.udp_header(U_NACK, 0, self.token).u32(id).u16(missing.len() as u16);
            for i in &missing {
                w.u16(*i);
            }
            self.send(&w.0);
            self.stats.record_nack_sent();
        }

        // Give up on the head-of-line frame only when it stops making progress (20-35 ms for
        // P-frames, 40-60 ms for keyframes / large frames since the last fragment arrived), so
        // a big frame that is still streaming in at a paced rate is never thrown away.
        if let Some(next) = self.next {
            if let Some(a) = self.frames.get(&next) {
                let is_key_or_large = a.key || a.count > 80;
                let base = if is_key_or_large {
                    (4 * rtt + 30_000).clamp(40_000, 60_000)
                } else {
                    (3 * rtt + 15_000).clamp(20_000, 35_000)
                };
                // Leave room for two repair attempts when repairs are slow (after a stall), and
                // count only time the link was alive (a radio off-channel is not a lost frame).
                let stall_timeout = base.max(2 * retry + rtt);
                let stalled = alive.saturating_sub(a.last_rx_alive.max(a.first_alive)) > stall_timeout;
                let too_old = now.saturating_sub(a.first_seen) > 400_000;
                if !a.complete() && (stalled || too_old) {
                    if let Some(mut dropped) = self.frames.remove(&next) {
                        dropped.count_remaining_missing(&self.stats);
                    }
                    self.next = Some(next.wrapping_add(1));
                    self.waiting_key = true;
                    self.stats.record_drop_net(1);
                    self.input.request_keyframe_throttled();
                    self.try_deliver(now);
                }
            }
        }
        if self.waiting_key {
            self.input.request_keyframe_throttled();
        }
        while self.frames.len() > 256 {
            if let Some((evicted_id, mut a)) = self.frames.pop_first() {
                a.count_remaining_missing(&self.stats);
                if self.next.is_some_and(|n| evicted_id >= n) {
                    self.next = Some(evicted_id.wrapping_add(1));
                    self.waiting_key = true;
                    self.stats.record_drop_net(1);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: u32 = 7;

    /// A receiver whose host is a socket of the test's: its NACKs arrive there.
    fn receiver() -> (UdpRx, UdpSocket, Receiver<Frame>) {
        let (rx, host, frames, _, _) = receiver_with_control();
        (rx, host, frames)
    }

    /// Also what it sends over TCP, and its events.
    #[allow(clippy::type_complexity)]
    fn receiver_with_control() -> (UdpRx, UdpSocket, Receiver<Frame>, Receiver<Vec<u8>>, Receiver<Event>) {
        let host = UdpSocket::bind("127.0.0.1:0").unwrap();
        // Loopback packets arrive through the kernel's input thread, not during `send_to`.
        host.set_read_timeout(Some(Duration::from_millis(20))).unwrap();
        let stats = Arc::new(Stats::default());
        stats.video_ready.store(true, Relaxed);
        let ((tcp, control), (ev_tx, events)) = (channel(), channel());
        let input = Arc::new(InputSender {
            tcp: Mutex::new(tcp),
            udp: UdpSocket::bind("127.0.0.1:0").unwrap(),
            host_udp: host.local_addr().unwrap(),
            token: TOKEN,
            seq: AtomicU32::new(0),
            pressed: Mutex::new(HashMap::new()),
            stats,
            last_kf_req_us: AtomicU64::new(0),
            swap_ctrl_cmd: AtomicBool::new(false),
            sent_privacy_image: Mutex::new(None),
        });
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let (rx, frames) = UdpRx::new(sock, host.local_addr().unwrap(), TOKEN, false, input, Arc::default(), Arc::default(), ev_tx);
        (rx, host, frames, control, events)
    }

    fn video(fid: u32, idx: u16, count: u16, key: bool) -> Vec<u8> {
        let mut w = Writer::with_capacity(24 + 100);
        w.udp_header(U_VIDEO, key as u8, TOKEN).u32(fid).u16(idx).u16(count).u64(0);
        w.0.extend_from_slice(&[0x55; 100]);
        w.0
    }

    /// Fragment `idx` of `data` cut into `unit`-byte fragments.
    fn fragment(fid: u32, idx: usize, data: &[u8], unit: usize) -> Vec<u8> {
        let mut w = Writer::with_capacity(24 + unit);
        let flags = VIDEO_F_KEY | if unit == SMALL_PAYLOAD { VIDEO_F_SMALL } else { 0 };
        w.udp_header(U_VIDEO, flags, TOKEN).u32(fid).u16(idx as u16).u16(data.len().div_ceil(unit) as u16).u64(0);
        w.0.extend_from_slice(&data[idx * unit..((idx + 1) * unit).min(data.len())]);
        w.0
    }

    /// The path drops what doesn't fit a 1280-byte MTU, for `ms`: keyframes of `data` come, only
    /// their last fragment gets through, and a heartbeat follows each. One every 16 ms by a clock
    /// of its own, from `start` at frame 0: a busy computer's sleeps took too long to count on.
    fn black_hole(rx: &mut UdpRx, data: &[u8], start: u64, first: u32, ms: u64) -> u32 {
        rx.mtu = 1280;
        let end = first + (ms / 16) as u32;
        for fid in first..end {
            for i in 0..data.len().div_ceil(MAX_PAYLOAD) {
                recv(rx, &fragment(fid, i, data, MAX_PAYLOAD));
            }
            recv(rx, &heartbeat(fid));
            rx.tick(start + fid as u64 * 16_000);
        }
        end
    }

    fn asked_for_small(control: &Receiver<Vec<u8>>) -> bool {
        control.try_iter().any(|m| m[4..] == [T_SMALL_PACKETS, 1])
    }

    #[test]
    fn small_mtu_path_gets_small_packets() {
        let data: Vec<u8> = (0..5000u32).map(|i| (i * 7) as u8).collect();
        let (mut rx, _host, frames, control, events) = receiver_with_control();
        let start = now_us();
        let fid = black_hole(&mut rx, &data, start, 1, 600);
        assert!(!asked_for_small(&control), "too early");
        let fid = black_hole(&mut rx, &data, start, fid, 400);
        assert!(asked_for_small(&control));
        assert!(frames.try_recv().is_err());
        // The host does as asked: the whole picture arrives, byte for byte (last fragment first).
        for i in (0..data.len().div_ceil(SMALL_PAYLOAD)).rev() {
            recv(&mut rx, &fragment(fid, i, &data, SMALL_PAYLOAD));
        }
        assert_eq!(frames.try_recv().expect("a frame").data, data);
        rx.small_asked_us = 1; // long ago
        rx.tick(now_us());
        assert!(events.try_recv().is_err(), "nothing to tell");
    }

    #[test]
    fn old_host_without_small_packets_is_reported_once() {
        let data = vec![9u8; 5000];
        let (mut rx, _host, _frames, control, events) = receiver_with_control();
        black_hole(&mut rx, &data, now_us(), 1, 1000);
        assert!(asked_for_small(&control));
        rx.small_asked_us = 1; // three seconds ago and more
        rx.big_lost_us = 1;
        std::thread::sleep(Duration::from_millis(5));
        let late = now_us() + SMALL_ANSWER_US;
        rx.check_packet_size(late);
        rx.check_packet_size(late);
        assert!(matches!(events.try_recv(), Ok(Event::Notice(t)) if t.contains("更新")));
        assert!(events.try_recv().is_err());
    }

    #[test]
    fn ordinary_loss_keeps_full_size_packets() {
        let data = vec![3u8; 5000];
        let (mut rx, _host, _frames, control, _events) = receiver_with_control();
        // Every frame loses its second fragment for good, the others arrive.
        let until = now_us() + 1_100_000;
        let mut fid = 1;
        while now_us() < until {
            for i in [0, 2, 3] {
                recv(&mut rx, &fragment(fid, i, &data, MAX_PAYLOAD));
            }
            recv(&mut rx, &heartbeat(fid));
            rx.tick(now_us());
            fid += 1;
            std::thread::sleep(Duration::from_millis(16));
        }
        assert!(!asked_for_small(&control));
    }

    fn heartbeat(fid: u32) -> Vec<u8> {
        let mut w = Writer::with_capacity(12);
        w.udp_header(U_HEARTBEAT, 0, TOKEN).u32(fid);
        w.0
    }

    /// As `run` does: a packet, then a tick if one is due now.
    fn recv(rx: &mut UdpRx, p: &[u8]) {
        rx.handle(p);
        if std::mem::take(&mut rx.tick_now) {
            rx.tick(now_us());
        }
    }

    /// The NACKs the host got (waits 20 ms for more): (frame, fragments; empty = the whole frame).
    fn nacks(host: &UdpSocket) -> Vec<(u32, Vec<u16>)> {
        let mut out = Vec::new();
        let mut buf = [0u8; 2048];
        while let Ok(n) = host.recv(&mut buf) {
            let mut r = Reader::new(&buf[..n]);
            let (_, Some(ty), _, _) = (r.u16(), r.u8(), r.u8(), r.u32()) else { continue };
            if ty == U_NACK {
                let (fid, count) = (r.u32().unwrap(), r.u16().unwrap());
                out.push((fid, (0..count).map(|_| r.u16().unwrap()).collect()));
            }
        }
        out
    }

    /// Keyframe 1 delivered; the session is streaming.
    fn streaming() -> (UdpRx, UdpSocket, Receiver<Frame>) {
        let (mut rx, host, frames) = receiver();
        recv(&mut rx, &video(1, 0, 1, true));
        rx.tick(now_us());
        assert_eq!(frames.try_recv().unwrap().id, 1);
        nacks(&host);
        (rx, host, frames)
    }

    #[test]
    fn frame_end_heartbeat_nacks_a_lost_last_fragment_at_once() {
        let (mut rx, host, _frames) = streaming();
        recv(&mut rx, &video(2, 0, 3, false));
        recv(&mut rx, &video(2, 1, 3, false));
        rx.tick(now_us());
        assert_eq!(nacks(&host), vec![], "fragment 2 may still be on the wire");
        recv(&mut rx, &heartbeat(2));
        assert_eq!(nacks(&host), vec![(2, vec![2])]);
    }

    #[test]
    fn frame_end_heartbeat_nacks_a_frame_lost_whole() {
        let (mut rx, host, _frames) = streaming();
        recv(&mut rx, &heartbeat(2));
        assert_eq!(nacks(&host), vec![(2, vec![])]);
    }

    #[test]
    fn frame_end_heartbeat_also_covers_a_frame_already_being_repaired() {
        let (mut rx, host, _frames) = streaming();
        for i in [0, 2] {
            recv(&mut rx, &video(2, i, 6, false));
        }
        rx.tick(now_us());
        recv(&mut rx, &video(2, 3, 6, false));
        rx.tick(now_us());
        assert_eq!(nacks(&host), vec![(2, vec![1])], "a hole below what arrived a tick ago");
        recv(&mut rx, &video(2, 4, 6, false));
        recv(&mut rx, &heartbeat(2));
        // Fragment 1 waits for its retry timer; the lost last one goes out now.
        assert_eq!(nacks(&host), vec![(2, vec![5])]);
    }

    #[test]
    fn frame_resent_whole_is_not_nacked_again_while_it_arrives() {
        let (mut rx, host, _frames) = streaming();
        recv(&mut rx, &heartbeat(2));
        assert_eq!(nacks(&host), vec![(2, vec![])]);
        // Its resent fragments come in one by one, behind newer frames.
        recv(&mut rx, &video(2, 0, 3, false));
        recv(&mut rx, &heartbeat(3));
        rx.tick(now_us());
        assert!(nacks(&host).iter().all(|(id, _)| *id != 2));
    }

    #[test]
    fn frame_sink_takes_frames_in_place_of_the_channel() {
        let (mut rx, _host, frames) = receiver();
        let got = Arc::new(Mutex::new(Vec::new()));
        let g = got.clone();
        rx.sink_slot.set(Box::new(move |f: Frame| g.lock().unwrap().push(f.id)));
        recv(&mut rx, &video(1, 0, 1, true));
        rx.tick(now_us());
        recv(&mut rx, &video(2, 0, 2, false));
        recv(&mut rx, &video(2, 1, 2, false));
        assert_eq!(*got.lock().unwrap(), vec![1, 2]);
        assert!(frames.try_recv().is_err());
    }

    #[test]
    fn input_blocked_event() {
        // The host's T_INPUT_BLOCKED body: u8 1 + exe name, or u8 0.
        let mut body = vec![1u8];
        body.extend_from_slice("任务管理器.exe".as_bytes());
        match parse_event(T_INPUT_BLOCKED, &body) {
            Some(Event::InputBlocked(Some(app))) => assert_eq!(app, "任务管理器.exe"),
            _ => panic!("expected InputBlocked(Some)"),
        }
        assert!(matches!(parse_event(T_INPUT_BLOCKED, &[0]), Some(Event::InputBlocked(None))));
        assert!(parse_event(T_INPUT_BLOCKED, &[]).is_none());
        assert!(crate::session::input_blocked_notice("Taskmgr.exe").contains("「Taskmgr.exe」"));
    }

    #[test]
    fn host_error_event() {
        let mut body = vec![HOST_ERROR_RETRY];
        body.extend_from_slice("对方电脑的显卡驱动重置了".as_bytes());
        match parse_event(T_HOST_ERROR, &body) {
            Some(Event::HostError { retry: true, text }) => assert_eq!(text, "对方电脑的显卡驱动重置了"),
            _ => panic!("expected HostError"),
        }
        assert!(matches!(parse_event(T_HOST_ERROR, b"\0x"), Some(Event::HostError { retry: false, .. })));
        // Nothing to show: ignored.
        assert!(parse_event(T_HOST_ERROR, &[1]).is_none());
        assert!(parse_event(T_HOST_ERROR, &[]).is_none());
    }

    #[test]
    fn chroma_event() {
        assert!(matches!(parse_event(T_CHROMA, &[0]), Some(Event::Chroma(false))));
        assert!(matches!(parse_event(T_CHROMA, &[1]), Some(Event::Chroma(true))));
        assert!(parse_event(T_CHROMA, &[]).is_none());
    }

    #[test]
    fn clipboard_files_event_round_trip() {
        let clip = crate::files::ClipFiles {
            id: 9,
            tops: vec![("报告.pdf".into(), false), ("目录".into(), true)],
            files: Some(3),
            total: Some(5u64 << 30),
            image: false,
        };
        let encoded = clip.encode();
        match parse_event(T_CLIPBOARD, &encoded) {
            Some(Event::ClipboardFiles(c)) => assert_eq!(c, clip),
            other => panic!("unexpected event: {}", other.is_some()),
        }
        let shelf = crate::files::Shelf::default();
        let png = b"\x89PNG\r\n\x1a\nnot really";
        let image = shelf.offer_image(png).expect("offered");
        assert!(image.image && image.total == Some(png.len() as u64));
        assert_eq!(image.encode()[0], CLIP_IMAGE);
        match parse_event(T_CLIPBOARD, &image.encode()) {
            Some(Event::ClipboardFiles(c)) => assert_eq!(c, image),
            other => panic!("unexpected event: {}", other.is_some()),
        }
        shelf.clear();
        let empty = crate::files::ClipFiles::empty();
        match parse_event(T_CLIPBOARD, &empty.encode()) {
            Some(Event::ClipboardFiles(c)) => assert!(c.tops.is_empty() && c.id == 0),
            _ => panic!("expected empty ClipboardFiles"),
        }
        // F_FILE_CLIP_BIDIR and F_CHROMA_444 are distinct Hello flag bits.
        let all = [
            F_CURSOR_IN_VIDEO,
            F_AUDIO,
            F_CLIPBOARD,
            F_TELEMETRY,
            F_FILE_CLIP,
            F_FILE_BROWSE,
            F_FILE_CLIP_BIDIR,
            F_CHROMA_444,
        ];
        let mut combined = 0u8;
        for f in all {
            assert_eq!(combined & f, 0);
            combined |= f;
        }
    }

    fn test_params() -> Params {
        Params {
            width: 2560,
            height: 1440,
            fps: 120,
            bitrate_kbps: 58_000,
            hevc: false,
            chroma_444: false,
            video_transport: VideoTransport::Auto,
            cursor_in_video: false,
            audio: true,
            clipboard: true,
            display_id: 0,
            password: "secret".into(),
            swap_ctrl_cmd: true,
            viewport: None,
            screen: None,
            regions: false,
        }
    }

    #[test]
    fn hello_trailers() {
        let mut p = test_params();
        let base = hello(&p).len();
        let tail = |p: &Params| {
            let h = hello(p);
            h[base..].chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<u16>>()
        };
        assert!(tail(&p).is_empty(), "nothing after the password without a window or screen");
        p.viewport = Some((1280, 720));
        assert_eq!(tail(&p), [1280, 720]);
        // The screen comes after the viewport; without a window, a 0×0 viewport keeps its place.
        p.screen = Some((3840, 2160, 150));
        assert_eq!(tail(&p), [1280, 720, 3840, 2160, 150]);
        p.viewport = None;
        assert_eq!(tail(&p), [0, 0, 3840, 2160, 150]);
        p.screen = Some((0, 0, 100));
        assert!(tail(&p).is_empty());
    }

    fn hello_ack_payload() -> Vec<u8> {
        let mut w = Writer::default();
        w.u8(0) // status ok
            .u32(42) // token
            .u16(47801) // udp_port
            .u16(2228) // width
            .u16(1440) // height
            .u16(120) // fps
            .u32(58_000) // bitrate_kbps
            .u8(0) // H.264
            .u8(F_AUDIO | F_CLIPBOARD | F_TELEMETRY) // granted
            .u32(1); // display_id
        write_displays(
            &mut w,
            &[DisplayInfo { id: 1, width: 3456, height: 2234, main: true, name: "Built-in".into() }],
        );
        w.str8("MacBook Pro").u8(OS_MAC);
        w.0
    }

    #[test]
    fn connect_tolerates_early_cursor_shape_before_hello_ack() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let srv = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let (ty, _) = read_msg(&mut s).unwrap();
            assert_eq!(ty, T_HELLO);
            // Simulate an older Mac host sending CursorShape (0x07) ahead of HelloAck (0x02).
            let mut cur = Writer::default();
            cur.u32(0x12345678).u16(1).u16(2).u16(2).u16(2).bytes(&[0u8; 16]);
            write_msg(&mut s, T_CURSOR_SHAPE, &cur.0).unwrap();
            write_msg(&mut s, T_HELLO_ACK, &hello_ack_payload()).unwrap();
            // Keep socket alive until client drops it.
            let _ = read_msg(&mut s);
        });

        let client = connect("127.0.0.1", port, &test_params()).expect("connect should succeed");
        assert_eq!(client.info.host_name, "MacBook Pro");
        assert_eq!(client.info.width, 2228);
        assert_eq!(client.info.height, 1440);
        // Asked for nothing it didn't grant: the viewer keeps drawing the pointer itself.
        assert!(client.info.audio && client.info.telemetry && !client.info.cursor_in_video);
        match client.events.recv_timeout(Duration::from_secs(2)).unwrap() {
            Event::CursorShape { id, hot_x, hot_y, w, h, bgra } => {
                assert_eq!((id, hot_x, hot_y, w, h, bgra.len()), (0x12345678, 1, 2, 2, 2, 16));
            }
            _ => panic!("expected early CursorShape event to be preserved"),
        }
        drop(client);
        srv.join().unwrap();
    }

    #[test]
    fn connect_rejects_unexpected_reply_type() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let srv = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let _ = read_msg(&mut s).unwrap();
            write_msg(&mut s, 0x55, &[1, 2, 3]).unwrap();
        });

        let err = connect("127.0.0.1", port, &test_params()).err().expect("should fail");
        assert!(err.to_string().contains("无法识别（类型 0x55）"), "got: {err}");
        srv.join().unwrap();
    }

    #[test]
    fn connect_reports_a_host_that_closes_without_answering() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let srv = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let _ = read_msg(&mut s).unwrap();
        });
        let err = connect("127.0.0.1", port, &test_params()).err().expect("should fail");
        assert_eq!(err.to_string(), HELLO_ACK_CLOSED);
        srv.join().unwrap();
    }

    #[test]
    fn auto_tcp_detector_triggers_on_sustained_qos_not_awdl() {
        let mut det = AutoTcpDetector::default();
        assert_eq!(det.on_window(0, 0, 0, 0), None);
        // Periodic Wi-Fi AWDL loss (15%) with 0 dropped frames (repaired by NACK) must NOT switch.
        let (mut exp, mut miss) = (0u32, 0u32);
        for _ in 0..10 {
            exp += 500;
            miss += 75;
            assert_eq!(det.on_window(exp, miss, 0, 0), None);
        }
        // Sustained QoS (>10% loss + frame drops) for 6 windows (~3 s) triggers switch.
        let mut drops = 0u32;
        let mut switched = false;
        for _ in 0..6 {
            exp += 500;
            miss += 80;
            drops += 1;
            if det.on_window(exp, miss, drops, 0).is_some() {
                switched = true;
            }
        }
        assert!(switched);

        // Severe loss (>25%) for 4 windows (~2 s) triggers even without drops counted yet.
        let mut det2 = AutoTcpDetector::default();
        assert_eq!(det2.on_window(0, 0, 0, 0), None);
        let (mut e2, mut m2) = (0u32, 0u32);
        for i in 0..4 {
            e2 += 500;
            m2 += 150;
            let res = det2.on_window(e2, m2, 0, 0);
            assert_eq!(res.is_some(), i == 3);
        }

        // Startup no-UDP-video timeout at 2 s.
        assert_eq!(AutoTcpDetector::check_startup(true, 1_000, 0, 1_500_000), None);
        assert!(AutoTcpDetector::check_startup(true, 1_000, 0, 2_100_000).is_some());
        assert_eq!(AutoTcpDetector::check_startup(true, 1_000, 500_000, 5_000_000), None);
    }

    #[test]
    fn tcp_video_rx_handshake_and_frame_delivery() {
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let (ty, body) = read_msg(&mut s).unwrap();
            assert_eq!(ty, VIDEO_HELLO);
            assert_eq!(u32::from_le_bytes(body.try_into().unwrap()), TOKEN);
            write_msg(&mut s, VIDEO_HELLO, &[0]).unwrap();
            let (ty, body) = read_msg(&mut s).unwrap();
            assert_eq!(ty, VIDEO_READY);
            assert!(body.is_empty());
            // Send a P-frame first (must be skipped), then a keyframe, then a P-frame, then a region packet.
            for (fid, flags, payload) in [
                (10u32, 0u8, b"skip".as_slice()),
                (11, VIDEO_F_KEY, b"key-au"),
                (12, 0, b"p-au"),
                (13, VIDEO_F_REGION, b"reg-au"),
            ] {
                let mut w = Writer::with_capacity(18 + payload.len());
                w.u32((TCP_VIDEO_FRAME_HEADER + payload.len()) as u32)
                    .u8(VIDEO_FRAME)
                    .u8(flags)
                    .u32(fid)
                    .u64(1000 + fid as u64)
                    .bytes(payload);
                s.write_all(&w.0).unwrap();
            }
        });

        let sock = connect_video_tcp(addr, TOKEN).unwrap();
        let (frame_tx, frame_rx) = channel();
        let sink_slot = FrameSinkSlot::default();
        let frame_out = Arc::new(Mutex::new(FrameOutput { tx: frame_tx, sink_slot, sink: None }));
        let stats = Arc::new(Stats::default());
        stats.video_ready.store(true, Relaxed);
        let clock = Arc::new(ClockSync::default());
        let last_delivered = Arc::new(AtomicU32::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let (ev_tx, _ev_rx) = channel();
        let ctl_dummy = TcpListener::bind("127.0.0.1:0").unwrap();
        let ctl_sock = TcpStream::connect(ctl_dummy.local_addr().unwrap()).unwrap();
        let tcp_rx = TcpVideoRx {
            sock,
            regions: true,
            frame_out,
            stats: stats.clone(),
            clock,
            last_delivered: last_delivered.clone(),
            stop,
            control_tcp: ctl_sock,
            ev_tx,
            activate_on_keyframe: true,
        };
        let th = std::thread::spawn(move || tcp_rx.run());
        let f1 = frame_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let f2 = frame_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let f3 = frame_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!((f1.id, f1.key, f1.region, f1.data.as_slice()), (11, true, false, b"key-au".as_slice()));
        assert_eq!((f2.id, f2.key, f2.region, f2.data.as_slice()), (12, false, false, b"p-au".as_slice()));
        assert_eq!((f3.id, f3.key, f3.region, f3.data.as_slice()), (13, false, true, b"reg-au".as_slice()));
        assert!(stats.video_tcp_active.load(Relaxed));
        assert_eq!(last_delivered.load(Relaxed), 13);
        server.join().unwrap();
        th.join().unwrap();
    }

    #[test]
    fn connect_video_tcp_falls_back_when_old_host_closes() {
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let _ = read_msg(&mut s);
            // Old host ignores unknown VIDEO_HELLO and closes immediately.
        });
        assert!(connect_video_tcp(addr, TOKEN).is_err());
        server.join().unwrap();
    }
}
