//! Optional TCP video sender for the Windows host (`VIDEO_HELLO` / `VIDEO_READY` / `VIDEO_FRAME`).
//!
//! Keeps high-bitrate video off UDP when cross-ISP UDP QoS throttles it, while audio, mouse
//! movement, ping/pong and telemetry continue on UDP. Uses a bounded send buffer (1 MiB) and a
//! drop-to-keyframe queue so a slow TCP link never accumulates multi-second latency.

use crate::net::{now_us, read_msg, write_msg};
use crate::proto::*;
use anyhow::Result;
use std::collections::VecDeque;
use std::io::Write;
use std::net::{Shutdown, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::Duration;

/// Bounded kernel send buffer: big enough for high-bitrate WAN BDP (100 Mbps @ 50 ms = 625 KiB),
/// small enough to avoid multi-second kernel bufferbloat.
const TCP_VIDEO_SNDBUF: usize = 1 << 20;
/// Drop stale queued P-frames once this many frames wait behind an in-flight write.
const MAX_QUEUED_FRAMES: usize = 3;
/// Or once the oldest queued frame has waited this long without going out.
const MAX_QUEUE_AGE_US: u64 = 100_000;
/// Queue wait or write stall above these thresholds flags TCP congestion to RateControl.
const CONGEST_WAIT_US: u64 = 25_000;
const CONGEST_WRITE_US: u64 = 60_000;

struct VideoJob {
    data: Vec<u8>,
    key: bool,
    capture_us: u64,
    enqueued_us: u64,
    frame_id: u32,
}

#[derive(Default)]
struct Queue {
    frames: VecDeque<VideoJob>,
    closed: bool,
}

#[derive(Default)]
pub struct Stats {
    pub frames: AtomicU64,
    pub bytes: AtomicU64,
    pub drops: AtomicU64,
    pub cap_to_tx_sum_us: AtomicU64,
    congested: AtomicBool,
}

impl Stats {
    pub fn take_congested(&self) -> bool {
        self.congested.swap(false, Relaxed)
    }
}

pub struct TcpVideo {
    sock: TcpStream,
    q: Mutex<Queue>,
    cv: Condvar,
    ready: AtomicBool,
    closed: AtomicBool,
    pub stats: Stats,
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
    /// Video frames are dropped/ignored until the client sends `VIDEO_READY`, at which point
    /// `on_ready` is invoked (to clamp bitrate for TCP and force an initial keyframe).
    pub fn accept(
        mut stream: TcpStream,
        on_ready: Box<dyn FnOnce() + Send>,
        on_need_keyframe: Box<dyn Fn() + Send + Sync>,
    ) -> Result<Arc<Self>> {
        stream.set_nodelay(true)?;
        let sr = socket2::SockRef::from(&stream);
        let _ = sr.set_send_buffer_size(TCP_VIDEO_SNDBUF);
        stream.set_write_timeout(Some(Duration::from_secs(5)))?;
        write_msg(&mut stream, VIDEO_HELLO, &[0])?;
        let sock_for_close = stream.try_clone()?;
        let tv = Arc::new(TcpVideo {
            sock: sock_for_close,
            q: Mutex::new(Queue::default()),
            cv: Condvar::new(),
            ready: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            stats: Stats::default(),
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

    pub fn send_frame(&self, data: Vec<u8>, key: bool, capture_us: u64, frame_id: u32) {
        if self.closed.load(Relaxed) || !self.ready.load(Relaxed) {
            return;
        }
        let mut q = self.q.lock().unwrap();
        if q.closed {
            return;
        }
        q.frames.push_back(VideoJob {
            data,
            key,
            capture_us,
            enqueued_us: now_us(),
            frame_id,
        });
        self.cv.notify_one();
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

        let mut waiting_key = true;
        let mut hdr = [0u8; 4 + TCP_VIDEO_FRAME_HEADER];
        loop {
            let job = {
                let mut q = self.q.lock().unwrap();
                while q.frames.is_empty() && !q.closed {
                    q = self.cv.wait(q).unwrap();
                }
                if q.closed {
                    break;
                }
                let now = now_us();
                let stale = q.frames.len() >= MAX_QUEUED_FRAMES
                    || q.frames.front().is_some_and(|f| now.saturating_sub(f.enqueued_us) > MAX_QUEUE_AGE_US);
                if stale {
                    if let Some(pos) = q.frames.iter().rposition(|f| f.key) {
                        if pos > 0 {
                            q.frames.drain(..pos);
                            self.stats.drops.fetch_add(pos as u64, Relaxed);
                            self.stats.congested.store(true, Relaxed);
                        }
                        waiting_key = false;
                    } else {
                        let dropped = q.frames.len() as u64;
                        q.frames.clear();
                        self.stats.drops.fetch_add(dropped, Relaxed);
                        self.stats.congested.store(true, Relaxed);
                        waiting_key = true;
                        drop(q);
                        on_need_keyframe();
                        continue;
                    }
                }
                q.frames.pop_front()
            };
            let Some(job) = job else { continue };
            if waiting_key && !job.key {
                self.stats.drops.fetch_add(1, Relaxed);
                continue;
            }
            if job.key {
                waiting_key = false;
            }
            let payload_len = job.data.len();
            let frame_len = TCP_VIDEO_FRAME_HEADER + payload_len;
            if frame_len > MAX_VIDEO_FRAME {
                self.stats.drops.fetch_add(1, Relaxed);
                waiting_key = true;
                on_need_keyframe();
                continue;
            }
            let t_start = now_us();
            let queue_wait = t_start.saturating_sub(job.enqueued_us);
            hdr[0..4].copy_from_slice(&(frame_len as u32).to_le_bytes());
            hdr[4] = VIDEO_FRAME;
            hdr[5] = job.key as u8;
            hdr[6..10].copy_from_slice(&job.frame_id.to_le_bytes());
            hdr[10..18].copy_from_slice(&job.capture_us.to_le_bytes());
            if stream.write_all(&hdr).is_err() || stream.write_all(&job.data).is_err() {
                break;
            }
            let t_done = now_us();
            let write_us = t_done.saturating_sub(t_start);
            if queue_wait > CONGEST_WAIT_US || write_us > CONGEST_WRITE_US {
                self.stats.congested.store(true, Relaxed);
            }
            self.stats.frames.fetch_add(1, Relaxed);
            self.stats.bytes.fetch_add((4 + frame_len) as u64, Relaxed);
            if t_done > job.capture_us {
                self.stats.cap_to_tx_sum_us.fetch_add(t_done - job.capture_us, Relaxed);
            }
        }
        self.close();
    }
}

/// Per-session holder so the video encoder callback can route frames to TCP once attached,
/// or fall back to UDP before attachment.
#[derive(Default)]
pub struct TcpVideoSlot {
    inner: RwLock<Option<Arc<TcpVideo>>>,
}

impl TcpVideoSlot {
    pub fn attach(&self, tv: Arc<TcpVideo>) {
        let old = self.inner.write().unwrap().replace(tv);
        if let Some(old) = old {
            old.close();
        }
    }

    pub fn get(&self) -> Option<Arc<TcpVideo>> {
        self.inner.read().unwrap().as_ref().filter(|t| !t.is_closed()).cloned()
    }

    pub fn close(&self) {
        if let Some(old) = self.inner.write().unwrap().take() {
            old.close();
        }
    }

    pub fn bytes(&self) -> u64 {
        self.inner.read().unwrap().as_ref().map_or(0, |t| t.stats.bytes.load(Relaxed))
    }

    pub fn frames(&self) -> u64 {
        self.inner.read().unwrap().as_ref().map_or(0, |t| t.stats.frames.load(Relaxed))
    }

    pub fn drops(&self) -> u64 {
        self.inner.read().unwrap().as_ref().map_or(0, |t| t.stats.drops.load(Relaxed))
    }

    pub fn cap_to_tx_sum_us(&self) -> u64 {
        self.inner.read().unwrap().as_ref().map_or(0, |t| t.stats.cap_to_tx_sum_us.load(Relaxed))
    }

    pub fn take_congested(&self) -> bool {
        self.inner.read().unwrap().as_ref().is_some_and(|t| t.stats.take_congested())
    }
}

fn raise_priority() {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST};
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }
}
