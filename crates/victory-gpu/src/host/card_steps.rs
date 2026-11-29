//! Steps of a submission that read title memory flights in the air may
//! still write, done on the card in the flights' order instead of on the
//! CPU after a wait for them (`VICTORY_CARD_STEPS`, see [`stage`]).

use std::sync::Arc;

use super::*;
use crate::shadow::Shadow;

/// The stage (`VICTORY_CARD_STEPS`; off by default): `1` constant buffers
/// of descriptor tables (`Step::Fill` with a slot of its own), `2` the
/// title's buffer copies (`Step::Copy`) too, with the steps of the same
/// submission that depend on them. Only with the relay's second stage
/// (`relay_exact`).
///
/// Why: eleven dispatches a frame (the skinning passes, in two early
/// submissions) write through a view of the title's whole 174 MB heap, at
/// places they read out of job records in buffers: no bound of what they
/// write is known before they ran (frame capture replay2: 17af15c4015cb4b6,
/// 55679a0547649d0b, 89d08e561897d4e5, fdd56d97a806bcca and three more,
/// all through one view at offset 5920 of the title's bindless table). The
/// title's ring of constants lies in the same heap. One constant buffer of
/// 480 bytes and one copy of 20 KiB a frame, at a new place of the ring
/// each time, waited for these passes to land: 25-30 ms of a 105 ms frame,
/// the submitting thread standing (run record-1; with `VICTORY_FILL_TITLE=1`
/// in run relaycopy-1 the copy alone took over the wait).
///
/// What is done: a list of ours goes to the card in front of the
/// submission's lists, in the same call. It copies the bytes read from the
/// host copy that the flights write into a buffer of ours, and from there
/// to the destination's host copy (a copy), or the fill's descriptor slot
/// is pointed at that buffer (a fill; the slot is the fill's alone, the
/// root signatures say such descriptors are volatile, and the list that
/// names it has not gone to the card).
///
/// Why that is the value the CPU would have read after the wait. After the
/// wait title memory holds, for every byte read, what the title wrote, or
/// what the last of the flights that wrote it wrote (the landings put it
/// there, in order). The host copy on the card holds the same when our list
/// runs: every flight that may write one of these bytes writes this same
/// host copy ([`holder`]: a write through another host copy, a read-back
/// or a value written behind a flight there, and the old wait is taken),
/// they are all ahead of our list on the queue, and the title's own bytes
/// are brought up to date by a refresh step of our list, which is prepared
/// like any other list's (also under flights' declared writes:
/// `stale_under_flights`, which settles if it cannot). Nothing of this
/// submission writes these bytes earlier than our list: the steps are done
/// in front of all its lists in either case, and among themselves in the
/// order they stand in wherever one depends on another: [`plan`] takes
/// every copy and fill of the submission that writes what a taken one
/// reads or writes, or reads what a taken one writes. Every draw that
/// reads a buffer view of the heap relies on the same refresh and the same
/// order; what is new is only that a constant buffer and a copy do too.
/// Where a page is not mapped the host copy may hold other bytes than the
/// CPU's copy would have left: refused.
///
/// For a copy's destination our list declares a shader write, exactly the
/// bytes copied, after a refresh of them: from there on it is what any
/// shader's write is. The relay compares, and puts what changed into title
/// memory before the title is told anything of this flight (its
/// bottom-of-pipe writes and fences come after, in order); CPU steps of
/// later submissions that read it find it declared and wait, or are done
/// here. Refused: a step of the submission that cannot be taken (a texture,
/// vertices expanded, a fill of memory of another kind) reads the
/// destination behind the copy, or a refresh brings another host copy of it
/// up to date ([`plan`], [`elsewhere`]). While such a copy is in the air a
/// submission that refreshes another host copy of its destination, or
/// reads it in a step that is not checked otherwise, waits for it
/// ([`copied_read`]); with the copy done on the CPU it was there at once.
///
/// What stage 2 does not see: code of ours that reads title memory away
/// from a submission's steps (the pass over textures picked by index, while
/// a list is recorded). With the CPU's copy such a read of the destination
/// found the bytes at once; now it finds them when the flight has landed.
/// The landing tells the guards (`crate::watch::landing`), so a texture
/// made from older bytes is made again. This is why stage 2 is its own.
pub(super) fn stage() -> u32 {
    static STAGE: OnceLock<u32> = OnceLock::new();
    *STAGE.get_or_init(|| match std::env::var("VICTORY_CARD_STEPS").ok().as_deref() {
        Some("1") => 1,
        Some("2") => 2,
        _ => 0,
    })
}

/// Whether a copy at its place in a list ([`place`]) is only in the way of
/// what is done on the card in front of the lists if that stands behind it in
/// them (`VICTORY_PLACED_ORDER=1`; off: wherever it stands), and a
/// submission where it does is cut behind the copy's list ([`cut_for`]). Off:
/// the case did not come up once in runs submit-1 to submit-3, so it has only
/// its tests behind it.
///
/// The fills of constant buffers read the title's ring (7,500 a frame in the
/// opening), and one copy of a few hundred bytes a frame writes into it at its
/// place in a list. The whole submission was refused for it, and stood 40 to
/// 60 ms until the flights had landed (run n19).
fn placed_order() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_PLACED_ORDER") {
        return on;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PLACED_ORDER").is_none_or(|v| v != "0"))
}

/// Whether a fill behind a copy at its place in a list that reads only bytes the copy writes is
/// done on the card out of the bytes the copy reads (`VICTORY_PLACED_READS=1`; off: the
/// submission is refused for it, [`BEHIND_PLACED`], and waits until the flights have landed).
///
/// In the boat cutscene of the opening this was the one reason submissions were refused for:
/// 0.2 to 0.5 of them a frame, each a wait of about 30 ms for the card, 9 to 14 ms of every
/// frame of the submitting thread (runs v2q and cloud4, 2026-11-27, RTX 4070 SUPER: 37.9 ms a
/// frame where the title asks for 33.3).
fn placed_reads() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_PLACED_READS"))
}

/// Fills of `does` that stand behind a copy at its place, read nothing but bytes it writes and
/// would have to be done on the card (flights write what the copy reads or writes, or what
/// the fill reads): they are made to read the same bytes where the copy takes them from.
/// Returns how many.
///
/// A fill done on the card is done in front of all the lists, the copy at its place in one:
/// the fill would read the destination as it was before the copy. What the copy puts there
/// is its source as the submission finds it (so the CPU does it too, when the submission
/// waits: [`place::Placed`] puts the source's bytes into title memory, the fill reads them
/// there), and that the card holds in front of the lists.
///
/// Left as it is, and refused as before: a fill that reads more than the copy wrote, one
/// whose memory cannot be given bytes on the card, and one with a buffer copy between the
/// copy at its place and itself that writes what either of them reads.
fn read_behind_placed(does: &mut [Does], written: &[(usize, usize)]) -> usize {
    read_behind_placed_inner(does, written, true)
}

fn read_behind_placed_inner(does: &mut [Does], written: &[(usize, usize)], count: bool) -> usize {
    let placed: Vec<(usize, (usize, usize), usize)> = does
        .iter()
        .enumerate()
        .filter_map(|(i, d)| match *d {
            Does::Placed { dst, src, len } => Some((i, (dst, dst + len), src)),
            _ => None,
        })
        .collect();
    if placed.is_empty() {
        return 0;
    }
    let mut moved = 0;
    for i in 0..does.len() {
        let Does::Fill { src, len, asked, to } = does[i] else {
            continue;
        };
        if !to.can_card() {
            continue;
        }
        // From the fill back: each copy at its place whose bytes it reads (a copy may read
        // what one ahead of it wrote).
        let (mut at, mut before, mut waits) = (src, i, asked);
        let found = loop {
            let Some(&(p, to_range, from)) = placed.iter().rev().find(|&&(p, to_range, _)| p < before && meet(to_range, (at, at + len))) else {
                break before < i;
            };
            let copies = &does[p + 1..before];
            let between =
                |range: (usize, usize)| copies.iter().any(|d| matches!(*d, Does::Copy { dst, len: n, .. } if meet((dst, dst + n), range)));
            if at < to_range.0 || at + len > to_range.1 || between((at, at + len)) {
                break false;
            }
            waits |= touches(written, to_range.0, to_range.1) || touches(written, from, from + (to_range.1 - to_range.0));
            (at, before) = (from + (at - to_range.0), p);
            if between((at, at + len)) {
                break false;
            }
        };
        // (Nothing in the air writes any of it: title memory has the copy's bytes, the CPU's
        // fill reads them there.)
        if found && waits {
            does[i] = Does::Fill { src: at, len, asked: true, to };
            moved += 1;
        }
    }
    if count && moved > 0 {
        DONE[4].fetch_add(moved as u64, Ordering::Relaxed);
    }
    moved
}

/// Why a submission whose fills read where a copy at its place does ([`read_behind_placed`]) is
/// refused all the same.
const PLACED_READER: &str = "a step other than a fill done on the card reads what a copy at its place writes";

/// Whether a step reads the destination of a copy at its place whose source or destination
/// flights may write: title memory does not hold that copy's bytes until they have landed
/// (`place::Placed`), so a texture, expanded vertices, a buffer copy or a fill that reads them
/// there reads what was there before. Without [`read_behind_placed`] the fills behind the copy
/// had the submission refused, and it waited; with them out of the way nothing did.
/// Seen as one character's skin drawn as coloured noise for some seconds in the opening (runs
/// d1 and rel2b of 2026-11-27, not in v5q and v6q with the same switches).
fn placed_read_on_cpu(does: &[Does], written: &[(usize, usize)]) -> bool {
    does.iter().enumerate().any(|(p, d)| {
        let Does::Placed { dst, src, len } = *d else {
            return false;
        };
        if !touches(written, src, src + len) && !touches(written, dst, dst + len) {
            return false;
        }
        let to_range = (dst, dst + len);
        does[p + 1..].iter().any(|r| match *r {
            Does::Read { from, to: end, .. } => meet((from, end), to_range),
            Does::Copy { src, len: n, .. } => meet((src, src + n), to_range),
            Does::Fill { src, len: n, asked, to } => !(asked && to.can_card()) && meet((src, src + n), to_range),
            Does::Placed { src, len: n, .. } => meet((src, src + n), to_range),
            _ => false,
        })
    })
}

/// Why [`plan`] refuses for [`place`].
const BEHIND_PLACED: &str = "a copy at its place in a list writes what it reads, or reads or writes what it writes";

/// The bytes of our buffer between reading and writing: what one submission
/// may do this way (each place read once, however many fills take it).
const BETWEEN: u64 = 16 << 20;

/// The most steps of a submission done this way.
const MOST: usize = 65536;

/// How a fill's bytes get where its list reads them, if the card brings
/// them.
#[derive(Clone)]
pub(super) enum FillTo {
    /// A descriptor slot that shows the fill's memory, and nothing else does
    /// (title heap, slot): it is made to show our buffer instead.
    Slot(usize, u32),
    /// A buffer the card can write, filled from its beginning.
    Buffer(ID3D12Resource),
}

/// Title memory something in the air writes: the host copy it goes through
/// (`None`: none, the bytes reach title memory when the flight lands), from,
/// to, and whether it is the destination of a copy done here.
#[derive(Clone)]
pub(super) struct Writer {
    shadow: Option<Arc<Shadow>>,
    from: usize,
    to: usize,
    copy: bool,
}

/// What a single flight writes, precomputed once when the flight enters [`LINE`].
pub(super) fn flight_writers(
    lists: &[crate::list::Detached],
    order: &[usize],
    back: &[Declared],
    own: Option<&Taken>,
) -> Vec<Writer> {
    let mut out = Vec::new();
    for (shadow, ranges) in back {
        out.extend(ranges.iter().map(|&(from, to)| Writer {
            shadow: Some(shadow.clone()),
            from,
            to,
            copy: false,
        }));
    }
    for &i in order {
        for &(_, at, [row, rows, pitch]) in &lists[i].host().deferred().backs {
            out.push(Writer {
                shadow: None,
                from: at,
                to: at + rows.saturating_sub(1) * pitch + row,
                copy: false,
            });
        }
    }
    out.extend(own.into_iter().flat_map(Taken::copied));
    out
}

/// What `items` of the line write.
pub(super) fn writers(items: &[Late]) -> Vec<Writer> {
    let total: usize = items
        .iter()
        .map(|item| match item {
            Late::Run(flight) => flight.writers.len(),
            Late::Write(..) => 1,
            Late::Signal(..) => 0,
        })
        .sum();
    let mut out = Vec::with_capacity(total);
    for item in items {
        match item {
            Late::Run(flight) => {
                if stage() > 0 {
                    out.extend_from_slice(&flight.writers);
                } else {
                    out.extend(flight_writers(&flight.lists, &flight.order, &flight.back, flight.own.as_ref()));
                }
            }
            Late::Write(at, _, bytes) => out.push(Writer {
                shadow: None,
                from: *at,
                to: *at + *bytes,
                copy: false,
            }),
            Late::Signal(..) => {}
        }
    }
    out
}

/// The destinations of copies done here that have not landed.
pub(super) fn copies(line: &Line) -> Vec<Writer> {
    if stage() < 2 {
        return Vec::new();
    }
    let flying = line.line.iter().filter_map(|l| match l {
        Late::Run(flight) => flight.own.as_ref(),
        _ => None,
    });
    let landing = line.landing.iter().filter(|w| w.copy).map(|w| Writer {
        shadow: w.shadow.clone(),
        ..*w
    });
    flying.flat_map(Taken::copied).chain(landing).collect()
}

/// Whether `runs` refresh another host copy of a destination in `copies`,
/// or read it in a step that flights are not waited for otherwise
/// (`Step::Host`): that reads title memory, where the copy is not yet.
pub(super) fn copied_read(copies: &[Writer], runs: &[&HostList]) -> bool {
    if copies.is_empty() {
        return false;
    }
    runs.iter().any(|list| {
        let deferred = list.deferred();
        let raw_step_hits = |step: &Step| match step {
            Step::Refresh(shadow, at, len) => copies
                .iter()
                .any(|w| w.from < *at + *len && *at < w.to && w.shadow.as_ref().is_none_or(|s| !Arc::ptr_eq(s, shadow))),
            Step::Host(_, (from, to)) => copies.iter().any(|w| w.from < *to && *from < w.to),
            Step::Plane((at, len), _) => copies.iter().any(|w| w.from < at.saturating_add(*len) && *at < w.to),
            _ => false,
        };
        if deferred.has_valid_summary() {
            if deferred
                .non_refresh_indices
                .iter()
                .any(|&idx| raw_step_hits(&deferred.copies[idx as usize]))
            {
                return true;
            }
            let maybe_refresh_hit = deferred.pure_refreshes.iter().any(|(shadow, ivs)| {
                copies.iter().any(|w| {
                    w.shadow.as_ref().is_none_or(|s| !Arc::ptr_eq(s, shadow))
                        && ivs.iter().any(|(from, to)| w.from < to && from < w.to)
                })
            });
            if !maybe_refresh_hit {
                return false;
            }
            return deferred.copies.iter().any(|step| match step {
                Step::Refresh(..) => raw_step_hits(step),
                _ => false,
            });
        }
        deferred.copies.iter().any(raw_step_hits)
    })
}

/// Lightweight inline destination of [`Does::Fill`], avoiding re-locking
/// `HostList::deferred()` during [`Host::take_steps`] for slot fills.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DoesFill {
    None,
    Slot(usize, u32),
    Buffer,
}

impl DoesFill {
    #[inline]
    fn can_card(self) -> bool {
        !matches!(self, DoesFill::None)
    }
}

/// What a step of a submission does to title memory, as the plan sees it.
/// `asked`: flights in the air stop it from being done on the CPU now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Does {
    Copy { dst: usize, src: usize, len: usize, asked: bool },
    /// `to`: how its memory can be given the bytes on the card.
    Fill { src: usize, len: usize, asked: bool, to: DoesFill },
    /// Another read on the CPU (a texture, vertices expanded).
    Read { from: usize, to: usize, asked: bool },
    /// A refresh of a host copy (named by its address).
    Refresh { shadow: usize, from: usize, to: usize },
    /// A copy that its list does on the card ([`place`]).
    Placed { dst: usize, src: usize, len: usize },
    /// Anything, anywhere.
    Run,
}

fn meet(a: (usize, usize), b: (usize, usize)) -> bool {
    a.0 < b.1 && b.0 < a.1
}

/// The bytes `d` reads and writes as a copy or a fill (empty ranges for
/// what it does not).
fn reads_writes(d: &Does) -> Option<((usize, usize), (usize, usize))> {
    match *d {
        Does::Copy { dst, src, len, .. } => Some(((src, src + len), (dst, dst + len))),
        Does::Fill { src, len, .. } => Some(((src, src + len), (0, 0))),
        _ => None,
    }
}

fn touched(ranges: &[(usize, usize)], r: (usize, usize)) -> bool {
    touches(ranges, r.0, r.1)
}

/// The steps of `does` (by place) to be done on the card, in order, each
/// with its level; or why not. All that are asked for, and every copy and
/// fill that is in the way of one that is done there: it writes what that
/// one reads or writes, or reads what it writes, whichever comes first. So
/// what is left on the CPU writes none of their bytes, and reads of them
/// only what a taken copy has not been told to write yet: bytes a step
/// ahead of it reads, in title memory as it is.
///
/// `behind`: for [`BEHIND_PLACED`], the copy at its place and the first step
/// behind it that is in its way.
///
/// Steps of a level are done together, every read before every write; a
/// step that writes what an earlier one reads or writes, or reads what it
/// writes, is of a higher level. Our list does them level by level.
fn plan(does: &[Does], stage: u32, by_order: bool, behind: &mut Option<(usize, usize)>) -> Result<Vec<(usize, u32)>, &'static str> {
    let takes = |d: &Does| match *d {
        Does::Copy { .. } if stage < 2 => Err("a buffer copy (VICTORY_CARD_STEPS=2 does it on the card)"),
        Does::Fill { to: DoesFill::None, .. } => Err("a fill of memory the card cannot be given the bytes of"),
        _ => Ok(()),
    };
    let mut more = Vec::new();
    let (mut has_copy, mut has_placed) = (false, false);
    for (i, d) in does.iter().enumerate() {
        match *d {
            Does::Run => return Err("a step of ours runs"),
            Does::Read { asked: true, .. } => return Err("a texture reads it"),
            Does::Copy { asked, .. } => {
                has_copy = true;
                if asked {
                    more.push(i);
                }
            }
            Does::Fill { asked: true, .. } => more.push(i),
            Does::Placed { .. } => has_placed = true,
            _ => {}
        }
    }
    if more.is_empty() {
        return Ok(Vec::new());
    }
    if !has_copy {
        for &i in &more {
            takes(&does[i])?;
        }
        if more.len() > MOST {
            return Err("too many steps depend on it");
        }
        if has_placed {
            let mut read = Vec::new();
            join_ranges(&mut read, more.iter().filter_map(|&i| reads_writes(&does[i]).map(|(r, _)| r)));
            for (p, d) in does.iter().enumerate() {
                if let Does::Placed { dst, len, .. } = *d
                    && touched(&read, (dst, dst + len))
                {
                    let to = (dst, dst + len);
                    let after = more.partition_point(|&i| i <= p);
                    let found = more[after..]
                        .iter()
                        .copied()
                        .find(|&i| reads_writes(&does[i]).is_some_and(|(r, _)| meet(r, to)));
                    *behind = found.map(|i| (p, i));
                    if !by_order || found.is_some() {
                        return Err(BEHIND_PLACED);
                    }
                }
            }
        }
        return Ok(more.into_iter().map(|i| (i, 0)).collect());
    }
    let mut taken = vec![false; does.len()];
    let mut taken_count = 0usize;
    let (mut read, mut written) = (Vec::new(), Vec::new());
    while !more.is_empty() {
        // (Joined once for the round: one by one the 2,800 fills of a frame
        // sorted the ranges each time, 16 ms of the submitting thread.)
        let (mut reads, mut writes) = (Vec::new(), Vec::new());
        for i in std::mem::take(&mut more) {
            takes(&does[i])?;
            if !taken[i] {
                taken[i] = true;
                taken_count += 1;
            }
            if let Some((r, w)) = reads_writes(&does[i]) {
                if w.0 < w.1 && meet(r, w) {
                    return Err("a copy onto itself");
                }
                reads.push(r);
                writes.push(w);
            }
        }
        join_ranges(&mut read, reads);
        if writes.iter().any(|w| w.0 < w.1) {
            join_ranges(&mut written, writes);
        }
        if taken_count > MOST {
            return Err("too many steps depend on it");
        }
        for (i, d) in does.iter().enumerate() {
            // A fill that cannot be taken is looked at below.
            if taken[i] || matches!(d, Does::Fill { to: DoesFill::None, .. }) {
                continue;
            }
            if let Some((r, w)) = reads_writes(d)
                && (touched(&written, r) || touched(&written, w) || touched(&read, w))
            {
                more.push(i);
            }
        }
    }
    // A copy at its place in a list comes after what is done in front of all
    // of them: as it should after the steps ahead of it, but not after those
    // behind it that read or write its bytes.
    if has_placed {
        for (p, d) in does.iter().enumerate() {
            if let Does::Placed { dst, src, len } = *d
                && (touched(&read, (dst, dst + len)) || touched(&written, (dst, dst + len)) || touched(&written, (src, src + len)))
            {
                let (to, from) = ((dst, dst + len), (src, src + len));
                let in_the_way = |i: usize| {
                    reads_writes(&does[i]).is_some_and(|(r, w)| meet(r, to) || w.0 < w.1 && (meet(w, to) || meet(w, from)))
                };
                let found = (p + 1..does.len()).find(|&i| taken[i] && in_the_way(i));
                *behind = found.map(|i| (p, i));
                if !by_order || found.is_some() {
                    return Err(BEHIND_PLACED);
                }
            }
        }
    }
    let order: Vec<usize> = (0..does.len()).filter(|&i| taken[i]).collect();
    // What stays on the CPU and reads what an earlier taken copy writes
    // would read it too early.
    let mut behind: Vec<(usize, usize)> = Vec::new();
    for (i, d) in does.iter().enumerate() {
        if taken[i] {
            if let Some((_, w)) = reads_writes(d)
                && w.0 < w.1
            {
                join_ranges(&mut behind, [w]);
            }
            continue;
        }
        match *d {
            Does::Read { from, to, .. } if touched(&behind, (from, to)) => {
                return Err("a texture or expanded vertices read what it writes");
            }
            Does::Fill { src, len, .. } if touched(&behind, (src, src + len)) => {
                return Err("a fill of memory the card cannot be given the bytes of reads what it writes");
            }
            _ => {}
        }
    }
    let mut out: Vec<(usize, u32)> = Vec::with_capacity(order.len());
    // The copies among them, which alone put others behind them or have to
    // stand behind others.
    let mut copies: Vec<usize> = Vec::new();
    for &i in &order {
        let Some((r, w)) = reads_writes(&does[i]) else {
            continue;
        };
        let writes = w.0 < w.1;
        let mut level = 0;
        // Behind what writes what this reads or writes, and, if this
        // writes, behind what reads it.
        if writes {
            for k in 0..out.len() {
                let (j, at): (usize, u32) = out[k];
                let Some((jr, jw)) = reads_writes(&does[j]) else {
                    continue;
                };
                if at >= level && (meet(jw, r) || meet(jw, w) || meet(jr, w)) {
                    level = at + 1;
                }
            }
        } else {
            for &k in &copies {
                let (j, at): (usize, u32) = out[k];
                let Some((jr, jw)) = reads_writes(&does[j]) else {
                    continue;
                };
                if at >= level && (meet(jw, r) || meet(jw, w) || meet(jr, w)) {
                    level = at + 1;
                }
            }
        }
        if writes {
            copies.push(out.len());
        }
        out.push((i, level));
    }
    Ok(out)
}

/// Whether a refresh of `does` brings a host copy other than `shadow` up to
/// date in `[from, to)`.
fn elsewhere(does: &[Does], shadow: usize, from: usize, to: usize) -> bool {
    does.iter().any(|d| match *d {
        Does::Refresh { shadow: s, from: a, to: b } => s != shadow && meet((a, b), (from, to)),
        _ => false,
    })
}

/// The host copy that holds `[from, to)` on the card once what `writers`
/// write is there: the one they all write it through, or without any the
/// one shaders would be given.
fn holder(writers: &[Writer], from: usize, to: usize) -> Result<Arc<Shadow>, &'static str> {
    let mut found: Option<&Arc<Shadow>> = None;
    for w in writers.iter().filter(|w| meet((w.from, w.to), (from, to))) {
        match (&w.shadow, found) {
            (None, _) => return Err("a read-back or a value behind a flight is written there"),
            (Some(s), Some(f)) if !Arc::ptr_eq(s, f) => return Err("flights write it through two host copies"),
            (Some(s), _) => found = Some(s),
        }
    }
    let shadow = match found {
        Some(s) => s.clone(),
        None => crate::shadow::find(from as u64, (to - from) as u64).ok_or("no host copy of it")?,
    };
    let (start, len) = shadow.span();
    if shadow.in_place() || (from as u64) < start || to as u64 > start + len {
        return Err("no host copy holds all of it");
    }
    Ok(shadow)
}

/// Interval cache over sorted, disjoint `written` spans (`[(lo, hi)]`), turning
/// sequential ring-buffer `touches` checks in [`does_of`] from `O(log N)` binary
/// searches into `O(1)` range bounds comparisons.
struct TouchesCache<'a> {
    written: &'a [(usize, usize)],
    span: (usize, usize),
    hit: bool,
}

impl<'a> TouchesCache<'a> {
    fn new(written: &'a [(usize, usize)]) -> Self {
        Self {
            written,
            span: (usize::MAX, 0),
            hit: false,
        }
    }

    #[inline]
    fn touches(&mut self, from: usize, to: usize) -> bool {
        if from >= to || self.written.is_empty() {
            return false;
        }
        if self.span.0 <= from && to <= self.span.1 {
            return self.hit;
        }
        let idx = self.written.partition_point(|r| r.1 <= from);
        if let Some(&(w_lo, w_hi)) = self.written.get(idx) {
            if w_lo < to {
                if w_lo <= from && to <= w_hi {
                    self.span = (w_lo, w_hi);
                    self.hit = true;
                }
                return true;
            }
            let gap_lo = if idx > 0 { self.written[idx - 1].1 } else { 0 };
            self.span = (gap_lo, w_lo);
            self.hit = false;
            false
        } else {
            let gap_lo = self.written.last().map_or(0, |r| r.1);
            self.span = (gap_lo, usize::MAX);
            self.hit = false;
            false
        }
    }

    #[inline]
    fn read_blocked(&mut self, src: usize, len: usize) -> bool {
        self.touches(src, src + len) && !fill_is_titles(src, len)
    }

    #[inline]
    fn copy_blocked(&mut self, dst: usize, src: usize, len: usize) -> bool {
        self.read_blocked(src, len) || self.touches(dst, dst + len)
    }
}

/// What the steps of `runs` do, and which step each is (its list by address,
/// its place in it). `written`: what flights may write.
fn does_of(written: &[(usize, usize)], runs: &[&HostList]) -> (Vec<Does>, Vec<(usize, usize)>) {
    // `Does::Refresh` is only consulted by `elsewhere`, which only runs for
    // `Does::Copy`; skip pushing the ~20,000 `Step::Refresh` entries per
    // submission when no `Step::Copy` is present.
    // One list's lock at a time: a submission may name a list twice.
    let mut approx_steps = 0usize;
    let mut keep_refresh = false;
    for list in runs {
        let d = list.deferred();
        if d.has_valid_summary() {
            keep_refresh |= d.has_copy_step;
            approx_steps += d.non_refresh_indices.len();
        } else {
            keep_refresh |= d.copies.iter().any(|step| matches!(step, Step::Copy(..)));
            approx_steps += d.copies.len();
        }
    }
    if keep_refresh {
        approx_steps = approx_steps.max(runs.len() * 64);
    }
    let mut does = Vec::with_capacity(approx_steps);
    let mut steps = Vec::with_capacity(approx_steps);
    let mut cache = TouchesCache::new(written);
    let mut push_step = |run_idx: usize, i: usize, step: &Step| {
        let d = match step {
            &Step::Copy(dst, src, len) => Does::Copy {
                dst,
                src,
                len,
                asked: cache.copy_blocked(dst, src, len),
            },
            Step::Fill(_, src, len, to) => Does::Fill {
                src: *src,
                len: *len,
                asked: cache.read_blocked(*src, *len),
                to: match to {
                    None => DoesFill::None,
                    Some(FillTo::Slot(heap, index)) => DoesFill::Slot(*heap, *index),
                    Some(FillTo::Buffer(_)) => DoesFill::Buffer,
                },
            },
            Step::Texture(staging) => {
                let (at, len) = staging.memory();
                Does::Read {
                    from: at,
                    to: at + len,
                    asked: cache.touches(at, at + len),
                }
            }
            &Step::Plane((at, len), _) => Does::Read {
                from: at,
                to: at.saturating_add(len),
                asked: cache.touches(at, at.saturating_add(len)),
            },
            &Step::Host(_, (from, to)) if from < to => Does::Read { from, to, asked: false },
            Step::Refresh(shadow, at, len) => {
                if !keep_refresh {
                    return;
                }
                Does::Refresh {
                    shadow: Arc::as_ptr(shadow) as usize,
                    from: *at,
                    to: *at + *len,
                }
            }
            Step::Run(_) => Does::Run,
            Step::Placed(p) => Does::Placed { dst: p.dst, src: p.src, len: p.len },
            Step::GpuWrite(..) | Step::Host(..) => return,
        };
        does.push(d);
        steps.push((run_idx, i));
    };
    for (run_idx, &list) in runs.iter().enumerate() {
        let d = list.deferred();
        if !keep_refresh && d.has_valid_summary() {
            for &idx in &d.non_refresh_indices {
                let i = idx as usize;
                push_step(run_idx, i, &d.copies[i]);
            }
        } else {
            for (i, step) in d.copies.iter().enumerate() {
                push_step(run_idx, i, step);
            }
        }
    }
    (does, steps)
}

/// With flights in the air: before which of `runs` the submission is cut so
/// that what reads or writes the bytes of a copy at its place in an earlier
/// list ([`BEHIND_PLACED`]) is done on the card in front of a submission of
/// its own, behind that copy.
pub(super) fn cut_for(runs: &[&HostList]) -> Option<usize> {
    if stage() == 0 || !relay_exact() || !placed_order() || runs.len() < 2 {
        return None;
    }
    // (Most submissions have none.)
    let first = runs.iter().position(|l| {
        let d = l.deferred();
        if d.has_valid_summary() {
            d.has_placed_step
        } else {
            d.copies.iter().any(|s| matches!(s, Step::Placed(_)))
        }
    })?;
    if first + 1 == runs.len() {
        return None;
    }
    let written = line().written.clone();
    blocked_by(&written, runs, false)?;
    let (mut does, steps) = does_of(&written, runs);
    if placed_reads() {
        let mut trial = does.clone();
        if read_behind_placed_inner(&mut trial, &written, false) > 0 && !placed_read_on_cpu(&trial, &written) {
            does = trial;
        }
    }
    let mut behind = None;
    if plan(&does, stage(), true, &mut behind) != Err(BEHIND_PLACED) {
        return None;
    }
    let (placed, reader) = behind?;
    let place = |i: usize| {
        let ptr = std::ptr::from_ref::<HostList>(runs[steps[i].0]) as usize;
        runs.iter().position(|l| std::ptr::from_ref::<HostList>(*l) as usize == ptr)
    };
    let cut = place(placed)? + 1;
    (place(reader)? >= cut).then_some(cut)
}

/// Sorts `writers` by start address and joins overlapping or touching entries
/// that share the same host copy and `copy` flag.
fn compact_writers(writers: &mut Vec<Writer>) {
    let key = |w: &Writer| (w.from, w.shadow.as_ref().map_or(0, |s| Arc::as_ptr(s) as usize), w.copy);
    writers.sort_unstable_by_key(key);
    let mut out: Vec<Writer> = Vec::with_capacity(writers.len());
    for w in writers.drain(..) {
        match out.last_mut() {
            Some(last)
                if w.from <= last.to
                    && last.copy == w.copy
                    && match (&last.shadow, &w.shadow) {
                        (None, None) => true,
                        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                        _ => false,
                    } =>
            {
                last.to = last.to.max(w.to);
            }
            _ => out.push(w),
        }
    }
    *writers = out;
}

/// Maximal conflict-free span `[safe_lo, safe_hi)` containing `[src, end)` for
/// which [`holder`] is guaranteed to return `shadow`.
fn safe_holder_span(writers: &[Writer], src: usize, end: usize, shadow: &Arc<Shadow>) -> Option<(usize, usize)> {
    let (start, slen) = shadow.span();
    let (s_lo, s_hi) = (start as usize, (start + slen) as usize);
    let same = |w: &Writer| w.shadow.as_ref().is_some_and(|s| Arc::ptr_eq(s, shadow));
    let covered = {
        let (mut lo, mut hi) = (usize::MAX, 0usize);
        for w in writers {
            if !same(w) || w.to < s_lo || w.from > s_hi {
                continue;
            }
            if lo == usize::MAX {
                if w.from <= src && w.to > src {
                    (lo, hi) = (w.from, w.to);
                }
            } else if w.from <= hi {
                hi = hi.max(w.to);
            } else {
                break;
            }
        }
        (lo <= src && end <= hi).then_some((lo.max(s_lo), hi.min(s_hi)))
    };
    let (mut safe_lo, mut safe_hi) = if covered == Some((s_lo, s_hi))
        || (crate::shadow::in_buffer(start, slen) == Some((start, slen))
            && !crate::shadow::small_buffer_in(start, slen, slen.saturating_sub(1)))
    {
        (s_lo, s_hi)
    } else {
        covered?
    };
    for w in writers {
        if !same(w) && meet((w.from, w.to), (safe_lo, safe_hi)) {
            if w.to <= src {
                safe_lo = safe_lo.max(w.to);
            } else if w.from >= end {
                safe_hi = safe_hi.min(w.from);
            } else {
                return None;
            }
        }
    }
    (safe_lo <= src && end <= safe_hi).then_some((safe_lo, safe_hi))
}

/// Direct-mapped L1 page cache of 4 KiB title pages proven readable during a
/// submission (`[usize::MAX; 1024]`: zero heap allocation, bijective on 4 MiB
/// contiguous spans).
struct MappedCache {
    slots: [usize; 1024],
    last_page: usize,
}

impl MappedCache {
    const fn new() -> Self {
        Self {
            slots: [usize::MAX; 1024],
            last_page: usize::MAX,
        }
    }
}

/// Whether every page of `[from, to)` can be read (through the kernel:
/// asking Windows walks the page tables, milliseconds in the title's heap).
/// `known`: pages that could be, of the same submission: its fills' places
/// lie eight to a page, and each was read whole to find out.
fn mapped(from: usize, to: usize, known: &mut MappedCache) -> bool {
    const PAGE: usize = 4096;
    (from / PAGE..to.div_ceil(PAGE)).all(|page| {
        if known.last_page == page {
            return true;
        }
        let idx = (page ^ (page >> 12)) & 1023;
        if known.slots[idx] == page {
            known.last_page = page;
            return true;
        }
        let there = read_into((page * PAGE).max(from) as *const u8, &mut [0]);
        if there {
            known.slots[idx] = page;
            known.last_page = page;
        }
        there
    })
}

/// A table by addresses and numbers of ours.
type HashMap<K, V> = std::collections::HashMap<K, V, std::hash::BuildHasherDefault<AddressHash>>;

/// A step done on the card.
struct Op {
    from: (u32, usize),
    len: usize,
    /// Its place in the buffer between, and index into `unique_reads`.
    at: u64,
    read_idx: u32,
    level: u32,
    to: To,
}

/// Coalesces level-0 read-only `unique_reads` (`(from_id, src, len, at, level)`)
/// sharing the same shadow buffer `from_id` and mod-256 byte phase `(src & 255)`
/// across mapped gaps up to `MAX_GAP` bytes, returning `(merged_copies, new_ats)`
/// where each merged copy is `(from_id, span_src, span_len, span_at)` and every
/// `new_ats[idx]` remains 256-byte aligned (`(new_at & 255) == 0`).
fn coalesce_cbv_reads(
    unique_reads: &[(u32, usize, usize, u64, u32)],
    between_cap: u64,
    mut is_mapped: impl FnMut(usize, usize) -> bool,
) -> Option<(Vec<(u32, usize, usize, u64)>, Vec<u64>)> {
    const MAX_GAP: usize = 4096;
    let n = unique_reads.len();
    if n < 2 {
        return None;
    }
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_unstable_by_key(|&idx| {
        let (from_id, src, len, _, _) = unique_reads[idx];
        (from_id, (src & 255) as u8, src, len)
    });
    let mut merged: Vec<(u32, usize, usize, u64)> = Vec::with_capacity(n / 2 + 1);
    let mut new_ats: Vec<u64> = vec![0; n];
    let mut active: Option<(u32, u8, usize, usize, u64)> = None;
    let mut cur_between = 0u64;
    let mut any_merged = false;
    for &idx in &order {
        let (from_id, src, len, _, _) = unique_reads[idx];
        let end_src = src + len;
        let phase = (src & 255) as u8;
        if let Some((cur_from, cur_phase, span_src, span_end, span_at)) = active
            && from_id == cur_from
            && phase == cur_phase
            && src <= span_end + MAX_GAP
        {
            let next_end = span_end.max(end_src);
            let next_bytes = ((next_end - span_src) as u64).next_multiple_of(256);
            if span_at + next_bytes <= between_cap && (src <= span_end || is_mapped(span_end, src)) {
                active = Some((cur_from, cur_phase, span_src, next_end, span_at));
                let new_at = span_at + (src - span_src) as u64;
                debug_assert_eq!(new_at & 255, 0);
                new_ats[idx] = new_at;
                any_merged = true;
                continue;
            }
        }
        if let Some((cur_from, _, span_src, span_end, span_at)) = active {
            let span_len = span_end - span_src;
            merged.push((cur_from, span_src, span_len, span_at));
            cur_between = span_at + (span_len as u64).next_multiple_of(256);
        }
        let need = (len as u64).next_multiple_of(256);
        if cur_between + need > between_cap {
            return None;
        }
        active = Some((from_id, phase, src, end_src, cur_between));
        new_ats[idx] = cur_between;
    }
    if let Some((cur_from, _, span_src, span_end, span_at)) = active {
        merged.push((cur_from, span_src, span_end - span_src, span_at));
    }
    any_merged.then_some((merged, new_ats))
}

enum To {
    /// A host copy (index into `shadows`), and the title address.
    Copy(u32, usize),
    /// A descriptor slot (title heap, slot).
    Slot(usize, u32),
    /// A buffer's beginning.
    Buffer(ID3D12Resource),
}

/// Records a level of what [`stage`] describes into `list` (open): `reads`
/// are copied into `between` (source, offset in it, offset in `between`,
/// bytes), then `writes` out of it (destination, offset in it, offset in
/// `between`, bytes). `between` is left readable as constants (and must be
/// so, unless this is the `first` level), the others in the common state,
/// as the submission's lists expect them.
fn record(
    first: bool,
    list: &ID3D12GraphicsCommandList,
    between: &ID3D12Resource,
    reads: &[(&ID3D12Resource, u64, u64, u64)],
    writes: &[(&ID3D12Resource, u64, u64, u64)],
) {
    let common = D3D12_RESOURCE_STATE_COMMON;
    let (source, dest) = (D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COPY_DEST);
    let mut sources: Vec<&ID3D12Resource> = Vec::new();
    let mut dests: Vec<&ID3D12Resource> = Vec::new();
    for (all, list) in [(reads, &mut sources), (writes, &mut dests)] {
        for &(buffer, ..) in all {
            let raw = buffer.as_raw();
            if list.last().is_some_and(|b| b.as_raw() == raw) {
                continue;
            }
            if !list.iter().any(|b| b.as_raw() == raw) {
                list.push(buffer);
            }
        }
    }
    let both = |b: &ID3D12Resource| dests.iter().any(|d| d.as_raw() == b.as_raw());
    let constants = source | D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER;
    let mut barriers = vec![transition(between, dest, constants)];
    barriers.extend(sources.iter().map(|b| transition(b, source, if both(b) { dest } else { common })));
    let done: Vec<D3D12_RESOURCE_BARRIER> = dests.iter().map(|b| transition(b, dest, common)).collect();
    // SAFETY: an open list; live buffers, and the callers' ranges lie in
    // them. The buffers start in the common state (the list is the first of
    // its call) and are promoted by their first use.
    unsafe {
        if first {
            // What earlier lists' shaders wrote into the buffers read or
            // overwritten here, first.
            let mut uavs: Vec<D3D12_RESOURCE_BARRIER> =
                Vec::with_capacity(sources.len() + dests.len());
            for &b in &sources {
                uavs.push(crate::indirect::uav_barrier_for(b));
            }
            for &b in &dests {
                if !both(b) {
                    uavs.push(crate::indirect::uav_barrier_for(b));
                }
            }
            if !uavs.is_empty() {
                list.ResourceBarrier(&uavs);
            }
        } else {
            list.ResourceBarrier(&[transition(between, constants, dest)]);
        }
        let mut r_idx = 0usize;
        while r_idx < reads.len() {
            let (buffer, offset, at, mut len) = reads[r_idx];
            let raw = buffer.as_raw();
            r_idx += 1;
            while r_idx < reads.len() {
                let (nb, noff, nat, nlen) = reads[r_idx];
                if nb.as_raw() == raw && noff == offset + len && nat == at + len {
                    len += nlen;
                    r_idx += 1;
                } else {
                    break;
                }
            }
            list.CopyBufferRegion(between, at, buffer, offset, len);
        }
        list.ResourceBarrier(&barriers);
        let mut w_idx = 0usize;
        while w_idx < writes.len() {
            let (buffer, offset, at, mut len) = writes[w_idx];
            let raw = buffer.as_raw();
            w_idx += 1;
            while w_idx < writes.len() {
                let (nb, noff, nat, nlen) = writes[w_idx];
                if nb.as_raw() == raw && noff == offset + len && nat == at + len {
                    len += nlen;
                    w_idx += 1;
                } else {
                    break;
                }
            }
            list.CopyBufferRegion(buffer, offset, between, at, len);
        }
        if !done.is_empty() {
            list.ResourceBarrier(&done);
        }
    }
}

/// The list in front of a submission's, and its buffer ([`BETWEEN`] bytes).
struct Own {
    list: HostList,
    between: ID3D12Resource,
    reset_done: bool,
}

// SAFETY: D3D12 objects are free-threaded, and the list is touched by one
// thread at a time (the submitting one until it is sent, then the one that
// lands it, then nobody until it is taken out of `POOL`).
unsafe impl Send for Own {}

/// Those that have landed: closed, their steps dropped.
static POOL: Mutex<Vec<Own>> = Mutex::new(Vec::new());

/// Since the last frame-rate line: fills and copies done on the card, their
/// bytes, submissions that waited instead, refused by a check, and fills that read where a
/// copy at its place ahead of them takes its bytes from ([`read_behind_placed`]).
static DONE: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];

/// What [`Host::card_steps`] took off a submission: the list that does it,
/// for the submission to run first, and the steps the CPU leaves out (their
/// list by address, their place in it).
pub(super) struct Taken {
    own: Own,
    steps: ByCopy<Vec<u32>>,
    copied: Vec<(Arc<Shadow>, usize, usize)>,
}

impl Taken {
    pub(super) fn list(&self) -> &HostList {
        &self.own.list
    }

    /// Sorted step indices of `list` done on the card.
    #[inline]
    pub(super) fn steps_for(&self, list: &HostList) -> &[u32] {
        self.steps
            .get(&(std::ptr::from_ref(list) as usize))
            .map_or(&[], Vec::as_slice)
    }

    /// Whether step `i` of `list` is done by this.
    #[inline]
    pub(super) fn takes(&self, list: &HostList, i: usize) -> bool {
        u32::try_from(i)
            .ok()
            .is_some_and(|step| self.steps_for(list).binary_search(&step).is_ok())
    }

    fn copied(&self) -> impl Iterator<Item = Writer> {
        self.copied.iter().map(|(shadow, from, to)| Writer {
            shadow: Some(shadow.clone()),
            from: *from,
            to: *to,
            copy: true,
        })
    }

    /// The submission has run and landed: defer command list reset to
    /// [`Host::own_list`] so `victory-relay` returns immediately.
    pub(super) fn landed(mut self) {
        self.own.reset_done = false;
        POOL.lock().unwrap_or_else(|e| e.into_inner()).push(self.own);
    }
}

impl Host {
    /// With flights in the air: if what keeps `runs` from being prepared
    /// now is reads of title memory that can all be done on the card
    /// ([`stage`]), the list that does them. `None` if nothing is in the
    /// way or the old wait is due. Under the submission lock.
    pub(super) fn card_steps(&self, runs: &[&HostList]) -> Option<Taken> {
        if stage() == 0 || !relay_exact() {
            return None;
        }
        let (written, copies) = {
            let line = line();
            if line.written.is_empty() {
                return None;
            }
            (line.written.clone(), copies(&line))
        };
        blocked_by(&written, runs, false)?;
        let taken = if copied_read(&copies, runs) {
            Err("a copy done on the card is read through another host copy")
        } else {
            self.take_steps(&written, runs)
        };
        match taken {
            Ok(taken) => taken,
            Err(why) => {
                DONE[3].fetch_add(1, Ordering::Relaxed);
                count_refusal(why);
                #[cfg(feature = "diagnostics")]
                refused(why);
                let _ = why;
                None
            }
        }
    }

    fn take_steps(&self, written: &[(usize, usize)], runs: &[&HostList]) -> Result<Option<Taken>, &'static str> {
        let mut spent = crate::timeline::span("steps on the card: chosen");
        let (mut does, steps) = does_of(written, runs);
        let by_source = placed_reads() && read_behind_placed(&mut does, written) > 0;
        if by_source && placed_read_on_cpu(&does, written) {
            return Err(PLACED_READER);
        }
        let chosen = plan(&does, stage(), placed_order() || by_source, &mut None)?;
        if chosen.is_empty() {
            return Ok(None);
        }
        spent.next("steps on the card: what holds their bytes");
        let mut writers = {
            let line = line();
            let mut all = writers(&line.line);
            all.extend(line.landing.iter().map(|w| Writer {
                shadow: w.shadow.clone(),
                ..*w
            }));
            compact_writers(&mut all);
            all
        };
        let mut ops: Vec<Op> = Vec::with_capacity(chosen.len());
        let mut shadows: Vec<Arc<Shadow>> = Vec::with_capacity(32);
        let mut shadow_ids: ByCopy<u32> = ByCopy::default();
        let intern_shadow = |s: &Arc<Shadow>, shadows: &mut Vec<Arc<Shadow>>, shadow_ids: &mut ByCopy<u32>| -> u32 {
            let key = Arc::as_ptr(s) as usize;
            *shadow_ids.entry(key).or_insert_with(|| {
                let id = shadows.len() as u32;
                shadows.push(s.clone());
                id
            })
        };
        // The places read (host copy id, address, bytes, level): where in the
        // buffer between their bytes are, plus unique `Vacant` reads in order.
        let mut places: HashMap<(u32, usize, usize, u32), (u64, u32)> =
            HashMap::with_capacity_and_hasher(chosen.len().min(4096), Default::default());
        let mut last_place: Option<((u32, usize, usize, u32), (u64, u32))> = None;
        let mut unique_reads: Vec<(u32, usize, usize, u64, u32)> = Vec::with_capacity(chosen.len().min(1024));
        // Some 2,800 fills a frame, of a few hundred places: what holds each
        // is looked for once, as long as no copy is added to the writers.
        let mut held: HashMap<(usize, usize), u32> = HashMap::default();
        let mut held_spans: Vec<(usize, usize, u32)> = Vec::new();
        let mut last_span_idx: Option<usize> = None;
        let mut room = MappedCache::new();
        let mut last_list: Option<(usize, std::sync::MutexGuard<'_, Deferred>)> = None;
        let mut end = 0u64;
        let mut max_level = 0u32;
        let mut has_writes = false;
        for &(i, level) in &chosen {
            let Some(((src, _), (dst, _))) = reads_writes(&does[i]) else {
                continue;
            };
            let (Does::Copy { len, .. } | Does::Fill { len, .. }) = does[i] else {
                continue;
            };
            if len == 0 {
                return Err("nothing to read");
            }
            let resolved_buffer = if matches!(does[i], Does::Fill { to: DoesFill::Buffer, .. }) {
                let (run_idx, step_at) = steps[i];
                if last_list.as_ref().is_none_or(|(idx, _)| *idx != run_idx) {
                    drop(last_list.take());
                    last_list = Some((run_idx, runs[run_idx].deferred()));
                }
                let Some(Step::Fill(_, _, _, Some(FillTo::Buffer(buffer)))) =
                    last_list.as_ref().and_then(|(_, d)| d.copies.get(step_at))
                else {
                    continue;
                };
                Some(buffer.clone())
            } else if matches!(does[i], Does::Fill { to: DoesFill::None, .. }) {
                continue;
            } else {
                None
            };
            let end_src = src + len;
            let from_id = if let Some(idx) = last_span_idx
                && let Some(&(lo, hi, sid)) = held_spans.get(idx)
                && lo <= src
                && end_src <= hi
            {
                sid
            } else if let Some((idx, &(_, _, sid))) = held_spans
                .iter()
                .enumerate()
                .find(|&(_, &(lo, hi, _))| lo <= src && end_src <= hi)
            {
                last_span_idx = Some(idx);
                sid
            } else if let Some(&sid) = held.get(&(src, len)) {
                sid
            } else {
                let from = holder(&writers, src, end_src)?;
                let sid = intern_shadow(&from, &mut shadows, &mut shadow_ids);
                if let Some((lo, hi)) = safe_holder_span(&writers, src, end_src, &from) {
                    last_span_idx = Some(held_spans.len());
                    held_spans.push((lo, hi, sid));
                } else {
                    held.insert((src, len), sid);
                }
                sid
            };
            let place = (from_id, src, len, level);
            let (at, read_idx) = if let Some((prev, val)) = last_place
                && prev == place
            {
                val
            } else {
                let val = match places.entry(place) {
                    std::collections::hash_map::Entry::Occupied(o) => *o.get(),
                    std::collections::hash_map::Entry::Vacant(v) => {
                        if end + len as u64 > BETWEEN {
                            return Err("too much at once");
                        }
                        if !mapped(src, end_src, &mut room) {
                            return Err("not all of what it reads is mapped");
                        }
                        let at = end;
                        end = (end + len as u64).next_multiple_of(256);
                        let read_idx = unique_reads.len() as u32;
                        v.insert((at, read_idx));
                        unique_reads.push((from_id, src, len, at, level));
                        (at, read_idx)
                    }
                };
                last_place = Some((place, val));
                val
            };
            let to = match does[i] {
                Does::Copy { .. } => {
                    let to = holder(&writers, dst, dst + len)?;
                    if elsewhere(&does, Arc::as_ptr(&to) as usize, dst, dst + len) {
                        return Err("another host copy of what it writes is read");
                    }
                    if !mapped(dst, dst + len, &mut room) {
                        return Err("not all of what it writes is mapped");
                    }
                    let to_id = intern_shadow(&to, &mut shadows, &mut shadow_ids);
                    // What the steps behind it read of it is in that host
                    // copy, or nowhere.
                    writers.push(Writer {
                        shadow: Some(to),
                        from: dst,
                        to: dst + len,
                        copy: true,
                    });
                    compact_writers(&mut writers);
                    held.clear();
                    held_spans.clear();
                    last_span_idx = None;
                    has_writes = true;
                    To::Copy(to_id, dst)
                }
                Does::Fill { to: DoesFill::Slot(heap, index), .. } => To::Slot(heap, index),
                Does::Fill { to: DoesFill::Buffer, .. } => {
                    has_writes = true;
                    To::Buffer(resolved_buffer.expect("checked above"))
                }
                _ => continue,
            };
            max_level = max_level.max(level);
            ops.push(Op {
                from: (from_id, src),
                len,
                at,
                read_idx,
                level,
                to,
            });
        }
        drop(last_list);
        spent.next("steps on the card: the list");
        let Some(own) = self.own_list() else {
            return Err("no host list or buffer for it");
        };
        // First every refresh, then the writes: the bytes compared with are
        // the title's. (One step for each host copy, over all that is read of
        // it: a flush brings a copy up to date from the first range asked for
        // to the last, whatever the steps.)
        let mut spans: Vec<Option<(usize, usize)>> = vec![None; shadows.len()];
        for op in &ops {
            let to = match &op.to {
                To::Copy(to_id, dst) => Some((*to_id, *dst)),
                _ => None,
            };
            for (sid, at) in std::iter::once(op.from).chain(to) {
                match &mut spans[sid as usize] {
                    Some((lo, hi)) => (*lo, *hi) = ((*lo).min(at), (*hi).max(at + op.len)),
                    slot @ None => *slot = Some((at, at + op.len)),
                }
            }
        }
        for (sid, span) in spans.into_iter().enumerate() {
            if let Some((from, to)) = span {
                shadows[sid].refresh(&own.list, from as u64, (to - from) as u64);
            }
        }
        let mut copied = Vec::new();
        if has_writes {
            for op in &ops {
                if let To::Copy(to_id, dst) = &op.to {
                    let to = &shadows[*to_id as usize];
                    to.gpu_writes(&own.list, *dst as u64, op.len as u64);
                    copied.push((to.clone(), *dst, *dst + op.len));
                }
            }
        }
        let coalesced = if max_level == 0 && !has_writes && unique_reads.len() >= 2 {
            coalesce_cbv_reads(&unique_reads, BETWEEN, |lo, hi| mapped(lo, hi, &mut room))
        } else {
            None
        };
        if let Some((ref merged, ref new_ats)) = coalesced {
            #[cfg(feature = "diagnostics")]
            {
                end = merged.last().map_or(0, |&(_, _, slen, sat)| sat + (slen as u64).next_multiple_of(256));
            }
            let _ = merged;
            for op in &mut ops {
                op.at = new_ats[op.read_idx as usize];
            }
        }
        #[cfg(feature = "diagnostics")]
        own.list.note_op(|| format!("{} copies of title memory done on the card, {end} bytes (VICTORY_CARD_STEPS)", ops.len()));
        let mut reads = Vec::with_capacity(unique_reads.len());
        let mut writes = Vec::new();
        if let Some((merged, _)) = coalesced {
            for (from_id, span_src, span_len, span_at) in merged {
                let from_shadow = &shadows[from_id as usize];
                reads.push((&from_shadow.buffer, from_shadow.offset(span_src as u64), span_at, span_len as u64));
            }
            record(true, &own.list.list, &own.between, &reads, &[]);
        } else {
            for level in 0..=max_level {
                reads.clear();
                writes.clear();
                for &(from_id, src, len, at, r_level) in &unique_reads {
                    if r_level == level {
                        let from_shadow = &shadows[from_id as usize];
                        reads.push((&from_shadow.buffer, from_shadow.offset(src as u64), at, len as u64));
                    }
                }
                if has_writes {
                    for op in ops.iter().filter(|op| op.level == level) {
                        let len = op.len as u64;
                        match &op.to {
                            To::Copy(to_id, dst) => {
                                let to = &shadows[*to_id as usize];
                                writes.push((&to.buffer, to.offset(*dst as u64), op.at, len));
                            }
                            To::Buffer(buffer) => writes.push((buffer, 0, op.at, len)),
                            To::Slot(..) => {}
                        }
                    }
                }
                record(level == 0, &own.list.list, &own.between, &reads, &writes);
            }
        }
        own.list.close();
        // SAFETY: a live buffer.
        let gpu = unsafe { own.between.GetGPUVirtualAddress() };
        spent.next("steps on the card: the slots");
        // (11,000+ slots a frame in a street, two descriptors each: across the
        // hot `wide` worker pool, a slot always on the same bucket, in the steps' order.)
        let parts = if ops.len() < 384 { 1 } else { (ops.len() / 256).clamp(2, 8) };
        if parts == 1 {
            let mut single: Vec<(usize, u32, u64, u32)> = Vec::with_capacity(ops.len());
            for op in &ops {
                if let To::Slot(heap, index) = &op.to {
                    single.push((*heap, *index, op.at, op.len as u32));
                }
            }
            if !single.is_empty() {
                crate::descriptor::constant_slots_batch(&own.between, gpu, &single);
            }
        } else {
            let mut buckets: Vec<Vec<(usize, u32, u64, u32)>> =
                (0..parts).map(|_| Vec::with_capacity(ops.len() / parts + 16)).collect();
            let mut has_slots = false;
            for op in &ops {
                if let To::Slot(heap, index) = &op.to {
                    has_slots = true;
                    buckets[*index as usize / 4 % parts].push((*heap, *index, op.at, op.len as u32));
                }
            }
            if has_slots {
                buckets.retain(|b| !b.is_empty());
                if buckets.len() == 1 {
                    crate::descriptor::constant_slots_batch(&own.between, gpu, &buckets[0]);
                } else if !buckets.is_empty() {
                    let between = own.between.clone();
                    crate::shadow::wide_each(buckets.len(), move |part| {
                        crate::descriptor::constant_slots_batch(&between, gpu, &buckets[part]);
                    });
                }
            }
        }
        let copies = ops.iter().filter(|op| matches!(op.to, To::Copy(..))).count();
        DONE[0].fetch_add((ops.len() - copies) as u64, Ordering::Relaxed);
        DONE[1].fetch_add(copies as u64, Ordering::Relaxed);
        DONE[2].fetch_add(ops.iter().map(|op| op.len as u64).sum(), Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        noted(&ops, &shadows);
        spent.end();
        let mut by_run: Vec<Vec<u32>> = vec![Vec::new(); runs.len()];
        for &(i, _) in &chosen {
            let (run_idx, step_at) = steps[i];
            if let Ok(step_u32) = u32::try_from(step_at) {
                by_run[run_idx].push(step_u32);
            }
        }
        let mut taken_steps: ByCopy<Vec<u32>> = ByCopy::default();
        for (run_idx, mut run_steps) in by_run.into_iter().enumerate() {
            if run_steps.is_empty() {
                continue;
            }
            let ptr = std::ptr::from_ref::<HostList>(runs[run_idx]) as usize;
            taken_steps.entry(ptr).or_default().append(&mut run_steps);
        }
        for list_steps in taken_steps.values_mut() {
            if !list_steps.is_sorted() {
                list_steps.sort_unstable();
            }
            list_steps.dedup();
        }
        Ok(Some(Taken {
            own,
            steps: taken_steps,
            copied,
        }))
    }

    /// A list of ours open for recording, and its buffer.
    fn own_list(&self) -> Option<Own> {
        let pooled = POOL.lock().unwrap_or_else(|e| e.into_inner()).pop();
        if let Some(mut own) = pooled {
            if !own.reset_done {
                own.list.reset();
            }
            own.reset_done = false;
            return Some(own);
        }
        let between = self.uav_buffer(BETWEEN)?;
        name(&between, || "copies of title memory on the card".into());
        let list = self.new_list().ok()?;
        Some(Own { list, between, reset_done: false })
    }
}

/// Diagnostics: the copies and fills done on the card since the last
/// frame-rate line, by bytes, host copy read and host copy written (start
/// and length; zeros for a fill): how many, and the last title addresses.
#[cfg(feature = "diagnostics")]
type Noted = std::collections::HashMap<(usize, (u64, u64), (u64, u64)), (u64, usize, usize)>;
#[cfg(feature = "diagnostics")]
static NOTED: Mutex<Option<Noted>> = Mutex::new(None);

#[cfg(feature = "diagnostics")]
fn noted(ops: &[Op], shadows: &[Arc<Shadow>]) {
    let mut noted = NOTED.lock().unwrap_or_else(|e| e.into_inner());
    let noted = noted.get_or_insert_with(Default::default);
    for op in ops {
        let (to, dst) = match &op.to {
            To::Copy(to_id, dst) => (shadows[*to_id as usize].span(), *dst),
            To::Slot(..) | To::Buffer(_) => ((0, 0), 0),
        };
        let e = noted.entry((op.len, shadows[op.from.0 as usize].span(), to)).or_default();
        *e = (e.0 + 1, op.from.1, dst);
    }
}

/// Why submissions were refused since the last line, and how often (few a frame: a list is enough).
static REFUSALS: std::sync::Mutex<Vec<(&'static str, u32)>> = std::sync::Mutex::new(Vec::new());

fn count_refusal(why: &'static str) {
    let mut all = REFUSALS.lock().unwrap_or_else(|e| e.into_inner());
    match all.iter_mut().find(|(w, _)| std::ptr::eq(*w, why)) {
        Some((_, n)) => *n += 1,
        None => all.push((why, 1)),
    }
}

/// For the frame-rate line.
pub(super) fn log(frames: f64) {
    if stage() == 0 {
        return;
    }
    let refusals = std::mem::take(&mut *REFUSALS.lock().unwrap_or_else(|e| e.into_inner()));
    if !refusals.is_empty() {
        let all: Vec<String> = refusals.iter().map(|(why, n)| format!("{:.2} {why}", f64::from(*n) / frames)).collect();
        tracing::info!("submissions refused for the card's steps, per frame: {}", all.join("; "));
    }
    let d: Vec<f64> = DONE.iter().map(|d| d.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    tracing::info!(
        "steps done on the card instead of waiting for flights, per frame (VICTORY_CARD_STEPS={}): {:.2} fills, {:.2} buffer \
         copies, {:.1} KB; {:.2} submissions refused and waited; {:.2} fills read where a copy at its place takes its bytes \n         from (VICTORY_PLACED_READS)",
        stage(),
        d[0],
        d[1],
        d[2] / 1024.0,
        d[3],
        d[4],
    );
    #[cfg(feature = "diagnostics")]
    {
        let noted = NOTED.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
        let mut noted: Vec<_> = noted.into_iter().collect();
        noted.sort_unstable_by_key(|(_, e)| std::cmp::Reverse(e.0));
        for ((len, from, to), (n, src, dst)) in noted.into_iter().take(5) {
            let n = n as f64 / frames;
            if to.1 == 0 {
                tracing::info!("done on the card, per frame: {n:.2} fills of {len:#x} bytes from the host copy of {:#x}+{:#x} (last {src:#x})", from.0, from.1);
            } else {
                tracing::info!(
                    "done on the card, per frame: {n:.2} copies of {len:#x} bytes from the host copy of {:#x}+{:#x} (last {src:#x}) \
                     to that of {:#x}+{:#x} (last {dst:#x})",
                    from.0,
                    from.1,
                    to.0,
                    to.1
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn copy(dst: usize, src: usize, len: usize, asked: bool) -> Does {
        Does::Copy { dst, src, len, asked }
    }

    fn fill(src: usize, len: usize, asked: bool) -> Does {
        Does::Fill { src, len, asked, to: DoesFill::Slot(0, 0) }
    }

    fn stuck(src: usize, len: usize) -> Does {
        Does::Fill { src, len, asked: false, to: DoesFill::None }
    }

    /// What is done on the card, as (place, level), in stage 2.
    fn planned(does: &[Does]) -> Vec<(usize, u32)> {
        plan(does, 2, true, &mut None).unwrap()
    }

    /// Only what is asked for is taken, all of it, and a step that stands
    /// in none of their ways stays where it is.
    #[test]
    fn steps_apart_from_one_another_are_taken() {
        let does = [
            copy(1000, 5000, 100, false),
            fill(2000, 64, true),
            Does::Refresh { shadow: 1, from: 0, to: 9000 },
            copy(3000, 6000, 100, true),
            fill(1000, 64, false),
            Does::Read { from: 3100, to: 4000, asked: false },
            stuck(3100, 5),
        ];
        assert_eq!(planned(&does), [(1, 0), (3, 0)]);
        // Two fills of the same bytes.
        assert_eq!(plan(&[fill(0, 64, true), fill(32, 64, true)], 1, true, &mut None), Ok(vec![(0, 0), (1, 0)]));
        assert_eq!(plan(&[fill(0, 64, false)], 1, true, &mut None), Ok(vec![]));
        // Ends that touch are apart.
        let does = [
            copy(1000, 5000, 100, true),
            copy(900, 9000, 100, false),
            copy(1100, 9000, 5, false),
            copy(4900, 9000, 100, false),
        ];
        assert_eq!(planned(&does), [(0, 0)]);
    }

    /// What depends on a taken step, or it on it, is taken too, on the level
    /// the order of the steps asks for.
    #[test]
    fn steps_that_depend_on_one_another_are_taken_in_order() {
        let taken = copy(1000, 5000, 100, true);
        // Reads what it writes, behind and ahead of it.
        assert_eq!(planned(&[taken, fill(1099, 64, false)]), [(0, 0), (1, 1)]);
        assert_eq!(planned(&[fill(1099, 64, false), taken]), [(0, 0), (1, 1)]);
        assert_eq!(planned(&[taken, copy(7000, 1050, 10, false)]), [(0, 0), (1, 1)]);
        // Writes what it reads, and what it writes.
        assert_eq!(planned(&[copy(5099, 9000, 1, false), taken]), [(0, 0), (1, 1)]);
        assert_eq!(planned(&[taken, copy(5099, 9000, 1, false)]), [(0, 0), (1, 1)]);
        assert_eq!(planned(&[taken, copy(999, 9000, 2, false)]), [(0, 0), (1, 1)]);
        // The same list twice.
        assert_eq!(planned(&[taken, taken]), [(0, 0), (1, 1)]);
        // A chain, with steps apart from it in between, and two fills of one
        // copy on one level.
        let does = [
            copy(8000, 7000, 50, false),
            taken,
            copy(2000, 1010, 20, false),
            fill(90_000, 10, false),
            fill(2000, 20, false),
            fill(2010, 20, true),
            copy(1000, 2005, 5, false),
            fill(1000, 100, false),
        ];
        assert_eq!(planned(&does), [(1, 0), (2, 1), (4, 2), (5, 2), (6, 2), (7, 3)]);
        // A fill is in nobody's way.
        assert_eq!(planned(&[taken, fill(5000, 100, false)]), [(0, 0)]);
        // A copy ahead that a taken one only shares its source with.
        assert_eq!(planned(&[copy(7000, 5000, 10, false), taken]), [(1, 0)]);
    }

    /// A copy at its place in a list is in the way of what reads or writes its
    /// bytes behind it, not of what did ahead of it.
    #[test]
    fn copies_at_their_place_stand_in_the_way_of_what_is_behind_them() {
        let placed = Does::Placed { dst: 2000, src: 3000, len: 64 };
        let behind = |does: &[Does]| {
            let mut found = None;
            let refused = plan(does, 2, true, &mut found);
            assert!(refused.is_ok() || found.is_some() && refused == Err(BEHIND_PLACED));
            assert_eq!(plan(does, 2, false, &mut None).is_err(), does.len() > 1 && !matches!(does, [_, Does::Fill { src: 5000, .. }]));
            found
        };
        assert_eq!(behind(&[fill(2032, 64, true), placed]), None);
        assert_eq!(behind(&[placed, fill(2032, 64, true)]), Some((0, 1)));
        assert_eq!(behind(&[placed, fill(5000, 64, true)]), None);
        assert_eq!(behind(&[fill(2000, 8, true), placed, fill(2000, 8, true)]), Some((1, 2)));
        // One that writes what it copies from, and one that writes over it.
        assert_eq!(behind(&[copy(3000, 5000, 8, true), placed]), None);
        assert_eq!(behind(&[placed, copy(3000, 5000, 8, true)]), Some((0, 1)));
        assert_eq!(behind(&[copy(2060, 5000, 8, true), placed]), None);
        assert_eq!(behind(&[placed, copy(2060, 5000, 8, true)]), Some((0, 1)));
    }

    /// Whatever the steps, done level by level (in a level every read
    /// before every write) they read and leave what they read and leave one
    /// after the other, the CPU's steps ahead of all of them.
    #[test]
    fn levels_do_what_the_order_does() {
        let mut seed = 12345u32;
        let mut random = move |n: u32| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (seed >> 16) % n
        };
        let (mut done, mut refused) = (0, 0);
        for _ in 0..4000 {
            let does: Vec<Does> = (0..2 + random(9))
                .map(|_| {
                    let (at, other, len) = (random(60) as usize, random(60) as usize, 1 + random(8) as usize);
                    let asked = random(4) == 0;
                    match random(8) {
                        0..4 => copy(at, other, len, asked),
                        4..6 => fill(at, len, asked),
                        6 => stuck(at, len),
                        _ => Does::Read { from: at, to: at + len, asked: false },
                    }
                })
                .collect();
            let Ok(chosen) = plan(&does, 2, true, &mut None) else {
                refused += 1;
                continue;
            };
            done += 1;
            let start: Vec<u32> = (0..80).collect();
            // One after the other: what each reads, and what is left.
            let mut memory = start.clone();
            let mut wanted = Vec::new();
            for d in &does {
                let (from, to) = match *d {
                    Does::Read { from, to, .. } => (from, to),
                    _ => reads_writes(d).unwrap().0,
                };
                wanted.push(memory[from..to].to_vec());
                if let Does::Copy { dst, src, len, .. } = *d {
                    memory.copy_within(src..src + len, dst);
                }
            }
            // The CPU's, then the card's.
            let mut cpu = start.clone();
            let taken = |i: usize| chosen.iter().any(|c| c.0 == i);
            for (i, d) in does.iter().enumerate().filter(|&(i, _)| !taken(i)) {
                let (from, to) = match *d {
                    Does::Read { from, to, .. } => (from, to),
                    _ => reads_writes(d).unwrap().0,
                };
                assert_eq!(cpu[from..to], wanted[i][..], "step {i} of {does:?}");
                if let Does::Copy { dst, src, len, .. } = *d {
                    cpu.copy_within(src..src + len, dst);
                }
            }
            let mut card = cpu.clone();
            for level in 0..=chosen.iter().map(|c| c.1).max().unwrap_or(0) {
                let of: Vec<usize> = chosen.iter().filter(|c| c.1 == level).map(|c| c.0).collect();
                let before = card.clone();
                for i in of {
                    let ((from, to), (dst, _)) = reads_writes(&does[i]).unwrap();
                    assert_eq!(before[from..to], wanted[i][..], "step {i} of {does:?}: {chosen:?}");
                    if matches!(does[i], Does::Copy { .. }) {
                        card[dst..dst + to - from].copy_from_slice(&before[from..to]);
                    }
                }
            }
            assert_eq!(card, memory, "{does:?}: {chosen:?}");
        }
        assert!(done > 500 && refused > 100, "{done} {refused}");
    }

    /// What cannot be done on the card refuses the lot, where it stands in
    /// the way.
    #[test]
    fn a_fill_behind_a_copy_at_its_place_reads_where_the_copy_does() {
        let fill = |src| Does::Fill { src, len: 0x100, asked: true, to: DoesFill::Slot(1, 7) };
        let mut does = vec![
            fill(0x1000),
            Does::Placed { dst: 0x1000, src: 0x9000, len: 0x200 },
            fill(0x1080),
            fill(0x1180),
        ];
        // Ahead of the copy: as it was. Behind it and inside: from the source. Partly outside: as it was.
        assert_eq!(read_behind_placed(&mut does, &[(0x1000, 0x1200)]), 1);
        assert!(matches!(does[0], Does::Fill { src: 0x1000, to: DoesFill::Slot(1, 7), .. }));
        assert!(matches!(does[2], Does::Fill { src: 0x9080, to: DoesFill::Slot(1, 7), .. }));
        assert!(matches!(does[3], Does::Fill { src: 0x1180, to: DoesFill::Slot(1, 7), .. }));
        // The one partly outside is still in the copy's way; without it nothing is.
        assert_eq!(plan(&does, 2, true, &mut None), Err(BEHIND_PLACED));
        does.pop();
        assert!(plan(&does, 2, true, &mut None).is_ok());
        // A buffer copy between them that writes what the fill reads: left alone.
        let mut does = vec![
            Does::Placed { dst: 0x1000, src: 0x9000, len: 0x200 },
            Does::Copy { dst: 0x1040, src: 0x5000, len: 0x80, asked: false },
            fill(0x1080),
        ];
        assert_eq!(read_behind_placed(&mut does, &[(0x1000, 0x1200)]), 0);
        // Nothing in the air writes any of it: the CPU's fill is right.
        let mut does = vec![Does::Placed { dst: 0x1000, src: 0x9000, len: 0x200 }, Does::Fill { src: 0x1080, len: 0x100, asked: false, to: DoesFill::Slot(1, 7) }];
        assert_eq!(read_behind_placed(&mut does, &[(0x4000, 0x5000)]), 0);
        // Two copies in a row: the bytes are followed back through both.
        let mut does = vec![
            Does::Placed { dst: 0x9000, src: 0x7000, len: 0x200 },
            Does::Placed { dst: 0x1000, src: 0x9000, len: 0x200 },
            fill(0x1080),
        ];
        assert_eq!(read_behind_placed(&mut does, &[(0x1000, 0x1200)]), 1);
        assert!(matches!(does[2], Does::Fill { src: 0x7080, to: DoesFill::Slot(1, 7), .. }));
    }

    #[test]
    fn steps_in_the_way_are_refused() {
        let taken = copy(1000, 5000, 100, true);
        assert!(plan(&[taken, Does::Run], 2, true, &mut None).is_err());
        // A texture that itself waits for flights; a fill that cannot be
        // taken but waits.
        assert!(plan(&[taken, Does::Read { from: 1, to: 2, asked: true }], 2, true, &mut None).is_err());
        assert!(plan(&[Does::Fill { src: 1, len: 1, asked: true, to: DoesFill::None }], 2, true, &mut None).is_err());
        // Reads on the CPU of what it writes: behind it, not ahead of it.
        for read in [Does::Read { from: 900, to: 1001, asked: false }, stuck(1050, 3)] {
            assert!(plan(&[taken, read], 2, true, &mut None).is_err(), "{read:?} behind");
            assert_eq!(planned(&[read, taken]), [(1, 0)], "{read:?} ahead");
        }
        // Also of what is taken along.
        assert!(plan(&[taken, copy(3000, 1000, 10, false), stuck(3005, 1)], 2, true, &mut None).is_err());
        // Into itself, and copies without stage 2.
        assert!(plan(&[copy(1000, 1050, 100, true)], 2, true, &mut None).is_err());
        assert!(plan(&[taken], 1, true, &mut None).is_err());
        assert!(plan(&[fill(1000, 4, true), copy(1000, 5000, 100, false)], 1, true, &mut None).is_err());
    }

    #[test]
    fn a_refresh_of_another_host_copy_is_seen() {
        let does = [Does::Refresh { shadow: 7, from: 100, to: 200 }];
        assert!(!elsewhere(&does, 7, 100, 200));
        assert!(elsewhere(&does, 8, 199, 300));
        assert!(!elsewhere(&does, 8, 200, 300));
    }

    /// A value written behind a flight, or a read-back, is in no host copy
    /// before it lands.
    #[test]
    fn what_no_host_copy_holds_is_refused() {
        let writers = [Writer { shadow: None, from: 100, to: 108, copy: false }];
        assert!(holder(&writers, 104, 120).is_err());
    }

    /// Reads are all before writes, between two buffers and within one, and
    /// the buffers are usable in the lists that follow in the same call.
    #[test]
    fn the_card_copies_what_is_recorded() {
        let Some(host) = host() else {
            return; // no host GPU
        };
        let (a, a_data) = host.shared_buffer(1 << 16).unwrap();
        let (b, b_data) = host.shared_buffer(1 << 16).unwrap();
        // SAFETY: mappings of 64 KiB.
        let (a_bytes, b_bytes) =
            unsafe { (std::slice::from_raw_parts_mut(a_data, 1 << 16), std::slice::from_raw_parts_mut(b_data, 1 << 16)) };
        for (i, (x, y)) in a_bytes.iter_mut().zip(b_bytes.iter_mut()).enumerate() {
            (*x, *y) = (i as u8 ^ (i >> 8) as u8, 0xee);
        }
        let was = a_bytes.to_vec();
        let own = host.own_list().unwrap();
        // Within `a` (there and back), from `a` to `b`, and a read alone.
        record(
            true,
            &own.list.list,
            &own.between,
            &[(&a, 33, 0, 100), (&a, 2000, 256, 100), (&a, 5001, 512, 7), (&a, 9, 1024, 4)],
            &[(&a, 2000, 0, 100), (&a, 33, 256, 100), (&b, 77, 512, 7)],
        );
        // A level behind it, of what it wrote.
        record(false, &own.list.list, &own.between, &[(&b, 77, 2048, 7)], &[(&b, 1077, 2048, 7)]);
        own.list.close();
        // A list behind it that uses the buffers in other ways.
        let next = host.new_list().unwrap();
        let (out, out_data) = host.shared_buffer(1 << 16).unwrap();
        // SAFETY: an open list; live buffers.
        unsafe {
            next.list.CopyBufferRegion(&out, 0, &own.between, 1024, 4);
            next.list.CopyBufferRegion(&b, 4096, &a, 33, 100);
        }
        next.close();
        host.execute(&[&own.list, &next]);
        // With the debug layer (`VICTORY_D3D12_DEBUG=1`, diagnostics).
        assert_eq!(host.log_messages(), None);
        assert_eq!(a_bytes[2000..2100], was[33..133]);
        assert_eq!(a_bytes[33..133], was[2000..2100]);
        assert_eq!(b_bytes[77..84], was[5001..5008]);
        assert_eq!(b_bytes[1077..1084], was[5001..5008]);
        assert_eq!(b_bytes[4096..4196], was[2000..2100]);
        // SAFETY: a mapping of 64 KiB.
        assert_eq!(unsafe { std::slice::from_raw_parts(out_data, 4) }, &was[9..13]);
        assert!(b_bytes[..77].iter().all(|&x| x == 0xee));
        a_bytes[2000..2100].copy_from_slice(&was[2000..2100]);
        a_bytes[33..133].copy_from_slice(&was[33..133]);
        assert_eq!(a_bytes, &was[..]);
        // As the landing does: its next use records anew.
        POOL.lock().unwrap().push(own);
        let own = host.own_list().unwrap();
        own.list.close();
    }

    /// The whole way, in a process of its own with the relay on:
    /// `VICTORY_RELAY=2 VICTORY_CARD_STEPS=2 cargo test -p victory-gpu --lib
    /// card_steps -- --ignored --test-threads=1`. A flight's list writes
    /// part of what the next submission's copy reads, the title wrote the
    /// rest; the copy is done on the card behind the flight, and a second
    /// one reads what the first wrote. Title memory ends as on the CPU.
    #[test]
    #[ignore = "wants VICTORY_RELAY=2 VICTORY_CARD_STEPS=2 and a process of its own"]
    fn a_copy_behind_a_flight_reads_what_the_flight_wrote() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        const LEN: usize = 4 << 20;
        // Without it (`TEST_UNWATCHED=1`) the title's bytes cannot be put in
        // under a flight's writes: the flights that declared them are waited
        // for.
        let write_watch = if std::env::var_os("TEST_UNWATCHED").is_some() { 0 } else { 0x20_0000 };
        let Some(host) = host() else {
            return;
        };
        assert!(relay_exact() && stage() == 2, "set VICTORY_RELAY=2 VICTORY_CARD_STEPS=2");
        // Two title buffers: in the first a copy within it, from it into the
        // second, and back.
        let (title, start) = {
            // SAFETY: memory of our own, never freed.
            let base = unsafe { VirtualAlloc(std::ptr::null(), LEN, MEM_RESERVE | MEM_COMMIT | write_watch, PAGE_READWRITE) }.cast::<u8>();
            assert!(!base.is_null());
            // SAFETY: `LEN` bytes just committed.
            (unsafe { std::slice::from_raw_parts_mut(base, LEN) }, base as usize)
        };
        const HALF: usize = LEN / 2;
        crate::shadow::register(0x1111, start as u64, HALF as u64);
        crate::shadow::register(0x2222, (start + HALF) as u64, HALF as u64);
        let first = crate::shadow::find(start as u64, 64).unwrap();
        let (slow_from, slow_to) = (host.uav_buffer(64 << 20).unwrap(), host.uav_buffer(64 << 20).unwrap());
        let before = DONE[1].load(Ordering::Relaxed);
        let mut lists = Vec::new();
        for round in 0..8usize {
            // The title writes; then a "shader" of a flight writes 300 bytes
            // of what the copy reads, behind some work.
            let seed = |i: usize| (i * 7 + round * 13 + i / 251) as u8;
            for (i, b) in title[4000..6000].iter_mut().enumerate() {
                *b = seed(i);
            }
            let (upload, data) = host.upload_buffer(4096).unwrap();
            for i in 0..300 {
                // SAFETY: inside the mapping.
                unsafe { data.add(i).write(0x80 | (round * 31 + i) as u8) };
            }
            let a = host.new_list().unwrap();
            first.refresh(&a, start as u64, HALF as u64);
            first.gpu_writes(&a, start as u64, HALF as u64);
            // SAFETY: an open list; live buffers.
            unsafe {
                for _ in 0..24 {
                    a.list.CopyBufferRegion(&slow_to, 0, &slow_from, 0, 64 << 20);
                }
                a.list.CopyBufferRegion(&first.buffer, 4500, &upload, 0, 300);
                a.list
                    .ResourceBarrier(&[transition(&first.buffer, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON)]);
            }
            a.close();
            host.execute_own(&a);
            // With the flight in the air, beside what it writes.
            for (i, b) in title[5300..5400].iter_mut().enumerate() {
                *b = seed(1300 + i) ^ 0x5c;
            }
            // Thousands of runs of bytes of its own.
            for b in title[1_700_000..1_708_000].iter_mut().step_by(2) {
                *b = 1 + round as u8;
            }
            // Into the second buffer, and within the first.
            let b = host.new_list().unwrap();
            b.defer_copy((start + HALF + 100) as *mut u8, (start + 4001) as *const u8, 1500);
            b.defer_copy((start + 900_001) as *mut u8, (start + 4400) as *const u8, 777);
            b.defer_copy((start + HALF + 10_000) as *mut u8, (start + 1_700_000) as *const u8, 8000);
            // What depends on them: a copy of the first copy, upload memory
            // filled from that, and the first one's bytes copied over.
            b.defer_copy((start + 1_500_000) as *mut u8, (start + HALF + 600) as *const u8, 700);
            let (staging, staged) = b.upload(host, 4096).unwrap();
            b.defer_fill_buffer(&staging, staged, (start + 1_500_100) as *const u8, 500);
            b.defer_copy((start + HALF + 300) as *mut u8, (start + 8000) as *const u8, 64);
            b.close();
            host.execute_own(&b);
            // What the first wrote, read by the next submission.
            let c = host.new_list().unwrap();
            c.defer_copy((start + 1_200_000) as *mut u8, (start + HALF + 100) as *const u8, 1500);
            c.close();
            let number = host.execute_own(&c);
            settle_now(WHY_SYNC);
            assert!(FINISHED.load(Ordering::Acquire) >= number);
            let wanted: Vec<u8> = (0..2000)
                .map(|i| match i {
                    500..800 => 0x80 | (round * 31 + i - 500) as u8,
                    1300..1400 => seed(i) ^ 0x5c,
                    _ => seed(i),
                })
                .collect();
            assert!(title[4000..6000] == wanted[..], "what the flight wrote, round {round}");
            // (The copy over the first one's bytes came last.)
            let mut over = wanted[1..1501].to_vec();
            over[200..264].fill(0);
            assert!(title[HALF + 100..HALF + 1600] == over[..], "the copy to the other buffer, round {round}");
            assert!(title[1_500_000..1_500_700] == wanted[501..1201], "the copy behind a copy, round {round}");
            // SAFETY: the mapping, which the flight wrote and has landed.
            let staged = unsafe { std::slice::from_raw_parts(staged, 500) };
            assert!(staged == &wanted[601..1101], "the fill behind it, round {round}");
            assert!(title[900_001..900_778] == wanted[400..1177], "the copy within the buffer, round {round}");
            assert!(title[1_200_000..1_201_500] == over[..], "the copy of the copy, round {round}");
            assert!(title[HALF..HALF + 100].iter().all(|&x| x == 0));
            assert!(title[HALF + 1600..HALF + 10_000].iter().all(|&x| x == 0));
            assert!(title[HALF + 18_000..].iter().all(|&x| x == 0));
            let runs = &title[HALF + 10_000..HALF + 18_000];
            assert!(runs.chunks(2).all(|b| b == [1 + round as u8, 0]), "the runs, round {round}");
            a.keep(&upload);
            lists.extend([a, b, c]);
        }
        assert_eq!(host.log_messages(), None);
        let done = DONE[1].load(Ordering::Relaxed) - before;
        eprintln!("{done} of 48 copies were done on the card, {} submissions waited", DONE[3].load(Ordering::Relaxed));
        eprintln!("settles for title memory under shader writes: {}", LATE_STATS[WHY_STALE].load(Ordering::Relaxed));
        assert!(done >= 20, "only {done} copies were done on the card");
    }

    #[test]
    fn coalesce_cbv_reads_preserves_phase_alignment_and_splits_unmapped_gaps() {
        let unique = vec![
            (0u32, 0x1040usize, 64usize, 0u64, 0u32),
            (0, 0x1000, 128, 256, 0),
            (0, 0x1140, 80, 512, 0),
            (0, 0x1080, 64, 768, 0),
            (0, 0x1100, 200, 1024, 0),
            // Same phase (0x40), across an unmapped gap `[0x1800, 0x1900)`: must split.
            (0, 0x1940, 64, 1280, 0),
        ];
        let (merged, new_ats) = coalesce_cbv_reads(&unique, BETWEEN, |lo, hi| !(lo <= 0x1800 && hi > 0x1800))
            .expect("coalesced reads");
        // Phases:
        // - phase 0x00: 0x1000..0x1080 and 0x1100..0x11c8 -> merged [0x1000, 0x11c8) len 0x1c8 (padded 0x200) at 0
        // - phase 0x40: 0x1040..0x1080 and 0x1140..0x1190 -> merged [0x1040, 0x1190) len 0x150 (padded 0x200) at 0x200;
        //               0x1940..0x1980 split across unmapped gap -> [0x1940, 0x1980) len 0x40 (padded 0x100) at 0x400
        // - phase 0x80: 0x1080..0x10c0 -> [0x1080, 0x10c0) len 0x40 at 0x500
        assert_eq!(
            merged,
            vec![
                (0, 0x1000, 0x1c8, 0),
                (0, 0x1040, 0x150, 0x200),
                (0, 0x1940, 0x40, 0x400),
                (0, 0x1080, 0x40, 0x500),
            ]
        );
        for &at in &new_ats {
            assert_eq!(at & 255, 0, "CBV offset {at:#x} must stay 256-byte aligned");
        }
        assert_eq!(new_ats, vec![0x200, 0, 0x300, 0x500, 0x100, 0x400]);
    }

    #[test]
    fn touches_cache_matches_exact_touches_across_gaps_hits_and_straddles() {
        let written = [(1000usize, 2000usize), (4000, 8000), (12000, 12500)];
        let mut cache = TouchesCache::new(&written);
        let probes = [
            (0usize, 500usize),
            (500, 1000),
            (900, 1001),
            (1000, 1480),
            (1480, 1960),
            (1960, 2040),
            (2000, 3000),
            (3000, 4000),
            (3999, 4001),
            (4100, 4580),
            (7900, 8100),
            (8000, 12000),
            (12500, 20000),
            (500, 13000),
            (500, 500),
        ];
        for (a, b) in probes {
            assert_eq!(
                cache.touches(a, b),
                touches(&written, a, b),
                "probe [{a}, {b})"
            );
        }
    }
}
