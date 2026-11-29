//! The card's own time for single calls of the title's, recorded into its
//! lists (`VICTORY_BVH_STATS=1`, asked for by the builder's interposer in
//! victory-hle). Two timestamps go into the host list of a title list, one
//! before the call and one after it, through `crate::list::external`, so
//! `VICTORY_THIN=1` keeps their order with the title's own calls. The
//! dispatches that walk the structures are stamped the same way where they are
//! recorded (`crate::draw`, [`stamp_here_keyed`]): there the host list is in hand
//! and the place in it is the dispatch's own.
//!
//! Where the bytes are: a pair is resolved right after its second stamp into
//! one read-back buffer, which is mapped once. That is 16 bytes a pair, card
//! to PC memory, and nothing else moves. The title never reads them; we do,
//! when a pair is reused and at the periodic line. Everything is on the one
//! direct queue, so the card's frequency is the host queue's.
//!
//! A pair is read when it is reused or at the line, whichever comes first.
//! The line's numbers are of calls recorded at least [`AGE`] frames before,
//! since a list runs up to three frames after the title records it. Work the
//! card has recorded before a call and still runs when the first stamp is
//! written counts in that call: each kind is therefore an upper bound.
//!
//! A pair can carry a key ([`stamp_here_keyed`]): the walking dispatches are
//! keyed by their program (`crate::pipeline::Shader`'s key), so the line can
//! say which programs the trace time is spent in. Keyed pairs are added by
//! key as well as by kind; past [`KEYS_MOST`] keys the rest go under key 0.
//! A keyed pair of a direct dispatch also carries its threads (groups times
//! the program's group size), so the line can say whether a program's
//! dispatch is direct and of one size; an indirect one's are the card's.
//!
//! The ring and its two stamps are shared with `super::program_stamps`
//! (`VICTORY_PROGRAM_STATS`), which keeps a larger ring of its own for every
//! dispatch and the title's draws by pass.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{
    AtomicU8, AtomicU64, AtomicUsize,
    Ordering::{Acquire, Relaxed, Release},
};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;

use super::{Host, HostList, host};

/// Kinds of call that are told apart in the sums.
pub const CALL_STAMP_KINDS: usize = 10;
/// The kind of a dispatch that walks the structures (the title's ray tracing
/// itself, not the builder's calls, which the interposer numbers from 0):
/// stamped by this crate where the dispatch is recorded ([`stamp_here_keyed`]).
pub const CALL_STAMP_TRACE: usize = 7;
const _: () = assert!(CALL_STAMP_TRACE < CALL_STAMP_KINDS);
/// The kinds of our own builds on the card, beside the title's: bottom
/// levels and top levels of the hardware's structures (`VICTORY_RT_HW`).
pub const CALL_STAMP_HW_BOTTOM: usize = 8;
pub const CALL_STAMP_HW_TOP: usize = 9;
const _: () =
    assert!(CALL_STAMP_TRACE < CALL_STAMP_HW_BOTTOM && CALL_STAMP_HW_TOP < CALL_STAMP_KINDS);
/// The bit of a key that says the dispatch's walk was helped by the
/// hardware's structures; the rest of the key names the program.
pub const CALL_STAMP_ASSISTED: u64 = 1 << 63;
/// The bit of a key, beside [`CALL_STAMP_ASSISTED`], that says every walk of
/// the dispatch's program is guided by the card (the trace ends the walk on
/// its miss or hands it its leaf); assisted without it or
/// [`CALL_STAMP_MIXED`], every walk is bound.
pub const CALL_STAMP_WHOLE: u64 = 1 << 62;
/// The bit of a key, beside [`CALL_STAMP_ASSISTED`], that says some walks of
/// the dispatch's program are guided and the others bound, so its card time
/// is said apart from the programs whose walks are all one or the other.
pub const CALL_STAMP_MIXED: u64 = 1 << 61;
/// Keys added up apart, at most; the pairs of any further key are added
/// under key 0 (a run has some 64 walking programs).
const KEYS_MOST: usize = 256;
/// Pairs of stamps kept before the oldest are read and used again (about
/// twenty frames of calls at 200 a frame, an estimate).
const PAIRS: usize = 4096;
/// A pair that is not in use.
const NONE: u8 = u8::MAX;
/// Frames after which a pair's list has run (lists land at most three late).
pub(super) const AGE: u64 = 8;
/// The bit of a pair's threads that says its dispatch was direct; the rest
/// are its threads. 0: indirect (the card's arguments), or not a dispatch.
const DIRECT: u64 = 1 << 63;

/// The query heap and the read-back memory of all the pairs.
pub(super) struct Ring {
    heap: ID3D12QueryHeap,
    back: ID3D12Resource,
    /// The mapping of `back`, two words a pair.
    data: usize,
    /// Pairs the heap and the mapping hold.
    pairs: usize,
    pub(super) ticks_per_ms: f64,
}

impl Ring {
    /// The first stamp of pair `at`, at this place of `host`'s calls.
    pub(super) fn begin(&self, host: &HostList, at: usize) {
        if at >= self.pairs {
            return;
        }
        // SAFETY: a heap of ours with 2 * pairs slots, on a list being recorded.
        unsafe {
            host.list
                .EndQuery(&self.heap, D3D12_QUERY_TYPE_TIMESTAMP, 2 * at as u32)
        };
    }

    /// The second stamp of pair `at`, and the pair resolved into the
    /// read-back memory: 16 bytes, card to PC memory, when `host` runs.
    pub(super) fn end(&self, host: &HostList, at: usize) {
        if at >= self.pairs {
            return;
        }
        // SAFETY: the heap and the read-back buffer are ours and live for the run; the pair's two slots and 16 bytes are inside them.
        unsafe {
            host.list
                .EndQuery(&self.heap, D3D12_QUERY_TYPE_TIMESTAMP, 2 * at as u32 + 1);
            host.list.ResolveQueryData(
                &self.heap,
                D3D12_QUERY_TYPE_TIMESTAMP,
                2 * at as u32,
                2,
                &self.back,
                16 * at as u64,
            );
        }
    }

    /// Reads pair `at`'s two stamps and clears them, for whoever took the
    /// pair's kind out (so nobody else reads it). Zeros outside the ring.
    pub(super) fn read_and_clear(&self, at: usize) -> (u64, u64) {
        if at >= self.pairs {
            return (0, 0);
        }
        // SAFETY: inside the mapping (`at < pairs`); the card writes whole words, and only the one who swapped the kind out reads or clears them.
        unsafe {
            let p = (self.data as *mut u64).add(2 * at);
            let read = (p.read_volatile(), p.add(1).read_volatile());
            p.write_volatile(0);
            p.add(1).write_volatile(0);
            read
        }
    }
}

// SAFETY: free-threaded objects; a pair of the mapping is read only by whoever swaps its kind out.
unsafe impl Send for Ring {}
// SAFETY: as above.
unsafe impl Sync for Ring {}

static RING: OnceLock<Option<Ring>> = OnceLock::new();
/// The next pair to hand out.
static NEXT: AtomicUsize = AtomicUsize::new(0);
/// By pair: the kind of its call (`NONE` once read), and the frame it was recorded in.
static KIND_AT: [AtomicU8; PAIRS] = [const { AtomicU8::new(NONE) }; PAIRS];
static FRAME_AT: [AtomicU64; PAIRS] = [const { AtomicU64::new(0) }; PAIRS];
/// By pair: the key of its call (0: none), stored before its kind.
static KEY_AT: [AtomicU64; PAIRS] = [const { AtomicU64::new(0) }; PAIRS];
/// By pair: its dispatch's threads with [`DIRECT`], or 0 (indirect, or not a
/// dispatch), stored before its kind.
static THREADS_AT: [AtomicU64; PAIRS] = [const { AtomicU64::new(0) }; PAIRS];
/// By key since the last look ([`add_keyed`]).
static BY_KEY: Mutex<Option<HashMap<u64, KeySums>>> = Mutex::new(None);
/// By kind since the last look: card ticks and pairs read.
static TICKS: [AtomicU64; CALL_STAMP_KINDS] = [const { AtomicU64::new(0) }; CALL_STAMP_KINDS];
static READ: [AtomicU64; CALL_STAMP_KINDS] = [const { AtomicU64::new(0) }; CALL_STAMP_KINDS];
/// Pairs read that the card had not written (or in nonsense order).
static LOST: AtomicU64 = AtomicU64::new(0);
/// Card ticks of the pairs read since the start, while the stage times are shown
/// (`super::stage_times`, one flag looked at a pair read): the walking dispatches
/// ([`CALL_STAMP_TRACE`]), the title's builder calls (the kinds below it), and our own
/// builds and passes ([`CALL_STAMP_HW_BOTTOM`], [`CALL_STAMP_HW_TOP`]). They never go back
/// to 0: the readout takes what came between two looks. [`TICKS`] and the builder's line
/// are not touched by them.
static SHOWN_TICKS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Which of [`SHOWN_TICKS`] a pair of `kind` adds to; none for a kind past them.
fn shown_group(kind: usize) -> Option<usize> {
    match kind {
        CALL_STAMP_TRACE => Some(0),
        k if k < CALL_STAMP_TRACE => Some(1),
        CALL_STAMP_HW_BOTTOM | CALL_STAMP_HW_TOP => Some(2),
        _ => None,
    }
}

/// [`SHOWN_TICKS`] as of now in card microseconds: trace, the title's builds, ours (for
/// `super::stage_times`). Raw ticks are summed and converted once here, so the sub-microsecond
/// part of each short pair is not dropped. Nothing is read without a ring (no clock).
pub(crate) fn shown_us() -> [u64; 3] {
    let Some(ring) = RING.get().and_then(Option::as_ref) else {
        return [0; 3];
    };
    if !(ring.ticks_per_ms > 0.0) {
        return [0; 3];
    }
    std::array::from_fn(|i| {
        (SHOWN_TICKS[i].load(Relaxed) as f64 * 1000.0 / ring.ticks_per_ms) as u64
    })
}

/// The first stamp of a call is in its list; give it back to
/// [`call_stamp_end`] once the call is recorded.
#[must_use]
pub struct CallStamp(usize);

/// One key's pairs read since the last look: card ticks, pairs, and of the
/// direct dispatches among them their count, threads added up, and the
/// fewest and most threads one had.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct KeySums {
    ticks: u64,
    read: u64,
    direct: u64,
    threads: u64,
    least: u64,
    most: u64,
}

/// What one key's pairs add up to since the last look, for the line.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CallStampKey {
    /// The key (a walking program's, with its bits of how it walked).
    pub key: u64,
    /// Card milliseconds and pairs read.
    pub ms: f64,
    pub read: u64,
    /// Of those, the direct dispatches, their threads added up, and the
    /// fewest and most threads of one (0 and 0 without a direct one).
    pub direct: u64,
    pub threads: u64,
    pub least: u64,
    pub most: u64,
}

/// What the pairs read since the last look add up to, by kind.
#[derive(Default, Debug)]
pub struct CallStampSums {
    /// Card milliseconds.
    pub ms: [f64; CALL_STAMP_KINDS],
    /// Pairs read.
    pub read: [u64; CALL_STAMP_KINDS],
    /// Pairs that were not written.
    pub lost: u64,
    /// The keyed pairs by key, the most milliseconds first. Key 0 holds the
    /// keys past the most kept.
    pub by_key: Vec<CallStampKey>,
}

impl Host {
    /// One query heap and one read-back buffer for `pairs` pairs ([`PAIRS`]
    /// here; `super::program_stamps` asks for its own). Made once, on the
    /// first stamped call, so this one small creation happens on the title's
    /// thread.
    pub(super) fn make_stamp_ring(&self, pairs: usize) -> windows::core::Result<Ring> {
        // (A heap of more than 2^32 stamps cannot be asked for.)
        let Some(stamps) = pairs
            .checked_mul(2)
            .and_then(|n| u32::try_from(n).ok())
            .filter(|&n| n > 0)
        else {
            return Err(windows::core::Error::empty());
        };
        // SAFETY: plain object creation and one mapping that stays; zeroed before any list can write it.
        unsafe {
            let mut heap: Option<ID3D12QueryHeap> = None;
            self.device.CreateQueryHeap(
                &D3D12_QUERY_HEAP_DESC {
                    Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
                    Count: stamps,
                    NodeMask: 0,
                },
                &mut heap,
            )?;
            let heap = heap.ok_or_else(windows::core::Error::empty)?;
            let back = self
                .read_back_buffer(16 * pairs as u64)
                .ok_or_else(windows::core::Error::empty)?;
            let mut data = std::ptr::null_mut();
            back.Map(0, None, Some(&mut data))?;
            if data.is_null() {
                return Err(windows::core::Error::empty());
            }
            std::ptr::write_bytes(data.cast::<u8>(), 0, 16 * pairs);
            Ok(Ring {
                heap,
                back,
                data: data as usize,
                pairs,
                ticks_per_ms: self.queue.GetTimestampFrequency()? as f64 / 1000.0,
            })
        }
    }
}

fn ring() -> Option<&'static Ring> {
    if let Some(made) = RING.get() {
        return made.as_ref();
    }
    // (No host yet is asked again by the next call; only a failed creation is kept.)
    let host = host()?;
    RING.get_or_init(|| {
        host.make_stamp_ring(PAIRS)
            .inspect_err(|e| tracing::warn!(error = %e, "ray tracing: no timestamps around the builder's calls"))
            .ok()
    })
    .as_ref()
}

/// The ticks from `start` to `end`, if the card wrote both and in order.
pub(super) fn pair_ticks(start: u64, end: u64) -> Option<u64> {
    if start == 0 || end < start {
        return None;
    }
    Some(end - start)
}

/// Whether a pair recorded in frame `taken` is old enough to be read at `now`.
pub(super) fn old_enough(taken: u64, now: u64) -> bool {
    now >= taken.saturating_add(AGE)
}

/// Adds `ticks` of one pair to `key`'s sums in `map`, with its dispatch's
/// `threads` ([`DIRECT`] and the count; 0 for an indirect one): a key that
/// is not there yet is added under 0 once [`KEYS_MOST`] keys are, so the map
/// stays bounded whatever keys come.
fn add_keyed(map: &mut HashMap<u64, KeySums>, key: u64, ticks: u64, threads: u64) {
    let key = if map.contains_key(&key) || map.len() < KEYS_MOST {
        key
    } else {
        0
    };
    let sums = map.entry(key).or_default();
    sums.ticks = sums.ticks.saturating_add(ticks);
    sums.read += 1;
    if threads & DIRECT != 0 {
        let threads = threads & !DIRECT;
        // (The first direct one sets both bounds.)
        sums.least = if sums.direct == 0 {
            threads
        } else {
            sums.least.min(threads)
        };
        sums.most = sums.most.max(threads);
        sums.direct += 1;
        sums.threads = sums.threads.saturating_add(threads);
    }
}

/// The threads of a direct dispatch of `groups` groups of `size` threads,
/// as a pair keeps them ([`DIRECT`] set; saturating, a dispatch that large
/// is not one the card runs). Without the group size the threads are not
/// known and the dispatch counts as an indirect one does.
pub(crate) fn direct_threads(groups: [u32; 3], size: Option<[u32; 3]>) -> u64 {
    let Some(size) = size else {
        return 0;
    };
    let product = |v: [u32; 3]| v.iter().fold(1u64, |n, &d| n.saturating_mul(u64::from(d)));
    (product(groups).saturating_mul(product(size)) & !DIRECT) | DIRECT
}

/// Reads pair `at` and clears it; the swap of its kind makes the read
/// exclusive, so two threads never count one pair twice.
fn take(ring: &Ring, at: usize) {
    let kind = KIND_AT[at].swap(NONE, Acquire);
    // (Acquire above: the key and threads stored before the kind are this pair's.)
    let key = KEY_AT[at].load(Relaxed);
    let threads = THREADS_AT[at].load(Relaxed);
    let (start, end) = ring.read_and_clear(at);
    let kind = usize::from(kind);
    if kind >= CALL_STAMP_KINDS {
        return;
    }
    match pair_ticks(start, end) {
        Some(ticks) => {
            TICKS[kind].fetch_add(ticks, Relaxed);
            READ[kind].fetch_add(1, Relaxed);
            // (Only while the stage times are shown; off, this is the one look at a flag.)
            if super::stage_times::on()
                && let Some(group) = shown_group(kind)
                && ring.ticks_per_ms > 0.0
            {
                SHOWN_TICKS[group].fetch_add(ticks, Relaxed);
            }
            // A keyed pair is added by its key too (one short lock; only the
            // walking dispatches carry keys).
            if key != 0 {
                let mut by_key = BY_KEY.lock().unwrap_or_else(|e| e.into_inner());
                add_keyed(by_key.get_or_insert_with(HashMap::new), key, ticks, threads);
            }
        }
        None => {
            LOST.fetch_add(1, Relaxed);
        }
    }
}

/// `VICTORY_BVH_STATS=1` with `VICTORY_RT_NATIVE=1` (off; read once), or the
/// hardware's structures on (`VICTORY_RT_HW`, `crate::rt::on`), for the
/// stamps this crate records itself ([`stamp_here_keyed`]). The interposer in
/// victory-hle reads the same for its own stamps and for the line that takes
/// the sums; this crate cannot ask it, and without the title's ray tracing
/// nobody would read what is stamped here. The hardware's half is asked each
/// time, not kept: it is known only once the device is made.
pub(crate) fn on() -> bool {
    static STATS: OnceLock<bool> = OnceLock::new();
    *STATS.get_or_init(|| {
        ["VICTORY_BVH_STATS", "VICTORY_RT_NATIVE"]
            .iter()
            .all(|name| std::env::var_os(name).is_some_and(|v| v == "1"))
    }) || crate::rt::on()
}

/// Takes the next pair for a call of `kind` keyed `key` (0: none), recorded
/// in this frame, with its dispatch's `threads` ([`direct_threads`]; 0:
/// none known). None if the timestamps cannot be had (no such kind, no heap).
fn pair_for(kind: usize, key: u64, threads: u64) -> Option<usize> {
    if kind >= CALL_STAMP_KINDS {
        return None;
    }
    let ring = ring()?;
    let at = NEXT.fetch_add(1, Relaxed) % PAIRS;
    // (The pair's last user is long done, or its numbers are lost.)
    take(ring, at);
    FRAME_AT[at].store(crate::frame::current(), Relaxed);
    KEY_AT[at].store(key, Relaxed);
    THREADS_AT[at].store(threads, Relaxed);
    // (Release: whoever sees the kind sees this frame, key and threads, not the pair's last ones.)
    KIND_AT[at].store(kind as u8, Release);
    Some(at)
}

/// The first stamp of pair `at`, at this place of `host`'s calls.
fn first_stamp(host: &HostList, at: usize) {
    // (The heap is read here, so a closure that calls this carries only the pair.)
    if let Some(ring) = RING.get().and_then(Option::as_ref) {
        ring.begin(host, at);
    }
}

/// The second stamp of pair `at`, and the pair resolved into the read-back
/// memory: 16 bytes, card to PC memory, when `host` runs.
fn second_stamp(host: &HostList, at: usize) {
    if let Some(ring) = RING.get().and_then(Option::as_ref) {
        ring.end(host, at);
    }
}

/// Records the first stamp of a call of `kind` into the host list that
/// records title list `list`, at this place of its calls. None if the
/// timestamps cannot be had (no list, no kind, no heap); the call is then
/// not measured. Called on the title's recording thread.
pub fn call_stamp_begin(list: *const c_void, kind: usize) -> Option<CallStamp> {
    if list.is_null() {
        return None;
    }
    let at = pair_for(kind, 0, 0)?;
    let asked = crate::list::external(
        list.cast(),
        Box::new(move |host| {
            first_stamp(host, at);
            // (Nothing of the title's state changed: no replay.)
            false
        }),
    );
    if !asked {
        KIND_AT[at].store(NONE, Relaxed);
        return None;
    }
    Some(CallStamp(at))
}

/// Records the second stamp of the call that `stamp` began, and resolves the
/// pair into the read-back memory. Same list, called right after the call.
pub fn call_stamp_end(list: *const c_void, stamp: CallStamp) {
    let at = stamp.0;
    if list.is_null() || at >= PAIRS {
        return;
    }
    crate::list::external(
        list.cast(),
        Box::new(move |host| {
            second_stamp(host, at);
            false
        }),
    );
}

/// [`call_stamp_begin`] for a caller that is recording into the host list
/// itself (a dispatch in `crate::draw`): the first stamp of a call of `kind`
/// goes into `list` here, before what the caller records next. None if the
/// timestamps cannot be had; the call is then not measured. On whichever
/// thread records the host list (the title's, or with `VICTORY_THIN=1` one
/// that translates its calls), so the order with the list's other calls is
/// the caller's own. The call is also added up by `key` (a walking dispatch
/// by its program's key; 0: by kind alone).
pub(crate) fn stamp_here_keyed(list: &HostList, kind: usize, key: u64) -> Option<CallStamp> {
    stamp_here_threads(list, kind, key, 0)
}

/// [`stamp_here_keyed`] for a dispatch whose threads are known
/// ([`direct_threads`]; 0 for an indirect one): they are added up by its key
/// beside the card's time.
pub(crate) fn stamp_here_threads(
    list: &HostList,
    kind: usize,
    key: u64,
    threads: u64,
) -> Option<CallStamp> {
    let at = pair_for(kind, key, threads)?;
    first_stamp(list, at);
    Some(CallStamp(at))
}

/// [`call_stamp_end`] for the same caller: the second stamp of the call that
/// `stamp` began, right after what was recorded into `list` for it.
pub(crate) fn stamp_done(list: &HostList, stamp: CallStamp) {
    second_stamp(list, stamp.0);
}

/// Reads every pair recorded at least [`AGE`] frames ago into the sums ([`take`]).
fn take_old(ring: &Ring) {
    let now = crate::frame::current();
    for at in 0..PAIRS {
        if KIND_AT[at].load(Acquire) != NONE && old_enough(FRAME_AT[at].load(Relaxed), now) {
            take(ring, at);
        }
    }
}

/// The pairs old enough are read now, into the same sums the builder's line takes, so that
/// the stage times (`super::stage_times`, twice a second on the thread that presents) are
/// not left waiting for a pair to be used again or for that line. What the line says over
/// its ten seconds is the same pairs. Nothing without a heap.
pub(crate) fn read_old() {
    if let Some(ring) = RING.get().and_then(Option::as_ref) {
        take_old(ring);
    }
}

/// What the pairs recorded at least [`AGE`] frames ago add up to since the
/// last call (milliseconds of card time and pairs read, by kind). Zeros
/// without a heap.
pub fn call_stamps_taken() -> CallStampSums {
    let mut sums = CallStampSums::default();
    let Some(ring) = RING.get().and_then(Option::as_ref) else {
        return sums;
    };
    take_old(ring);
    for k in 0..CALL_STAMP_KINDS {
        sums.ms[k] = TICKS[k].swap(0, Relaxed) as f64 / ring.ticks_per_ms;
        sums.read[k] = READ[k].swap(0, Relaxed);
    }
    sums.lost = LOST.swap(0, Relaxed);
    // The keys' sums are swapped out whole (one lock), then sorted here.
    let by_key = BY_KEY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
        .unwrap_or_default();
    sums.by_key = keyed_said(by_key, ring.ticks_per_ms);
    sums
}

/// The keys' sums as the line takes them: in milliseconds, the most first
/// (the lower key first among equals, so the order does not depend on the
/// map's). A clock of no frequency gives no milliseconds.
fn keyed_said(by_key: HashMap<u64, KeySums>, ticks_per_ms: f64) -> Vec<CallStampKey> {
    let ticks_per_ms = if ticks_per_ms > 0.0 {
        ticks_per_ms
    } else {
        f64::INFINITY
    };
    let mut said: Vec<CallStampKey> = by_key
        .into_iter()
        .map(|(key, s)| CallStampKey {
            key,
            ms: s.ticks as f64 / ticks_per_ms,
            read: s.read,
            direct: s.direct,
            threads: s.threads,
            least: s.least,
            most: s.most,
        })
        .collect();
    said.sort_by(|a, b| b.ms.total_cmp(&a.ms).then(a.key.cmp(&b.key)));
    said
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::{
        AGE, CALL_STAMP_HW_BOTTOM, CALL_STAMP_KINDS, CALL_STAMP_TRACE, DIRECT, KEYS_MOST, KeySums,
        add_keyed, direct_threads, keyed_said, old_enough, on, pair_for, pair_ticks,
    };

    /// Without the switches nothing of ours is stamped, and a kind there is
    /// no sum for takes no pair (asked before the heap is, so no host is
    /// needed to say so); tracing comes before our own builds' kinds.
    #[test]
    fn nothing_is_stamped_without_the_switch_or_for_no_kind() {
        // (The test process has neither VICTORY_BVH_STATS nor VICTORY_RT_NATIVE,
        // and no device noted a tier.)
        assert!(!on());
        assert!(pair_for(CALL_STAMP_KINDS, 0, 0).is_none());
        assert!(pair_for(usize::MAX, 7, 0).is_none());
        assert!(CALL_STAMP_TRACE < CALL_STAMP_HW_BOTTOM);
    }

    /// A pair counts only when the card wrote both stamps, in order.
    #[test]
    fn a_pair_counts_only_when_the_card_wrote_it() {
        assert_eq!(pair_ticks(0, 5), None);
        assert_eq!(pair_ticks(100, 90), None);
        assert_eq!(pair_ticks(100, 150), Some(50));
        assert_eq!(pair_ticks(100, 100), Some(0));
        assert!(!old_enough(10, 10 + AGE - 1));
        assert!(old_enough(10, 10 + AGE));
        assert!(!old_enough(u64::MAX, 5));
    }

    /// Keyed pairs add up by key; once the most keys are kept, a new key's
    /// pairs go under key 0 and a kept key still adds to its own.
    #[test]
    fn keyed_pairs_add_up_by_key_and_overflow_to_none() {
        let mut map = HashMap::new();
        let sums = |ticks, read| KeySums {
            ticks,
            read,
            ..KeySums::default()
        };
        add_keyed(&mut map, 0xabc, 10, 0);
        add_keyed(&mut map, 0xabc, 5, 0);
        add_keyed(&mut map, 0xdef, u64::MAX, 0);
        add_keyed(&mut map, 0xdef, 1, 0);
        assert_eq!(map[&0xabc], sums(15, 2));
        assert_eq!(map[&0xdef], sums(u64::MAX, 2));
        // Two keys are kept already: the last two of these go under 0.
        for key in 1..=KEYS_MOST as u64 {
            add_keyed(&mut map, 0x1000 + key, 1, 0);
        }
        assert_eq!(map.len(), KEYS_MOST + 1);
        assert_eq!(map[&0], sums(2, 2));
        add_keyed(&mut map, 0xabc, 1, 0);
        assert_eq!(map[&0xabc], sums(16, 3));
        add_keyed(&mut map, 0x9999_9999, 4, 0);
        assert_eq!(map[&0], sums(6, 3));
        assert_eq!(map.len(), KEYS_MOST + 1);
    }

    /// A direct dispatch's threads are its groups times the program's group
    /// size, marked direct; without the size, or indirect, none are known.
    /// A key adds them up with the fewest and most of one, and the line
    /// takes the keys in card milliseconds, the most first.
    #[test]
    fn a_keys_direct_dispatches_add_up_their_threads() {
        assert_eq!(
            direct_threads([120, 68, 1], Some([8, 8, 1])),
            DIRECT | (120 * 68 * 64)
        );
        assert_eq!(direct_threads([0, 4, 4], Some([64, 1, 1])), DIRECT);
        assert_eq!(direct_threads([7, 1, 1], None), 0);
        // (Saturating, and the direct bit is never taken for a count.)
        assert_eq!(direct_threads([u32::MAX; 3], Some([u32::MAX; 3])), u64::MAX);
        let mut map = HashMap::new();
        add_keyed(
            &mut map,
            0xa,
            30,
            direct_threads([10, 1, 1], Some([64, 1, 1])),
        );
        add_keyed(
            &mut map,
            0xa,
            10,
            direct_threads([30, 1, 1], Some([64, 1, 1])),
        );
        add_keyed(&mut map, 0xa, 20, 0);
        assert_eq!(
            map[&0xa],
            KeySums {
                ticks: 60,
                read: 3,
                direct: 2,
                threads: 2560,
                least: 640,
                most: 1920
            }
        );
        add_keyed(&mut map, 0xb, 90, 0);
        add_keyed(
            &mut map,
            0xc,
            60,
            direct_threads([1, 1, 1], Some([32, 1, 1])),
        );
        let said = keyed_said(map, 10.0);
        let keys: Vec<u64> = said.iter().map(|k| k.key).collect();
        assert_eq!(keys, [0xb, 0xa, 0xc]);
        assert_eq!(
            (
                said[1].ms,
                said[1].read,
                said[1].direct,
                said[1].threads,
                said[1].least,
                said[1].most
            ),
            (6.0, 3, 2, 2560, 640, 1920)
        );
        assert_eq!((said[0].direct, said[0].least, said[0].most), (0, 0, 0));
        assert_eq!(
            (said[2].direct, said[2].threads, said[2].least, said[2].most),
            (1, 32, 32, 32)
        );
        // No frequency (a heap that said none): no milliseconds, not infinities.
        let mut one = HashMap::new();
        add_keyed(&mut one, 1, 5, 0);
        assert_eq!(keyed_said(one, 0.0)[0].ms, 0.0);
    }
}
