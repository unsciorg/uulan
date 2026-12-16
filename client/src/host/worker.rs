//! Runs an encoder that blocks until its picture is done (native NVENC, Quick Sync) on a thread
//! of its own, one picture in flight. On the capture thread it held the capture up: every
//! picture was captured, converted and encoded in turn, so at 4K a P2 NVENC picture (~8.5 ms,
//! just over a 120 Hz refresh) missed every other refresh and the stream ran at 60 fps (RTX 4060
//! Laptop; 120 fps with the worker). With it the GPU converts the next picture while this one is
//! being encoded.

use anyhow::{bail, Result};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

/// An encoder that returns from `encode` once the picture has been handed to the output.
/// `T` is the picture: a texture from the capture's ring, which outlives the one held here.
pub trait Blocking<T>: Send + Sync + 'static {
    fn encode(&self, picture: &T, capture_us: u64) -> Result<()>;
}

struct State<T> {
    job: Option<(T, u64)>,
    busy: bool,
    stop: bool,
    error: Option<String>,
}

struct Pipe<T> {
    state: Mutex<State<T>>,
    cv: Condvar,
}

pub struct Worker<E, T: Send + 'static> {
    /// The encoder itself: rate changes and keyframe requests go straight to it.
    pub enc: Arc<E>,
    pipe: Arc<Pipe<T>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl<E: Blocking<T>, T: Clone + Send + 'static> Worker<E, T> {
    pub fn new(enc: E, name: &str) -> Result<Self> {
        let enc = Arc::new(enc);
        let state = State { job: None, busy: false, stop: false, error: None };
        let pipe = Arc::new(Pipe { state: Mutex::new(state), cv: Condvar::new() });
        let (e, p) = (enc.clone(), pipe.clone());
        let thread = std::thread::Builder::new().name(name.into()).spawn(move || loop {
            let mut st = p.state.lock().unwrap();
            while st.job.is_none() && !st.stop {
                st = p.cv.wait(st).unwrap();
            }
            if st.stop {
                return;
            }
            let (picture, t) = st.job.take().unwrap();
            drop(st);
            let result = e.encode(&picture, t);
            drop(picture);
            let mut st = p.state.lock().unwrap();
            st.busy = false;
            if let Err(e) = result {
                st.error = Some(format!("{e:#}"));
            }
            p.cv.notify_all();
        })?;
        Ok(Self { enc, pipe, thread: Some(thread) })
    }

    /// Whether the picture before has been encoded (waits up to `d` for it).
    pub fn wait_ready(&self, d: Duration) -> bool {
        let st = self.pipe.state.lock().unwrap();
        let (st, _) = self.pipe.cv.wait_timeout_while(st, d, |s| s.busy && s.error.is_none()).unwrap();
        !st.busy || st.error.is_some()
    }

    /// Hands the picture to the worker; an error is the previous picture's.
    pub fn submit(&self, picture: &T, capture_us: u64) -> Result<()> {
        let mut st = self.pipe.state.lock().unwrap();
        if let Some(e) = st.error.take() {
            bail!("{e}");
        }
        if st.busy {
            bail!("a picture is still being encoded");
        }
        st.busy = true;
        st.job = Some((picture.clone(), capture_us));
        self.pipe.cv.notify_all();
        Ok(())
    }
}

impl<E, T: Send + 'static> Drop for Worker<E, T> {
    /// Waits for the picture in flight: the encoder is closed only after it.
    fn drop(&mut self) {
        self.pipe.state.lock().unwrap().stop = true;
        self.pipe.cv.notify_all();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    /// Takes 30 ms a picture; picture 0 fails.
    struct Slow(Mutex<Vec<u32>>);

    impl Blocking<u32> for Slow {
        fn encode(&self, picture: &u32, _capture_us: u64) -> Result<()> {
            std::thread::sleep(Duration::from_millis(30));
            if *picture == 0 {
                bail!("picture 0");
            }
            self.0.lock().unwrap().push(*picture);
            Ok(())
        }
    }

    #[test]
    fn submit_does_not_wait_and_takes_one_at_a_time() {
        let w = Worker::new(Slow(Mutex::new(Vec::new())), "t").unwrap();
        let t = Instant::now();
        w.submit(&1, 0).unwrap();
        assert!(t.elapsed() < Duration::from_millis(20));
        assert!(!w.wait_ready(Duration::ZERO));
        assert!(w.submit(&2, 0).is_err());
        assert!(w.wait_ready(Duration::from_secs(5)));
        w.submit(&3, 0).unwrap();
        let enc = w.enc.clone();
        drop(w); // waits for the picture in flight, if it started
        assert!(matches!(enc.0.lock().unwrap().as_slice(), [1] | [1, 3]));
    }

    #[test]
    fn an_error_reaches_the_next_submit() {
        let w = Worker::new(Slow(Mutex::new(Vec::new())), "t").unwrap();
        w.submit(&0, 0).unwrap();
        assert!(w.wait_ready(Duration::from_secs(5)));
        assert_eq!(w.submit(&1, 0).unwrap_err().to_string(), "picture 0");
        w.submit(&1, 0).unwrap();
    }
}
