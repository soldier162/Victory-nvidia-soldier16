//! The card's time by program for every compute dispatch, and for the title's
//! draws by pass (`VICTORY_PROGRAM_STATS=1`; off by default, read once).
//!
//! `VICTORY_BVH_STATS` stamps only the dispatches that walk the ray-tracing
//! structures (`super::call_stamps`, the line's "trace by program"). This is
//! the same mechanism for everything else the title records: a pair of
//! timestamps in the host list around each compute dispatch, keyed by its
//! program (the compute stage's key, printed as the stats lines print it: the
//! last 15 digits of the program's logged hash), and one pair around each run
//! of draws.
//!
//! Why draws go by run and not one by one: some 5,000 draws a frame, two
//! stamps and a resolve each, would be 15,000 commands a frame of our own
//! between the title's, and the resolve after each one keeps the card from
//! overlapping a draw with the next, so the frame measured would not be the
//! frame played. A run is the draws one host list records into one set of
//! targets: it begins at the first draw after the targets change (or after a
//! dispatch, or in a new list) and ends where the targets change again, at a
//! dispatch, or where the list closes. That is the title's pass as the card
//! sees it, a few hundred a frame at most. A run is keyed by its targets
//! (each one's format and size, and the depth target's) and the programs of
//! its first draw, so two passes into the same targets stay apart while
//! their first programs differ; a pass whose first draw changes from frame
//! to frame shows as several rows with the same targets.
//!
//! Where the bytes are: each pair is resolved right after its second stamp
//! into one read-back buffer, mapped once: 16 bytes a pair, card to PC
//! memory. The ring holds [`PAIRS`] pairs; a pair is read when it is used
//! again or at the line, never before `call_stamps::AGE` (8) frames, so its
//! list has run. A pair still too young when its place comes round again is
//! not taken (the line counts those): a stamp is dropped rather than read
//! before the card wrote it.
//!
//! Off, nothing here runs: the callers ask [`on`] (one cached flag) before
//! anything else, and no heap is made.

use std::collections::HashMap;
use std::sync::atomic::{
    AtomicU8, AtomicU64, AtomicUsize,
    Ordering::{Acquire, Relaxed, Release},
};
use std::sync::{Mutex, OnceLock};

use super::call_stamps::{Ring, old_enough, pair_ticks};
use super::{HostList, host};

/// Pairs of the ring: `call_stamps::AGE` (8) frames of 4,096 pairs
/// (dispatches and runs) a frame, 512 KiB of read-back memory and 64 Ki
/// timestamps.
const PAIRS: usize = 32768;
/// A pair not in use, and what each one in use was stamped around.
const FREE: u8 = 0;
const DISPATCH: u8 = 1;
const RUN: u8 = 2;
/// Keys added up apart, at most (both kinds together); the pairs of any
/// further key go under key 0 of their kind.
const KEYS_MOST: usize = 1024;
/// Rows the line prints.
const SHOWN: usize = 25;
/// How often the line is printed.
const EVERY_MS: u64 = 10_000;
/// A dispatch's groups as a pair keeps them: this bit for a direct one, and
/// each axis in [`AXIS_BITS`] bits (x lowest). 0: indirect, the card's.
const GROUPS_DIRECT: u64 = 1 << 63;
const AXIS_BITS: u32 = 21;
const AXIS_MOST: u32 = (1 << AXIS_BITS) - 1;

/// By pair: what it is ([`FREE`] once read), the frame it was recorded in,
/// its key, its dispatch's groups ([`groups_packed`]) and the draws of its
/// run (1 for a dispatch). All but the kind are stored before it.
static KIND_AT: [AtomicU8; PAIRS] = [const { AtomicU8::new(FREE) }; PAIRS];
static FRAME_AT: [AtomicU64; PAIRS] = [const { AtomicU64::new(0) }; PAIRS];
static KEY_AT: [AtomicU64; PAIRS] = [const { AtomicU64::new(0) }; PAIRS];
static GROUPS_AT: [AtomicU64; PAIRS] = [const { AtomicU64::new(0) }; PAIRS];
static COUNT_AT: [AtomicU64; PAIRS] = [const { AtomicU64::new(0) }; PAIRS];

static RING: OnceLock<Option<Ring>> = OnceLock::new();
/// The next pair to hand out.
static NEXT: AtomicUsize = AtomicUsize::new(0);
/// By kind and key since the last line ([`add`]).
static SUMS: Mutex<Option<HashMap<(u8, u64), Sums>>> = Mutex::new(None);
/// What each run's key stands for ([`Pass::text`]), kept for the run; at
/// most [`KEYS_MOST`].
static PASSES: Mutex<Option<HashMap<u64, String>>> = Mutex::new(None);
/// Since the last line: pairs read that the card had not written (or in
/// nonsense order), and stamps not taken because their place in the ring
/// was still too young.
static LOST: AtomicU64 = AtomicU64::new(0);
static SKIPPED: AtomicU64 = AtomicU64::new(0);

/// `VICTORY_PROGRAM_STATS=1` (off; read once). Read with a plain cached
/// flag, not `asked_for!`: a run opened while it is on must be closed while
/// it is on, so the switch cannot change during a run.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PROGRAM_STATS").is_some_and(|v| v == "1"))
}

/// The ring, made on the first stamp (on the recording thread: one query
/// heap and one read-back buffer). None without a host or after a failed
/// creation, which is kept.
fn ring() -> Option<&'static Ring> {
    if let Some(made) = RING.get() {
        return made.as_ref();
    }
    let host = host()?;
    RING.get_or_init(|| {
        let made = host
            .make_stamp_ring(PAIRS)
            .inspect_err(|e| tracing::warn!(error = %e, "card time by program (VICTORY_PROGRAM_STATS): no timestamps"))
            .ok();
        if made.is_some() {
            tracing::info!(
                "card time by program (VICTORY_PROGRAM_STATS): two timestamps around every compute dispatch and every run of draws into one set of targets"
            );
        }
        made
    })
    .as_ref()
}

/// One kind and key's pairs read since the last line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Sums {
    /// Card ticks and pairs.
    ticks: u64,
    pairs: u64,
    /// Dispatches (one a pair) or draws (of the runs).
    items: u64,
    /// Of the dispatches: those whose groups are the card's (indirect),
    /// the groups of the direct ones added up, the first direct one's shape
    /// ([`groups_packed`]; 0 before one) and whether another had another.
    indirect: u64,
    groups: u64,
    shape: u64,
    varied: bool,
}

/// `groups` of a direct dispatch as a pair keeps them, each axis at most
/// [`AXIS_MOST`] (the card runs at most 65,535 an axis); 0 for an indirect
/// one (`None`).
fn groups_packed(groups: Option<[u32; 3]>) -> u64 {
    let Some([x, y, z]) = groups else {
        return 0;
    };
    let axis = |v: u32| u64::from(v.min(AXIS_MOST));
    GROUPS_DIRECT | axis(x) | axis(y) << AXIS_BITS | axis(z) << (2 * AXIS_BITS)
}

/// The groups [`groups_packed`] kept; `None` for an indirect dispatch.
fn groups_unpacked(packed: u64) -> Option<[u32; 3]> {
    if packed & GROUPS_DIRECT == 0 {
        return None;
    }
    let axis = |at: u32| ((packed >> at) & u64::from(AXIS_MOST)) as u32;
    Some([axis(0), axis(AXIS_BITS), axis(2 * AXIS_BITS)])
}

/// Adds one pair of `kind` keyed `key` to `map`: `ticks` of the card's time,
/// a dispatch's `groups` ([`groups_packed`]) or a run's `count` of draws. A
/// key not there yet goes under key 0 of its kind once [`KEYS_MOST`] keys
/// are, so the map stays bounded whatever keys come.
fn add(
    map: &mut HashMap<(u8, u64), Sums>,
    kind: u8,
    key: u64,
    ticks: u64,
    groups: u64,
    count: u64,
) {
    let slot = if map.contains_key(&(kind, key)) || map.len() < KEYS_MOST {
        (kind, key)
    } else {
        (kind, 0)
    };
    let sums = map.entry(slot).or_default();
    sums.ticks = sums.ticks.saturating_add(ticks);
    sums.pairs += 1;
    sums.items = sums.items.saturating_add(count);
    if kind != DISPATCH {
        return;
    }
    match groups_unpacked(groups) {
        Some(shape) => {
            let all = shape
                .iter()
                .fold(1u64, |n, &d| n.saturating_mul(u64::from(d)));
            sums.groups = sums.groups.saturating_add(all);
            if sums.shape == 0 {
                sums.shape = groups;
            } else if sums.shape != groups {
                sums.varied = true;
            }
        }
        None => sums.indirect += 1,
    }
}

/// Reads pair `at` and clears it; the swap of its kind makes the read
/// exclusive, so two threads never count one pair twice. A pair whose
/// second stamp was never recorded (its list was reset first) reads as not
/// written: the read-back words are cleared at every read.
fn take(ring: &Ring, at: usize) {
    if at >= PAIRS {
        return;
    }
    let kind = KIND_AT[at].swap(FREE, Acquire);
    if kind == FREE {
        return;
    }
    // (Acquire above: what was stored before the kind is this pair's.)
    let key = KEY_AT[at].load(Relaxed);
    let groups = GROUPS_AT[at].load(Relaxed);
    let count = COUNT_AT[at].load(Relaxed);
    let (start, end) = ring.read_and_clear(at);
    match pair_ticks(start, end) {
        Some(ticks) => {
            let mut sums = SUMS.lock().unwrap_or_else(|e| e.into_inner());
            add(
                sums.get_or_insert_with(HashMap::new),
                kind,
                key,
                ticks,
                groups,
                count,
            );
        }
        None => {
            LOST.fetch_add(1, Relaxed);
        }
    }
}

/// Takes the next pair for a dispatch or run keyed `key`, recorded in this
/// frame, with a dispatch's `groups` ([`groups_packed`]). None if the
/// timestamps cannot be had, or if the pair whose place comes round is
/// still too young to read (counted).
fn pair_for(kind: u8, key: u64, groups: u64) -> Option<usize> {
    if kind == FREE {
        return None;
    }
    let ring = ring()?;
    let at = NEXT.fetch_add(1, Relaxed) % PAIRS;
    let now = crate::frame::current();
    if KIND_AT[at].load(Acquire) != FREE {
        if !old_enough(FRAME_AT[at].load(Relaxed), now) {
            SKIPPED.fetch_add(1, Relaxed);
            return None;
        }
        take(ring, at);
    }
    FRAME_AT[at].store(now, Relaxed);
    KEY_AT[at].store(key, Relaxed);
    GROUPS_AT[at].store(groups, Relaxed);
    COUNT_AT[at].store(1, Relaxed);
    // (Release: whoever sees the kind sees this pair's frame, key and groups.)
    KIND_AT[at].store(kind, Release);
    Some(at)
}

/// The first stamp of a compute dispatch is in its list; give it back to
/// [`dispatch_end`] once the dispatch is recorded.
#[must_use]
pub(crate) struct Stamp(usize);

/// A compute dispatch of the program keyed `key` is recorded into `list`
/// next, of `groups` groups (`None`: indirect, the card's arguments). The
/// run of draws open in `list` ends here, so its pair does not take in the
/// dispatch; then the dispatch's first stamp. None if no pair can be had.
/// On the thread that records `list`.
pub(crate) fn dispatch_begin(list: &HostList, key: u64, groups: Option<[u32; 3]>) -> Option<Stamp> {
    end_run(list);
    let at = pair_for(DISPATCH, key, groups_packed(groups))?;
    ring()?.begin(list, at);
    Some(Stamp(at))
}

/// The second stamp of the dispatch [`dispatch_begin`] stamped, right after
/// it in the same list, and the pair resolved.
pub(crate) fn dispatch_end(list: &HostList, stamp: Stamp) {
    if let Some(ring) = RING.get().and_then(Option::as_ref) {
        ring.end(list, stamp.0);
    }
}

/// The run of draws a host list has open: its pair and the draws so far.
pub(crate) struct Run {
    at: usize,
    draws: u64,
    /// The frame the pair was recorded in: the pair is this run's only while
    /// its slot still holds that frame (it may have been read and handed on).
    frame: u64,
}

/// What one title list has bound as targets, as a run of its draws is keyed
/// and named: each colour target's format and size, and the depth target's
/// (size 0 by 0 where it is not known). Kept by the draw state
/// (`crate::draw::State`) and set only while [`on`].
#[derive(Default)]
pub(crate) struct Pass {
    /// The targets hashed, for the runs' keys.
    hash: u64,
    colour: Vec<(u32, i32, i32)>,
    depth: Option<(u32, i32, i32)>,
}

/// One step of the keys' hash: a 64-bit multiply and fold, so that the same
/// targets and programs give the same key in every frame and every run.
fn mix(hash: u64, word: u64) -> u64 {
    let x = (hash ^ word)
        .wrapping_add(0x9E37_79B9_7F4A_7C15)
        .wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^ (x >> 31)
}

impl Pass {
    /// The targets are now `colour` and `depth` (format, width, height).
    pub(crate) fn set(
        &mut self,
        colour: impl IntoIterator<Item = (u32, i32, i32)>,
        depth: Option<(u32, i32, i32)>,
    ) {
        self.colour.clear();
        self.colour.extend(colour);
        self.depth = depth;
        let word = |(format, w, h): (u32, i32, i32)| {
            u64::from(format) | u64::from(w as u32 as u16) << 32 | u64::from(h as u32 as u16) << 48
        };
        let mut hash = mix(0, self.colour.len() as u64);
        for &target in &self.colour {
            hash = mix(hash, word(target));
        }
        // (A depth target hashes apart from a colour one of the same format.)
        self.hash = mix(hash, self.depth.map_or(u64::MAX, word));
    }

    /// The key of a run into these targets whose first draw ran `programs`
    /// (its stages' keys, in order); never 0, which holds the keys past the
    /// most kept.
    fn key(&self, programs: impl IntoIterator<Item = u64>) -> u64 {
        programs.into_iter().fold(mix(self.hash, 1), mix).max(1)
    }

    /// How the line names a run into these targets whose first draw ran
    /// `programs`.
    fn text(&self, programs: impl IntoIterator<Item = u64>) -> String {
        let target = |(format, w, h): (u32, i32, i32)| {
            if w > 0 && h > 0 {
                format!("{w}x{h} format {format}")
            } else {
                format!("format {format}")
            }
        };
        let mut into: Vec<String> = self.colour.iter().map(|&t| target(t)).collect();
        if let Some(depth) = self.depth {
            into.push(format!("depth {}", target(depth)));
        }
        let into = if into.is_empty() {
            "no targets".to_string()
        } else {
            into.join(", ")
        };
        let programs: Vec<String> = programs.into_iter().map(program_name).collect();
        let programs = if programs.is_empty() {
            "none known".to_string()
        } else {
            programs.join("/")
        };
        format!("into {into}; first draw {programs}")
    }
}

/// A program as the stats lines name it (as `VICTORY_BVH_STATS`'s trace by
/// program does): the last 15 digits of its logged hash; the key's top bits
/// are not the program's.
fn program_name(key: u64) -> String {
    format!("#{:015x}", key & 0x0FFF_FFFF_FFFF_FFFF)
}

/// A draw of `p` (`None`: its pipeline is not known here) is recorded into
/// `list` next, into the targets `pass` says: it joins the run `list` has
/// open, or opens one keyed by the targets and its programs. On the thread
/// that records `list`.
pub(crate) fn draw(list: &HostList, pass: &Pass, p: Option<&crate::pipeline::host::HostPipeline>) {
    // No ring (no host, or its creation failed): nothing to hash or lock.
    let Some(ring) = ring() else {
        return;
    };
    let mut run = list.program_run.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(open) = run.as_mut() {
        open.draws = open.draws.saturating_add(1);
        return;
    }
    let programs = || {
        p.into_iter()
            .flat_map(|p| p.stages.iter().map(|s| s.shader.key))
    };
    let key = pass.key(programs());
    // Named once a key (the text is made only for a key not yet named).
    {
        let mut names = PASSES.lock().unwrap_or_else(|e| e.into_inner());
        let names = names.get_or_insert_with(HashMap::new);
        if names.len() < KEYS_MOST && !names.contains_key(&key) {
            names.insert(key, pass.text(programs()));
        }
    }
    // With no pair to be had the run still opens, on a placeholder past the
    // ring ([`end_run`] lets it go), so the rest of its draws join it and the
    // pair is asked for, and counted as not taken, once a run.
    let Some(at) = pair_for(RUN, key, 0) else {
        *run = Some(Run {
            at: PAIRS,
            draws: 1,
            frame: 0,
        });
        return;
    };
    ring.begin(list, at);
    *run = Some(Run {
        at,
        draws: 1,
        frame: FRAME_AT[at].load(Relaxed),
    });
}

/// The run of draws `list` has open ends here (the targets change, a
/// dispatch comes, the list closes): its draws are noted with the pair and
/// the second stamp recorded. Nothing without one.
pub(crate) fn end_run(list: &HostList) {
    let Some(run) = list
        .program_run
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
    else {
        return;
    };
    if run.at >= PAIRS {
        return;
    }
    // The slot may have been read and handed to another pair while this
    // list kept the run open (8 frames or more): then it is not ours to
    // write, and the run is lost.
    if KIND_AT[run.at].load(Acquire) != RUN || FRAME_AT[run.at].load(Relaxed) != run.frame {
        LOST.fetch_add(1, Relaxed);
        return;
    }
    COUNT_AT[run.at].store(run.draws, Relaxed);
    if let Some(ring) = RING.get().and_then(Option::as_ref) {
        ring.end(list, run.at);
    }
}

/// `list` is reset: a run still open in it lost its first stamp with the
/// commands, and is let go unended (its pair reads as not written).
pub(crate) fn list_reset(list: &HostList) {
    list.program_run
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
}

/// What the line is said over: frames, the card's clock, the frame's card
/// time if the card meter has it (ms a frame), and the stamps lost and
/// skipped.
struct Window {
    frames: f64,
    ticks_per_ms: f64,
    frame_ms: Option<f64>,
    lost: u64,
    skipped: u64,
}

/// The line's text: a head, then a row each of the [`SHOWN`] kinds and keys
/// with the most card time (the lower kind and key first among equals).
///
/// Each row's milliseconds are an upper bound of the card's time in that
/// program's dispatches, or in that pass's draws: a pair runs from the card
/// writing its first stamp to its second, so work recorded before the
/// first that the card was still running then (a barrier's wait, the
/// previous dispatch draining, a copy) counts in it, and so do our own
/// commands recorded between the two (a run takes in the barriers and
/// copies between its draws). The share is of the frame's card time by the
/// card meter (`crate::cardmeter`: the title's lists and our present
/// copies, read a second after they ran), or, with that meter off, of the
/// time stamped here; the shares need not add up to 100. An indirect
/// execution (`ExecuteIndirect`) counts as one dispatch or one draw however
/// many commands its arguments hold, so "dispatches a frame" and "draws a
/// frame" count recorded calls, not the card's.
fn said(sums: HashMap<(u8, u64), Sums>, names: &HashMap<u64, String>, w: &Window) -> Vec<String> {
    let frames = if w.frames > 0.0 { w.frames } else { 1.0 };
    let ticks_per_ms = if w.ticks_per_ms > 0.0 {
        w.ticks_per_ms
    } else {
        f64::INFINITY
    };
    let ms = |ticks: u64| ticks as f64 / ticks_per_ms / frames;
    let per = |n: u64| n as f64 / frames;
    let mut rows: Vec<((u8, u64), Sums)> = sums.into_iter().collect();
    rows.sort_by(|a, b| b.1.ticks.cmp(&a.1.ticks).then(a.0.cmp(&b.0)));
    // The head: what was stamped, by kind, and what the shares are of.
    let of = |kind: u8| rows.iter().filter(move |r| r.0.0 == kind);
    let total =
        |kind: u8, f: fn(&Sums) -> u64| of(kind).map(|r| f(&r.1)).fold(0u64, u64::saturating_add);
    let stamped = ms(rows
        .iter()
        .map(|r| r.1.ticks)
        .fold(0u64, u64::saturating_add));
    let (frame_ms, source) = match w.frame_ms {
        Some(frame) if frame > 0.0 => (
            frame,
            "by the card meter: the title's lists and our present copies",
        ),
        _ => (
            stamped,
            "the time stamped here; the card meter is off or read nothing",
        ),
    };
    let mut lines = vec![format!(
        "card time by program (VICTORY_PROGRAM_STATS), per frame over {:.0} frames: {stamped:.2} ms stamped, {:.2} in {:.1} compute dispatches \
         of {} programs and {:.2} in {:.1} runs of {:.1} draws into {} passes; the frame's card time {frame_ms:.2} ms ({source}); \
         {} stamps not read, {} not taken (the ring full); the {} most, each an upper bound (it takes in work queued before it), \
         with its part of the frame's card time:",
        frames,
        ms(total(DISPATCH, |s| s.ticks)),
        per(total(DISPATCH, |s| s.pairs)),
        of(DISPATCH).count(),
        ms(total(RUN, |s| s.ticks)),
        per(total(RUN, |s| s.pairs)),
        per(total(RUN, |s| s.items)),
        of(RUN).count(),
        w.lost,
        w.skipped,
        rows.len().min(SHOWN),
    )];
    for ((kind, key), s) in rows.into_iter().take(SHOWN) {
        let here = ms(s.ticks);
        let share = if frame_ms > 0.0 {
            100.0 * here / frame_ms
        } else {
            0.0
        };
        let what = if kind == DISPATCH {
            let name = if key == 0 {
                format!("programs past the {KEYS_MOST} kept apart")
            } else {
                format!("program {}", program_name(key))
            };
            // The groups: one shape, or their mean when shapes vary; the
            // indirect ones' are the card's.
            let direct = s.items.saturating_sub(s.indirect);
            let groups = match groups_unpacked(s.shape) {
                _ if direct == 0 => "groups the card's (indirect)".to_string(),
                Some([x, y, z]) if !s.varied => format!("groups {x}x{y}x{z}"),
                _ => format!(
                    "{:.0} groups a direct dispatch on average (shapes vary)",
                    s.groups as f64 / direct.max(1) as f64
                ),
            };
            let indirect = if s.indirect != 0 && direct != 0 {
                format!(", {:.1} of them indirect", per(s.indirect))
            } else {
                String::new()
            };
            format!(
                "{name}: {:.1} dispatches a frame{indirect}, {groups}",
                per(s.items)
            )
        } else {
            let name = match names.get(&key) {
                _ if key == 0 => "passes past those kept apart".to_string(),
                Some(text) => format!("pass {text}"),
                None => format!("pass #{key:016x}"),
            };
            format!(
                "{name}: {:.1} runs and {:.1} draws a frame",
                per(s.pairs),
                per(s.items)
            )
        };
        lines.push(format!(
            "  card {here:6.2} ms a frame {share:5.1} %: {what}"
        ));
    }
    lines
}

/// When the line was last printed (ms, `crate::host::now_ms`) and the frame
/// then; none before the first call.
static LAST: Mutex<Option<(u64, u64)>> = Mutex::new(None);

/// Every ten seconds while [`on`], the line ([`said`]) of the pairs recorded
/// at least `call_stamps::AGE` (8) frames before: so the numbers are of the
/// ten seconds before last, shifted by those frames. Called from the frame-rate line,
/// on the presenting thread.
pub(crate) fn line() {
    if !on() {
        return;
    }
    let now = super::now_ms();
    let frame = crate::frame::current();
    let (since, first) = {
        let Ok(mut last) = LAST.try_lock() else {
            return;
        };
        match *last {
            Some((at, _)) if now < at.saturating_add(EVERY_MS) => return,
            Some((_, then)) => {
                *last = Some((now, frame));
                (then, false)
            }
            // The first call opens the window: what was gathered before it
            // (loading) is swept and thrown away below, not said.
            None => {
                *last = Some((now, frame));
                (frame, true)
            }
        }
    };
    let Some(ring) = RING.get().and_then(Option::as_ref) else {
        return;
    };
    for at in 0..PAIRS {
        if KIND_AT[at].load(Acquire) != FREE && old_enough(FRAME_AT[at].load(Relaxed), frame) {
            take(ring, at);
        }
    }
    if first {
        SUMS.lock().unwrap_or_else(|e| e.into_inner()).take();
        LOST.swap(0, Relaxed);
        SKIPPED.swap(0, Relaxed);
        let _ = crate::cardmeter::lists_us_for_programs();
        return;
    }
    let sums = SUMS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
        .unwrap_or_default();
    let names = PASSES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .unwrap_or_default();
    let frames = frame.saturating_sub(since).max(1) as f64;
    let window = Window {
        frames,
        ticks_per_ms: ring.ticks_per_ms,
        frame_ms: crate::cardmeter::lists_us_for_programs().map(|us| us as f64 / 1e3 / frames),
        lost: LOST.swap(0, Relaxed),
        skipped: SKIPPED.swap(0, Relaxed),
    };
    for text in said(sums, &names, &window) {
        tracing::info!("{text}");
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::{
        DISPATCH, KEYS_MOST, LAST, PAIRS, Pass, RING, RUN, SHOWN, Sums, Window, add, groups_packed,
        groups_unpacked, line, on, pair_for, said,
    };

    /// A free pair is never handed out, whatever the switch says.
    #[test]
    fn a_free_kind_is_never_a_pair() {
        assert!(pair_for(0, 5, 0).is_none());
        assert!(PAIRS.is_power_of_two());
    }

    /// Without the switch the line returns before anything: no window is
    /// opened, no ring is made, and the card meter's share for it is not
    /// collected.
    #[test]
    fn the_line_is_inert_without_the_switch() {
        // (The test process does not set VICTORY_PROGRAM_STATS.)
        assert!(!on());
        line();
        assert!(LAST.lock().unwrap_or_else(|e| e.into_inner()).is_none());
        assert!(RING.get().is_none());
        assert_eq!(crate::cardmeter::lists_us_for_programs().unwrap_or(0), 0);
    }

    /// A direct dispatch's groups survive the pair, an indirect one has
    /// none, and an axis past what the card runs is held at the most kept.
    #[test]
    fn a_dispatchs_groups_are_kept_with_its_pair() {
        assert_eq!(
            groups_unpacked(groups_packed(Some([160, 90, 1]))),
            Some([160, 90, 1])
        );
        assert_eq!(
            groups_unpacked(groups_packed(Some([0, 0, 0]))),
            Some([0, 0, 0])
        );
        assert_eq!(
            groups_unpacked(groups_packed(Some([65535, 65535, 65535]))),
            Some([65535, 65535, 65535])
        );
        assert_eq!(
            groups_unpacked(groups_packed(Some([u32::MAX, 1, 2]))),
            Some([(1 << 21) - 1, 1, 2])
        );
        assert_eq!(groups_packed(None), 0);
        assert_eq!(groups_unpacked(0), None);
    }

    /// Pairs add up by kind and key: a program's dispatches with their
    /// groups (one shape, or shapes that vary, and the indirect ones apart),
    /// a pass's runs with their draws; keys past the most go under 0 of
    /// their kind, and a kept key still adds to its own.
    #[test]
    fn pairs_add_up_by_program_and_pass() {
        let mut map = HashMap::new();
        add(
            &mut map,
            DISPATCH,
            0xa,
            100,
            groups_packed(Some([8, 4, 1])),
            1,
        );
        add(
            &mut map,
            DISPATCH,
            0xa,
            50,
            groups_packed(Some([8, 4, 1])),
            1,
        );
        assert_eq!(
            map[&(DISPATCH, 0xa)],
            Sums {
                ticks: 150,
                pairs: 2,
                items: 2,
                indirect: 0,
                groups: 64,
                shape: groups_packed(Some([8, 4, 1])),
                varied: false
            }
        );
        add(
            &mut map,
            DISPATCH,
            0xa,
            10,
            groups_packed(Some([2, 1, 1])),
            1,
        );
        add(&mut map, DISPATCH, 0xa, 10, groups_packed(None), 1);
        let a = map[&(DISPATCH, 0xa)];
        assert_eq!(
            (a.ticks, a.pairs, a.items, a.indirect, a.groups, a.varied),
            (170, 4, 4, 1, 66, true)
        );
        // A run of the same key is another row: kinds never mix.
        add(&mut map, RUN, 0xa, 400, 0, 120);
        add(&mut map, RUN, 0xa, 200, 0, 80);
        let run = map[&(RUN, 0xa)];
        assert_eq!(
            (
                run.ticks,
                run.pairs,
                run.items,
                run.indirect,
                run.groups,
                run.shape
            ),
            (600, 2, 200, 0, 0, 0)
        );
        // Fill the map (two keys are kept already): the last two of these
        // go under 0 of their kind, and so do the next new keys of each.
        for key in 0..KEYS_MOST as u64 {
            add(&mut map, DISPATCH, 0x1000 + key, 1, 0, 1);
        }
        assert_eq!(map.len(), KEYS_MOST + 1);
        assert_eq!(
            (map[&(DISPATCH, 0)].ticks, map[&(DISPATCH, 0)].indirect),
            (2, 2)
        );
        add(&mut map, RUN, 0x5555, 7, 0, 3);
        add(
            &mut map,
            DISPATCH,
            0x6666,
            9,
            groups_packed(Some([1, 1, 1])),
            1,
        );
        assert_eq!(map[&(RUN, 0)].items, 3);
        assert_eq!(
            (map[&(DISPATCH, 0)].ticks, map[&(DISPATCH, 0)].pairs),
            (11, 3)
        );
        add(
            &mut map,
            DISPATCH,
            0xa,
            30,
            groups_packed(Some([8, 4, 1])),
            1,
        );
        assert_eq!(map[&(DISPATCH, 0xa)].ticks, 200);
        assert_eq!(map.len(), KEYS_MOST + 2);
        // (Saturating: a stale stamp cannot wrap the sums.)
        add(&mut map, RUN, 0xa, u64::MAX, 0, u64::MAX);
        assert_eq!(
            (map[&(RUN, 0xa)].ticks, map[&(RUN, 0xa)].items),
            (u64::MAX, u64::MAX)
        );
    }

    /// A run's key is the same for the same targets and first programs, and
    /// differs for another target, size, depth or program; it is never 0.
    #[test]
    fn a_runs_key_is_its_targets_and_first_programs() {
        let mut a = Pass::default();
        a.set([(10, 2560, 1440), (28, 2560, 1440)], Some((40, 2560, 1440)));
        let mut b = Pass::default();
        b.set([(10, 2560, 1440), (28, 2560, 1440)], Some((40, 2560, 1440)));
        assert_eq!(a.key([0x11, 0x22]), b.key([0x11, 0x22]));
        assert_ne!(a.key([0x11, 0x22]), a.key([0x11, 0x23]));
        assert_ne!(a.key([0x11, 0x22]), a.key([0x22, 0x11]));
        assert_ne!(a.key([0x11]), a.key([]));
        b.set([(10, 2560, 1440), (28, 1280, 720)], Some((40, 2560, 1440)));
        assert_ne!(a.key([0x11]), b.key([0x11]));
        b.set([(10, 2560, 1440), (28, 2560, 1440)], None);
        assert_ne!(a.key([0x11]), b.key([0x11]));
        // A depth target is not a colour target of the same format and size.
        let mut c = Pass::default();
        c.set([(40, 64, 64)], None);
        let mut d = Pass::default();
        d.set([], Some((40, 64, 64)));
        assert_ne!(c.key([1]), d.key([1]));
        assert_ne!(Pass::default().key([]), 0);
        assert_eq!(
            a.text([0x1234_5678_9abc_def0, 0xf00]),
            "into 2560x1440 format 10, 2560x1440 format 28, depth 2560x1440 format 40; first draw #23456789abcdef0/#000000000000f00"
        );
        assert_eq!(
            Pass::default().text([]),
            "into no targets; first draw none known"
        );
        c.set([(2, 0, 0)], None);
        assert_eq!(c.text([5]), "into format 2; first draw #000000000000005");
    }

    /// The line: a head with the totals by kind and what the shares are of,
    /// then the most card time first, at most the rows shown, each with its
    /// groups or draws.
    #[test]
    fn the_line_says_the_most_card_time_first() {
        let mut map = HashMap::new();
        // Two programs and a pass over 10 frames, 1,000 ticks a millisecond.
        for _ in 0..10 {
            add(
                &mut map,
                DISPATCH,
                0xa,
                3_000,
                groups_packed(Some([160, 90, 1])),
                1,
            );
            add(&mut map, DISPATCH, 0xb, 500, groups_packed(None), 1);
            add(&mut map, RUN, 0xc, 5_000, 0, 830);
        }
        add(
            &mut map,
            DISPATCH,
            0xb,
            500,
            groups_packed(Some([4, 1, 1])),
            1,
        );
        let mut names = HashMap::new();
        names.insert(
            0xc,
            "into 2560x1440 format 10; first draw #00000000000000c".to_string(),
        );
        let window = |frame_ms| Window {
            frames: 10.0,
            ticks_per_ms: 1000.0,
            frame_ms,
            lost: 2,
            skipped: 3,
        };
        let lines = said(map.clone(), &names, &window(Some(23.0)));
        assert_eq!(lines.len(), 4);
        assert!(
            lines[0].starts_with(
                "card time by program (VICTORY_PROGRAM_STATS), per frame over 10 frames: 8.55 ms stamped, 3.55 in 2.1 compute dispatches of 2 programs \
                 and 5.00 in 1.0 runs of 830.0 draws into 1 passes; the frame's card time 23.00 ms (by the card meter"
            ),
            "{}",
            lines[0]
        );
        assert!(
            lines[0].contains("2 stamps not read, 3 not taken (the ring full); the 3 most"),
            "{}",
            lines[0]
        );
        assert_eq!(
            lines[1],
            "  card   5.00 ms a frame  21.7 %: pass into 2560x1440 format 10; first draw #00000000000000c: 1.0 runs and 830.0 draws a frame"
        );
        assert_eq!(
            lines[2],
            "  card   3.00 ms a frame  13.0 %: program #00000000000000a: 1.0 dispatches a frame, groups 160x90x1"
        );
        assert_eq!(
            lines[3],
            "  card   0.55 ms a frame   2.4 %: program #00000000000000b: 1.1 dispatches a frame, 1.0 of them indirect, groups 4x1x1"
        );
        // Without the card meter the shares are of what was stamped.
        let alone = said(map, &names, &window(None));
        assert!(
            alone[0].contains("the frame's card time 8.55 ms (the time stamped here"),
            "{}",
            alone[0]
        );
        assert!(alone[1].contains("5.00 ms a frame  58.5 %"), "{}", alone[1]);
        // Shapes that vary say their mean; all indirect says so; key 0 and an
        // unnamed pass are said as such; past the rows shown nothing is.
        let mut map = HashMap::new();
        add(
            &mut map,
            DISPATCH,
            0xd,
            900,
            groups_packed(Some([10, 1, 1])),
            1,
        );
        add(
            &mut map,
            DISPATCH,
            0xd,
            900,
            groups_packed(Some([30, 1, 1])),
            1,
        );
        add(&mut map, DISPATCH, 0xe, 800, 0, 1);
        add(&mut map, DISPATCH, 0, 700, 0, 1);
        add(&mut map, RUN, 0, 600, 0, 4);
        add(&mut map, RUN, 0xf, 500, 0, 2);
        for key in 0..SHOWN as u64 {
            add(&mut map, RUN, 0x100 + key, 1, 0, 1);
        }
        let lines = said(
            map,
            &HashMap::new(),
            &Window {
                frames: 1.0,
                ticks_per_ms: 1000.0,
                frame_ms: Some(10.0),
                lost: 0,
                skipped: 0,
            },
        );
        assert_eq!(lines.len(), 1 + SHOWN);
        assert!(lines[1].ends_with("program #00000000000000d: 2.0 dispatches a frame, 20 groups a direct dispatch on average (shapes vary)"), "{}", lines[1]);
        assert!(
            lines[2].ends_with(
                "program #00000000000000e: 1.0 dispatches a frame, groups the card's (indirect)"
            ),
            "{}",
            lines[2]
        );
        assert!(lines[3].ends_with(&format!("programs past the {KEYS_MOST} kept apart: 1.0 dispatches a frame, groups the card's (indirect)")), "{}", lines[3]);
        assert!(
            lines[4].ends_with("passes past those kept apart: 1.0 runs and 4.0 draws a frame"),
            "{}",
            lines[4]
        );
        assert!(
            lines[5].ends_with("pass #000000000000000f: 1.0 runs and 2.0 draws a frame"),
            "{}",
            lines[5]
        );
        // Nothing stamped, no clock: a head with zeros, no rows, no NaN.
        let empty = said(
            HashMap::new(),
            &HashMap::new(),
            &Window {
                frames: 0.0,
                ticks_per_ms: 0.0,
                frame_ms: None,
                lost: 0,
                skipped: 0,
            },
        );
        assert_eq!(empty.len(), 1);
        assert!(
            !empty[0].contains("NaN") && !empty[0].contains("inf"),
            "{}",
            empty[0]
        );
    }
}
