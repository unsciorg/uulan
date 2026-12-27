//! Optional TCP video sender (`VIDEO_HELLO` / `VIDEO_READY` / `VIDEO_FRAME`), shared by every host.
//!
//! Keeps high-bitrate video off UDP when cross-ISP UDP QoS throttles it, while audio, mouse
//! movement, ping/pong and telemetry continue on UDP. Uses a bounded send buffer (1 MiB) and a
//! drop-to-keyframe queue so a slow TCP link cannot accumulate unbounded pending frames.

use crate::log;
use crate::stats::{StageSampler, StageSummary};
use anyhow::Result;
use std::collections::VecDeque;
use std::io::Write;
use std::net::{Shutdown, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::Duration;
use uulan_core::net::{now_us, read_msg, write_msg};
use uulan_core::proto::*;

/// Bounded kernel send buffer: big enough for high-bitrate WAN BDP (100 Mbps @ 50 ms = 625 KiB),
/// small enough to avoid multi-second kernel bufferbloat.
const TCP_VIDEO_SNDBUF: usize = 1 << 20;
/// Hard limits on pending frames, excluding the single write already in progress.
const MAX_QUEUED_FRAMES: usize = 3;
const MAX_QUEUED_BYTES: usize = MAX_VIDEO_FRAME;
/// Drop queued frames that have waited this long without going out.
const MAX_QUEUE_AGE_US: u64 = 100_000;
/// Retry when the session's keyframe throttle suppressed a recovery request.
const KEYFRAME_RETRY: Duration = Duration::from_millis(400);

struct VideoJob {
    data: Vec<u8>,
    flags: u8,
    capture_us: u64,
    enqueued_us: u64,
    frame_id: u32,
}

struct Queue {
    frames: VecDeque<VideoJob>,
    waiting_key: bool,
    request_key: bool,
    closed: bool,
}

impl Default for Queue {
    fn default() -> Self {
        Self { frames: VecDeque::new(), waiting_key: true, request_key: false, closed: false }
    }
}

impl Queue {
    fn stale(&self, now: u64) -> bool {
        self.frames.front().is_some_and(|f| now.saturating_sub(f.enqueued_us) >= MAX_QUEUE_AGE_US)
    }

    fn reset(&mut self) -> u32 {
        let dropped = self.frames.len() as u32;
        self.frames.clear();
        self.waiting_key = true;
        self.request_key = true;
        dropped
    }

    /// Called by the producer, even while the writer is blocked in write_all.
    /// Never send dependent frames across a gap created here.
    fn push(&mut self, job: VideoJob) -> u32 {
        let wire_bytes = job.data.len() + TCP_VIDEO_FRAME_HEADER;
        if wire_bytes > MAX_VIDEO_FRAME {
            return self.reset() + 1;
        }

        let mut dropped = 0;
        let queued_bytes: usize = self.frames.iter().map(|f| f.data.len() + TCP_VIDEO_FRAME_HEADER).sum();
        if self.frames.len() >= MAX_QUEUED_FRAMES
            || queued_bytes + wire_bytes > MAX_QUEUED_BYTES
            || self.stale(job.enqueued_us)
        {
            dropped = self.reset();
        }
        if job.flags & VIDEO_F_KEY != 0 {
            self.waiting_key = false;
            self.request_key = false;
        } else if self.waiting_key {
            return dropped + 1;
        }
        self.frames.push_back(job);
        dropped
    }
}

#[derive(Default)]
struct StatsInner {
    frames: u64,
    bytes: u64,
    drops: u32,
    send_errors: u32,
    send_queue: StageSampler,
    cap_to_tx: StageSampler,
}

/// 500 ms host-interval counters for the active TCP video channel.
#[derive(Clone, Copy, Debug, Default)]
pub struct TcpIntervalStats {
    pub active: bool,
    pub bytes: u64,
    pub frames: u64,
    pub drops: u32,
    pub send_errors: u32,
    pub send_queue: StageSummary,
    pub cap_to_tx: StageSummary,
}

pub struct TcpVideo {
    sock: TcpStream,
    q: Mutex<Queue>,
    cv: Condvar,
    ready: AtomicBool,
    closed: AtomicBool,
    stats: Mutex<StatsInner>,
}

impl TcpVideo {
    pub fn hello_token(body: &[u8]) -> Option<u32> {
        Reader::new(body).u32()
    }

    pub fn reject(mut stream: TcpStream) {
        let _ = write_msg(&mut stream, VIDEO_HELLO, &[1]);
        let _ = stream.shutdown(Shutdown::Both);
    }

    /// Accepts a validated `VIDEO_HELLO` socket, replies `status = 0`, and spawns the send thread.
    /// Frames stay on UDP until the client sends `VIDEO_READY`, at which point `on_ready` is
    /// invoked (to clamp the starting bitrate to 30 Mbps and force an initial keyframe).
    pub fn accept(
        mut stream: TcpStream,
        on_ready: Box<dyn FnOnce() + Send>,
        on_need_keyframe: Box<dyn Fn() + Send + Sync>,
    ) -> Result<Arc<Self>> {
        stream.set_nodelay(true)?;
        let sr = socket2::SockRef::from(&stream);
        let _ = sr.set_send_buffer_size(TCP_VIDEO_SNDBUF);
        set_nosigpipe(&stream);
        stream.set_write_timeout(Some(Duration::from_secs(5)))?;
        write_msg(&mut stream, VIDEO_HELLO, &[0])?;
        let sock_for_close = stream.try_clone()?;
        let tv = Arc::new(TcpVideo {
            sock: sock_for_close,
            q: Mutex::new(Queue::default()),
            cv: Condvar::new(),
            ready: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            stats: Mutex::new(StatsInner::default()),
        });
        let me = tv.clone();
        std::thread::Builder::new()
            .name("host-tcp-video-tx".into())
            .spawn(move || {
                raise_priority();
                me.run(stream, on_ready, on_need_keyframe);
            })?;
        Ok(tv)
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Relaxed)
    }

    pub fn is_active(&self) -> bool {
        self.ready.load(Relaxed) && !self.closed.load(Relaxed)
    }

    /// Enqueues a video frame when TCP video is ready; otherwise returns `Err(data)` so UDP sends it.
    pub fn send_frame(&self, frame_id: u32, flags: u8, capture_us: u64, data: Vec<u8>) -> std::result::Result<(), Vec<u8>> {
        if self.closed.load(Relaxed) || !self.ready.load(Relaxed) {
            return Err(data);
        }
        let mut q = self.q.lock().unwrap();
        if q.closed {
            return Err(data);
        }
        let dropped = q.push(VideoJob { data, flags, capture_us, enqueued_us: now_us(), frame_id });
        let wake = !q.frames.is_empty() || q.request_key;
        drop(q);
        if dropped > 0 {
            let mut stats = self.stats.lock().unwrap();
            stats.drops = stats.drops.saturating_add(dropped);
        }
        if wake {
            self.cv.notify_one();
        }
        Ok(())
    }

    pub fn backlog_us(&self) -> u64 {
        if self.closed.load(Relaxed) || !self.ready.load(Relaxed) {
            return 0;
        }
        let q = self.q.lock().unwrap();
        q.frames.front().map_or(0, |f| now_us().saturating_sub(f.enqueued_us))
    }

    pub fn take_interval(&self) -> TcpIntervalStats {
        let mut s = self.stats.lock().unwrap();
        TcpIntervalStats {
            active: self.is_active(),
            bytes: std::mem::take(&mut s.bytes),
            frames: std::mem::take(&mut s.frames),
            drops: std::mem::take(&mut s.drops),
            send_errors: std::mem::take(&mut s.send_errors),
            send_queue: s.send_queue.take(),
            cap_to_tx: s.cap_to_tx.take(),
        }
    }

    pub fn close(&self) {
        if self.closed.swap(true, Relaxed) {
            return;
        }
        {
            let mut q = self.q.lock().unwrap();
            q.closed = true;
            q.frames.clear();
        }
        self.cv.notify_all();
        let _ = self.sock.shutdown(Shutdown::Both);
    }

    fn run(
        &self,
        mut stream: TcpStream,
        on_ready: Box<dyn FnOnce() + Send>,
        on_need_keyframe: Box<dyn Fn() + Send + Sync>,
    ) {
        // Wait for VIDEO_READY so we never flood frames before the viewer attaches its decoder.
        let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
        let ok = matches!(read_msg(&mut stream), Ok((VIDEO_READY, _)));
        let _ = stream.set_read_timeout(None);
        if !ok || self.closed.load(Relaxed) {
            self.close();
            return;
        }
        self.ready.store(true, Relaxed);
        on_ready();

        let mut hdr = [0u8; 4 + TCP_VIDEO_FRAME_HEADER];
        loop {
            let mut q = self.q.lock().unwrap();
            while q.frames.is_empty() && !q.closed && !q.request_key {
                if q.waiting_key {
                    let (next, timeout) = self.cv.wait_timeout(q, KEYFRAME_RETRY).unwrap();
                    q = next;
                    if timeout.timed_out() && q.waiting_key && !q.closed {
                        q.request_key = true;
                    }
                } else {
                    q = self.cv.wait(q).unwrap();
                }
            }
            if q.closed {
                break;
            }
            let dropped = if q.stale(now_us()) { q.reset() } else { 0 };
            let request_key = std::mem::take(&mut q.request_key);
            let job = q.frames.pop_front();
            drop(q);
            if dropped > 0 {
                let mut stats = self.stats.lock().unwrap();
                stats.drops = stats.drops.saturating_add(dropped);
            }
            if request_key {
                on_need_keyframe();
            }
            let Some(job) = job else { continue };
            let frame_len = TCP_VIDEO_FRAME_HEADER + job.data.len();
            let t_start = now_us();
            let queue_wait = t_start.saturating_sub(job.enqueued_us);
            hdr[0..4].copy_from_slice(&(frame_len as u32).to_le_bytes());
            hdr[4] = VIDEO_FRAME;
            hdr[5] = job.flags;
            hdr[6..10].copy_from_slice(&job.frame_id.to_le_bytes());
            hdr[10..18].copy_from_slice(&job.capture_us.to_le_bytes());
            if let Err(e) = stream.write_all(&hdr).and_then(|()| stream.write_all(&job.data)) {
                log(format!("TCP video send failed: {e}"));
                self.stats.lock().unwrap().send_errors += 1;
                break;
            }
            let t_done = now_us();
            let mut s = self.stats.lock().unwrap();
            s.send_queue.record(queue_wait);
            s.frames += 1;
            s.bytes += (4 + frame_len) as u64;
            if job.capture_us > 0 && t_done >= job.capture_us {
                s.cap_to_tx.record(t_done - job.capture_us);
            }
        }
        self.close();
    }
}

/// Per-session holder so the video encoder routes frames to TCP once ready, or falls back to UDP.
#[derive(Default)]
pub struct TcpVideoSlot {
    inner: RwLock<Option<Arc<TcpVideo>>>,
}

impl TcpVideoSlot {
    pub fn replace(&self, tv: Arc<TcpVideo>) {
        let old = self.inner.write().unwrap().replace(tv);
        if let Some(old) = old {
            old.close();
        }
    }

    pub fn is_active(&self) -> bool {
        self.inner.read().unwrap().as_ref().is_some_and(|t| t.is_active())
    }

    pub fn send(&self, frame_id: u32, flags: u8, capture_us: u64, data: Vec<u8>) -> std::result::Result<(), Vec<u8>> {
        let cur = self.inner.read().unwrap().as_ref().filter(|t| t.is_active()).cloned();
        match cur {
            Some(tv) => tv.send_frame(frame_id, flags, capture_us, data),
            None => Err(data),
        }
    }

    pub fn backlog_us(&self) -> u64 {
        self.inner.read().unwrap().as_ref().map_or(0, |t| t.backlog_us())
    }

    pub fn take_interval(&self) -> TcpIntervalStats {
        self.inner
            .read()
            .unwrap()
            .as_ref()
            .filter(|t| !t.is_closed())
            .map_or_else(TcpIntervalStats::default, |t| t.take_interval())
    }

    pub fn close(&self) {
        if let Some(old) = self.inner.write().unwrap().take() {
            old.close();
        }
    }
}

fn set_nosigpipe(_stream: &TcpStream) {
    #[cfg(target_os = "macos")]
    unsafe {
        use std::os::unix::io::AsRawFd;
        let yes: libc::c_int = 1;
        libc::setsockopt(
            _stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_NOSIGPIPE,
            &yes as *const _ as *const libc::c_void,
            std::mem::size_of_val(&yes) as libc::socklen_t,
        );
    }
}

fn raise_priority() {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST};
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn tcp_video_accepts_and_forwards_frames_with_flags() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let ready_calls = Arc::new(AtomicUsize::new(0));
        let ready_c = ready_calls.clone();

        let srv = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let (ty, body) = read_msg(&mut s).unwrap();
            assert_eq!(ty, VIDEO_HELLO);
            assert_eq!(TcpVideo::hello_token(&body), Some(77));
            TcpVideo::accept(
                s,
                Box::new(move || {
                    ready_c.fetch_add(1, Relaxed);
                }),
                Box::new(|| {}),
            )
            .unwrap()
        });

        let mut client = TcpStream::connect(addr).unwrap();
        write_msg(&mut client, VIDEO_HELLO, &77u32.to_le_bytes()).unwrap();
        let (ty, body) = read_msg(&mut client).unwrap();
        assert_eq!((ty, body.as_slice()), (VIDEO_HELLO, &[0][..]));
        write_msg(&mut client, VIDEO_READY, &[]).unwrap();

        let tv = srv.join().unwrap();
        let slot = TcpVideoSlot::default();
        slot.replace(tv);
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while ready_calls.load(Relaxed) == 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(slot.is_active());

        // Non-keyframe before first keyframe is dropped.
        assert!(slot.send(1, 0, 100, b"drop-p".to_vec()).is_ok());
        // Keyframe and region packet pass through with flags intact.
        assert!(slot.send(2, VIDEO_F_KEY, 200, b"key-au".to_vec()).is_ok());
        assert!(slot.send(3, VIDEO_F_REGION, 300, b"reg-au".to_vec()).is_ok());

        let (t1, b1) = read_msg(&mut client).unwrap();
        let (t2, b2) = read_msg(&mut client).unwrap();
        assert_eq!(t1, VIDEO_FRAME);
        assert_eq!(b1[0], VIDEO_F_KEY);
        assert_eq!(u32::from_le_bytes(b1[1..5].try_into().unwrap()), 2);
        assert_eq!(&b1[13..], b"key-au");

        assert_eq!(t2, VIDEO_FRAME);
        assert_eq!(b2[0], VIDEO_F_REGION);
        assert_eq!(u32::from_le_bytes(b2[1..5].try_into().unwrap()), 3);
        assert_eq!(&b2[13..], b"reg-au");

        let mut total_frames = 0u64;
        let mut total_drops = 0u32;
        let mut total_bytes = 0u64;
        let mut last_active = false;
        let stat_deadline = std::time::Instant::now() + Duration::from_secs(2);
        while total_frames < 2 && std::time::Instant::now() < stat_deadline {
            let iv = slot.take_interval();
            last_active |= iv.active;
            total_frames += iv.frames;
            total_drops += iv.drops;
            total_bytes += iv.bytes;
            if total_frames < 2 {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        assert!(last_active && total_frames == 2 && total_drops >= 1 && total_bytes > 0);
        slot.close();
    }
}


#[cfg(test)]
mod queue_tests {
    use super::*;

    fn frame(id: u32, key: bool, at: u64, size: usize) -> VideoJob {
        VideoJob {
            data: vec![0; size],
            flags: if key { VIDEO_F_KEY } else { 0 },
            capture_us: at,
            enqueued_us: at,
            frame_id: id,
        }
    }

    #[test]
    fn blocked_writer_bounds_queue_and_resumes_at_keyframe() {
        let mut q = Queue::default();
        assert_eq!(q.push(frame(1, true, 1, 32)), 0);
        for id in 2..=3 {
            assert_eq!(q.push(frame(id, false, id.into(), 32)), 0);
        }
        assert_eq!(q.frames.len(), MAX_QUEUED_FRAMES);
        assert_eq!(q.push(frame(4, false, 4, 32)), 4);
        assert!(q.frames.is_empty() && q.request_key);
        for id in 5..100 {
            assert_eq!(q.push(frame(id, false, id.into(), 32)), 1);
            assert!(q.frames.is_empty());
        }
        assert_eq!(q.push(frame(100, true, 100, 32)), 0);
        assert_eq!(q.push(frame(101, false, 101, 32)), 0);
        assert!(!q.request_key);
        assert_eq!(q.frames.iter().map(|f| f.frame_id).collect::<Vec<_>>(), [100, 101]);
    }

    #[test]
    fn queue_drops_aged_frames_and_honors_byte_budget() {
        let mut q = Queue::default();
        assert_eq!(q.push(frame(1, true, 1, 32)), 0);
        assert_eq!(q.push(frame(2, true, 1 + MAX_QUEUE_AGE_US, 32)), 1);
        assert_eq!(q.frames.front().unwrap().frame_id, 2);

        let near_limit = MAX_QUEUED_BYTES - TCP_VIDEO_FRAME_HEADER;
        assert_eq!(q.push(frame(3, true, 2 + MAX_QUEUE_AGE_US, near_limit)), 1);
        assert_eq!(q.frames.front().unwrap().frame_id, 3);
        assert_eq!(q.push(frame(4, false, 3 + MAX_QUEUE_AGE_US, 1)), 2);
        assert!(q.frames.is_empty() && q.request_key);
    }
}
