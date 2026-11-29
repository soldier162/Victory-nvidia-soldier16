//! The floors the driver's shader compiles are held to, and what a refused
//! compile is told to its maker.
//!
//! It sits beside the pressure switch of `crate::residency`, which it does not
//! replace: that switch limits optional work (texture prefetch, idle upload
//! storage) from the same system figures; this is the admission of one thing
//! that cannot be undone half way, a compile inside the driver.
//!
//! Why: the card's shader compiler runs inside our process and takes
//! gigabytes for a big program. Where it finds no memory it ends the process
//! (`ptxas fatal: Memory allocation failure`), and an allocation that fails
//! in a driver library cannot be caught, so it has to be kept from
//! happening: before the driver is asked to compile, the commit the PC can
//! still promise is looked at (`crate::compilemem`).
//!
//! Commit is the hard limit: when it is exhausted allocations fail for the
//! whole process. It is counted as the pressure switch counts it: what is
//! left under the commit limit of the moment plus what a system-managed
//! pagefile can still grow by (`residency::commit_growth`; Windows grows it
//! when commit reaches the limit, and a guard that counted the limit of the
//! moment alone put off nearly every compile on a PC with 17 GB of RAM free).
//! Under the commit floor (`VICTORY_COMMIT_FLOOR_MB`, default 4096; `0` turns
//! the commit checks off) compiles go one at a time, and one starts only
//! while the commit left after it stays over a reserve
//! (`VICTORY_COMMIT_RESERVE_MB`, default 1024); under the reserve compiles
//! are put off. Free physical memory is not: Windows
//! trims working sets and pages to the pagefile, and the title itself commits
//! some 17 GB, so on a 31 GB PC what is free sits near 3 GB in every run. It
//! is a soft throttle (`VICTORY_MEMORY_FLOOR_MB`, default 1024; `0` off):
//! under it nothing is refused for that alone, compiles are let start one at
//! a time. A floor of 3072 refused 4,182 compiles in one run.
//!
//! shortcut: the figures are the system's, read when asked, with no
//! reservation: two threads that ask together can both be let through. The
//! floors are large against any one compile, which covers that.

use std::sync::atomic::{AtomicU64, Ordering};

const PHYSICAL_FLOOR_MB: u64 = 1024;
const COMMIT_FLOOR_MB: u64 = 4096;
/// Commit that must remain after a compile that runs alone under the commit floor.
const COMMIT_RESERVE_MB: u64 = 1024;

/// What the system says is free.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Figures {
    /// The PC's physical memory.
    pub(crate) physical: u64,
    /// Physical memory available now.
    pub(crate) free_physical: u64,
    /// Commit that can still be promised: the commit limit of the moment
    /// less the commit, plus what the pagefiles can still grow by.
    pub(crate) free_commit: u64,
    /// The part of `free_commit` that is pagefile growth still to come. For
    /// the log only; nothing is decided on it.
    pub(crate) commit_growth: u64,
}

/// What must remain free after a compile starts (0: not checked).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Floors {
    pub(crate) physical: u64,
    pub(crate) commit: u64,
    /// What must remain of the commit after a compile that starts while the
    /// commit left is under its floor (never more than that floor).
    pub(crate) reserve: u64,
}

/// The answer for one compile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    Allow,
    /// Free physical memory would fall under its (soft) floor: nothing is
    /// refused for that alone ([`Verdict::refuses`]).
    Throttle,
    /// The commit left is under its floor, but a compile that runs alone
    /// leaves the reserve: compiles go one at a time.
    OneAtATime,
    /// The commit left would fall under its floor and the reserve.
    Commit,
}

impl Verdict {
    /// Whether the compile is turned down: only for commit.
    pub(crate) fn refuses(self) -> bool {
        self == Verdict::Commit
    }

    /// Whether compiles must go one at a time under this verdict.
    pub(crate) fn single(self) -> bool {
        matches!(self, Verdict::Throttle | Verdict::OneAtATime)
    }

    fn text(self) -> &'static str {
        match self {
            Verdict::Allow => "allowed",
            Verdict::Throttle => "free physical memory would fall under its soft floor",
            Verdict::OneAtATime => "the commit left is under its floor: compiles go one at a time",
            Verdict::Commit => "the commit left would fall under its floor and its reserve",
        }
    }
}

/// The floors the switches name; a value that is not a number is the default.
pub(crate) fn floors_of(physical_mb: Option<&str>, commit_mb: Option<&str>, reserve_mb: Option<&str>) -> Floors {
    let mb = |v: Option<&str>, default: u64| {
        v.and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(default).saturating_mul(1 << 20)
    };
    let commit = mb(commit_mb, COMMIT_FLOOR_MB);
    // With the commit check off there is no reserve either.
    Floors { physical: mb(physical_mb, PHYSICAL_FLOOR_MB), commit, reserve: mb(reserve_mb, COMMIT_RESERVE_MB).min(commit) }
}

/// Whether a compile expected to take `one` bytes may start while compiles
/// already expected to take `taken` bytes run. Unknown figures (the call
/// failed) let it through: nothing is known to be wrong.
///
/// Over the commit floor the answer is as it always was. Under it, nothing
/// would ever start, so a compile may go one at a time as long as the commit
/// left after it stays over the reserve; the caller holds the "one at a
/// time" ([`Verdict::single`]).
pub(crate) fn decide(taken: u64, one: u64, figures: Option<Figures>, floors: Floors) -> Verdict {
    let Some(f) = figures else {
        return Verdict::Allow;
    };
    let left = f.free_commit.saturating_sub(taken);
    if floors.commit > 0 && left < floors.commit {
        return if left.saturating_sub(one) < floors.reserve { Verdict::Commit } else { Verdict::OneAtATime };
    }
    if floors.physical > 0 && f.free_physical.saturating_sub(taken) < floors.physical {
        return Verdict::Throttle;
    }
    Verdict::Allow
}

/// The figures from the system's raw ones: the commit left is counted as the
/// pressure switch counts it (`crate::residency`), the limit of the moment
/// plus the growth the pagefiles still have.
pub(crate) fn figures_of(physical: u64, free_physical: u64, commit_now: u64, growth: u64) -> Figures {
    Figures { physical, free_physical, free_commit: commit_now.saturating_add(growth), commit_growth: growth }
}

/// The system's figures now (`crate::residency`'s own query).
/// `VICTORY_COMMIT_GROWTH=0` leaves the growth out, as it does there.
pub(crate) fn figures_now() -> Option<Figures> {
    let m = crate::residency::memory_status()?;
    Some(figures_of(m.ullTotalPhys, m.ullAvailPhys, m.ullAvailPageFile, crate::residency::commit_growth(&m)))
}

/// The floors of this run.
pub(crate) fn floors() -> Floors {
    static FLOORS: std::sync::OnceLock<Floors> = std::sync::OnceLock::new();
    *FLOORS.get_or_init(|| {
        let floors = floors_of(
            std::env::var("VICTORY_MEMORY_FLOOR_MB").ok().as_deref(),
            std::env::var("VICTORY_COMMIT_FLOOR_MB").ok().as_deref(),
            std::env::var("VICTORY_COMMIT_RESERVE_MB").ok().as_deref(),
        );
        tracing::info!(
            physical_mb = floors.physical >> 20,
            commit_mb = floors.commit >> 20,
            reserve_mb = floors.reserve >> 20,
            "memory guard: a driver compile starts one at a time while free physical memory is under the first floor or the commit left is under the second, and is put off while it would leave commit under the reserve (VICTORY_MEMORY_FLOOR_MB, VICTORY_COMMIT_FLOOR_MB, VICTORY_COMMIT_RESERVE_MB; 0 turns a check off)"
        );
        floors
    })
}

/// Compiles refused (put off), since the start.
static REFUSED: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// Set when a compile on this thread was refused for the PC's memory
    /// ([`take_deferred`]).
    static DEFERRED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A compile the gate (`crate::compilemem`) did not let start: counted, said
/// in the log (the first, and every power of two after), and told to the
/// pipeline's maker, which makes the pipeline again later.
pub(crate) fn refuse_compile(what: &str, verdict: Verdict, figures: Option<Figures>) {
    let n = REFUSED.fetch_add(1, Ordering::Relaxed) + 1;
    if n == 1 || n.is_power_of_two() {
        tracing::warn!(
            what,
            so_far = n,
            free_physical_mb = figures.map_or(0, |f| f.free_physical >> 20),
            free_commit_mb = figures.map_or(0, |f| f.free_commit >> 20),
            of_it_pagefile_growth_mb = figures.map_or(0, |f| f.commit_growth >> 20),
            reason = verdict.text(),
            "memory guard: a compile is put off (it is made again later; the process goes on)"
        );
    }
    DEFERRED.set(true);
}

/// Whether a compile on this thread was refused by the guard since the last
/// call. A pipeline whose compile was refused so is not refused for good: it
/// is made again later (`pipeline::make`).
pub(crate) fn take_deferred() -> bool {
    DEFERRED.replace(false)
}

/// Whether a compile on this thread was refused since [`take_deferred`]
/// (looked at, not taken).
pub(crate) fn deferred() -> bool {
    DEFERRED.get()
}

/// The error a refused compile gives: what the driver itself gives when it
/// finds no memory.
pub(crate) fn refusal() -> windows::core::Error {
    windows::core::Error::from(windows::Win32::Foundation::E_OUTOFMEMORY)
}

#[cfg(test)]
mod tests {
    use super::{Figures, Floors, Verdict, decide, figures_of, floors_of};

    const MB: u64 = 1 << 20;
    const GB: u64 = 1 << 30;

    fn figures(free_physical: u64, free_commit: u64) -> Option<Figures> {
        Some(figures_of(31 * GB, free_physical, free_commit, 0))
    }

    /// The figures of a PC like the one in the report, in MB.
    fn pc(free_physical_mb: u64, commit_now_mb: u64, growth_mb: u64) -> Option<Figures> {
        Some(figures_of(31_621 * MB, free_physical_mb * MB, commit_now_mb * MB, growth_mb * MB))
    }

    fn floors() -> Floors {
        floors_of(None, None, None)
    }

    #[test]
    fn the_defaults_are_one_gb_of_memory_four_of_commit_and_one_of_reserve() {
        assert_eq!(floors(), Floors { physical: GB, commit: 4 * GB, reserve: GB });
        assert_eq!(floors_of(Some(" 1024 "), Some("0"), None), Floors { physical: GB, commit: 0, reserve: 0 });
        assert_eq!(floors_of(Some("many"), Some(""), Some("lots")), floors(), "what is not a number is the default");
        assert_eq!(floors_of(None, Some("512"), None).reserve, 512 * MB, "never more than the floor");
    }

    #[test]
    fn the_figures_count_the_growth_of_the_pagefiles_as_commit_left() {
        let f = figures_of(31_621 * MB, 16_168 * MB, 3_882 * MB, 20_480 * MB);
        assert_eq!(f.free_commit, 24_362 * MB);
        assert_eq!(f.commit_growth, 20_480 * MB);
        assert_eq!(figures_of(1, 1, u64::MAX, 5).free_commit, u64::MAX, "no wrap around");
    }

    #[test]
    fn plenty_of_room_lets_a_compile_through() {
        assert_eq!(decide(0, GB, figures(20 * GB, 40 * GB), floors()), Verdict::Allow);
        // Just on the floors: what remains is the floor, which is allowed.
        assert_eq!(decide(GB, GB, figures(2 * GB, 5 * GB), floors()), Verdict::Allow);
    }

    #[test]
    fn free_memory_under_its_floor_throttles_and_refuses_nothing() {
        assert_eq!(decide(0, 0, figures(GB - 1, 40 * GB), floors()), Verdict::Throttle);
        assert_eq!(decide(64 * MB, 0, figures(GB + 63 * MB, 40 * GB), floors()), Verdict::Throttle);
        assert_eq!(decide(64 * MB, 0, figures(GB + 64 * MB, 40 * GB), floors()), Verdict::Allow);
        // More than is free: throttled, not wrapped around, and not refused.
        let v = decide(40 * GB, GB, figures(2 * GB, 400 * GB), floors());
        assert_eq!(v, Verdict::Throttle);
        assert!(!v.refuses());
        // Commit comes first: with both short the answer is the hard one.
        assert_eq!(decide(0, 0, figures(0, 0), floors()), Verdict::Commit);
    }

    #[test]
    fn only_commit_refuses_and_only_the_soft_verdicts_go_one_at_a_time() {
        assert!(Verdict::Commit.refuses());
        for v in [Verdict::Allow, Verdict::Throttle, Verdict::OneAtATime] {
            assert!(!v.refuses());
        }
        assert!(Verdict::Throttle.single() && Verdict::OneAtATime.single());
        assert!(!Verdict::Allow.single() && !Verdict::Commit.single());
    }

    #[test]
    fn commit_under_its_floor_goes_one_at_a_time_down_to_the_reserve() {
        // Under the floor, with room for the compile and the reserve: one at a time.
        assert_eq!(decide(0, GB, figures(20 * GB, 4 * GB - 1), floors()), Verdict::OneAtATime);
        // The edge of the reserve: the commit left after it is the reserve, or a byte less.
        assert_eq!(decide(0, GB, figures(20 * GB, 2 * GB), floors()), Verdict::OneAtATime);
        assert_eq!(decide(0, GB, figures(20 * GB, 2 * GB - 1), floors()), Verdict::Commit);
        // Over the floor with the compiles taken off the figure: as before.
        assert_eq!(decide(GB, GB, figures(20 * GB, 5 * GB), floors()), Verdict::Allow);
        assert_eq!(decide(GB, GB, figures(20 * GB, 5 * GB - 1), floors()), Verdict::OneAtATime);
    }

    #[test]
    fn the_first_put_off_of_the_report_goes_one_at_a_time() {
        let f = pc(16_168, 3_882, 0);
        assert_eq!(decide(0, 1024 * MB, f, floors()), Verdict::OneAtATime, "it was Commit");
        assert_eq!(decide(1024 * MB, 1024 * MB, f, floors()), Verdict::OneAtATime);
        assert_eq!(decide(2048 * MB, 1024 * MB, f, floors()), Verdict::Commit);
        // With the growth Windows had, eight workers at the learned cost go.
        assert_eq!(decide(8 * 338 * MB, 338 * MB, pc(16_168, 3_882, 20_480), floors()), Verdict::Allow);
    }

    #[test]
    fn the_worst_moment_of_the_report_depends_on_the_growth() {
        // 127 MB left under the limit of the moment, 7.5 GB of memory free.
        assert_eq!(decide(0, 256 * MB, pc(7_524, 127, 0), floors()), Verdict::Commit);
        assert_eq!(decide(0, 256 * MB, pc(7_524, 127, 2_048), floors()), Verdict::OneAtATime);
        assert_eq!(decide(0, 256 * MB, pc(7_524, 127, 4_096), floors()), Verdict::Allow);
    }

    #[test]
    fn a_floor_of_zero_is_not_checked_and_unknown_figures_let_it_through() {
        let off = floors_of(Some("0"), Some("0"), None);
        assert_eq!(off.reserve, 0, "no commit check, no reserve");
        assert_eq!(decide(40 * GB, GB, figures(0, 0), off), Verdict::Allow);
        assert_eq!(decide(40 * GB, GB, None, floors()), Verdict::Allow);
        let commit_only = floors_of(Some("0"), None, None);
        assert_eq!(decide(0, 0, figures(0, 40 * GB), commit_only), Verdict::Allow);
        assert_eq!(decide(0, 0, figures(40 * GB, 0), commit_only), Verdict::Commit);
        // Nothing of commit is checked with its floor off, nothing is refused.
        assert_eq!(decide(0, GB, figures(40 * GB, 0), floors_of(None, Some("0"), None)), Verdict::Allow);
    }

    #[test]
    fn a_reserve_of_zero_lets_one_compile_go_with_no_commit_left() {
        let no_reserve = floors_of(None, None, Some("0"));
        assert_eq!(decide(0, GB, figures(40 * GB, 0), no_reserve), Verdict::OneAtATime);
    }

    #[test]
    fn a_compile_refused_for_memory_is_told_to_its_maker_once() {
        super::take_deferred();
        assert!(!super::deferred());
        super::refuse_compile("a test", Verdict::Commit, figures(GB, 2 * GB));
        assert!(super::deferred(), "looking does not take it");
        assert!(super::take_deferred(), "refused: told");
        assert!(!super::take_deferred(), "and taken");
    }
}
