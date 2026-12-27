//! Work done in short bursts, one per picture, that the stream waits for each time. Between bursts
//! a Mac clocks its cores and memory down, and a burst is over before they are back: comparing two
//! 4K pictures takes 1.3 ms every 8 ms (however many threads), but 0.4 ms back to back. Told when
//! each burst has to be done, the system keeps them fast enough; the threads that share a burst
//! must all belong to it. Elsewhere this does nothing.

#[cfg(target_os = "macos")]
pub use mac::{share, Work};

#[cfg(target_os = "macos")]
mod mac {
    use std::cell::Cell;
    use std::ffi::{c_char, c_void};
    use std::panic::{catch_unwind, AssertUnwindSafe};
    use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicUsize, Ordering::SeqCst};
    use std::sync::Arc;
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};

    #[link(name = "AudioToolbox", kind = "framework")]
    extern "C" {
        /// The public way to a work interval of one's own. Only audio needs the real-time thread
        /// the documentation speaks of.
        fn AudioWorkIntervalCreate(name: *const c_char, clock: u32, attr: *const c_void) -> *mut c_void;
    }
    extern "C" {
        fn os_workgroup_join(group: *mut c_void, token: *mut Token) -> i32;
        fn os_workgroup_leave(group: *mut c_void, token: *mut Token);
        fn os_workgroup_interval_start(group: *mut c_void, start: u64, deadline: u64, data: *mut c_void) -> i32;
        fn os_workgroup_interval_finish(group: *mut c_void, data: *mut c_void) -> i32;
        fn os_release(object: *mut c_void);
        fn mach_absolute_time() -> u64;
        fn mach_timebase_info(info: *mut [u32; 2]) -> i32;
        fn pthread_set_qos_class_self_np(class: u32, relative: i32) -> i32;
    }
    const OS_CLOCK_MACH_ABSOLUTE_TIME: u32 = 32;
    const QOS_CLASS_USER_INTERACTIVE: u32 = 0x21;

    /// Threads that share a burst with the one it belongs to. More don't make it shorter: reading
    /// the pictures from memory is most of it.
    const HELPERS: usize = 2;
    /// How long they look out for more before they sleep (waking one takes about as long).
    const LINGER: Duration = Duration::from_micros(40);

    /// os_workgroup_join_token_s (at most 40 bytes).
    #[repr(C, align(8))]
    struct Token([u8; 64]);

    struct Group(*mut c_void);
    // SAFETY: an os object: any thread may use it.
    unsafe impl Send for Group {}
    unsafe impl Sync for Group {}

    impl Group {
        fn join(&self) -> Option<Box<Token>> {
            let mut token = Box::new(Token([0; 64]));
            // SAFETY: the group is alive, the token large enough and kept until `leave`.
            (unsafe { os_workgroup_join(self.0, &mut *token) } == 0).then_some(token)
        }

        fn leave(&self, token: &mut Token) {
            // SAFETY: on the thread that joined with this token.
            unsafe { os_workgroup_leave(self.0, token) }
        }
    }

    impl Drop for Group {
        fn drop(&mut self) {
            // SAFETY: the last reference; every thread has left.
            unsafe { os_release(self.0) }
        }
    }

    /// What a burst's threads share at a time: `f(0)` to `f(n - 1)`, each taken by whoever is free.
    struct Job<'a> {
        f: &'a (dyn Fn(usize) + Sync),
        n: usize,
        next: AtomicUsize,
        failed: AtomicBool,
    }

    impl Job<'_> {
        fn run(&self) {
            loop {
                let i = self.next.fetch_add(1, SeqCst);
                if i >= self.n {
                    return;
                }
                (self.f)(i);
            }
        }
    }

    struct Crew {
        group: Group,
        /// On the stack of the thread in [`Crew::share`], which doesn't return while `busy` isn't 0.
        job: AtomicPtr<Job<'static>>,
        busy: AtomicUsize,
        /// Jobs so far: a helper that sees no new one sleeps.
        count: AtomicUsize,
        stop: AtomicBool,
    }

    impl Crew {
        fn help(&self) {
            let Some(mut token) = self.group.join() else { return };
            let mut seen = 0;
            let mut since = Instant::now();
            while !self.stop.load(SeqCst) {
                let count = self.count.load(SeqCst);
                if count != seen {
                    seen = count;
                    // Counted as busy before the job is looked at: once it is taken back and nobody
                    // is busy, nobody holds it.
                    self.busy.fetch_add(1, SeqCst);
                    // SAFETY: see `job`.
                    if let Some(job) = unsafe { self.job.load(SeqCst).as_ref() } {
                        if catch_unwind(AssertUnwindSafe(|| job.run())).is_err() {
                            job.failed.store(true, SeqCst);
                        }
                    }
                    self.busy.fetch_sub(1, SeqCst);
                    since = Instant::now();
                } else if since.elapsed() < LINGER {
                    std::hint::spin_loop();
                } else {
                    // (A job since `count` was read has unparked this thread: no sleep then.)
                    std::thread::park();
                    since = Instant::now();
                }
            }
            self.group.leave(&mut token);
        }
    }

    thread_local! {
        /// The burst this thread is in, if any: its Work.
        static NOW: Cell<*const Work> = const { Cell::new(std::ptr::null()) };
    }

    /// In a burst: `f(0)` to `f(n - 1)`, on its threads. False (nothing done) if this thread isn't in
    /// one.
    pub fn share(n: usize, f: &(dyn Fn(usize) + Sync)) -> bool {
        // SAFETY: set from `begin` to `end` of a Work that this thread owns (`end` runs when it is
        // dropped, too).
        match unsafe { NOW.get().as_ref() } {
            Some(work) => {
                work.share(n, f);
                true
            }
            None => false,
        }
    }

    /// The bursts of one thread, the one that made it (so it isn't `Send`).
    pub struct Work {
        crew: Arc<Crew>,
        helpers: Vec<JoinHandle<()>>,
        token: Option<Box<Token>>,
        /// `mach_absolute_time` ticks per µs, as a fraction.
        ticks: (u64, u64),
    }

    impl Work {
        /// For the calling thread. None if the system won't.
        pub fn join() -> Option<Box<Work>> {
            let mut base = [0u32; 2];
            // SAFETY: as documented; no attributes.
            let group = unsafe {
                if mach_timebase_info(&mut base) != 0 || base[0] == 0 {
                    return None;
                }
                AudioWorkIntervalCreate(c"uulan".as_ptr(), OS_CLOCK_MACH_ABSOLUTE_TIME, std::ptr::null())
            };
            if group.is_null() {
                return None;
            }
            let group = Group(group);
            let token = group.join()?;
            let crew = Arc::new(Crew {
                group,
                job: AtomicPtr::new(std::ptr::null_mut()),
                busy: AtomicUsize::new(0),
                count: AtomicUsize::new(0),
                stop: AtomicBool::new(false),
            });
            let helpers = (0..HELPERS)
                .filter_map(|_| {
                    let crew = crew.clone();
                    let help = move || {
                        // SAFETY: this thread's own class.
                        unsafe { pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0) };
                        crew.help()
                    };
                    std::thread::Builder::new().name("uulan.work".into()).spawn(help).ok()
                })
                .collect();
            Some(Box::new(Work { crew, helpers, token: Some(token), ticks: (1000 * base[1] as u64, base[0] as u64) }))
        }

        /// A burst begins, to be done within `us`.
        pub fn begin(self: &mut Box<Self>, us: u64) {
            self.end();
            // SAFETY: this thread joined the group.
            let begun = unsafe {
                let now = mach_absolute_time();
                let deadline = now + us * self.ticks.0 / self.ticks.1;
                os_workgroup_interval_start(self.crew.group.0, now, deadline, std::ptr::null_mut()) == 0
            };
            if begun {
                NOW.set(&**self);
            }
        }

        /// It is done (nothing if none began).
        pub fn end(&mut self) {
            if std::ptr::eq(NOW.get(), self) {
                NOW.set(std::ptr::null());
                // SAFETY: as above, and one was started.
                unsafe { os_workgroup_interval_finish(self.crew.group.0, std::ptr::null_mut()) };
            }
        }

        fn share(&self, n: usize, f: &(dyn Fn(usize) + Sync)) {
            let job = Job { f, n, next: AtomicUsize::new(0), failed: AtomicBool::new(false) };
            if n < 2 {
                return job.run();
            }
            /// Takes the job back, also when this thread's part of it panics.
            struct Shared<'a>(&'a Work);
            impl Drop for Shared<'_> {
                fn drop(&mut self) {
                    self.0.crew.job.store(std::ptr::null_mut(), SeqCst);
                    while self.0.crew.busy.load(SeqCst) != 0 {
                        std::hint::spin_loop();
                    }
                    NOW.set(self.0);
                }
            }
            let crew = &*self.crew;
            crew.job.store((&job as *const Job).cast_mut().cast(), SeqCst);
            let shared = Shared(self);
            // One job at a time: what `f` shares goes elsewhere.
            NOW.set(std::ptr::null());
            crew.count.fetch_add(1, SeqCst);
            for h in &self.helpers {
                h.thread().unpark();
            }
            job.run();
            drop(shared);
            assert!(!job.failed.load(SeqCst), "a part of the work failed");
        }
    }

    impl Drop for Work {
        fn drop(&mut self) {
            self.end();
            self.crew.stop.store(true, SeqCst);
            for h in self.helpers.drain(..) {
                h.thread().unpark();
                let _ = h.join();
            }
            if let Some(mut token) = self.token.take() {
                self.crew.group.leave(&mut token);
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::sync::atomic::AtomicU32;

        #[test]
        fn bursts_share_all_the_work_once() {
            assert!(!share(1, &|_| {}));
            let mut work = Work::join().expect("a work interval");
            for round in 0..2_000usize {
                if round % 10 == 0 {
                    work.begin(2_000);
                }
                let n = round % 9;
                let done: Vec<AtomicU32> = (0..n).map(|_| AtomicU32::new(0)).collect();
                assert!(share(n, &|i| {
                    done[i].fetch_add(1, SeqCst);
                }));
                assert!(done.iter().all(|d| d.load(SeqCst) == 1), "round {round}");
                assert!(share(n.min(3), &|_| assert!(!share(2, &|_| {}) || n < 2)));
                if round % 100 == 99 {
                    // Long enough for the helpers to sleep.
                    work.end();
                    assert!(!share(1, &|_| {}));
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        }

        #[test]
        fn a_part_that_panics_is_reported_and_the_next_work_goes_on() {
            let mut work = Work::join().expect("a work interval");
            work.begin(2_000);
            for bad in 0..6 {
                let out = catch_unwind(AssertUnwindSafe(|| share(6, &|i| assert!(i != bad, "on purpose"))));
                assert!(out.is_err());
            }
            let sum = AtomicUsize::new(0);
            assert!(share(6, &|i| {
                sum.fetch_add(i, SeqCst);
            }));
            assert_eq!(sum.load(SeqCst), 15);
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub struct Work;

#[cfg(not(target_os = "macos"))]
impl Work {
    pub fn join() -> Option<Box<Work>> {
        None
    }
    pub fn begin(self: &mut Box<Self>, _us: u64) {}
    pub fn end(&mut self) {}
}

#[cfg(not(target_os = "macos"))]
pub fn share(_n: usize, _f: &(dyn Fn(usize) + Sync)) -> bool {
    false
}
