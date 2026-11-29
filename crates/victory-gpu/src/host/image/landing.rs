//! The landing: the gather's plan and recording, and, on the relay thread,
//! the fetch of the pairs and their write into title memory under the gate
//! (frame-build P7).
//!
//! Where the bytes are. LIVE (what shaders read and write) and GATHERED (LIVE
//! as it was when we last looked for shader writes) are buffers in the card's
//! memory, one pair per imaged copy. The gather is a compute pass in a list of
//! ours behind the submission's lists: every dword where LIVE is not GATHERED
//! goes to a stream buffer in the card's memory as an (offset, value) pair,
//! and GATHERED takes the value, so a dword is emitted once per shader change.
//! The counts of pairs go to a read-back buffer in the same list. Then, on the
//! relay thread, when the submission's fence is reached: the counts are read,
//! the pairs are copied by the image's copy queue from the stream into
//! read-back memory (the one bus crossing back, 8 bytes a pair), and written
//! from there into title memory, one store a dword ([`crate::land::words`]),
//! under the gate. There is no buffer in between: the title's CPU reads what
//! the relay wrote.
//!
//! Threads: `plan_gather` and `record_gather` run on the submitting thread
//! (under the submission lock) or on the sender that takes the submission;
//! `land` and `give_back` run on the relay thread (the tests call them from
//! their own).
//!
//! Counters are those of [`super::stat`]; the periodic line of the image
//! (frame-build P8) prints them.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

use super::pool::Pool;
use super::{GATE, STATS, Stream, Stretch, passes, queue, stat};
use crate::host::{Declared, Host, Prelude, QUEUE_ORDER, before_send, fail, name, send_thread};
use crate::shadow::Shadow;

/// Title memory is cut into parts on lines of this many bytes: a part never
/// crosses one, so a part is at most 1,024 dwords (what one group of the gather
/// pass takes).
const LINE: usize = 4096;

/// A copy's stretch of a stream holds at most this many pairs (8 MiB).
const PAIRS_MOST: u32 = 1 << 20;

/// Second gathers a copy may take at one landing before it is given up (said
/// once). Each stores at least what its stretch holds, so a copy of 64 MiB of
/// dwords is done in about sixteen rounds.
const ROUNDS_MOST: u32 = 64;

/// The tables of parts (upload memory, mapped): 64 MiB kept at most.
static TABLES: Pool<(ID3D12Resource, usize)> = Pool::new(64 << 20);
/// The streams the gathers store pairs into (card memory): 128 MiB kept at
/// most.
static STREAMS: Pool<ID3D12Resource> = Pool::new(128 << 20);
/// The counts of pairs, a dword a copy (card memory).
static COUNTS: Pool<ID3D12Resource> = Pool::new(8 << 20);
/// The read-back memory the counts are copied to, mapped.
static BACKS: Pool<(ID3D12Resource, usize)> = Pool::new(8 << 20);

/// Pairs each copy gave at its last landing, by the copy's number: the next
/// stretch is sized from it ([`capacity`]). Locked for a lookup or an insert.
static LAST: Mutex<Option<HashMap<u64, u32>>> = Mutex::new(None);

/// Fetches done on the copy queue so far: the value the next one signals
/// `CopyQueue::fetched` with.
static FETCHES: AtomicU64 = AtomicU64::new(0);

fn add(index: usize, n: u64) {
    STATS[index].fetch_add(n, Ordering::Relaxed);
}

/// One copy of a gather: where its parts are in the table, its stretch of the
/// stream, its slot in the counts, and the buffers the pass reads and writes.
struct Copy {
    /// The host copy whose title memory the pairs go to. `Some` for every
    /// copy [`plan_gather`] makes; the device test of this file stands in
    /// plain buffers for the copy and lands into memory of its own, with none.
    shadow: Option<Arc<Shadow>>,
    /// The copy's LIVE buffer (`Shadow::buffer`), read by the pass.
    live: ID3D12Resource,
    /// The copy's GATHERED twin, read and written by the pass.
    gathered: ID3D12Resource,
    /// The title address the copy starts at: pair offsets are relative to it.
    start: usize,
    /// The copy's number (`Shadow::id`), the key of [`LAST`].
    id: u64,
    /// Index of the copy's first part in the table.
    first: u32,
    /// Parts of the copy.
    parts: u32,
    /// Bytes into the stream where the copy's stretch begins.
    base: u32,
    /// Pairs the stretch holds.
    capacity: u32,
    /// Dwords the parts cover: no gather gives more pairs than this.
    dwords: u32,
    /// Index of the copy's dword in the counts.
    slot: u32,
}

/// What one submission's gather needs and leaves: the parts, the stream, the
/// counts and where they are read back. Made by [`plan_gather`] on the
/// submitting thread, recorded by [`record_gather`], landed by [`land`] on the
/// relay thread and given back by [`give_back`].
pub(in crate::host) struct Gathered {
    /// Upload memory, mapped: the parts (8 bytes each: offset in the copy,
    /// dwords), then zeros, a dword a copy, that zero the counts. The
    /// size class is first.
    table: (u64, ID3D12Resource, usize),
    /// Card memory: the copies' stretches. Moves into a [`Stream`] at the
    /// landing when it holds pairs.
    stream: Option<(u64, ID3D12Resource)>,
    /// Card memory: one dword a copy, the number of dwords that differed.
    counts: (u64, ID3D12Resource),
    /// Read-back memory, mapped: the counts, copied there by the gather's list.
    back: (u64, ID3D12Resource, usize),
    copies: Vec<Copy>,
}

impl Gathered {
    /// Byte offset in `table` of the zeros the counts are cleared from.
    fn zeros_at(&self) -> u64 {
        self.copies
            .last()
            .map_or(0, |c| (u64::from(c.first) + u64::from(c.parts)) * 8)
    }
}

/// A copy to gather, before the buffers are chosen: what [`plan_gather`] reads
/// off an imaged copy and the device test makes of plain buffers.
struct Wanted {
    shadow: Option<Arc<Shadow>>,
    live: ID3D12Resource,
    gathered: ID3D12Resource,
    start: usize,
    id: u64,
    parts: Vec<[u32; 2]>,
}

/// The parts of a copy: `ranges` are title addresses (start, end) of what
/// shaders may write; the copy is `[start, start + len)`. Each range is
/// widened to 4 KiB lines of title memory, clipped to the copy, the ranges
/// that overlap or touch are joined, and the result is cut at the lines: a part
/// is (offset in the copy, dwords) and at most 1,024 dwords. A copy not on
/// 4 bytes gets none (an imaged copy always is), nor do offsets past 4 GiB.
fn plan_parts(start: usize, len: usize, ranges: &[(usize, usize)]) -> Vec<[u32; 2]> {
    if start % 4 != 0 || len < 4 {
        return Vec::new();
    }
    // The copy's whole dwords.
    let Some(end) = start.checked_add(len / 4 * 4) else {
        return Vec::new();
    };
    // Widened and clipped.
    let mut spans: Vec<(usize, usize)> = ranges
        .iter()
        .filter(|r| r.0 < r.1)
        .filter_map(|&(a, b)| {
            let (a, b) = (a / LINE * LINE, b.checked_next_multiple_of(LINE)?);
            let (a, b) = (a.max(start), b.min(end));
            (a < b).then_some((a, b))
        })
        .collect();
    spans.sort_unstable();
    // Joined where they overlap or touch: two parts never overlap, because
    // two groups storing one dword of GATHERED at once would race.
    let mut joined: Vec<(usize, usize)> = Vec::with_capacity(spans.len());
    for (a, b) in spans {
        match joined.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => joined.push((a, b)),
        }
    }
    // Cut at the lines.
    let mut parts = Vec::new();
    for (a, b) in joined {
        let mut at = a;
        while at < b {
            let to = ((at / LINE + 1) * LINE).min(b);
            let Ok(offset) = u32::try_from(at - start) else {
                return parts;
            };
            parts.push([offset, ((to - at) / 4) as u32]);
            at = to;
        }
    }
    parts
}

/// Pairs a copy's stretch of the stream holds, from the dwords its parts cover
/// and the pairs it gave at its last landing: an eighth of the dwords and at
/// least 4,096, or twice what it gave last, never more than the dwords nor
/// 2^20.
fn capacity(dwords: u32, last: u32) -> u32 {
    let wanted = (dwords / 8).max(4096).max(last.saturating_mul(2));
    dwords.min(wanted).min(PAIRS_MOST)
}

/// Maps a read-back or upload buffer for its whole life: its address, `None`
/// (said) if the mapping fails.
fn map(buffer: &ID3D12Resource, bytes: u64, reading: bool) -> Option<usize> {
    let range = D3D12_RANGE {
        Begin: 0,
        End: if reading { bytes as usize } else { 0 },
    };
    let mut data = std::ptr::null_mut();
    // SAFETY: a live buffer of the host's, mapped for CPU access.
    unsafe { buffer.Map(0, Some(&range), Some(&mut data)) }
        .inspect_err(|e| tracing::warn!(error = %e, "no mapping for the image's gather"))
        .ok()?;
    (!data.is_null()).then_some(data as usize)
}

/// Plans the gather of a submission: for every declared copy that has twins
/// (an imaged copy a shader write that comes back was declared for), its parts
/// over the declared ranges, a stretch of the stream and a slot in the counts.
/// The table, the stream, the counts and their read-back memory come from
/// pools. `None` when no copy is left, or a buffer cannot be made (said):
/// those copies' shader writes stay on the card and the next gather finds them.
///
/// Submitting thread, under the submission lock. Bytes: the parts go into
/// upload memory (8 bytes a part), nothing of the copy's own is touched.
pub(in crate::host) fn plan_gather(host: &Host, declared: &[Declared]) -> Option<Gathered> {
    // The ranges of one copy are joined if the copy is named twice.
    let mut by_copy: Vec<(&Arc<Shadow>, Vec<(usize, usize)>)> = Vec::new();
    for (shadow, ranges) in declared {
        match by_copy.iter_mut().find(|(s, _)| Arc::ptr_eq(s, shadow)) {
            Some((_, all)) => all.extend_from_slice(ranges),
            None => by_copy.push((shadow, ranges.clone())),
        }
    }
    let mut wanted = Vec::with_capacity(by_copy.len());
    for (shadow, ranges) in by_copy {
        let Some((_, gathered)) = shadow.image_twins() else {
            continue;
        };
        let (start, len) = shadow.span();
        let (Ok(start), Ok(len)) = (usize::try_from(start), usize::try_from(len)) else {
            continue;
        };
        let parts = plan_parts(start, len, &ranges);
        if parts.is_empty() {
            continue;
        }
        wanted.push(Wanted {
            shadow: Some(shadow.clone()),
            live: shadow.buffer.clone(),
            gathered: gathered.clone(),
            start,
            id: shadow.id(),
            parts,
        });
    }
    assemble(host, wanted, &capacity)
}

/// The buffers of a gather over `wanted`, with each copy's stretch sized by
/// `capacity_of(dwords, last)`.
fn assemble(
    host: &Host,
    wanted: Vec<Wanted>,
    capacity_of: &dyn Fn(u32, u32) -> u32,
) -> Option<Gathered> {
    if wanted.is_empty() {
        return None;
    }
    passes::get()?;
    // The copies, and the parts of all of them one after the other.
    let mut copies: Vec<Copy> = Vec::with_capacity(wanted.len());
    let mut parts: Vec<[u32; 2]> = Vec::new();
    let mut stream_bytes = 0u64;
    {
        let last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        for w in wanted {
            let dwords: u64 = w.parts.iter().map(|p| u64::from(p[1])).sum();
            let (Ok(dwords), Ok(first), Ok(n)) = (
                u32::try_from(dwords),
                u32::try_from(parts.len()),
                u32::try_from(w.parts.len()),
            ) else {
                tracing::warn!("a copy of the image is too big to gather: skipped");
                continue;
            };
            let before = last
                .as_ref()
                .and_then(|m| m.get(&w.id))
                .copied()
                .unwrap_or(0);
            let capacity = capacity_of(dwords, before).min(dwords).min(PAIRS_MOST);
            // The stretch's place in the stream, in bytes: the pass takes a u32.
            let Ok(base) = u32::try_from(stream_bytes) else {
                tracing::warn!(
                    "the streams of a gather of the image are over 4 GiB: a copy was left for the next"
                );
                continue;
            };
            let Ok(slot) = u32::try_from(copies.len()) else {
                break;
            };
            if capacity == 0 || u64::from(capacity) * 8 + stream_bytes > u64::from(u32::MAX) {
                continue;
            }
            stream_bytes += u64::from(capacity) * 8;
            parts.extend_from_slice(&w.parts);
            copies.push(Copy {
                shadow: w.shadow,
                live: w.live,
                gathered: w.gathered,
                start: w.start,
                id: w.id,
                first,
                parts: n,
                base,
                capacity,
                dwords,
                slot,
            });
        }
    }
    if copies.is_empty() {
        return None;
    }
    let counts_bytes = copies.len() as u64 * 4;
    let table_bytes = parts.len() as u64 * 8 + counts_bytes;
    // Each buffer from its pool; a failure gives back what was taken.
    let (table_class, (table, table_data)) = TABLES.take(table_bytes, |class| {
        let made = host.upload_buffer(class)?;
        name(&made.0, || "victory: the image's parts".into());
        Some((made.0, made.1 as usize))
    })?;
    let stream = STREAMS.take(stream_bytes, |class| {
        let made = host.uav_buffer(class)?;
        name(&made, || "victory: the image's stream".into());
        add(stat::STREAM_BYTES, class);
        Some(made)
    });
    let counts = COUNTS.take(counts_bytes, |class| {
        let made = host.uav_buffer(class)?;
        name(&made, || "victory: the image's counts".into());
        Some(made)
    });
    let back = BACKS.take(counts_bytes, |class| {
        let made = host.read_back_buffer(class)?;
        let data = map(&made, class, true)?;
        Some((made, data))
    });
    let (stream, counts, back) = match (stream, counts, back) {
        (Some(stream), Some(counts), Some(back)) => (stream, counts, back),
        (stream, counts, back) => {
            tracing::warn!("no buffers for a gather of the image: its copies wait for the next");
            // Every buffer that was made goes back to its pool, by its class.
            TABLES.give(table_class, (table, table_data));
            if let Some((class, buffer)) = stream {
                STREAMS.give(class, buffer);
            }
            if let Some((class, buffer)) = counts {
                COUNTS.give(class, buffer);
            }
            if let Some((class, made)) = back {
                BACKS.give(class, made);
            }
            return None;
        }
    };
    // The parts, then zeros for the counts.
    // SAFETY: the mapping of upload memory is `table_class` bytes, at least
    // `table_bytes`; the writes stay inside the parts and the zeros after them.
    unsafe {
        let at = table_data as *mut u8;
        std::ptr::copy_nonoverlapping(parts.as_ptr().cast::<u8>(), at, parts.len() * 8);
        std::ptr::write_bytes(at.add(parts.len() * 8), 0, counts_bytes as usize);
        // The read-back counts come from a pool and hold what their last use
        // left: zero them, so a gather that is never recorded lands no pair.
        // SAFETY: the mapping is `back.0` bytes, at least `counts_bytes`.
        std::ptr::write_bytes(back.1.1 as *mut u8, 0, counts_bytes as usize);
    }
    Some(Gathered {
        table: (table_class, table, table_data),
        stream: Some(stream),
        counts,
        back: (back.0, back.1.0, back.1.1),
        copies,
    })
}

/// Records the gather into `list` (open, the last of the submission's lists,
/// of the DIRECT type): a UAV barrier for what the submission's shaders wrote;
/// the counts zeroed from the table; per copy, its parts (cut at 65,535
/// groups a dispatch); the counts copied to read-back memory.
///
/// LIVE is bound as a root SRV with no transition of its own, as the compare
/// list of `Host::card_record` binds `shadow.buffer`: the title's lists ran in
/// the same call. GATHERED, the stream and the counts are first used here, and
/// each change of use of them is one explicit transition ([`passes::States`]);
/// the call's end returns them to the common state, which is how the copy
/// queue may read the stream afterwards.
///
/// Where the bytes are: LIVE and GATHERED to the stream and the counts, all on
/// the card; the counts to read-back memory (4 bytes a copy), the only hop.
///
/// # Safety
/// `list` is open; `gathered` is the plan the list runs with, kept alive by
/// the caller until the submission it runs behind has landed.
pub(in crate::host) unsafe fn record_gather(list: &ID3D12GraphicsCommandList, gathered: &Gathered) {
    let Some(p) = passes::get() else {
        tracing::warn!("a gather of the image was not recorded: no passes");
        return;
    };
    let Some((_, stream)) = &gathered.stream else {
        tracing::warn!("a gather of the image was not recorded: its stream is gone");
        return;
    };
    if gathered.copies.is_empty() {
        return;
    }
    let counts_bytes = gathered.copies.len() as u64 * 4;
    let mut states = passes::States::new();
    // SAFETY: the caller's; every buffer named is held by `gathered` or by the
    // copies in it.
    unsafe {
        // What the submission's shaders wrote, first.
        crate::barstat::rb(list, &[passes::uav_barrier()]);
        // The counts to zero: a copy from the zeros after the parts.
        states.want(&gathered.counts.1, D3D12_RESOURCE_STATE_COPY_DEST);
        states.flush(list);
        list.CopyBufferRegion(
            &gathered.counts.1,
            0,
            &gathered.table.1,
            gathered.zeros_at(),
            counts_bytes,
        );
        states.want(&gathered.counts.1, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        states.want(stream, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        for copy in &gathered.copies {
            states.want(&copy.gathered, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        }
        states.flush(list);
        let table_gpu = gathered.table.1.GetGPUVirtualAddress();
        let stream_gpu = stream.GetGPUVirtualAddress();
        let counts_gpu = gathered.counts.1.GetGPUVirtualAddress();
        for copy in &gathered.copies {
            record_copy(p, list, table_gpu, stream_gpu, counts_gpu, copy);
        }
        // The counts go to read-back memory behind the last dispatch.
        states.want(&gathered.counts.1, D3D12_RESOURCE_STATE_COPY_SOURCE);
        states.flush(list);
        list.CopyBufferRegion(&gathered.back.1, 0, &gathered.counts.1, 0, counts_bytes);
    }
}

/// The dispatches of one copy's parts, cut at 65,535 groups. The count slot,
/// the stretch and its capacity are the same for all of them: the count is an
/// atomic add, so dispatches that overlap in time still give each pair its own
/// slot.
///
/// # Safety
/// `list` is open; the addresses are those of live buffers (the table, the
/// stream, the counts, the copy's own).
unsafe fn record_copy(
    p: &passes::Passes,
    list: &ID3D12GraphicsCommandList,
    table_gpu: u64,
    stream_gpu: u64,
    counts_gpu: u64,
    copy: &Copy,
) {
    let mut done = 0u32;
    while done < copy.parts {
        let groups = (copy.parts - done).min(passes::GROUPS_MOST);
        // SAFETY: the caller's.
        unsafe {
            passes::record_gather(
                p,
                list,
                table_gpu,
                copy.first + done,
                groups,
                copy.live.GetGPUVirtualAddress(),
                copy.gathered.GetGPUVirtualAddress(),
                stream_gpu,
                copy.base,
                copy.capacity,
                counts_gpu,
                copy.slot * 4,
            );
        }
        add(stat::GATHERS, 1);
        done += groups;
    }
}

/// The landing's own objects, made at the first landing: a COPY list for the
/// fetch, a DIRECT list for second gathers, a fence for the drawing queue and
/// the read-back memory for the pairs (grown by doubling). Used by the relay
/// thread alone, under [`RIG`].
struct Rig {
    fetch: Prelude,
    again: Prelude,
    fence: ID3D12Fence,
    fenced: u64,
    /// Size class, buffer and mapping of the pairs' read-back memory.
    pairs: Option<(u64, ID3D12Resource, usize)>,
}

static RIG: Mutex<Option<Rig>> = Mutex::new(None);

impl Rig {
    fn make(host: &Host) -> Option<Rig> {
        let fetch = queue::copy_list(&host.device)?;
        let again = host.make_prelude()?;
        // SAFETY: plain object creation on a live device.
        let fence: ID3D12Fence = unsafe { host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }
            .inspect_err(|e| tracing::warn!(error = %e, "no fence for the image's second gathers"))
            .ok()?;
        name(&fence, || "victory: the image's second gathers".into());
        Some(Rig {
            fetch,
            again,
            fence,
            fenced: 0,
            pairs: None,
        })
    }
}

/// One copy's pairs of a stream, as the landing writes them.
struct Job {
    shadow: Option<Arc<Shadow>>,
    start: usize,
    /// Bytes into the stream.
    base: u32,
    pairs: u32,
    /// Bytes into the pairs' read-back memory, set before the fetch.
    at: usize,
}

/// A stream with pairs in it, on its way to the gate.
struct Seg {
    buffer: ID3D12Resource,
    class: u64,
    jobs: Vec<Job>,
}

/// A second gather of one copy, for the `remaining` pairs its stretch had no
/// room for at the first: the copy's parts again, into a stream of their own,
/// on the drawing queue, waited for here. Repeats while a count does not fit.
/// Returns the streams that hold pairs, with each copy's pairs in them.
///
/// Relay thread. The title's threads may be submitting meanwhile: the list
/// goes on the queue under [`QUEUE_ORDER`], as the relay's fetch on the host
/// queue does, behind everything handed to the send thread so far.
fn regather(host: &Host, rig: &mut Rig, g: &Gathered, copy: &Copy, mut remaining: u32) -> Vec<Seg> {
    let mut segs = Vec::new();
    let Some(p) = passes::get() else {
        return segs;
    };
    let counts_at = u64::from(copy.slot) * 4;
    for round in 0..ROUNDS_MOST {
        let room = remaining.clamp(1, copy.dwords.max(1)).min(PAIRS_MOST);
        let Some((class, stream)) = STREAMS.take(u64::from(room) * 8, |class| {
            let made = host.uav_buffer(class)?;
            name(&made, || "victory: the image's stream".into());
            add(stat::STREAM_BYTES, class);
            Some(made)
        }) else {
            tracing::warn!(
                copy = copy.id,
                remaining,
                "no stream for a second gather of the image: the rest waits for the next landing"
            );
            break;
        };
        rig.fenced += 1;
        let number = rig.fenced;
        let (allocator, list) = &rig.again;
        // SAFETY: the list's last run was waited for by this thread; the
        // buffers are held by `g` and the copy until the wait below returns.
        let ran = unsafe {
            (|| -> windows::core::Result<()> {
                allocator.Reset()?;
                list.Reset(allocator, None)?;
                let mut states = passes::States::new();
                states.want(&g.counts.1, D3D12_RESOURCE_STATE_COPY_DEST);
                states.flush(list);
                list.CopyBufferRegion(
                    &g.counts.1,
                    counts_at,
                    &g.table.1,
                    g.zeros_at() + counts_at,
                    4,
                );
                states.want(&g.counts.1, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
                states.want(&stream, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
                states.want(&copy.gathered, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
                states.flush(list);
                let again = Copy {
                    shadow: None,
                    live: copy.live.clone(),
                    gathered: copy.gathered.clone(),
                    start: copy.start,
                    id: copy.id,
                    first: copy.first,
                    parts: copy.parts,
                    base: 0,
                    capacity: room,
                    dwords: copy.dwords,
                    slot: copy.slot,
                };
                record_copy(
                    p,
                    list,
                    g.table.1.GetGPUVirtualAddress(),
                    stream.GetGPUVirtualAddress(),
                    g.counts.1.GetGPUVirtualAddress(),
                    &again,
                );
                states.want(&g.counts.1, D3D12_RESOURCE_STATE_COPY_SOURCE);
                states.flush(list);
                list.CopyBufferRegion(&g.back.1, counts_at, &g.counts.1, counts_at, 4);
                list.Close()?;
                let lists = [Some(list.cast::<ID3D12CommandList>()?)];
                // Behind every send so far, ahead of every later one.
                send_thread::wait_idle();
                {
                    let _order = QUEUE_ORDER.lock().unwrap_or_else(|e| e.into_inner());
                    before_send(&host.queue);
                    host.queue.ExecuteCommandLists(&lists);
                }
                host.card_sent();
                host.queue.Signal(&rig.fence, number)?;
                queue::wait(&rig.fence, number);
                Ok(())
            })()
        };
        if let Err(e) = ran {
            fail(format_args!(
                "a second gather of what shaders wrote to the card's memory failed ({e})"
            ));
        }
        add(stat::OVERFLOWS, 1);
        // SAFETY: the gather ran (the fence is reached); the mapping holds a
        // dword a copy.
        let count = unsafe { ((g.back.2 + counts_at as usize) as *const u32).read_unaligned() };
        let kept = count.min(room);
        if kept > 0 {
            add(stat::PAIRS, u64::from(kept));
            segs.push(Seg {
                buffer: stream,
                class,
                jobs: vec![Job {
                    shadow: copy.shadow.clone(),
                    start: copy.start,
                    base: 0,
                    pairs: kept,
                    at: 0,
                }],
            });
        } else {
            STREAMS.give(class, stream);
        }
        if count <= room {
            return segs;
        }
        remaining = count - room;
        if round + 1 == ROUNDS_MOST {
            tracing::warn!(
                copy = copy.id,
                remaining,
                "a copy of the image still has pairs after {ROUNDS_MOST} second gathers: the rest waits for the next landing"
            );
        }
    }
    segs
}

/// Lands the gathers of the flights `relay_land` is landing, in the line's
/// order, all at once: sections 4.8, steps 1 to 4 of the design.
///
/// 1. The counts of every flight are read (their fences are reached, so the
///    gathers ran).
/// 2. A copy whose count is over its stretch gets a second gather
///    ([`regather`]) before anything is fetched.
/// 3. One COPY list on the image's copy queue copies every stretch with pairs
///    from its stream into read-back memory; the relay waits for it.
/// 4. Under the gate, the pairs are stored into title memory, the copies
///    spread over the landing's threads, and the streams are pushed on the
///    gate's list in flight order.
///
/// The second gathers run after every first stream of the landing is built, and
/// their pairs are stored last: they hold the newest values. One copy's pairs
/// are stored by one thread, in that order.
///
/// A known limit (spec 4.8 step 2): a second gather runs behind every flight
/// already sent, so a later flight that declared the same copy may have taken
/// the overflowed dwords into its own stream first; they then reach title
/// memory when that flight lands, which may be a later `relay_land` than the
/// one that tells this flight.
///
/// A flight's pairs are in title memory when this returns, before anything of
/// it is told. A [`Gathered`] leaves its stream (as an `Arc<Stream>` on the
/// gate's list) when it held pairs; [`give_back`] takes what is left.
///
/// Relay thread. Bytes: stream (card) -> read-back memory (the copy queue,
/// 8 bytes a pair) -> title memory (one store a dword).
pub(in crate::host) fn land(host: &Host, gathered: &mut [&mut Gathered]) {
    if gathered.is_empty() {
        return;
    }
    let Some(copy_queue) = queue::get() else {
        fail(format_args!("the image's copy queue is gone at a landing"));
    };
    let mut rig_slot = RIG.lock().unwrap_or_else(|e| e.into_inner());
    if rig_slot.is_none() {
        *rig_slot = Rig::make(host);
    }
    let Some(rig) = rig_slot.as_mut() else {
        fail(format_args!(
            "no lists or fence to land what shaders wrote to the card's memory (the image)"
        ));
    };
    // Step 1: the counts, and each flight's first stream, in the line's order.
    // The copies that overflowed are noted (flight, copy, pairs left) for step 2.
    let mut segs: Vec<Seg> = Vec::new();
    let mut over_all: Vec<(usize, usize, u32)> = Vec::new();
    for (f, g) in gathered.iter_mut().enumerate() {
        if g.back.2 == 0 {
            continue;
        }
        let mut jobs = Vec::new();
        let mut over: Vec<(usize, u32)> = Vec::new();
        // What each copy gave, noted under one short hold of the lock (the
        // submitting thread reads it to size the next stretches).
        let counts: Vec<u32> = g
            .copies
            .iter()
            .map(|copy| {
                // SAFETY: the gather ran; the mapping holds a dword a copy.
                unsafe { ((g.back.2 + copy.slot as usize * 4) as *const u32).read_unaligned() }
            })
            .collect();
        {
            let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
            let last = last.get_or_insert_with(HashMap::new);
            // A bounded table: the copies of a run are a few thousand.
            if last.len() > 1 << 16 {
                last.clear();
            }
            for (copy, &count) in g.copies.iter().zip(&counts) {
                last.insert(copy.id, count);
            }
        }
        for (i, (copy, &count)) in g.copies.iter().zip(&counts).enumerate() {
            let kept = count.min(copy.capacity);
            if kept > 0 {
                jobs.push(Job {
                    shadow: copy.shadow.clone(),
                    start: copy.start,
                    base: copy.base,
                    pairs: kept,
                    at: 0,
                });
                add(stat::PAIRS, u64::from(kept));
            }
            if count > copy.capacity {
                over.push((i, count - copy.capacity));
            }
        }
        // The stream moves into the segment only when it holds pairs.
        if !jobs.is_empty()
            && let Some((class, buffer)) = g.stream.take()
        {
            segs.push(Seg {
                buffer,
                class,
                jobs,
            });
        }
        over_all.extend(over.into_iter().map(|(i, remaining)| (f, i, remaining)));
    }
    // Step 2: the second gathers, after every first stream of the landing. A
    // second gather runs behind every flight sent so far, so its pairs are the
    // newest values of LIVE (and GATHERED holds them): they must be stored and
    // applied after the first streams, in the flights' order.
    for (f, i, remaining) in over_all {
        let g: &Gathered = &*gathered[f];
        let more = regather(host, rig, g, &g.copies[i], remaining);
        segs.extend(more);
    }
    // Where each job's pairs lie in the read-back memory.
    let mut total = 0usize;
    for job in segs.iter_mut().flat_map(|s| s.jobs.iter_mut()) {
        job.at = total;
        total += job.pairs as usize * 8;
    }
    if total == 0 {
        return;
    }
    // Step 3: the fetch.
    let fetching = Instant::now();
    if rig.pairs.as_ref().is_none_or(|p| p.0 < total as u64) {
        let class = Pool::<()>::bucket(total as u64);
        rig.pairs = host
            .read_back_buffer(class)
            .and_then(|buffer| map(&buffer, class, true).map(|data| (class, buffer, data)));
        if let Some((_, buffer, _)) = &rig.pairs {
            name(buffer, || "victory: the image's pairs".into());
        }
    }
    let Some((_, pairs_buffer, pairs_data)) = rig.pairs.clone() else {
        fail(format_args!(
            "no memory to fetch what shaders wrote to the card's memory ({total} bytes, the image)"
        ));
    };
    let number = FETCHES.fetch_add(1, Ordering::Relaxed) + 1;
    {
        let (allocator, list) = &rig.fetch;
        // SAFETY: the list's last run was waited for by this thread; the
        // streams are held by `segs` and the read-back buffer by `rig`.
        let ran = unsafe {
            (|| -> windows::core::Result<()> {
                allocator.Reset()?;
                list.Reset(allocator, None)?;
                for seg in &segs {
                    for job in &seg.jobs {
                        list.CopyBufferRegion(
                            &pairs_buffer,
                            job.at as u64,
                            &seg.buffer,
                            u64::from(job.base),
                            u64::from(job.pairs) * 8,
                        );
                    }
                }
                list.Close()?;
                let lists = [Some(list.cast::<ID3D12CommandList>()?)];
                before_send(&copy_queue.queue);
                copy_queue.queue.ExecuteCommandLists(&lists);
                copy_queue.queue.Signal(&copy_queue.fetched, number)?;
                queue::wait(&copy_queue.fetched, number);
                Ok(())
            })()
        };
        if let Err(e) = ran {
            fail(format_args!(
                "what shaders wrote to the card's memory could not be fetched ({e}, the image)"
            ));
        }
    }
    add(stat::US_FETCH, fetching.elapsed().as_micros() as u64);
    // Step 4: the writes, under the gate. The streams that hold a copy's pairs
    // go on the gate's list in the order of the flights.
    let (groups, items, spare) = plan_writes(segs, pairs_data);
    let (put, missing, writing) = (AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0));
    let landing = Instant::now();
    GATE.landing(copy_queue, items, || {
        let writes = Instant::now();
        // One index a copy: the jobs of one copy run one after another on one
        // thread, in the order they were planned (the flights', the second
        // gathers last), so a later value of a dword is stored after an earlier.
        crate::land::each(groups.len(), &|i| {
            let mut notes = crate::land::Notes::default();
            for write in &groups[i] {
                // SAFETY: `write.data` is the read-back mapping, which the fetch
                // filled with `write.pairs` pairs from here and which `rig`
                // keeps (4-byte aligned). `write.start` is the title address of
                // a copy kept alive by the streams in `items`, now on the gate's
                // list, and `write.copy` is that copy or null.
                let slice = unsafe {
                    std::slice::from_raw_parts(write.data as *const [u32; 2], write.pairs)
                };
                // SAFETY: as above; the pairs come from a gather over the copy's parts.
                let (stored, absent) = unsafe {
                    crate::land::words(write.start, slice, &mut notes, write.copy as *const Shadow)
                };
                put.fetch_add(stored, Ordering::Relaxed);
                missing.fetch_add(absent, Ordering::Relaxed);
            }
            notes.flush();
        });
        writing.store(writes.elapsed().as_micros() as u64, Ordering::Relaxed);
    });
    let in_gate = landing.elapsed().as_micros() as u64;
    add(stat::US_LAND, writing.load(Ordering::Relaxed));
    add(
        stat::US_GATE,
        in_gate.saturating_sub(writing.load(Ordering::Relaxed)),
    );
    add(stat::DWORDS_PUT, put.load(Ordering::Relaxed));
    add(stat::PAIRS_NOT_THERE, missing.load(Ordering::Relaxed));
    for (class, buffer) in spare {
        STREAMS.give(class, buffer);
    }
}

/// One store of a copy's pairs into title memory.
struct Write {
    /// The title address the copy starts at.
    start: usize,
    /// The host copy as an address, or 0 when there is none.
    copy: usize,
    /// Address of the pairs in the read-back mapping.
    data: usize,
    pairs: usize,
}

/// What step 4 of [`land`] writes and hands the gate, from the segments in
/// landing order: the writes grouped by copy (the copy's pointer, or its start
/// when it has none), each group in the order of the segments, so one thread
/// stores one copy's pairs in order; the streams for the gate's list in that
/// same order; and the streams with nothing for the gate, free for the pool.
/// `pairs_data` is the read-back mapping the jobs' `at` offsets lie in.
fn plan_writes(
    segs: Vec<Seg>,
    pairs_data: usize,
) -> (
    Vec<Vec<Write>>,
    Vec<Arc<Stream>>,
    Vec<(u64, ID3D12Resource)>,
) {
    let mut groups: Vec<Vec<Write>> = Vec::new();
    let mut index: HashMap<(usize, usize), usize> = HashMap::new();
    let mut items: Vec<Arc<Stream>> = Vec::new();
    let mut spare: Vec<(u64, ID3D12Resource)> = Vec::new();
    for seg in segs {
        let mut stretches = Vec::new();
        for job in &seg.jobs {
            let copy = job.shadow.as_ref().map_or(0, |s| Arc::as_ptr(s) as usize);
            // A host copy is one key by its pointer; with none, by its start.
            let key = if copy == 0 { (0, job.start) } else { (copy, 0) };
            let at = *index.entry(key).or_insert_with(|| {
                groups.push(Vec::new());
                groups.len() - 1
            });
            groups[at].push(Write {
                start: job.start,
                copy,
                data: pairs_data + job.at,
                pairs: job.pairs as usize,
            });
            if let Some(shadow) = &job.shadow {
                stretches.push(Stretch {
                    shadow: shadow.clone(),
                    base: job.base,
                    pairs: job.pairs,
                });
            }
        }
        if stretches.is_empty() {
            // Nothing for the gate (no host copy to apply to): the stream is free.
            spare.push((seg.class, seg.buffer));
        } else {
            items.push(Arc::new(Stream {
                buffer: seg.buffer,
                size: seg.class,
                stretches,
            }));
        }
    }
    (groups, items, spare)
}

/// Gives back what a landed [`Gathered`] still holds, to the pools: the table,
/// the counts, the read-back memory, and a stream that held no pair. A stream
/// that did is on the gate's list, and [`give_stream`] takes it after its
/// apply. Relay thread, after the submission's fence (no list of the gather
/// is in the air).
pub(in crate::host) fn give_back(gathered: Gathered) {
    let Gathered {
        table,
        stream,
        counts,
        back,
        copies: _,
    } = gathered;
    if let Some((class, buffer)) = stream {
        STREAMS.give(class, buffer);
    }
    TABLES.give(table.0, (table.1, table.2));
    COUNTS.give(counts.0, counts.1);
    BACKS.give(back.0, (back.1, back.2));
}

/// A stream whose pairs were applied (or that nobody will apply): back to the
/// pool if this was the last holder, else dropped here and given by the last.
pub(in crate::host) fn give_stream(stream: Arc<Stream>) {
    if let Ok(stream) = Arc::try_unwrap(stream) {
        STREAMS.give(stream.size, stream.buffer);
    }
}

#[cfg(test)]
mod tests {
    use super::super::model::Model;
    use super::*;
    use crate::host::host;
    use std::sync::atomic::AtomicU32;

    /// Offsets of a part's start and its dwords, as a list of pairs.
    fn parts(start: usize, len: usize, ranges: &[(usize, usize)]) -> Vec<(usize, usize)> {
        plan_parts(start, len, ranges)
            .iter()
            .map(|p| (p[0] as usize, p[1] as usize))
            .collect()
    }

    /// Ranges that overlap are joined, and none of the parts overlap.
    #[test]
    fn overlapping_ranges_make_parts_that_do_not_overlap() {
        // Title addresses 0x10000 up; two ranges in the same line, one touching it.
        let got = parts(
            0x10000,
            0x4000,
            &[(0x10100, 0x10200), (0x10180, 0x10300), (0x11000, 0x11004)],
        );
        assert_eq!(got, vec![(0, 1024), (0x1000, 1024)]);
        // Out of order, and one inside another.
        let got = parts(
            0x10000,
            0x4000,
            &[(0x12000, 0x12010), (0x10000, 0x13000), (0x10400, 0x10500)],
        );
        assert_eq!(got, vec![(0, 1024), (0x1000, 1024), (0x2000, 1024)]);
        let all = plan_parts(0x10000, 0x4000, &[(0x12000, 0x12010), (0x10000, 0x13000)]);
        for pair in all.windows(2) {
            assert!(
                pair[0][0] + pair[0][1] * 4 <= pair[1][0],
                "overlap: {pair:?}"
            );
        }
    }

    /// A range across three lines gives a part for each line, none longer than 1,024 dwords.
    #[test]
    fn a_range_over_three_lines_is_cut_at_the_lines() {
        let got = parts(0x20000, 0x10000, &[(0x20ff0, 0x22010)]);
        assert_eq!(got, vec![(0, 1024), (0x1000, 1024), (0x2000, 1024)]);
        assert!(got.iter().all(|p| p.1 <= 1024 && p.1 > 0));
    }

    /// A range past the copy's end is clipped, and so is one before its start.
    #[test]
    fn ranges_are_clipped_to_the_copy() {
        // The copy is 0x1800 bytes: its second line holds 0x800.
        let got = parts(0x30000, 0x1800, &[(0x30000, 0x40000)]);
        assert_eq!(got, vec![(0, 1024), (0x1000, 512)]);
        let got = parts(0x30000, 0x1800, &[(0x2f000, 0x30010)]);
        assert_eq!(got, vec![(0, 1024)]);
        // Wholly outside, or empty or backwards: nothing.
        assert!(parts(0x30000, 0x1800, &[(0x40000, 0x41000)]).is_empty());
        assert!(parts(0x30000, 0x1800, &[(0x30100, 0x30100), (0x30200, 0x30100)]).is_empty());
        assert!(parts(0x30000, 0x1800, &[]).is_empty());
    }

    /// A copy that starts off a 4 KiB line has a short first part, ending on the line.
    #[test]
    fn a_copy_off_a_line_has_a_short_first_part() {
        let got = parts(0x40c00, 0x3000, &[(0x40c40, 0x40c80)]);
        // The line ends at 0x41000: 0x400 bytes from the copy's start.
        assert_eq!(got, vec![(0, 256)]);
        let got = parts(0x40c00, 0x3000, &[(0x40c40, 0x41010)]);
        assert_eq!(got, vec![(0, 256), (0x400, 1024)]);
        // Not on 4 bytes: nothing; a copy of less than a dword: nothing.
        assert!(parts(0x40c02, 0x3000, &[(0x40c40, 0x41010)]).is_empty());
        assert!(parts(0x40c00, 3, &[(0x40c00, 0x41000)]).is_empty());
    }

    /// Parts never name a dword outside the copy; garbled input does not panic.
    #[test]
    fn garbled_ranges_do_not_panic() {
        assert!(parts(usize::MAX - 8, 64, &[(0, usize::MAX)]).is_empty());
        let _ = plan_parts(0x1000, usize::MAX, &[(0x1000, usize::MAX)]);
        let _ = plan_parts(0x1000, 0x1000, &[(usize::MAX - 1, usize::MAX)]);
        let _ = plan_parts(0, 0x1000, &[(0, 0x1000)]);
    }

    /// The stretch is a share of the dwords, grows after a big count, and
    /// never holds more than the copy has dwords or 2^20.
    #[test]
    fn capacity_is_bounded() {
        // Small: all the dwords (under 4,096).
        assert_eq!(capacity(100, 0), 100);
        assert_eq!(capacity(4096, 0), 4096);
        // Large: an eighth, at least 4,096.
        assert_eq!(capacity(80_000, 0), 10_000);
        assert_eq!(capacity(16_000, 0), 4096);
        // After a big count: twice it.
        assert_eq!(capacity(80_000, 30_000), 60_000);
        // Never over the dwords, never over 2^20, whatever `last` was.
        assert_eq!(capacity(5000, 4_000_000_000), 5000);
        assert_eq!(capacity(u32::MAX, u32::MAX), 1 << 20);
        assert_eq!(capacity(0, 0), 0);
        for (dwords, last) in [(1, 1), (7, 0), (1 << 22, 0), (1 << 22, 1 << 21)] {
            assert!(capacity(dwords, last) <= dwords);
        }
    }

    const DWORDS: usize = 64 * 1024;

    /// The device tests share the host's queues and the image's counters: one at a time.
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

    /// Everything the device tests need: the host, two LIVE and GATHERED pairs (two
    /// stand-in copies), and a stand-in for title memory, `DWORDS` dwords a copy.
    struct Bench {
        host: &'static Host,
        live: [ID3D12Resource; 2],
        gathered: [ID3D12Resource; 2],
        /// Atomic cells, so the landing's stores through an address made of
        /// them are stores into interior-mutable memory.
        title: Vec<AtomicU32>,
    }

    impl Bench {
        fn new(host: &'static Host) -> Option<Bench> {
            queue::ensure(&host.device)?;
            passes::ensure(&host.device)?;
            let bytes = (DWORDS * 4) as u64;
            Some(Bench {
                host,
                live: [host.uav_buffer(bytes)?, host.uav_buffer(bytes)?],
                gathered: [host.uav_buffer(bytes)?, host.uav_buffer(bytes)?],
                title: (0..DWORDS * 2).map(|_| AtomicU32::new(0)).collect(),
            })
        }

        /// The stand-in title memory, as plain words.
        fn title_words(&self) -> Vec<u32> {
            self.title
                .iter()
                .map(|w| w.load(Ordering::Relaxed))
                .collect()
        }

        /// Title address of stand-in copy `copy` (0 or 1).
        fn start(&self, copy: usize) -> usize {
            self.title.as_ptr() as usize + copy * DWORDS * 4
        }

        /// Copy `copy` over its first `n` dwords, to be gathered.
        fn wanted(&self, copy: usize, n: usize) -> Wanted {
            let start = self.start(copy);
            Wanted {
                shadow: None,
                live: self.live[copy].clone(),
                gathered: self.gathered[copy].clone(),
                start,
                id: u64::MAX - 7 - copy as u64,
                parts: plan_parts(start, DWORDS * 4, &[(start, start + n * 4)]),
            }
        }

        /// Runs `record` in a list of its own on the drawing queue and waits.
        fn run(&self, record: impl FnOnce(&ID3D12GraphicsCommandList)) {
            let commands = self.host.new_list().expect("a command list");
            record(&commands.list);
            // SAFETY: the list is open and ours; what it names lives until the
            // synchronous submission ends.
            unsafe {
                commands.list.Close().expect("close the list");
                self.host.execute_sync_internal(&commands);
                self.host
                    .device
                    .GetDeviceRemovedReason()
                    .expect("the device remains healthy");
            }
        }

        /// A shader write, simulated: constructed bytes copied into copy `copy`'s LIVE.
        fn write_to(&self, copy: usize, x: usize, v: u32) {
            let (upload, data) = self.host.upload_buffer(4).expect("an upload buffer");
            // SAFETY: the mapping holds four bytes.
            unsafe { data.cast::<u32>().write(v) };
            self.run(|list| {
                let mut states = passes::States::new();
                states.want(&self.live[copy], D3D12_RESOURCE_STATE_COPY_DEST);
                // SAFETY: the list is open; both buffers are big enough.
                unsafe {
                    states.flush(list);
                    list.CopyBufferRegion(&self.live[copy], (x * 4) as u64, &upload, 0, 4);
                }
            });
        }

        /// A shader write into the first copy's LIVE.
        fn write_live(&self, x: usize, v: u32) {
            self.write_to(0, x, v);
        }

        /// The first `DWORDS` dwords of `buffer`, read back.
        fn read(&self, buffer: &ID3D12Resource) -> Vec<u32> {
            let bytes = (DWORDS * 4) as u64;
            let back = self
                .host
                .read_back_buffer(bytes)
                .expect("a read-back buffer");
            self.run(|list| {
                let mut states = passes::States::new();
                states.want(buffer, D3D12_RESOURCE_STATE_COPY_SOURCE);
                // SAFETY: the list is open; both buffers are big enough.
                unsafe {
                    states.flush(list);
                    list.CopyBufferRegion(&back, 0, buffer, 0, bytes);
                }
            });
            let data = map(&back, bytes, true).expect("map");
            let mut words = vec![0u32; DWORDS];
            // SAFETY: the copy is done; the mapping is `bytes` long.
            unsafe {
                words
                    .as_mut_ptr()
                    .copy_from_nonoverlapping(data as *const u32, DWORDS)
            };
            words
        }

        /// A gather over `wanted`, recorded and run, not yet landed.
        fn gather(&self, wanted: Vec<Wanted>, capacity: &dyn Fn(u32, u32) -> u32) -> Gathered {
            let g = assemble(self.host, wanted, capacity).expect("a gather");
            self.run(|list| {
                // SAFETY: the list is open; `g` lives until the wait ends.
                unsafe { record_gather(list, &g) };
            });
            g
        }

        /// A gather of the first copy's first `n` dwords, recorded, run, and landed
        /// into `self.title`.
        fn gather_and_land(&self, n: usize, capacity: u32) {
            let mut g = self.gather(vec![self.wanted(0, n)], &|dwords, _| capacity.min(dwords));
            land(self.host, &mut [&mut g]);
            give_back(g);
        }
    }

    /// Shader writes simulated in LIVE are gathered, landed through `land::words` into
    /// memory standing in for title memory, and LIVE, GATHERED and that memory agree with
    /// the model (P1's), with room for every pair and with room for four, where the
    /// second gather finishes the job.
    #[test]
    fn gathered_pairs_land_in_title_memory() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let Some(host) = host() else { return };
        for capacity in [u32::MAX, 4] {
            let Some(bench) = Bench::new(host) else {
                return;
            };
            let mut model = Model {
                title: vec![0; DWORDS],
                live: vec![0; DWORDS],
                seen: vec![0; DWORDS],
                gathered: vec![0; DWORDS],
            };
            // Writes across the first, second and fourth part, 40 in all.
            let at: Vec<usize> = (0..40)
                .map(|i| [3, 700, 1030, 3300][i % 4] + i / 4 * 5)
                .collect();
            for (i, &x) in at.iter().enumerate() {
                let v = 0x1000 + i as u32;
                bench.write_live(x, v);
                model.live[x] = v;
            }
            let n = 4096;
            let overflows = STATS[stat::OVERFLOWS].load(Ordering::Relaxed);
            bench.gather_and_land(n, capacity);
            // With room for four pairs the second gathers did the rest; with room for all, none.
            let more = STATS[stat::OVERFLOWS].load(Ordering::Relaxed) - overflows;
            assert_eq!(
                more > 0,
                capacity == 4,
                "second gathers (capacity {capacity})"
            );
            // The model's gather with room for all of it, then the landing.
            let (pairs, count) = model.gather(0, n, usize::MAX);
            assert_eq!(count as usize, at.len());
            model.land(&pairs);
            let title = bench.title_words();
            assert_eq!(
                title[..n],
                model.title[..n],
                "title memory (capacity {capacity})"
            );
            assert_eq!(
                bench.read(&bench.live[0])[..n],
                model.live[..n],
                "live (capacity {capacity})"
            );
            assert_eq!(
                bench.read(&bench.gathered[0])[..n],
                model.gathered[..n],
                "gathered (capacity {capacity})"
            );
            // Nothing outside the declared dwords moved.
            assert!(title[n..].iter().all(|&w| w == 0));
            // A second gather finds nothing.
            bench.gather_and_land(n, capacity);
            assert_eq!(
                bench.title_words()[..n],
                model.title[..n],
                "nothing new (capacity {capacity})"
            );
        }
    }

    /// Two copies in one gather: the second has a slot and a stretch past the first's
    /// (slot 1, base over 0), and its stretch is too small, so its second gather runs
    /// with the slot's count offset. Each copy's title memory ends on its own LIVE.
    #[test]
    fn two_copies_in_one_gather_land_each_in_its_own_memory() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let Some(host) = host() else { return };
        let Some(bench) = Bench::new(host) else {
            return;
        };
        // 4,096 dwords for the first copy, 1,024 for the second.
        let first: Vec<usize> = vec![3, 700, 1030, 3300];
        let second: Vec<usize> = (0..10).map(|i| 5 + i * 97).collect();
        for &x in &first {
            bench.write_to(0, x, 0xa000 + x as u32);
        }
        for &x in &second {
            bench.write_to(1, x, 0xb000 + x as u32);
        }
        let overflows = STATS[stat::OVERFLOWS].load(Ordering::Relaxed);
        let mut g = bench.gather(
            vec![bench.wanted(0, 4096), bench.wanted(1, 1024)],
            // Room for the first copy's pairs, room for four of the second's ten.
            // (The stand-in memory is not on a 4 KiB line: the parts cover a little over
            // the 1,024 dwords asked for, and under 3,000.)
            &|dwords, _| if dwords < 3000 { 4 } else { dwords },
        );
        assert_eq!(g.copies.len(), 2);
        assert_eq!(g.copies[1].slot, 1);
        assert!(g.copies[1].base > 0);
        land(host, &mut [&mut g]);
        give_back(g);
        assert!(STATS[stat::OVERFLOWS].load(Ordering::Relaxed) > overflows);
        let title = bench.title_words();
        for &x in &first {
            assert_eq!(title[x], 0xa000 + x as u32, "first copy, dword {x}");
        }
        for &x in &second {
            assert_eq!(
                title[DWORDS + x],
                0xb000 + x as u32,
                "second copy, dword {x}"
            );
        }
        assert_eq!(
            title.iter().filter(|&&w| w != 0).count(),
            first.len() + second.len()
        );
        assert_eq!(
            bench.read(&bench.gathered[1])[..1024],
            bench.read(&bench.live[1])[..1024],
            "the second copy's GATHERED"
        );
    }

    /// Two flights' gathers over the same copy and dword, landed in one call: the later
    /// value is the one title memory ends on (one thread stores one copy's pairs, in
    /// the flights' order).
    #[test]
    fn the_later_flight_wins_in_one_landing() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let Some(host) = host() else { return };
        let Some(bench) = Bench::new(host) else {
            return;
        };
        for round in 0..8u32 {
            bench.write_live(5, 0x100 + round * 2);
            let mut one = bench.gather(vec![bench.wanted(0, 1024)], &|d, _| d);
            bench.write_live(5, 0x101 + round * 2);
            let mut two = bench.gather(vec![bench.wanted(0, 1024)], &|d, _| d);
            land(host, &mut [&mut one, &mut two]);
            give_back(one);
            give_back(two);
            assert_eq!(bench.title_words()[5], 0x101 + round * 2, "round {round}");
        }
    }

    /// A second gather lands after every first stream of its landing: its pairs are the
    /// newest, so a flight that came after the overflowing one cannot overwrite them.
    #[test]
    fn second_gathers_land_after_the_first_streams() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let Some(host) = host() else { return };
        let Some(bench) = Bench::new(host) else {
            return;
        };
        // Eight dwords written three times, a gather after each: the first and the
        // third have room for four of them, the second for all.
        for x in 0..8 {
            bench.write_live(x, 1);
        }
        let mut s1 = bench.gather(vec![bench.wanted(0, 1024)], &|d, _| 4.min(d));
        for x in 0..8 {
            bench.write_live(x, 2);
        }
        let mut s2 = bench.gather(vec![bench.wanted(0, 1024)], &|d, _| d);
        for x in 0..8 {
            bench.write_live(x, 3);
        }
        let mut s3 = bench.gather(vec![bench.wanted(0, 1024)], &|d, _| 4.min(d));
        // The first two land together: S1's second gather runs behind S3 and holds
        // the value 3 for the four dwords S3 did not take.
        land(host, &mut [&mut s1, &mut s2]);
        let title = bench.title_words();
        assert_eq!(
            title[..8].iter().filter(|&&w| w == 3).count(),
            4,
            "{title:?}"
        );
        assert_eq!(
            title[..8].iter().filter(|&&w| w == 2).count(),
            4,
            "{title:?}"
        );
        // S3 lands later and the title ends on the shader's last value.
        land(host, &mut [&mut s3]);
        assert!(bench.title_words()[..8].iter().all(|&w| w == 3));
        give_back(s1);
        give_back(s2);
        give_back(s3);
    }

    /// The writes of one copy are one group in the order of the segments; another copy
    /// is another group; streams with no host copy go back to the pool.
    #[test]
    fn writes_are_grouped_by_copy_in_landing_order() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let Some(host) = host() else { return };
        let Some(buffer) = host.uav_buffer(4096) else {
            return;
        };
        let job = |start: usize, at: usize| Job {
            shadow: None,
            start,
            base: 0,
            pairs: 2,
            at,
        };
        let segs = vec![
            Seg {
                buffer: buffer.clone(),
                class: 4096,
                jobs: vec![job(0x1000, 0), job(0x2000, 16)],
            },
            Seg {
                buffer: buffer.clone(),
                class: 4096,
                jobs: vec![job(0x1000, 32)],
            },
        ];
        let (groups, items, spare) = plan_writes(segs, 0x9000);
        assert_eq!(groups.len(), 2);
        let datas: Vec<Vec<usize>> = groups
            .iter()
            .map(|g| g.iter().map(|w| w.data).collect())
            .collect();
        assert_eq!(datas, vec![vec![0x9000, 0x9020], vec![0x9010]]);
        assert!(items.is_empty());
        assert_eq!(spare.len(), 2);
    }
}
