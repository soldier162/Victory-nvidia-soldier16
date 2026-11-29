//! The memory sample: one line a minute that says where the process's and the
//! card's memory stand, and what the memory switches have done since the start.
//!
//! The line is in every build. The memory lines of `copystat` are in
//! diagnostics builds only, so a player's log said nothing about memory but
//! the card's budget when the system changed it, and a run with the trim
//! could not be told from one without by its log.
//!
//! The idea is the sample line of Zeitad/VIctory-NVIDIA-MemoryStack 397e584
//! (a port of skornuta/victory-memory-stack). Here it is written on this
//! tree's own counters, and it is logged with or without the trim
//! (`VICTORY_ALLOCATOR_TRIM`) and the packed budgets (`VICTORY_BUDGET_PACK`):
//! a run without the switches can then be laid beside one with them.
//!
//! - [`tick`] is called at the end of the sweep (`super::sweep`), so the line
//!   comes after what the sweep let go. `VICTORY_SWEEP=0` (no sweep) means no
//!   sample either.
//! - [`period`] reads `VICTORY_MEMORY_SAMPLE_S`: the seconds between lines
//!   (60; 1 to 3600), or 0 for no line.
//!
//! Where the bytes are: nowhere new. Nothing is copied or moved for the line;
//! it reads counters the host keeps anyway, asks the system for the process's
//! memory and the card's once a period, and takes the lock of the packed
//! budgets' buffers for two lengths.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

/// The seconds between two lines when nothing is asked.
const EVERY_S: u64 = 60;

/// The seconds between two lines, from what `VICTORY_MEMORY_SAMPLE_S` holds
/// (`asked`; `None`: unset). Nothing, or what is not a number: [`EVERY_S`].
/// 0: no line at all (`None`). Any other number: that many seconds, 1 to 3600.
fn period(asked: Option<&str>) -> Option<u64> {
    // Trimmed first, as the trim's own seconds are (`super::allocator_trim`):
    // a value from a settings file may carry a space.
    match asked.and_then(|v| v.trim().parse::<u64>().ok()) {
        None => Some(EVERY_S),
        Some(0) => None,
        Some(s) => Some(s.clamp(1, 3600)),
    }
}

/// The seconds between lines now: `every`, and no more than 10 while the PC's
/// memory the card may use is not `Plenty`, so the log has the curve of a
/// shortage as it happens.
fn period_now(every: u64, room: crate::residency::SharedRoom) -> u64 {
    if room == crate::residency::SharedRoom::Plenty {
        every
    } else {
        every.min(10)
    }
}

/// The line, if a period has passed since the last one. `now`: the sweep's
/// time in milliseconds (`crate::host::now_ms`). The first call logs at once:
/// that line is the start's state, which the later ones are read against.
pub(super) fn tick(now: u64) {
    static EVERY: OnceLock<Option<u64>> = OnceLock::new();
    let asked = || period(std::env::var("VICTORY_MEMORY_SAMPLE_S").ok().as_deref());
    let Some(every) = *EVERY.get_or_init(asked) else {
        return;
    };
    let every = period_now(every, crate::residency::shared_room());
    // When the last line was logged; 0: never yet (so a time is never stored
    // as 0). Two sweeps cannot both pass: the exchange lets one through.
    static LAST: AtomicU64 = AtomicU64::new(0);
    let last = LAST.load(Ordering::Relaxed);
    if (last != 0 && now < last.saturating_add(every.saturating_mul(1000)))
        || LAST
            .compare_exchange(last, now.max(1), Ordering::Relaxed, Ordering::Relaxed)
            .is_err()
    {
        return;
    }
    let count = |c: &AtomicU64| c.load(Ordering::Relaxed);

    // The process, as the system accounts it, and the card. This asks the
    // card a second time beside the sweep's own look, once a period; no host
    // (none could be made) reads as zeros.
    let (working, private) = super::panel::process_memory();
    let [budget, used, _, shared] = super::host()
        .and_then(|h| h.video_memory())
        .unwrap_or_default();

    // Host lists and their scratch: alive now, and made since the start.
    let [lists, chunks, chunk_bytes, spare, spare_bytes] =
        [0, 1, 2, 3, 4].map(|i| count(&super::ALIVE[i]));
    let [lists_made, preludes_made] = [0, 1].map(|i| count(&super::LISTS[i]));
    let preludes = count(&super::PRELUDES_ALIVE);

    // The trim (`VICTORY_ALLOCATOR_TRIM`): all four stay 0 without it.
    let trim = match super::allocator_trim() {
        Some(s) => format!("every {s} s"),
        None => "off".to_owned(),
    };
    let [list_trims, prelude_trims] = [0, 1].map(|i| count(&super::ALLOCATOR_TRIMS[i]));
    let trimmed_lists = count(&crate::list::TRIMMED_LISTS);
    let spare_trimmed = count(&super::SPARE_TRIMMED);
    let spare_evicted = count(&super::SPARE_EVICTED);

    // The packed budgets (`VICTORY_BUDGET_PACK`): the two lengths are copied
    // out, so the lock is gone before anything is logged.
    let pack = if super::budget_pack() { "on" } else { "off" };
    let (slabs, free) = {
        let guard = super::BUDGET_SLABS
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        (guard.0.len(), guard.1.len())
    };

    // Slot eviction (`crate::resource::SLOT_EVICT`): textures let go, their
    // bytes, those made again, of them the ones back within two seconds, and
    // the attempts given up.
    let [evicted, evicted_bytes, back, back_fast, given_up] =
        [0, 1, 3, 4, 6].map(|i| count(&crate::resource::SLOT_EVICT[i]));

    // The PC's memory the card may use (`crate::residency`): its budget and
    // the room, the PC's free RAM, what holds it (`crate::shadow::shared_bytes`),
    // the buffers the ceiling refused, and what had to wait or be left out
    // (`super::short::COUNTS`).
    let [shared_budget, _, _, refused, refused_bytes] = crate::residency::shared_figures();
    let room = crate::residency::shared_room();
    let physical_free = crate::residency::physical_free();
    let [
        windows,
        window_bytes,
        copies,
        card_sides,
        window_card,
        private_cpu,
    ] = crate::shadow::shared_bytes();
    let [
        waits,
        left_without,
        preludes_waited,
        no_host_list,
        no_reset_list,
        reset_again,
    ] = [0, 1, 2, 3, 4, 5].map(|i| count(&super::short::COUNTS[i]));

    tracing::info!(
        "memory sample (frame {}): the process {} MB committed, {} MB in physical memory; \
         the card {} MB in use of a budget of {} MB, {} MB of the PC's shared with it in use; \
         host lists {} alive of {} made, preludes {} alive of {} made; \
         list scratch {} chunks {} MB, of them spare {} chunks {} MB; \
         allocator trim {}: {} list and {} prelude allocators taken anew, {} idle lists destroyed, \
         {} MB of spare scratch freed, {} MB more to keep chunks given back to a full pool; \
         packed budgets {}: {} buffers, {} slots free; \
         slot eviction: {} textures let go {} MB, {} made again ({} within two seconds), {} given up; \
         the PC's memory the card may use: budget {} MB, {} MB of the PC's RAM free, room {}, \
         {} windows {} MB, host copies {} MB, card copies' sides {} MB, windows' card sides {} MB, \
         CPU sides in the process's own memory {} MB, {} buffers {} MB refused at the ceiling; \
         waits for lists {}, submissions without a plan {}, preludes waited for {}, \
         title lists without a host list {}, resets without one {}, resets asked again {}",
        crate::frame::current(),
        private >> 20,
        working >> 20,
        used >> 20,
        budget >> 20,
        shared >> 20,
        lists,
        lists_made,
        preludes,
        preludes_made,
        chunks,
        chunk_bytes >> 20,
        spare,
        spare_bytes >> 20,
        trim,
        list_trims,
        prelude_trims,
        trimmed_lists,
        spare_trimmed >> 20,
        spare_evicted >> 20,
        pack,
        slabs,
        free,
        evicted,
        evicted_bytes >> 20,
        back,
        back_fast,
        given_up,
        shared_budget >> 20,
        physical_free >> 20,
        room.name(),
        windows,
        window_bytes >> 20,
        copies >> 20,
        card_sides >> 20,
        window_card >> 20,
        private_cpu >> 20,
        refused,
        refused_bytes >> 20,
        waits,
        left_without,
        preludes_waited,
        no_host_list,
        no_reset_list,
        reset_again
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Unset or not a number is a minute, 0 is no line, and a number is held
    /// between a second and an hour.
    #[test]
    fn period_of_what_is_asked() {
        assert_eq!(period(None), Some(60));
        assert_eq!(period(Some("0")), None);
        assert_eq!(period(Some(" 10 ")), Some(10));
        assert_eq!(period(Some("99999")), Some(3600));
        assert_eq!(period(Some("x")), Some(60));
    }

    /// A shortage of the PC's shared memory brings the line to every ten
    /// seconds at most, and never makes it slower.
    #[test]
    fn period_follows_the_room() {
        use crate::residency::SharedRoom::{Critical, Plenty, Tight};
        assert_eq!(period_now(60, Plenty), 60);
        assert_eq!(period_now(60, Tight), 10);
        assert_eq!(period_now(5, Critical), 5);
    }
}
