//! Injecting the viewer's input, on a thread of its own ([`InputQueue`]).
//!
//! An injected event can take the system a while: Windows' SendInput returns only once every
//! program's mouse and keyboard hooks have seen it. A mouse sends up to a thousand moves a second,
//! so where one takes over a millisecond they come in faster than they go. On the thread that
//! receives them, that filled the socket's buffer: every move, ping, report and NACK then waited
//! behind up to a minute of old moves (issue #34).

use crate::log;
use crate::platform::Input;
use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use uulan_core::proto::ScrollKind;

/// How long the end of a session waits for the last events.
const END_WAIT: Duration = Duration::from_secs(1);

/// Everything the viewer does, injected in the order it arrived. Moves that wait become one: the
/// newest position, or the sum of the relative ones.
pub(crate) struct InputQueue(Arc<Shared>);

struct Shared {
    q: Mutex<Queue>,
    wake: Condvar,
    done: Condvar,
}

#[derive(Default)]
struct Queue {
    events: VecDeque<Event>,
    /// Nothing more is taken in; the thread ends after what is in `events`.
    ended: bool,
    done: bool,
}

enum Event {
    Move(Move),
    Do(Box<dyn FnOnce(&dyn Input) + Send>),
}

/// To a position (if any), then by a distance.
#[derive(Default)]
struct Move {
    to: Option<(u16, u16)>,
    by: (i32, i32),
}

impl InputQueue {
    pub fn new(input: Arc<dyn Input>) -> Self {
        let shared = Arc::new(Shared { q: Mutex::default(), wake: Condvar::new(), done: Condvar::new() });
        let s = shared.clone();
        std::thread::Builder::new()
            .name("host-input".into())
            .spawn(move || {
                #[cfg(target_os = "macos")]
                crate::udp::raise_priority();
                s.run(&*input)
            })
            .unwrap();
        InputQueue(shared)
    }

    pub fn mouse_move(&self, x: u16, y: u16) {
        self.moved(|m| *m = Move { to: Some((x, y)), by: (0, 0) });
    }

    pub fn mouse_rel(&self, dx: i16, dy: i16) {
        self.moved(|m| m.by = (m.by.0.saturating_add(dx as i32), m.by.1.saturating_add(dy as i32)));
    }

    pub fn key(&self, scancode: u16, down: bool, repeat: bool) {
        self.then(move |i| i.key(scancode, down, repeat));
    }

    pub fn button(&self, button: u8, down: bool, x: u16, y: u16, at_current: bool) {
        self.then(move |i| i.button(button, down, x, y, at_current));
    }

    pub fn scroll(&self, dx: i16, dy: i16, kind: ScrollKind) {
        self.then(move |i| i.scroll(dx, dy, kind));
    }

    pub fn release_all(&self) {
        self.then(|i| i.release_all());
    }

    pub fn paste(&self) {
        self.then(|i| i.paste());
    }

    /// The session is over: lifts what the viewer holds, after all it did before, and returns once
    /// that is done. Nothing is injected afterwards.
    pub fn end(&self) {
        let mut q = self.0.q.lock().unwrap();
        if !q.ended {
            q.events.push_back(Event::Do(Box::new(|i| i.release_all())));
            q.ended = true;
        }
        self.0.wake.notify_one();
        let (mut q, late) = self.0.done.wait_timeout_while(q, END_WAIT, |q| !q.done).unwrap();
        if late.timed_out() {
            // Only the release is still wanted.
            let n = q.events.len().saturating_sub(1);
            q.events.drain(..n);
            log("input: the system is still busy with an injected event");
        }
    }

    fn moved(&self, f: impl FnOnce(&mut Move)) {
        self.push(|events| {
            if let Some(Event::Move(m)) = events.back_mut() {
                return f(m);
            }
            let mut m = Move::default();
            f(&mut m);
            events.push_back(Event::Move(m));
        });
    }

    fn then(&self, f: impl FnOnce(&dyn Input) + Send + 'static) {
        self.push(|events| events.push_back(Event::Do(Box::new(f))));
    }

    fn push(&self, f: impl FnOnce(&mut VecDeque<Event>)) {
        let mut q = self.0.q.lock().unwrap();
        if !q.ended {
            f(&mut q.events);
            self.0.wake.notify_one();
        }
    }
}

impl Drop for InputQueue {
    fn drop(&mut self) {
        self.0.q.lock().unwrap().ended = true;
        self.0.wake.notify_one();
    }
}

impl Shared {
    fn run(&self, input: &dyn Input) {
        let mut slow = Slow::default();
        while let Some(e) = self.next() {
            let t = Instant::now();
            match e {
                Event::Move(m) => m.inject(input),
                Event::Do(f) => f(input),
            }
            if let Some(line) = slow.add(t, t.elapsed()) {
                log(line);
            }
        }
    }

    fn next(&self) -> Option<Event> {
        let mut q = self.q.lock().unwrap();
        loop {
            if let Some(e) = q.events.pop_front() {
                return Some(e);
            }
            if q.ended {
                q.done = true;
                self.done.notify_all();
                return None;
            }
            q = self.wake.wait(q).unwrap();
        }
    }
}

impl Move {
    fn inject(self, input: &dyn Input) {
        if let Some((x, y)) = self.to {
            input.mouse_move(x, y);
        }
        let (mut dx, mut dy) = self.by;
        while (dx, dy) != (0, 0) {
            let step = |d: i32| d.clamp(i16::MIN as i32, i16::MAX as i32);
            let (sx, sy) = (step(dx), step(dy));
            input.mouse_rel(sx as i16, sy as i16);
            (dx, dy) = (dx - sx, dy - sy);
        }
    }
}

/// Tells when the system is slow to take input, which the viewer feels as a lagging pointer: the
/// thread was busy for over a quarter of a [`Slow::WINDOW`], or with one event for `Slow::LONG`.
#[derive(Default)]
struct Slow {
    since: Option<Instant>,
    told: Option<Instant>,
    events: u32,
    busy: Duration,
    longest: Duration,
}

impl Slow {
    const WINDOW: Duration = Duration::from_secs(5);
    const LONG: Duration = Duration::from_millis(100);
    const REMIND: Duration = Duration::from_secs(60);

    /// An event injected at `at` that took `took`: the line to log, if one is due.
    fn add(&mut self, at: Instant, took: Duration) -> Option<String> {
        let since = *self.since.get_or_insert(at);
        self.events += 1;
        self.busy += took;
        self.longest = self.longest.max(took);
        if at + took < since + Self::WINDOW {
            return None;
        }
        let w = std::mem::take(self);
        self.told = w.told;
        let slow = w.busy > Self::WINDOW / 4 || w.longest >= Self::LONG;
        if !slow || w.told.is_some_and(|t| at < t + Self::REMIND) {
            return None;
        }
        self.told = Some(at);
        let ms = |d: Duration| d.as_secs_f64() * 1000.0;
        Some(format!(
            "input: the system is slow to take it: {} events, {:.1} ms each, {:.0} ms the longest (another program's mouse or keyboard hook?)",
            w.events,
            ms(w.busy) / w.events as f64,
            ms(w.longest),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{channel, Receiver, Sender};

    #[derive(Debug, PartialEq)]
    enum Did {
        Move(u16, u16),
        Rel(i16, i16),
        Button(u8, bool),
        Key(u16, bool),
        Release,
    }

    /// Each event waits for a go, like a system that is slow to take them.
    struct Gated {
        did: Sender<Did>,
        go: Mutex<Receiver<()>>,
    }

    impl Gated {
        fn did(&self, d: Did) {
            self.did.send(d).unwrap();
            let _ = self.go.lock().unwrap().recv();
        }
    }

    impl Input for Gated {
        fn key(&self, sc: u16, down: bool, _: bool) {
            self.did(Did::Key(sc, down));
        }
        fn button(&self, b: u8, down: bool, _: u16, _: u16, _: bool) {
            self.did(Did::Button(b, down));
        }
        fn scroll(&self, _: i16, _: i16, _: ScrollKind) {}
        fn mouse_move(&self, x: u16, y: u16) {
            self.did(Did::Move(x, y));
        }
        fn mouse_rel(&self, dx: i16, dy: i16) {
            self.did(Did::Rel(dx, dy));
        }
        fn release_all(&self) {
            self.did(Did::Release);
        }
    }

    /// The queue, stuck in its first event (a move to 0,0); what it injects; its go.
    fn stuck() -> (InputQueue, Receiver<Did>, Sender<()>) {
        let ((did, seen), (go, gate)) = (channel(), channel());
        let q = InputQueue::new(Arc::new(Gated { did, go: Mutex::new(gate) }));
        q.mouse_move(0, 0);
        assert_eq!(seen.recv().unwrap(), Did::Move(0, 0));
        (q, seen, go)
    }

    #[test]
    fn waiting_moves_become_one_and_the_order_stays() {
        let (q, seen, go) = stuck();
        for n in 1..=10_000 {
            q.mouse_move(n, n);
        }
        q.button(0, true, 5, 5, false);
        q.mouse_move(7, 8);
        q.mouse_rel(1, -1);
        q.key(0x1E, true, false);
        // More than one relative move can say.
        for _ in 0..3 {
            q.mouse_rel(30_000, -10);
        }
        drop(go); // no more waiting
        q.end();
        let did: Vec<Did> = seen.try_iter().collect();
        let want = [
            Did::Move(10_000, 10_000),
            Did::Button(0, true),
            Did::Move(7, 8),
            Did::Rel(1, -1),
            Did::Key(0x1E, true),
            Did::Rel(32_767, -30),
            Did::Rel(32_767, 0),
            Did::Rel(24_466, 0),
            Did::Release,
        ];
        assert_eq!(did, want);
    }

    #[test]
    fn nothing_is_injected_after_the_end() {
        let (q, seen, go) = stuck();
        q.key(0x1E, true, false);
        // The system hangs: the session ends all the same, and only the release is left to do.
        let t = Instant::now();
        q.end();
        assert!(t.elapsed() < END_WAIT * 3);
        q.mouse_move(1, 1);
        q.key(0x30, true, false);
        drop(go);
        assert_eq!(seen.iter().collect::<Vec<_>>(), [Did::Release]);
    }

    #[test]
    fn a_slow_system_is_logged_once_a_minute() {
        let start = Instant::now();
        let lines = |took: Duration| {
            let mut slow = Slow::default();
            (0..90_000).filter_map(|ms| slow.add(start + Duration::from_millis(ms), took)).count()
        };
        assert_eq!(lines(Duration::from_micros(50)), 0);
        assert_eq!(lines(Duration::from_micros(900)), 2);
    }
}
