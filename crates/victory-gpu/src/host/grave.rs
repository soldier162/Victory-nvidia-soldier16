//! A thread that only drops what it is handed: the retired objects
//! `host::bury` lets go, once the submissions that may use them have run
//! on the card (`VICTORY_BURY_ASIDE=0`: dropped by the thread that buries,
//! as before).
//!
//! On the relay's thread that release came after the finished count and
//! before the line's ranges and the waiters woken, in what the landing line
//! calls "the rest" (about 7 ms a frame in the first gameplay area,
//! measured upstream; the landing line's "burying" says how much of that it
//! is here). What costs is the frees, not the references: upstream measured
//! 20,000 references to live textures at 0.14 ms to let go, and 100 buffers
//! and 20 textures at 12.7 ms freed.
//!
//! Credit: binarycleric (upstream PR #2007) and qlfu (upstream PR #1358).
//!
//! What is handed is past its last use on the card: `bury` takes only what
//! waited for submissions [`super::bury_lag`] older than one that has
//! finished. Dropping it later, on another thread, changes nothing for the
//! card. D3D12 objects are free-threaded, and what else the retired objects
//! do when dropped is counters and giving slots back to a pool under its
//! own lock, as on any thread that finishes a submission.
//!
//! Memory stays bounded: past [`MOST`] objects handed and not yet dropped,
//! a batch is dropped by the thread that buries, at the old cost (counted
//! for the relay's line), until the thread has caught up.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Condvar, Mutex};
use std::thread::JoinHandle;

/// Objects handed and not yet dropped past which the burying thread drops a
/// batch itself: some six frames of the first gameplay area's 20,000.
pub(crate) const MOST: usize = 1 << 17;

/// The counts the 5-second line shows.
#[derive(Default)]
pub(crate) struct Counts {
    /// Objects handed and not yet dropped, and the most there were since the
    /// line last looked.
    pending: Mutex<(usize, usize)>,
    drained: Condvar,
    /// Objects dropped by the thread, its microseconds dropping them, the
    /// batches.
    pub(crate) dropped: AtomicU64,
    pub(crate) dropping_us: AtomicU64,
    pub(crate) batches: AtomicU64,
    /// Objects the burying thread dropped itself, the thread being behind.
    pub(crate) behind: AtomicU64,
}

impl Counts {
    /// Objects handed and not yet dropped now; the most since the last call.
    pub(crate) fn backlog(&self) -> (usize, usize) {
        let mut p = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let peak = p.1;
        p.1 = p.0;
        (p.0, peak)
    }
}

/// The dropping thread(s) and the way to them. Dropped (in tests), they drop
/// all they were handed and their threads end.
pub(crate) struct Grave<T: Send + 'static> {
    send: Option<mpsc::Sender<Vec<T>>>,
    threads: Vec<JoinHandle<()>>,
    counts: std::sync::Arc<Counts>,
    most: usize,
}

impl<T: Send + 'static> Grave<T> {
    /// One background thread, below normal priority: what it drops waits for
    /// nothing. None when no thread can be made.
    pub(crate) fn new(name: &str, most: usize) -> Option<Self> {
        Self::new_workers(name, most, 1)
    }

    /// `workers` background threads sharing one queue (`workers >= 1`).
    /// Run 20261201-005119 retired 58,746 D3D12 objects/frame (111 ms of drop
    /// work), overflowing one `BELOW_NORMAL` worker past 131,072 (`136,203`)
    /// and stalling `victory-relay` 23.96 ms/frame dropping COM objects inline.
    pub(crate) fn new_workers(name: &str, most: usize, workers: usize) -> Option<Self> {
        let (send, receive) = mpsc::channel::<Vec<T>>();
        let receive = std::sync::Arc::new(Mutex::new(receive));
        let counts = std::sync::Arc::new(Counts::default());
        let workers = workers.max(1);
        let mut threads = Vec::with_capacity(workers);
        for idx in 0..workers {
            let theirs = counts.clone();
            let rx = receive.clone();
            let thread_name = if workers == 1 {
                name.to_owned()
            } else {
                format!("{name}-{idx}")
            };
            let label = thread_name.clone();
            let spawned = std::thread::Builder::new()
                .name(thread_name)
                .spawn(move || {
                    #[cfg(windows)]
                    let mut boosted = false;
                    #[cfg(windows)]
                    {
                        use windows_sys::Win32::System::Threading::{
                            GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
                        };
                        // SAFETY: this thread's own priority.
                        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
                        // Its frees stay off the cores the frames run on.
                        crate::cores::keep_off_the_frames_cores(&label);
                    }
                    // Until every sender is gone and all that was sent is dropped.
                    loop {
                        let next = {
                            let guard = rx.lock().unwrap_or_else(|e| e.into_inner());
                            guard.recv()
                        };
                        let Ok(batch) = next else { break };
                        #[cfg(windows)]
                        {
                            use windows_sys::Win32::System::Threading::{
                                GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
                                THREAD_PRIORITY_NORMAL,
                            };
                            let backlog = theirs.pending.lock().unwrap_or_else(|e| e.into_inner()).0;
                            if !boosted && backlog > 32_768 {
                                // SAFETY: this thread's own priority.
                                unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_NORMAL) };
                                boosted = true;
                            } else if boosted && backlog <= 16_384 {
                                // SAFETY: this thread's own priority.
                                unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
                                boosted = false;
                            }
                        }
                        let n = batch.len();
                        let began = std::time::Instant::now();
                        drop(batch);
                        theirs
                            .dropping_us
                            .fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
                        theirs.dropped.fetch_add(n as u64, Ordering::Relaxed);
                        theirs.batches.fetch_add(1, Ordering::Relaxed);
                        let mut p = theirs.pending.lock().unwrap_or_else(|e| e.into_inner());
                        p.0 -= n;
                        if p.0 == 0 {
                            theirs.drained.notify_all();
                        }
                    }
                })
                .ok();
            if let Some(handle) = spawned {
                threads.push(handle);
            }
        }
        if threads.is_empty() {
            return None;
        }
        Some(Grave {
            send: Some(send),
            threads,
            counts,
            most,
        })
    }

    pub(crate) fn counts(&self) -> &Counts {
        &self.counts
    }

    pub(crate) fn most(&self) -> usize {
        self.most
    }

    /// Gives `batch` to the thread to drop; whether it took it. Not when it
    /// is [`MOST`] behind (unless it holds nothing: a batch bigger than that
    /// still goes) or gone: the batch is then dropped here, now.
    pub(crate) fn hand(&self, batch: Vec<T>) -> bool {
        let n = batch.len();
        if n == 0 {
            return true;
        }
        {
            let mut p = self
                .counts
                .pending
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if p.0 > 0 && p.0 + n > self.most {
                drop(p);
                self.counts.behind.fetch_add(n as u64, Ordering::Relaxed);
                drop(batch);
                return false;
            }
            p.0 += n;
            p.1 = p.1.max(p.0);
        }
        // (The sender goes only with the grave itself; none is as good as gone.)
        let sent = match &self.send {
            Some(send) => send.send(batch),
            None => Err(mpsc::SendError(batch)),
        };
        if let Err(mpsc::SendError(batch)) = sent {
            // The thread is gone (it panicked): dropped here, as before.
            let mut p = self
                .counts
                .pending
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            p.0 -= n;
            drop(p);
            self.counts.behind.fetch_add(n as u64, Ordering::Relaxed);
            drop(batch);
            return false;
        }
        true
    }

    /// Waits until all that was handed has been dropped, at most `limit`;
    /// whether it was.
    #[cfg(test)]
    pub(crate) fn drained(&self, limit: std::time::Duration) -> bool {
        let p = self
            .counts
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let (p, _) = self
            .counts
            .drained
            .wait_timeout_while(p, limit, |p| p.0 > 0)
            .unwrap_or_else(|e| e.into_inner());
        p.0 == 0
    }
}

impl<T: Send + 'static> Drop for Grave<T> {
    fn drop(&mut self) {
        // The threads drop what is still on its way, then end.
        self.send = None;
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;
    use std::time::Duration;

    /// Counts its drops, and on which thread the last one was.
    struct Body(Arc<(AtomicUsize, Mutex<Option<std::thread::ThreadId>>)>);
    impl Drop for Body {
        fn drop(&mut self) {
            self.0.0.fetch_add(1, Ordering::SeqCst);
            *self.0.1.lock().unwrap() = Some(std::thread::current().id());
        }
    }

    fn bodies(
        n: usize,
        seen: &Arc<(AtomicUsize, Mutex<Option<std::thread::ThreadId>>)>,
    ) -> Vec<Body> {
        (0..n).map(|_| Body(seen.clone())).collect()
    }

    #[test]
    fn what_is_handed_is_dropped_on_the_thread() {
        let grave = Grave::new("test-grave", MOST).unwrap();
        let seen = Arc::new((AtomicUsize::new(0), Mutex::new(None)));
        assert!(grave.hand(bodies(1000, &seen)));
        assert!(grave.hand(bodies(24, &seen)));
        assert!(grave.drained(Duration::from_secs(10)));
        assert_eq!(seen.0.load(Ordering::SeqCst), 1024);
        let on = seen.1.lock().unwrap().unwrap();
        assert_ne!(
            on,
            std::thread::current().id(),
            "dropped on the grave's thread"
        );
        assert_eq!(grave.counts().dropped.load(Ordering::Relaxed), 1024);
        assert_eq!(grave.counts().behind.load(Ordering::Relaxed), 0);
        assert_eq!(grave.counts().backlog(), (0, 1024));
    }

    #[test]
    fn nothing_is_dropped_before_its_submission_and_the_lag() {
        let seen = Arc::new((AtomicUsize::new(0), Mutex::new(None)));
        let grave = Grave::new("test-grave", MOST).unwrap();
        // Retired while submissions 1-100 ran, in order, as `retire` keeps them.
        let mut retired: std::collections::VecDeque<(u64, Body)> =
            (1..=100).map(|at| (at, Body(seen.clone()))).collect();
        let lag = 64;
        // As `bury` asks: with submission 50 finished nothing is due yet.
        assert!(super::super::due(&mut retired, 50u64.saturating_sub(lag)).is_empty());
        assert_eq!(retired.len(), 100);
        // With 100 finished, those that waited for 1-36.
        let due = super::super::due(&mut retired, 100 - lag);
        assert_eq!(due.len(), 36);
        assert!(grave.hand(due));
        assert!(grave.drained(Duration::from_secs(10)));
        assert_eq!(seen.0.load(Ordering::SeqCst), 36);
        assert_eq!(
            retired.front().map(|(at, _)| *at),
            Some(37),
            "the rest still wait"
        );
        // A number out of order (threads that overtook each other) holds
        // those behind it until it is due itself.
        let mut retired: std::collections::VecDeque<(u64, Body)> = [5, 9, 7, 8]
            .into_iter()
            .map(|at| (at, Body(seen.clone())))
            .collect();
        assert_eq!(super::super::due(&mut retired, 8).len(), 1);
        assert_eq!(retired.len(), 3);
    }

    #[test]
    fn dropping_the_grave_drops_all_it_holds_and_ends_its_thread() {
        let seen = Arc::new((AtomicUsize::new(0), Mutex::new(None)));
        let gate = Arc::new(Mutex::new(()));
        /// Holds the thread until the test lets it go.
        struct Gate(Arc<Mutex<()>>);
        impl Drop for Gate {
            fn drop(&mut self) {
                drop(self.0.lock().unwrap());
            }
        }
        let grave: Grave<Box<dyn std::any::Any + Send>> = Grave::new("test-grave", MOST).unwrap();
        let held = gate.lock().unwrap();
        assert!(grave.hand(vec![Box::new(Gate(gate.clone()))]));
        for _ in 0..10 {
            assert!(
                grave.hand(
                    bodies(100, &seen)
                        .into_iter()
                        .map(|b| Box::new(b) as Box<dyn std::any::Any + Send>)
                        .collect()
                )
            );
        }
        // Nothing after the gate is dropped yet.
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(seen.0.load(Ordering::SeqCst), 0);
        drop(held);
        let began = std::time::Instant::now();
        drop(grave);
        assert_eq!(
            seen.0.load(Ordering::SeqCst),
            1000,
            "all dropped before the grave is gone"
        );
        assert!(began.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn a_grave_behind_hands_back_and_stays_bounded() {
        let seen = Arc::new((AtomicUsize::new(0), Mutex::new(None)));
        let gate = Arc::new(Mutex::new(()));
        struct Gate(Arc<Mutex<()>>);
        impl Drop for Gate {
            fn drop(&mut self) {
                drop(self.0.lock().unwrap());
            }
        }
        let grave: Grave<Box<dyn std::any::Any + Send>> = Grave::new("test-grave", 100).unwrap();
        let boxed = |n| {
            bodies(n, &seen)
                .into_iter()
                .map(|b| Box::new(b) as Box<dyn std::any::Any + Send>)
                .collect::<Vec<_>>()
        };
        let held = gate.lock().unwrap();
        // The thread stands at the gate with one object handed.
        assert!(grave.hand(vec![Box::new(Gate(gate.clone()))]));
        assert!(grave.hand(boxed(99)));
        // 100 handed: one more is past the bound, dropped here, now.
        assert!(!grave.hand(boxed(5)));
        assert_eq!(seen.0.load(Ordering::SeqCst), 5);
        assert_eq!(*seen.1.lock().unwrap(), Some(std::thread::current().id()));
        assert_eq!(grave.counts().behind.load(Ordering::Relaxed), 5);
        assert_eq!(grave.counts().backlog().0, 100);
        drop(held);
        assert!(grave.drained(Duration::from_secs(10)));
        assert_eq!(seen.0.load(Ordering::SeqCst), 104);
        // Caught up: handed again, even a batch bigger than the bound.
        assert!(grave.hand(boxed(500)));
        assert!(grave.drained(Duration::from_secs(10)));
        assert_eq!(seen.0.load(Ordering::SeqCst), 604);
    }

    /// `bury`'s own path: with the grave what is due is dropped on its
    /// thread and the burying thread returns before it is; without, here,
    /// before `bury_from` returns. What is not due stays either way.
    #[test]
    fn bury_drops_on_the_grave_with_the_switch_and_here_without() {
        let here = std::thread::current().id();
        for aside in [true, false] {
            let seen = Arc::new((AtomicUsize::new(0), Mutex::new(None)));
            let grave = Grave::new("test-grave", MOST).unwrap();
            // Two shards, as the threads' own: odd numbers in one, even in the other.
            let retired: [Mutex<std::collections::VecDeque<(u64, Body)>>; 2] = [0, 1].map(|odd| {
                Mutex::new(
                    (1..=10)
                        .filter(|at| at % 2 == odd)
                        .map(|at| (at, Body(seen.clone())))
                        .collect(),
                )
            });
            // Submission 9 finished, lag 4: those of 1-5 are due.
            super::super::bury_from(&retired, 9, 4, aside.then_some(&grave));
            if !aside {
                assert_eq!(
                    seen.0.load(Ordering::SeqCst),
                    5,
                    "dropped before bury returns"
                );
            }
            assert!(grave.drained(Duration::from_secs(10)));
            assert_eq!(seen.0.load(Ordering::SeqCst), 5);
            let on = seen.1.lock().unwrap().unwrap();
            assert_eq!(
                on == here,
                !aside,
                "aside {aside}: dropped on the grave's thread only with the switch"
            );
            assert_eq!(
                grave.counts().dropped.load(Ordering::Relaxed),
                if aside { 5 } else { 0 }
            );
            let left: Vec<Option<u64>> = retired
                .iter()
                .map(|r| r.lock().unwrap().front().map(|(at, _)| *at))
                .collect();
            assert_eq!(
                left,
                [Some(6), Some(7)],
                "the rest of each shard still waits"
            );
            // Nothing more is due at the same count.
            super::super::bury_from(&retired, 9, 4, aside.then_some(&grave));
            assert!(grave.drained(Duration::from_secs(10)));
            assert_eq!(seen.0.load(Ordering::SeqCst), 5);
        }
    }

    /// With the grave full (past its bound) `bury_from` does not queue the
    /// batch: it is dropped on the thread that buries, at once, and what is
    /// not due stays in its shard.
    #[test]
    fn a_full_grave_makes_bury_drop_on_the_burying_thread() {
        let here = std::thread::current().id();
        let seen = Arc::new((AtomicUsize::new(0), Mutex::new(None)));
        let gate = Arc::new(Mutex::new(()));
        /// Holds the grave's thread until the test lets it go.
        struct Gate(Arc<Mutex<()>>);
        impl Drop for Gate {
            fn drop(&mut self) {
                drop(self.0.lock().unwrap());
            }
        }
        struct Held(#[allow(dead_code)] Body);
        // A grave that takes at most 4 objects before it is behind.
        let grave: Grave<Box<dyn std::any::Any + Send>> = Grave::new("test-grave", 4).unwrap();
        let held = gate.lock().unwrap();
        assert!(grave.hand(vec![Box::new(Gate(gate.clone()))]));
        assert!(grave.hand(vec![Box::new(1u8), Box::new(2u8), Box::new(3u8)]));
        let retired: [Mutex<std::collections::VecDeque<(u64, Box<dyn std::any::Any + Send>)>>; 1] =
            [Mutex::new(
                (1..=10)
                    .map(|at| {
                        (
                            at,
                            Box::new(Held(Body(seen.clone()))) as Box<dyn std::any::Any + Send>,
                        )
                    })
                    .collect(),
            )];
        // Six are due; the grave is full: all six go here, now.
        super::super::bury_from(&retired, 6, 0, Some(&grave));
        assert_eq!(seen.0.load(Ordering::SeqCst), 6);
        assert_eq!(*seen.1.lock().unwrap(), Some(here));
        assert_eq!(grave.counts().behind.load(Ordering::Relaxed), 6);
        assert_eq!(retired[0].lock().unwrap().len(), 4, "what is not due stays");
        drop(held);
        assert!(grave.drained(Duration::from_secs(10)));
    }

    /// A landing tells the line and wakes its waiters before it buries with
    /// the grave, and after it without (as before the grave); with no flight
    /// landed it buries nothing.
    #[test]
    fn a_landing_tells_before_it_buries_only_with_the_grave() {
        let order = |last: u64, aside: bool| {
            let done = std::cell::RefCell::new(Vec::new());
            super::super::tell_and_bury(
                last,
                aside,
                |n| done.borrow_mut().push(format!("bury {n}")),
                || done.borrow_mut().push("tell".into()),
            );
            done.into_inner()
        };
        assert_eq!(order(7, true), ["tell", "bury 7"]);
        assert_eq!(order(7, false), ["bury 7", "tell"]);
        assert_eq!(order(0, true), ["tell"]);
        assert_eq!(order(0, false), ["tell"]);
    }
}
