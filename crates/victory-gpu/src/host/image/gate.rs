//! The gate: the order of captures of title memory and landings of shader
//! writes into it.
//!
//! One mutex holds `issued`, the number of the last capture enqueued, and
//! `landed`, the items (streams) whose landing has been written into title
//! memory and not yet applied to the twins, in landing order.
//!
//! - A capture is enqueued under the lock ([`Gate::issue`]): it takes
//!   everything on `landed` and numbers itself. So every item it takes was
//!   written into title memory before the capture reads it.
//! - A landing ([`Gate::landing`]) writes title memory only while the copy
//!   fence has reached `issued`, that is, while no capture is in flight, and
//!   pushes its items on `landed` in the same hold of the lock. So every
//!   capture reads title memory entirely before or entirely after each
//!   landing's writes, and the thread that enqueues the capture knows which:
//!   an item on the list it took was written before its capture read, any
//!   other after.
//! - [`Gate::wait_issued`] is for the submitting thread before it writes title
//!   memory itself: the capture still on the copy queue must be done reading.
//!
//! Threads: `issue`, `take_landed` and `wait_issued` run on the submitting
//! thread, `landing` on the relay thread. What the lock is held over: `enqueue`
//! (submitting thread, in `issue`); `write`, the whole landing's stores into
//! title memory, and the push (relay thread, every round of `landing`); and, in
//! the third round of `landing`, also the wait for one capture (under a
//! millisecond [guess]), so that a landing is not starved by captures enqueued
//! one after the other. The submitting thread can therefore wait, in `issue`,
//! `take_landed` (when something is landed) or `wait_issued`, for up to one
//! landing's write plus one capture.
//!
//! No bytes of the title are here: the gate holds numbers and handles.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

/// What the gate asks of the copy queue: how far it has got, and a way to
/// wait until it has got to a number.
pub(in crate::host) trait Clock {
    /// The last capture number the copy queue has finished.
    fn reached(&self) -> u64;
    /// Returns when `reached() >= value`.
    fn wait(&self, value: u64);
}

struct State<T> {
    /// The number of the last capture enqueued.
    issued: u64,
    /// Items whose landing is written into title memory and not yet taken by
    /// a capture, in landing order.
    landed: Vec<T>,
}

/// See the module doc.
pub(in crate::host) struct Gate<T> {
    state: Mutex<State<T>>,
    /// Mirrors "`landed` is not empty", so [`Gate::take_landed`] is one load
    /// when there is nothing. Written only under the lock.
    any: AtomicBool,
}

/// How many rounds of unlocked waiting a landing makes before it keeps the
/// lock over the wait (the third).
const ROUNDS_UNLOCKED: usize = 2;

impl<T> Gate<T> {
    pub(in crate::host) const fn new() -> Self {
        Gate {
            state: Mutex::new(State {
                issued: 0,
                landed: Vec::new(),
            }),
            any: AtomicBool::new(false),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State<T>> {
        // A panic of another thread while it held the lock leaves numbers and a
        // list, both whole: go on with them.
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Enqueues a capture. Under the lock: takes `landed`, numbers the capture
    /// (`issued + 1`) and calls `enqueue` with the number, so no landing can be
    /// written between the number being given and the job being on its way.
    ///
    /// `enqueue` returns whether the job is on its way (the capture thread is
    /// there and took it). On `false` nothing will ever move the clock to the
    /// number, so it is given back in the same hold of the lock (no landing can
    /// have seen it) and the items go back on `landed`: `None` is returned and
    /// the gate is as it was. Otherwise the number and the items taken.
    /// Submitting thread.
    pub(in crate::host) fn issue(
        &self,
        enqueue: impl FnOnce(u64) -> bool,
    ) -> Option<(u64, Vec<T>)> {
        let mut state = self.lock();
        let taken = std::mem::take(&mut state.landed);
        let number = state.issued + 1;
        // A panic of `enqueue` unwinds before `issued` is raised, so a number
        // that never reached the queue is never left behind either.
        if !enqueue(number) {
            state.landed = taken;
            self.any.store(!state.landed.is_empty(), Ordering::Release);
            return None;
        }
        state.issued = number;
        self.any.store(false, Ordering::Release);
        Some((number, taken))
    }

    /// Takes `landed` alone, for a submission with nothing to capture. No lock
    /// is taken when nothing is there. Submitting thread.
    pub(in crate::host) fn take_landed(&self) -> Vec<T> {
        if !self.any.load(Ordering::Acquire) {
            return Vec::new();
        }
        let mut state = self.lock();
        self.any.store(false, Ordering::Release);
        std::mem::take(&mut state.landed)
    }

    /// Writes into title memory (`write`) while no capture is in flight, and
    /// pushes `items` on `landed` in the same hold of the lock. Relay thread.
    ///
    /// Up to two rounds of: lock; if the clock has reached `issued`, write and
    /// push and return; otherwise read `issued`, unlock, wait for the clock to
    /// reach it, try again. The third round keeps the lock over the wait, so no
    /// capture can be enqueued behind the one waited for.
    pub(in crate::host) fn landing<R>(
        &self,
        clock: &dyn Clock,
        items: Vec<T>,
        write: impl FnOnce() -> R,
    ) -> R {
        let mut round = 0;
        loop {
            let mut state = self.lock();
            if round >= ROUNDS_UNLOCKED && clock.reached() < state.issued {
                // Last round: the lock stays while the capture finishes.
                clock.wait(state.issued);
            }
            if clock.reached() >= state.issued {
                let written = write();
                if !items.is_empty() {
                    state.landed.extend(items);
                    self.any.store(true, Ordering::Release);
                }
                return written;
            }
            let issued = state.issued;
            drop(state);
            clock.wait(issued);
            round += 1;
        }
    }

    /// Returns when the last capture issued so far has been read by the copy
    /// queue: before the submitting thread writes title memory itself (a copy
    /// done on the CPU), so the capture on the queue cannot read what it wrote.
    /// Submitting thread.
    pub(in crate::host) fn wait_issued(&self, clock: &dyn Clock) {
        let issued = self.lock().issued;
        if clock.reached() < issued {
            clock.wait(issued);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;
    use std::sync::{Arc, Condvar};

    /// A copy queue made of a number and a condition variable.
    struct TestClock {
        done: Mutex<u64>,
        moved: Condvar,
    }

    impl TestClock {
        fn new() -> Self {
            TestClock {
                done: Mutex::new(0),
                moved: Condvar::new(),
            }
        }
        fn advance_to(&self, value: u64) {
            let mut done = self.done.lock().unwrap();
            *done = (*done).max(value);
            self.moved.notify_all();
        }
    }

    impl Clock for TestClock {
        fn reached(&self) -> u64 {
            *self.done.lock().unwrap()
        }
        fn wait(&self, value: u64) {
            let mut done = self.done.lock().unwrap();
            while *done < value {
                done = self.moved.wait(done).unwrap();
            }
        }
    }

    /// A landing never writes while a capture is in flight: a capture thread
    /// finishes each capture some time after it was enqueued, a landing thread
    /// writes in between, and under the lock the writer finds the clock at the
    /// number of the last capture enqueued.
    #[test]
    fn a_landing_never_writes_while_a_capture_is_in_flight() {
        const ROUNDS: u64 = 1_000;
        let gate = Arc::new(Gate::<u32>::new());
        let clock = Arc::new(TestClock::new());
        // The number of the last capture enqueued, set by `enqueue` under the
        // gate's lock: the writer reads it under the same lock.
        let mirror = Arc::new(AtomicU64::new(0));
        let (jobs, work) = std::sync::mpsc::channel::<u64>();

        let capture_thread = {
            let clock = clock.clone();
            std::thread::spawn(move || {
                for number in work {
                    std::thread::yield_now();
                    clock.advance_to(number);
                }
            })
        };
        let landing_thread = {
            let (gate, clock, mirror) = (gate.clone(), clock.clone(), mirror.clone());
            std::thread::spawn(move || {
                for i in 0..ROUNDS {
                    let checked = gate.landing(&*clock, vec![i as u32], || {
                        assert!(
                            clock.reached() >= mirror.load(Ordering::Acquire),
                            "written with a capture in flight"
                        );
                        true
                    });
                    assert!(checked);
                }
            })
        };
        let mut taken_all = Vec::new();
        for _ in 0..ROUNDS {
            let (_, taken) = gate
                .issue(|number| {
                    mirror.store(number, Ordering::Release);
                    jobs.send(number).is_ok()
                })
                .expect("the capture thread is there");
            taken_all.extend(taken);
            std::thread::yield_now();
        }
        drop(jobs);
        capture_thread.join().unwrap();
        landing_thread.join().unwrap();
        // Whatever the captures did not take is still there, in order, and
        // nothing was lost or doubled.
        taken_all.extend(gate.take_landed());
        let expected: Vec<u32> = (0..ROUNDS as u32).collect();
        assert_eq!(taken_all, expected);
    }

    /// What was taken is gone afterwards, and comes in landing order.
    #[test]
    fn a_taken_list_is_empty_afterwards_and_in_landing_order() {
        let gate = Gate::<u32>::new();
        let clock = TestClock::new();
        assert!(gate.take_landed().is_empty());
        gate.landing(&clock, vec![1, 2], || ());
        gate.landing(&clock, vec![3], || ());
        gate.landing(&clock, Vec::new(), || ());
        assert_eq!(gate.take_landed(), vec![1, 2, 3]);
        assert!(gate.take_landed().is_empty());
        gate.landing(&clock, vec![4], || ());
        let (number, taken) = gate.issue(|_| true).unwrap();
        assert_eq!((number, taken), (1, vec![4]));
        let (number, taken) = gate.issue(|_| true).unwrap();
        assert_eq!((number, taken), (2, Vec::new()));
        assert!(gate.take_landed().is_empty());
    }

    /// A capture that did not reach the queue leaves no number and no lost
    /// items: the next capture takes the number and what was landed.
    #[test]
    fn a_capture_that_did_not_leave_gives_back_its_number_and_items() {
        let gate = Gate::<u32>::new();
        let clock = TestClock::new();
        gate.landing(&clock, vec![1, 2], || ());
        assert!(gate.issue(|number| number == 0).is_none());
        // Nothing waits for number 1, and the landing still works.
        gate.wait_issued(&clock);
        gate.landing(&clock, vec![3], || ());
        let (number, taken) = gate.issue(|_| true).unwrap();
        assert_eq!((number, taken), (1, vec![1, 2, 3]));
    }

    /// `wait_issued` returns only when the clock has reached the number read.
    #[test]
    fn wait_issued_returns_only_when_the_clock_reached_the_value_read() {
        let gate = Arc::new(Gate::<u32>::new());
        let clock = Arc::new(TestClock::new());
        // Nothing issued: no wait.
        gate.wait_issued(&*clock);
        gate.issue(|_| true).unwrap();
        gate.issue(|_| true).unwrap();
        let returned = Arc::new(AtomicBool::new(false));
        let waiter = {
            let (gate, clock, returned) = (gate.clone(), clock.clone(), returned.clone());
            std::thread::spawn(move || {
                gate.wait_issued(&*clock);
                returned.store(true, Ordering::Release);
            })
        };
        clock.advance_to(1);
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(
            !returned.load(Ordering::Acquire),
            "returned with the clock at 1 of 2"
        );
        clock.advance_to(2);
        waiter.join().unwrap();
        assert!(returned.load(Ordering::Acquire));
    }

    /// A clock that does not move until its third wait, and says at each wait
    /// whether the gate's lock is held.
    struct Stubborn {
        gate: Arc<Gate<u32>>,
        reached: AtomicU64,
        held: Mutex<Vec<bool>>,
    }

    impl Clock for Stubborn {
        fn reached(&self) -> u64 {
            self.reached.load(Ordering::Acquire)
        }
        fn wait(&self, value: u64) {
            let held = self.gate.state.try_lock().is_err();
            let mut seen = self.held.lock().unwrap();
            seen.push(held);
            if seen.len() == 3 {
                self.reached.store(value, Ordering::Release);
            }
        }
    }

    /// Two rounds wait with the lock let go, the third keeps it.
    #[test]
    fn the_third_round_holds_the_lock() {
        let gate = Arc::new(Gate::<u32>::new());
        gate.issue(|_| true).unwrap();
        let clock = Stubborn {
            gate: gate.clone(),
            reached: AtomicU64::new(0),
            held: Mutex::new(Vec::new()),
        };
        let wrote = gate.landing(&clock, vec![9], || true);
        assert!(wrote);
        assert_eq!(*clock.held.lock().unwrap(), vec![false, false, true]);
        assert_eq!(gate.take_landed(), vec![9]);
    }
}
