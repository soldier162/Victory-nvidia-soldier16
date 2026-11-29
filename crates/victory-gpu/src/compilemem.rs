//! What the driver's shader compiler takes while the title loads, and the
//! number of compiles allowed at once, which follows from it.
//!
//! It sits on the make path (`pipeline::make`, `pipeline::library`) and reads
//! the pressure state of `crate::residency`.
//!
//! The driver compiles inside our process, on the pipeline workers' threads,
//! and a large program takes gigabytes. With a dozen workers compiling
//! together the NVIDIA compiler once found no memory and ended the process
//! (`ptxas fatal: Memory allocation failure`). A compile in a driver library
//! cannot be caught, so it must not *start* unless the memory is there: it
//! starts only when the commit the PC can still promise, less what the
//! compiles already running are expected to take, stays above the commit
//! floor (`crate::memguard`, 4096 MB, the hard limit). The commit is counted
//! with the growth the pagefiles still have, as the pressure switch counts
//! it. Under that floor compiles go one at a time, and one starts only while
//! the commit left after it stays over the reserve (1024 MB); under the
//! reserve it is put off. Where a pipeline no draw asked for (the early
//! list's, made ahead of use) and one a draw asked for are both waiting for
//! that one place, the one a draw asked for goes first. Whether a draw asked
//! is decided per compile by the maker ([`while_unasked`]), not by which
//! worker thread runs it.
//!
//! The expected cost of a compile is learned. Each compile is measured by the
//! process's private bytes (sampled four times a second while any compile
//! runs, so the peak is seen, not the figure after the compiler has freed its
//! scratch memory) from its start to its end, shared among the compiles that
//! overlapped it. Until a few are measured the guess is 1 GB. The floor of
//! free physical memory (1024 MB) is soft: under it compiles go one at a
//! time and none is refused for that; at least one always runs, so loading
//! progresses (a thread of the early list gives its place to a waiting thread
//! of any other kind). The residency state is read the same way at one point: an
//! allocation that just failed with out-of-memory
//! ([`crate::residency::upload_refused`]) lets no second compile start for
//! its half second.
//!
//! A compile that is not let start is put off, not refused for good: a
//! pipeline worker waits for the ones running (up to 10 s), any other thread
//! at most a second, then the pipeline is made again a second later
//! (`pipeline::make`, `RETRY_AFTER_MS`), and is never recorded as refused.
//!
//! `VICTORY_COMPILE_MEMORY=0` leaves the admission out (compiles are still
//! measured and logged).
//!
//! shortcut: the private bytes of the process are the process's, not the
//! compile's: what a thread allocates for the title while a compile runs is
//! counted in it. That errs towards a dearer compile, the safe side.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, Once, OnceLock};
use std::time::{Duration, Instant};

use crate::memguard::{Figures, Floors, Verdict};

const MB: u64 = 1 << 20;

/// What a compile is expected to take before any is measured.
pub(crate) const FIRST_GUESS: u64 = 1 << 30;
/// The learned figure stays between these.
const LEAST: u64 = 256 * MB;
const MOST: u64 = 6 << 30;
/// Compiles measured before the guess gives way to the measured figure.
const TRUSTED_AFTER: u64 = 4;
/// How often the process's memory is looked at (milliseconds).
const SAMPLE_MS: u64 = 250;
/// The log line comes this often while compiles run or have started.
const LINE_MS: u64 = 5_000;
/// How long a pipeline worker waits to be let start before the compile is
/// put off (the pipeline is made again a second later); any other thread (a
/// draw that cannot wait) waits less.
const WAIT_WORKER: Duration = Duration::from_secs(10);
const WAIT_OTHER: Duration = Duration::from_millis(1000);

/// Whether compiles are admitted by memory (`VICTORY_COMPILE_MEMORY`, on).
fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("VICTORY_COMPILE_MEMORY").is_none_or(|v| v != "0");
        tracing::info!(
            on,
            "compile memory: a driver compile starts only while the PC's commit, less what the compiles running are expected to take (first guess {} MB each, then learned), stays over the commit floor; under the soft floor of free memory they go one at a time (VICTORY_COMPILE_MEMORY=0 turns it off)",
            FIRST_GUESS >> 20
        );
        on
    })
}

/// What compiles are expected to take, from what they took.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Estimator {
    samples: u64,
    /// Running average of the measured figures.
    mean: f64,
    /// The biggest lately: it falls by a twentieth with each new sample.
    peak: f64,
}

impl Estimator {
    pub(crate) fn record(&mut self, bytes: u64) {
        let b = bytes as f64;
        self.samples += 1;
        self.mean = if self.samples == 1 { b } else { self.mean * 0.8 + b * 0.2 };
        self.peak = (self.peak * 0.95).max(b);
    }

    /// Bytes one compile is expected to take.
    pub(crate) fn expected(&self) -> u64 {
        if self.samples < TRUSTED_AFTER {
            // Not trusted yet: the guess, or a bigger one already seen.
            return FIRST_GUESS.max(self.peak as u64).min(MOST);
        }
        ((self.mean * 1.5).max(self.peak * 0.5) as u64).clamp(LEAST, MOST)
    }
}

/// Whether one more compile may start. `running` compiles are in progress,
/// each expected to take `expected` bytes that the system's free figures may
/// not show yet: they are taken off before the floors are applied. With none
/// running only the floors are asked, so a compile always goes ahead where
/// the PC itself has room. `just_failed`: an allocation failed a moment ago
/// (`residency::upload_refused`): while others run, wait.
pub(crate) fn admit(figures: Option<Figures>, floors: Floors, running: usize, expected: u64, just_failed: bool) -> Verdict {
    let verdict = crate::memguard::decide((running as u64).saturating_mul(expected), expected, figures, floors);
    if verdict == Verdict::Allow && just_failed && running > 0 { Verdict::Throttle } else { verdict }
}

/// One compile in progress.
struct Running {
    id: u64,
    name: String,
    private_at_start: u64,
    peak_private: u64,
    /// The most compiles that ran with this one (itself included).
    overlap: u64,
}

#[derive(Default)]
struct State {
    running: Vec<Running>,
    next_id: u64,
    estimator: Estimator,
    started: u64,
    finished: u64,
    most_at_once: u64,
    /// Compiles that had to wait to be let start, and for how long.
    waited: u64,
    waited_ms: u64,
    /// Compiles put off after waiting (made again later by `pipeline::make`).
    deferred: u64,
    /// The biggest compiles measured: (bytes, program name).
    biggest: Vec<(u64, String)>,
    started_since_line: u64,
    /// The threads now waiting in [`begin`] whose compile does not yield:
    /// what draws ask for. A compile no draw asked for gives them its place
    /// when compiles must go one at a time.
    urgent: usize,
}

impl State {
    /// Admits a compile if the rule says so; the figures are the system's now.
    /// Returns the verdict and, if admitted, the compile's id. `yields`: the
    /// compile is one no draw asked for, which does not take the one place
    /// while a compile that does not yield waits for it.
    #[allow(clippy::too_many_arguments)]
    fn try_start(
        &mut self,
        name: &str,
        figures: Option<Figures>,
        floors: Floors,
        private: u64,
        gated: bool,
        just_failed: bool,
        yields: bool,
    ) -> (Verdict, u64) {
        let mut verdict = if gated {
            admit(figures, floors, self.running.len(), self.estimator.expected(), just_failed)
        } else {
            Verdict::Allow
        };
        // Short of free physical memory (a soft floor) or under the commit
        // floor with a reserve to spare: compiles go one at a time, never
        // refused for that alone.
        if verdict.single() && self.running.is_empty() && !(yields && self.urgent > 0) {
            verdict = Verdict::Allow;
        }
        let id = self.next_id;
        if verdict == Verdict::Allow {
            self.next_id += 1;
            self.started += 1;
            self.started_since_line += 1;
            self.running.push(Running { id, name: name.to_owned(), private_at_start: private, peak_private: private, overlap: 1 });
            let n = self.running.len() as u64;
            self.most_at_once = self.most_at_once.max(n);
            for r in &mut self.running {
                r.overlap = r.overlap.max(n);
            }
        }
        (verdict, id)
    }

    /// A compile ended: what it took is measured and learned. Returns it.
    fn finish(&mut self, id: u64, private_now: u64) -> Option<u64> {
        let at = self.running.iter().position(|r| r.id == id)?;
        let r = self.running.swap_remove(at);
        self.finished += 1;
        let peak = r.peak_private.max(private_now);
        let took = peak.saturating_sub(r.private_at_start) / r.overlap.max(1);
        self.estimator.record(took);
        self.biggest.push((took, r.name));
        self.biggest.sort_by_key(|b| std::cmp::Reverse(b.0));
        self.biggest.truncate(3);
        Some(took)
    }

    fn sample(&mut self, private: u64) {
        for r in &mut self.running {
            r.peak_private = r.peak_private.max(private);
        }
    }
}

struct Gate {
    state: Mutex<State>,
    changed: Condvar,
}

fn gate() -> &'static Gate {
    static GATE: OnceLock<Gate> = OnceLock::new();
    static SAMPLER: Once = Once::new();
    let g = GATE.get_or_init(|| Gate { state: Mutex::new(State::default()), changed: Condvar::new() });
    SAMPLER.call_once(|| {
        if let Err(e) = std::thread::Builder::new().name("victory-compile-memory".into()).spawn(sampler) {
            tracing::warn!(error = %e, "no compile memory sampler");
        }
    });
    g
}

/// A compile that may run; dropping it (the compile is over, made or not)
/// measures it and lets a waiting one start.
pub(crate) struct Permit {
    id: u64,
}

impl Drop for Permit {
    fn drop(&mut self) {
        let g = gate();
        let private = process_memory().private;
        g.state.lock().unwrap_or_else(|e| e.into_inner()).finish(self.id, private);
        g.changed.notify_all();
    }
}

thread_local! {
    /// Set while this thread builds a pipeline no draw asked for.
    static UNASKED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Runs `build` with the compiles it starts on this thread marked as asked
/// for by no draw (`unasked`), or as asked for, and puts the mark back as it
/// was afterwards, also when `build` panics.
pub(crate) fn while_unasked<R>(unasked: bool, build: impl FnOnce() -> R) -> R {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            UNASKED.with(|u| u.set(self.0));
        }
    }
    let _restore = Restore(UNASKED.with(|u| u.replace(unasked)));
    build()
}

/// Asks to start a driver compile of the program `name` (its hash). `None`:
/// not now, for the PC's memory (the maker is told through `crate::memguard`
/// and makes the pipeline again later). `Some`: go ahead, and hold the
/// permit for the compile's length.
pub(crate) fn begin(name: &str) -> Option<Permit> {
    let g = gate();
    let floors = crate::memguard::floors();
    let gated = on();
    let this_thread = std::thread::current();
    let worker = this_thread.name().is_some_and(|n| n.starts_with("victory-pipelines-"));
    // A pipeline worker making a pipeline no draw asked for (the early
    // list's) gives way to the compiles that draws wait on. Any other
    // thread, or a compile a draw asked for, does not.
    let yields = worker && UNASKED.with(|u| u.get());
    let patience = if worker { WAIT_WORKER } else { WAIT_OTHER };
    let began = Instant::now();
    let mut waited = false;
    let mut state = g.state.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        let figures = crate::memguard::figures_now();
        let private = process_memory().private;
        let (verdict, id) = state.try_start(name, figures, floors, private, gated, crate::residency::upload_refused(), yields);
        if verdict == Verdict::Allow {
            if waited {
                state.waited += 1;
                state.waited_ms += began.elapsed().as_millis() as u64;
                if !yields {
                    state.urgent -= 1;
                }
            }
            return Some(Permit { id });
        }
        // `OneAtATime` (under the soft floor of free physical memory, or
        // under the commit floor with the reserve to spare) waits for the
        // compile running, with none running it starts unless it yields, and
        // a pipeline worker has no patience limit for it. `Commit` (the
        // commit left after it would be under the reserve) is put off at
        // once when none run, and after the thread's patience when some do.
        // A thread other than the pipeline workers (one the title may be
        // waiting on) does not wait past its patience under the soft floor
        // either: its compile is put off and made again later instead of
        // holding that thread.
        let impatient = !worker && began.elapsed() >= patience;
        if (verdict.refuses() && (state.running.is_empty() || began.elapsed() >= patience)) || impatient {
            if waited {
                state.waited += 1;
                state.waited_ms += began.elapsed().as_millis() as u64;
                if !yields {
                    state.urgent -= 1;
                }
            }
            state.deferred += 1;
            drop(state);
            crate::memguard::refuse_compile(name, verdict, figures);
            return None;
        }
        if !waited && !yields {
            state.urgent += 1;
        }
        waited = true;
        // Woken when a compile ends; looked at again after a short while in
        // any case (other programs on the PC come and go).
        state = g.changed.wait_timeout(state, Duration::from_millis(200)).unwrap_or_else(|e| e.into_inner()).0;
    }
}

/// The process's memory: private bytes (committed, ours alone) and the
/// working set.
#[derive(Clone, Copy, Default)]
pub(crate) struct Process {
    pub(crate) private: u64,
    pub(crate) working: u64,
}

pub(crate) fn process_memory() -> Process {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS_EX { cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32, ..Default::default() };
    // SAFETY: our own process and a sized structure (the extended one starts
    // with the plain one, which the call takes by pointer and size).
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut c).cast(), c.cb) } != 0;
    if ok { Process { private: c.PrivateUsage as u64, working: c.WorkingSetSize as u64 } } else { Process::default() }
}

/// Looks at the process's memory while compiles run, and says in the log what
/// the compiles take.
fn sampler() {
    let mut last_line = Instant::now();
    loop {
        std::thread::sleep(Duration::from_millis(SAMPLE_MS));
        let g = gate();
        let private = process_memory().private;
        g.state.lock().unwrap_or_else(|e| e.into_inner()).sample(private);
        if last_line.elapsed() >= Duration::from_millis(LINE_MS) {
            last_line = Instant::now();
            line(g);
        }
    }
}

static LINES: AtomicU64 = AtomicU64::new(0);

fn line(g: &Gate) {
    let p = process_memory();
    let sys = crate::memguard::figures_now();
    let text = {
        let mut s = g.state.lock().unwrap_or_else(|e| e.into_inner());
        if s.running.is_empty() && s.started_since_line == 0 {
            return;
        }
        s.started_since_line = 0;
        let biggest: Vec<String> = s.biggest.iter().map(|(b, n)| format!("{n} {} MB", b >> 20)).collect();
        format!(
            "{} running (most at once {}), {} started, {} finished, {} waited to start ({} ms in all), {} put off after waiting; \
             one is expected to take {} MB (first guess {} MB; learned from {}: the mean {} MB, the biggest lately {} MB); \
             biggest measured: {}",
            s.running.len(),
            s.most_at_once,
            s.started,
            s.finished,
            s.waited,
            s.waited_ms,
            s.deferred,
            s.estimator.expected() >> 20,
            FIRST_GUESS >> 20,
            s.estimator.samples,
            (s.estimator.mean as u64) >> 20,
            (s.estimator.peak as u64) >> 20,
            if biggest.is_empty() { "none yet".to_owned() } else { biggest.join(", ") },
        )
    };
    let mb = |b: u64| b >> 20;
    let n = LINES.fetch_add(1, Ordering::Relaxed) + 1;
    tracing::info!(
        n,
        pressured = crate::residency::pressured(),
        "compile memory: process {} MB private, {} MB in memory; the PC has {} MB free and {} MB left to commit ({} MB of it pagefile growth); buffer mirror span {} MB, texture staging {} MB; compiles: {text}",
        mb(p.private),
        mb(p.working),
        sys.map_or(0, |f| mb(f.free_physical)),
        sys.map_or(0, |f| mb(f.free_commit)),
        sys.map_or(0, |f| mb(f.commit_growth)),
        mb(crate::shadow::live_span_bytes()),
        mb(crate::texture::live_staging_bytes()),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1 << 30;

    fn figures(free_physical: u64, free_commit: u64) -> Option<Figures> {
        Some(crate::memguard::figures_of(31 * GB, free_physical, free_commit, 0))
    }

    fn floors() -> Floors {
        crate::memguard::floors_of(None, None, None)
    }

    fn start(s: &mut State, name: &str, f: Option<Figures>, private: u64) -> Verdict {
        s.try_start(name, f, floors(), private, true, false, false).0
    }

    #[test]
    fn the_first_guess_is_one_gb_until_four_are_measured() {
        let mut e = Estimator::default();
        assert_eq!(e.expected(), GB);
        for _ in 0..3 {
            e.record(100 * MB);
        }
        assert_eq!(e.expected(), GB, "three small ones do not lower a guess");
        e.record(100 * MB);
        assert_eq!(e.expected(), LEAST, "measured, and not under the least");
        let mut big = Estimator::default();
        for _ in 0..4 {
            big.record(2 * GB);
        }
        assert_eq!(big.expected(), 3 * GB, "the mean and a half");
    }

    #[test]
    fn a_big_compile_raises_the_expectation_at_once() {
        let mut e = Estimator::default();
        e.record(3 * GB);
        assert_eq!(e.expected(), 3 * GB);
        for _ in 0..10 {
            e.record(200 * MB);
        }
        let after = e.expected();
        assert!((256 * MB..3 * GB).contains(&after), "it falls as small ones are measured: {after}");
        let mut huge = Estimator::default();
        huge.record(100 * GB);
        assert_eq!(huge.expected(), 6 * GB, "and has a ceiling");
    }

    #[test]
    fn none_running_asks_only_the_floors() {
        assert_eq!(admit(figures(GB, 40 * GB), floors(), 0, GB, false), Verdict::Allow);
        assert_eq!(admit(figures(GB - 1, 40 * GB), floors(), 0, GB, false), Verdict::Throttle);
        // Commit is the hard limit.
        assert_eq!(admit(figures(40 * GB, 4 * GB - 1), floors(), 0, GB, false), Verdict::OneAtATime);
    }

    #[test]
    fn the_cost_of_the_running_ones_is_taken_off_the_free_memory() {
        // 8 GB free, floor 1: seven compiles of 1 GB may be running, not eight.
        assert_eq!(admit(figures(8 * GB, 40 * GB), floors(), 7, GB, false), Verdict::Allow);
        assert_eq!(admit(figures(8 * GB, 40 * GB), floors(), 8, GB, false), Verdict::Throttle);
        // Dearer compiles, fewer at once.
        assert_eq!(admit(figures(8 * GB, 40 * GB), floors(), 3, 3 * GB, false), Verdict::Throttle);
        assert_eq!(admit(figures(8 * GB, 40 * GB), floors(), 2, 3 * GB, false), Verdict::Allow);
        // Commit is held to its floor the same way: 7 GB over a 4 GB floor
        // leaves room for three of 1 GB, not four.
        assert_eq!(admit(figures(30 * GB, 7 * GB), floors(), 3, GB, false), Verdict::Allow);
        assert_eq!(admit(figures(30 * GB, 7 * GB), floors(), 4, GB, false), Verdict::OneAtATime);
    }

    #[test]
    fn unknown_figures_and_off_floors_admit() {
        assert_eq!(admit(None, floors(), 12, 6 * GB, false), Verdict::Allow);
        let off = crate::memguard::floors_of(Some("0"), Some("0"), None);
        assert_eq!(admit(figures(0, 0), off, 12, 6 * GB, false), Verdict::Allow);
    }

    #[test]
    fn an_allocation_that_just_failed_lets_no_second_compile_start() {
        // Plenty of room, but the system just said out of memory: one goes on
        // alone, the next waits for it (a wait, not a refusal).
        let f = figures(20 * GB, 40 * GB);
        assert_eq!(admit(f, floors(), 0, GB, true), Verdict::Allow, "one always runs");
        let second = admit(f, floors(), 1, GB, true);
        assert_eq!(second, Verdict::Throttle);
        assert!(!second.refuses());
        assert_eq!(admit(f, floors(), 1, GB, false), Verdict::Allow);
        // The state does the same: the first starts, the second is not let.
        let mut s = State::default();
        assert_eq!(s.try_start("a", f, floors(), 0, true, true, false).0, Verdict::Allow);
        assert_eq!(s.try_start("b", f, floors(), 0, true, true, false).0, Verdict::Throttle);
        // Off: it makes no difference.
        assert_eq!(s.try_start("c", f, floors(), 0, false, true, false).0, Verdict::Allow);
    }

    #[test]
    fn the_state_starts_compiles_until_the_rule_says_wait_and_one_always_runs() {
        let mut s = State::default();
        let f = figures(8 * GB, 40 * GB);
        let mut started = 0;
        while start(&mut s, "p", f, 0) == Verdict::Allow {
            started += 1;
            assert!(started < 100);
        }
        assert_eq!(started, 8, "the eighth sees seven running, 7 GB over the floor");
        assert_eq!(s.running.len(), 8);
        // Short of free memory (half a GB, under the soft floor): one runs,
        // and the next waits (Throttle), none is refused.
        let mut low = State::default();
        let short = figures(GB / 2, 40 * GB);
        assert_eq!(start(&mut low, "a", short, 0), Verdict::Allow);
        let second = start(&mut low, "b", short, 0);
        assert_eq!(second, Verdict::Throttle);
        assert!(!second.refuses());
        // Out of commit it is refused.
        assert!(start(&mut State::default(), "c", figures(40 * GB, GB), 0).refuses());
        // With nothing running and room over the floor, one goes ahead
        // however dear the compiles are expected to be.
        let mut dear = State::default();
        dear.estimator.record(6 * GB);
        assert_eq!(start(&mut dear, "q", figures(3 * GB, 40 * GB), 0), Verdict::Allow);
        // Off: everything goes ahead.
        let mut off = State::default();
        for _ in 0..20 {
            assert_eq!(off.try_start("p", figures(GB, GB), floors(), 0, false, false, false).0, Verdict::Allow);
        }
    }

    /// The start of the reporter's PC: 3.9 GB left under the limit of the
    /// moment, no growth counted. The first compile starts, the next waits
    /// for it.
    #[test]
    fn under_the_commit_floor_compiles_go_one_at_a_time() {
        let f = Some(crate::memguard::figures_of(31_621 * MB, 16_168 * MB, 3_882 * MB, 0));
        let mut s = State::default();
        assert_eq!(start(&mut s, "a", f, 0), Verdict::Allow, "one always runs");
        let second = start(&mut s, "b", f, 0);
        assert_eq!(second, Verdict::OneAtATime);
        assert!(!second.refuses());
        assert_eq!(s.running.len(), 1);
        let id = s.running[0].id;
        s.finish(id, 0);
        assert_eq!(start(&mut s, "b", f, 0), Verdict::Allow, "and when it ends, the next");
    }

    /// An early-list worker gives the one place to a thread draws wait on.
    #[test]
    fn an_early_list_worker_yields_the_one_place_to_a_waiting_draw() {
        let f = Some(crate::memguard::figures_of(31_621 * MB, 16_168 * MB, 3_882 * MB, 0));
        let mut s = State { urgent: 1, ..State::default() };
        assert_eq!(s.try_start("a", f, floors(), 0, true, false, true).0, Verdict::OneAtATime);
        assert!(s.running.is_empty(), "nothing started");
        assert_eq!(s.try_start("a", f, floors(), 0, true, false, false).0, Verdict::Allow, "the draw's own compile goes");
        // With the growth counted there is no limit to share: nobody yields.
        let roomy = Some(crate::memguard::figures_of(31_621 * MB, 16_168 * MB, 3_882 * MB, 20_480 * MB));
        let mut s = State { urgent: 1, ..State::default() };
        assert_eq!(s.try_start("a", roomy, floors(), 0, true, false, true).0, Verdict::Allow);
    }

    /// An ordinary worker's compile no draw asked for yields to a waiting
    /// asked one, and the mark is put back after the build.
    #[test]
    fn an_unasked_compile_on_an_ordinary_worker_yields_to_an_asked_one() {
        assert!(!UNASKED.with(|u| u.get()));
        while_unasked(true, || assert!(UNASKED.with(|u| u.get())));
        assert!(!UNASKED.with(|u| u.get()), "put back");
        let f = Some(crate::memguard::figures_of(31_621 * MB, 16_168 * MB, 3_882 * MB, 0));
        let mut s = State { urgent: 1, ..State::default() };
        let yields = std::thread::Builder::new()
            .name("victory-pipelines-0".into())
            .spawn(|| while_unasked(true, || UNASKED.with(|u| u.get())))
            .unwrap()
            .join()
            .unwrap();
        assert!(yields);
        assert_eq!(s.try_start("a", f, floors(), 0, true, false, yields).0, Verdict::OneAtATime);
        assert!(s.running.is_empty());
        assert_eq!(s.try_start("b", f, floors(), 0, true, false, false).0, Verdict::Allow);
    }

    #[test]
    fn a_finished_compile_is_measured_by_its_peak_shared_among_the_overlapping() {
        let mut s = State::default();
        let f = figures(40 * GB, 40 * GB);
        start(&mut s, "a", f, 10 * GB);
        start(&mut s, "b", f, 10 * GB);
        s.sample(14 * GB);
        s.sample(12 * GB);
        // `a` ended with the peak seen: 4 GB over the two that ran together.
        let id = s.running[0].id;
        assert_eq!(s.finish(id, 11 * GB), Some(2 * GB));
        assert_eq!(s.finish(id, 11 * GB), None, "once");
        assert_eq!(s.finished, 1);
        assert_eq!(s.biggest, vec![(2 * GB, "a".to_owned())]);
        // Alone, it is its own.
        let mut alone = State::default();
        start(&mut alone, "c", f, GB);
        let id = alone.running[0].id;
        assert_eq!(alone.finish(id, 2 * GB), Some(GB));
    }

    #[test]
    fn the_biggest_three_are_kept() {
        let mut s = State::default();
        let f = figures(40 * GB, 40 * GB);
        for (i, size) in [1u64, 5, 3, 4, 2].into_iter().enumerate() {
            start(&mut s, &format!("p{i}"), f, 0);
            let id = s.running[0].id;
            s.finish(id, size * GB);
        }
        let sizes: Vec<u64> = s.biggest.iter().map(|b| b.0 / GB).collect();
        assert_eq!(sizes, vec![5, 4, 3]);
    }

    /// A compile that is put off tells its maker (the thread's flag), and a
    /// permit that is dropped leaves the gate free.
    #[test]
    fn begin_lets_one_compile_run_and_frees_the_gate_when_it_ends() {
        crate::memguard::take_deferred();
        // With nothing running it goes ahead wherever the PC has room; where
        // the PC has none it is put off, and says so.
        let permit = begin("a test");
        assert_eq!(permit.is_none(), crate::memguard::take_deferred());
        drop(permit);
        assert!(!crate::memguard::take_deferred());
    }
}