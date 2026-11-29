//! A host command list or buffer that cannot be made is waited for, never
//! fatal. The system answers `E_OUTOFMEMORY` for one when the PC's memory
//! that the card may use is full, and that is a state that passes once the
//! flights in the line have landed and the spares are freed. This module has
//! the counters the log reports, and the two small loops the callers share,
//! written over closures so a test can replay them without a device.
//!
//! Where the bytes are: nowhere. Nothing here touches a title's bytes; the
//! loops move command lists between pools and ask the caller to wait.

use std::sync::atomic::{AtomicU64, Ordering};

/// What had to wait or be left out, since the start (all in the memory
/// sample's line):
/// 0. waits for the two lists of a plan for copies in the card's memory;
/// 1. submissions left without a plan, for want of those lists;
/// 2. state preludes made only after waiting;
/// 3. title lists left without a host list at their submission;
/// 4. resets that found no host list to take;
/// 5. list resets that worked on a second try, after spares were freed.
pub(crate) static COUNTS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// When each counter was last reported, in `coarse_ms` plus one (0: never).
static SAID: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// Whether counter `which` may be reported in the log now: true at most once
/// a second for each counter, so a shortage that lasts does not fill the log
/// with one line per submission. An index out of range is never true.
pub(crate) fn said(which: usize) -> bool {
    let Some(last) = SAID.get(which) else {
        return false;
    };
    let now = crate::host::coarse_ms();
    let before = last.load(Ordering::Relaxed);
    // Two threads may both see the time pass: the exchange lets one report.
    (before == 0 || now >= (before - 1).saturating_add(1000))
        && last
            .compare_exchange(
                before,
                now.saturating_add(1),
                Ordering::Relaxed,
                Ordering::Relaxed,
            )
            .is_ok()
}

/// The two lists of a plan (`sync` and `check`), one of each, taken before
/// the plan takes anything else. `pop` takes what the pools hold (one of
/// each, or none), `make` makes one list, `wait` lets the flights in the line
/// land and spares go, and `back(is_check, list)` gives a list back to the
/// pool it came from.
///
/// 1. `pop`, then `make` for each one missing.
/// 2. If one is still missing: `wait`, `pop` again (a list taken for one
///    already in hand goes back at once), then `make` once more for each
///    still missing.
/// 3. Both in hand: `Some((sync, check))`. Otherwise what was taken goes back
///    and the answer is `None`.
pub(super) fn reserve_pair<T>(
    pop: &mut dyn FnMut() -> (Option<T>, Option<T>),
    make: &mut dyn FnMut() -> Option<T>,
    wait: &mut dyn FnMut(),
    back: &mut dyn FnMut(bool, T),
) -> Option<(T, T)> {
    let (mut sync, mut check) = pop();
    if sync.is_none() {
        sync = make();
    }
    if check.is_none() {
        check = make();
    }
    if sync.is_none() || check.is_none() {
        wait();
        let (more_sync, more_check) = pop();
        match (sync.is_none(), more_sync) {
            (true, taken) => sync = taken,
            (false, Some(extra)) => back(false, extra),
            (false, None) => {}
        }
        match (check.is_none(), more_check) {
            (true, taken) => check = taken,
            (false, Some(extra)) => back(true, extra),
            (false, None) => {}
        }
        if sync.is_none() {
            sync = make();
        }
        if check.is_none() {
            check = make();
        }
    }
    match (sync, check) {
        (Some(sync), Some(check)) => Some((sync, check)),
        (sync, check) => {
            if let Some(list) = sync {
                back(false, list);
            }
            if let Some(list) = check {
                back(true, list);
            }
            None
        }
    }
}

/// `ask` up to `tries` times (at least once): while it gives nothing and
/// tries remain, `between(n)` runs (`n` counts from 0) and `ask` goes again.
/// Returns the answer, if any, and the number of `between` calls.
pub(super) fn asked_again<T>(
    tries: u32,
    ask: &mut dyn FnMut() -> Option<T>,
    between: &mut dyn FnMut(u32),
) -> (Option<T>, u32) {
    let mut answer = ask();
    let mut waits = 0;
    while answer.is_none() && waits + 1 < tries {
        between(waits);
        waits += 1;
        answer = ask();
    }
    (answer, waits)
}

#[cfg(test)]
mod tests {
    use super::*;

    type Pair = (Option<i32>, Option<i32>);

    /// What a replay saw: the answer, the makes tried, the waits, and the
    /// lists given back as (is_check, list).
    struct Replay {
        answer: Option<(i32, i32)>,
        makes: u32,
        waited: u32,
        given_back: Vec<(bool, i32)>,
    }

    /// Runs `reserve_pair` over pools that answer from `pops` (one answer per
    /// `pop`, then empty) and a maker that answers from `made` (then fails).
    fn run(pops: Vec<Pair>, made: Vec<Option<i32>>) -> Replay {
        let pops = std::cell::RefCell::new(pops.into_iter());
        let made = std::cell::RefCell::new(made.into_iter());
        let (waited, makes) = (std::cell::Cell::new(0), std::cell::Cell::new(0));
        let given_back = std::cell::RefCell::new(Vec::new());
        let answer = reserve_pair(
            &mut || pops.borrow_mut().next().unwrap_or((None, None)),
            &mut || {
                makes.set(makes.get() + 1);
                made.borrow_mut().next().flatten()
            },
            &mut || waited.set(waited.get() + 1),
            &mut |is_check, list| given_back.borrow_mut().push((is_check, list)),
        );
        Replay {
            answer,
            makes: makes.get(),
            waited: waited.get(),
            given_back: given_back.into_inner(),
        }
    }

    #[test]
    fn a_pair_from_the_pools_needs_no_make_and_no_wait() {
        let r = run(vec![(Some(1), Some(2))], vec![]);
        assert_eq!((r.answer, r.makes, r.waited), (Some((1, 2)), 0, 0));
    }

    #[test]
    fn a_missing_list_is_made_before_anything_waits() {
        let r = run(vec![(Some(1), None)], vec![Some(7)]);
        assert_eq!((r.answer, r.makes, r.waited), (Some((1, 7)), 1, 0));
    }

    #[test]
    fn lists_that_cannot_be_made_are_waited_for() {
        let r = run(vec![(None, None), (Some(3), Some(4))], vec![None, None]);
        assert_eq!((r.answer, r.waited), (Some((3, 4)), 1));
    }

    #[test]
    fn a_pair_that_is_not_found_goes_back_whole() {
        let r = run(vec![(Some(1), None), (None, None)], vec![]);
        assert_eq!(
            (r.answer, r.waited, r.given_back),
            (None, 1, vec![(false, 1)])
        );
    }

    #[test]
    fn a_list_found_after_the_wait_completes_the_one_in_hand() {
        let r = run(vec![(Some(1), None), (None, Some(4))], vec![]);
        assert_eq!((r.answer, r.waited), (Some((1, 4)), 1));
    }

    #[test]
    fn a_list_taken_after_the_wait_for_one_already_in_hand_goes_back() {
        let r = run(vec![(Some(1), None), (Some(2), Some(4))], vec![]);
        assert_eq!((r.answer, r.given_back), (Some((1, 4)), vec![(false, 2)]));
    }

    #[test]
    fn a_question_asked_again_stops_at_the_first_answer() {
        let (mut asks, mut betweens) = (0, Vec::new());
        let (answer, waits) = asked_again(
            6,
            &mut || {
                asks += 1;
                (asks == 3).then_some(asks)
            },
            &mut |n| betweens.push(n),
        );
        assert_eq!((answer, waits), (Some(3), 2));
        assert_eq!(betweens, vec![0, 1]);
    }

    #[test]
    fn a_question_never_answered_is_asked_six_times_with_five_waits() {
        let (mut asks, mut between) = (0, 0);
        let (answer, waits) = asked_again::<i32>(
            6,
            &mut || {
                asks += 1;
                None
            },
            &mut |_| between += 1,
        );
        assert_eq!((answer, waits, asks, between), (None, 5, 6, 5));
        // No tries at all still asks once.
        assert_eq!(asked_again::<i32>(0, &mut || None, &mut |_| {}), (None, 0));
    }

    #[test]
    fn a_counter_is_reported_once_a_second_and_each_on_its_own() {
        // Counters 4 and 5 are used by no other test.
        assert!(said(4));
        assert!(!said(4));
        assert!(said(5));
        assert!(!said(COUNTS.len()), "no such counter");
    }
}
