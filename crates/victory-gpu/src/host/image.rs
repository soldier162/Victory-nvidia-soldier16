//! The image: a host copy of title memory that lies in the card's memory
//! with no CPU side beside it (`VICTORY_IMAGE`, off by default).
//!
//! Where the bytes are, for the parts in this directory:
//!
//! 1. Title memory (PC): the title's CPU writes it.
//! 2. A capture, on the image's own copy queue ([`queue`]): title memory ->
//!    a stage buffer in the card's memory, one bus crossing, no CPU copy.
//! 3. The merge, in a list of ours ahead of a submission's lists (a
//!    "prelude"): stage -> the copy shaders read (LIVE), card to card
//!    ([`passes`]).
//! 4. Shaders read and write LIVE.
//! 5. The gather, in a list of ours behind the submission's lists: the dwords
//!    shaders changed, as (offset, value) pairs in a stream buffer in the
//!    card's memory ([`passes`]).
//! 6. The landing, on the relay thread: the pairs are fetched and written into
//!    title memory, with the gate ([`gate`]) ordering the writes against the
//!    captures.
//!
//! What is here: the gate, the two compute passes, the copy queue, the pool
//! the stage and stream buffers come from, and `model.rs`, the reference the
//! tests hold the passes to. What reads them (the capture, the landing, the
//! submission's wiring) is `ring.rs`, `source.rs`, `probe.rs`, `landing.rs`
//! and `submit.rs`, each with its own module doc.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

use super::send;
use crate::shadow::Shadow;

pub(in crate::host) mod gate;
mod landing;
#[cfg(test)]
mod model;
pub(super) mod passes;
pub(super) mod pool;
mod probe;
pub(super) mod queue;
mod ring;
mod source;
pub(super) mod submit;

// What `Host::submit` and the relay call, as the build spec names them
// (`image::plan`, `image::take`, ...).
pub(super) use submit::{Done, Take, census, done, land, plan, record, take, wait_issued};

/// One copy's share of a stream: `pairs` (offset, value) pairs of 8 bytes
/// each, starting `base` bytes into the stream buffer. The shadow is kept so
/// the landing knows whose title memory the offsets are relative to.
pub(super) struct Stretch {
    pub shadow: Arc<Shadow>,
    /// Bytes into the stream buffer where this copy's pairs begin.
    pub base: u32,
    /// Pairs the copy gave back (at most the stretch's capacity).
    pub pairs: u32,
}

/// The buffer in the card's memory one submission's gather writes pairs into,
/// and which copy has which part of it. Alive from the take that made it
/// until the submission that applied it has landed (then it goes back to a
/// pool).
pub(super) struct Stream {
    pub buffer: ID3D12Resource,
    /// Bytes of `buffer`.
    pub size: u64,
    pub stretches: Vec<Stretch>,
}

/// The order of captures and landings (see `gate.rs`): the streams whose
/// landing is written into title memory and not yet applied to the twins of
/// the copies they belong to are on its list.
pub(super) static GATE: gate::Gate<Arc<Stream>> = gate::Gate::new();

/// Indices into [`STATS`]. Each is a count since the start of the run, added
/// to by the thread named in its line; the periodic line of the image
/// (`log`, with the wiring) prints them per frame.
pub(super) mod stat {
    /// Captures enqueued (submitting thread, `ring::capture`).
    pub const CAPTURES: usize = 0;
    /// Runs captured (submitting thread, `ring::capture`).
    pub const RUNS: usize = 1;
    /// Bytes the copy queue took straight out of our view of title memory
    /// (capture thread, `ring`).
    pub const BYTES_CARD: usize = 2;
    /// Bytes memcpy'd into upload memory first (capture thread, `ring`).
    pub const BYTES_MEMCPY: usize = 3;
    /// Bytes merged by dword, under a declared shader write (submitting
    /// thread, `submit::take`).
    pub const BYTES_WORDS: usize = 4;
    /// Runs that went by memcpy though they lie beside an opened part, outside
    /// what was opened of it (submitting thread, `source::of`).
    pub const RUNS_BESIDE_PART: usize = 5;
    /// Apply dispatches recorded, one per stretch (submitting thread,
    /// `submit::record`).
    pub const APPLIES: usize = 6;
    /// Pairs applied to SEEN (submitting thread, `submit::record`).
    pub const PAIRS_APPLIED: usize = 7;
    /// Gather dispatches recorded (submitting thread,
    /// `landing::record_gather`; relay thread, `landing::land`'s second
    /// gathers).
    pub const GATHERS: usize = 8;
    /// Pairs the gathers gave back, read at the landing (relay thread,
    /// `landing::land`).
    pub const PAIRS: usize = 9;
    /// Pairs whose page of title memory was not there at the landing (relay
    /// thread, `land::words` through `landing::land`).
    pub const PAIRS_NOT_THERE: usize = 10;
    /// Dwords stored into title memory (relay thread, `landing::land`).
    pub const DWORDS_PUT: usize = 11;
    /// Second gathers, for a copy that gave more pairs than its stretch held
    /// (relay thread, `landing::land`).
    pub const OVERFLOWS: usize = 12;
    /// Times the submitting thread waited for the copy fence before writing
    /// title memory itself (submitting thread, `submit::wait_issued`).
    pub const WAITS_TITLE_WRITES: usize = 13;
    /// Microseconds of the plan (submitting thread, `submit::plan`).
    pub const US_PLAN: usize = 14;
    /// Microseconds of `submit::take`, twins and capture enqueue included
    /// (submitting thread).
    pub const US_TAKE: usize = 15;
    /// Microseconds of `submit::record`, the prelude's wait for the capture
    /// included (submitting thread).
    pub const US_RECORD: usize = 16;
    /// Microseconds the gate's lock was waited for or held across a wait
    /// (submitting and relay threads).
    pub const US_GATE: usize = 17;
    /// Microseconds of the landing's writes into title memory (relay thread).
    pub const US_LAND: usize = 18;
    /// Microseconds of the landing's fetch of the pairs, the copy list and
    /// its wait; the second gathers' waits are not in it (relay thread).
    pub const US_FETCH: usize = 19;
    /// Copies refused twins because the budget was reached (submitting
    /// thread, `submit::take`).
    pub const NO_TWINS: usize = 20;
    /// Parts of our view of title memory opened (opener thread, `source`).
    pub const PARTS_OPEN: usize = 21;
    /// MiB of our view of title memory opened (opener thread, `source`).
    pub const MB_OPEN: usize = 22;
    /// Parts the opener refused (opener thread, `source`).
    pub const PARTS_REFUSED: usize = 23;
    /// Bytes of stream buffers made (submitting thread,
    /// `landing::plan_gather`; relay thread, `landing::land`'s second
    /// gathers).
    pub const STREAM_BYTES: usize = 24;
    /// Microseconds spent making twins (submitting thread, `submit::take`).
    pub const TWINS_US: usize = 25;
    /// How many there are.
    pub const COUNT: usize = 26;
}

/// The image's counters, indexed by [`stat`].
pub(super) static STATS: [AtomicU64; stat::COUNT] = [const { AtomicU64::new(0) }; stat::COUNT];

/// Whether the image is on: `VICTORY_IMAGE=1` and the start thread has found
/// everything it needs ([`start`] set `IMAGE_READY`). Read on every thread
/// that decides how a copy is made or a submission is sent.
pub(super) fn on() -> bool {
    crate::shadow::image_mode() == crate::shadow::ImageMode::On
        && crate::shadow::IMAGE_READY.load(Ordering::Acquire)
}

/// The periodic line of the image, beside `crate::port::log` in the frame-rate
/// block: the figures of [`STATS`] and of the copies' counters per frame, since
/// the last line (the counters that only grow, like parts opened and copies
/// refused twins, are printed as they stand). With `VICTORY_IMAGE=1` the image's
/// own line; with `VICTORY_IMAGE=check` the census of what it would take; with
/// the switch unset nothing. `frames` is the number of frames since the last
/// line; a figure of 0 or less prints nothing.
pub(super) fn log(frames: f64) {
    use crate::shadow::{IMAGE_COPIES, IMAGE_STRAYS, ImageMode, image_mode};
    if frames.is_nan() || frames <= 0.0 {
        return;
    }
    match image_mode() {
        ImageMode::Off => {}
        ImageMode::Check => submit::census_line(frames),
        ImageMode::On => {
            // Per frame, and cleared: what the counter did since the last line.
            let n = |i: usize| STATS[i].swap(0, Ordering::Relaxed) as f64 / frames;
            let mb = |i: usize| n(i) / (1 << 20) as f64;
            let ms = |i: usize| n(i) / 1000.0;
            // As they stand, since the start of the run.
            let total = |i: usize| STATS[i].load(Ordering::Relaxed);
            let gauge = |i: usize| IMAGE_COPIES[i].load(Ordering::Relaxed);
            tracing::info!(
                "title memory imaged on the card per frame (VICTORY_IMAGE): {:.1} captures of {:.1} runs, {:.2} MB from opened parts and {:.2} MB by memcpy ({:.1} runs beside an opened part), {:.2} MB merged by dword; {:.1} applies of {:.0} pairs; {:.1} gathers gave {:.0} pairs, {:.0} dwords put into title memory, {:.0} not there, {:.2} second gathers; the submitting thread: {:.2} ms planning, {:.2} ms taking, {:.2} ms recording, {:.2} ms at the gate, {:.1} waits before title writes; the relay: {:.2} ms fetching, {:.2} ms landing; {} imaged copies of {:.1} MB, twins {:.1} MB made in {:.2} ms a frame, {} carded copies made before the image was ready, {} windows promoted late; {} MB of our view opened in {} parts, {} refused; refreshes that reached an imaged copy {} (must be 0), copies refused twins {} (must be 0)",
                n(stat::CAPTURES),
                n(stat::RUNS),
                mb(stat::BYTES_CARD),
                mb(stat::BYTES_MEMCPY),
                n(stat::RUNS_BESIDE_PART),
                mb(stat::BYTES_WORDS),
                n(stat::APPLIES),
                n(stat::PAIRS_APPLIED),
                n(stat::GATHERS),
                n(stat::PAIRS),
                n(stat::DWORDS_PUT),
                n(stat::PAIRS_NOT_THERE),
                n(stat::OVERFLOWS),
                ms(stat::US_PLAN),
                ms(stat::US_TAKE),
                ms(stat::US_RECORD),
                ms(stat::US_GATE),
                n(stat::WAITS_TITLE_WRITES),
                ms(stat::US_FETCH),
                ms(stat::US_LAND),
                gauge(0),
                gauge(1) as f64 / (1 << 20) as f64,
                gauge(2) as f64 / (1 << 20) as f64,
                ms(stat::TWINS_US),
                gauge(3),
                gauge(4),
                total(stat::MB_OPEN),
                total(stat::PARTS_OPEN),
                total(stat::PARTS_REFUSED),
                IMAGE_STRAYS.load(Ordering::Relaxed),
                total(stat::NO_TWINS),
            );
        }
    }
}

/// Starts the image (frame-build 4.12): called once at the end of
/// `host::create()`. Returns at once unless `VICTORY_IMAGE=1` or
/// `VICTORY_IMAGE_PROBE=1`; then it only spawns `victory-image-start`, so the
/// thread creating the host never waits on the driver.
///
/// `VICTORY_IMAGE_PROBE` (`asked_for!`, off by default) runs the probe of
/// `probe.rs` on the start thread and changes nothing else.
pub(super) fn start() {
    let Some((on, probe)) = wanted(
        crate::shadow::image_mode(),
        crate::asked_for!("VICTORY_IMAGE_PROBE"),
    ) else {
        return;
    };
    let spawned = std::thread::Builder::new()
        .name("victory-image-start".into())
        .spawn(move || started(on, probe));
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "no thread to start the image: the layer runs as before");
    }
}

/// What [`start`] is asked for: `(image, probe)`, or `None` when neither
/// switch is set, in which case `start` returns before it spawns a thread or
/// touches the queue.
fn wanted(mode: crate::shadow::ImageMode, probe: bool) -> Option<(bool, bool)> {
    let on = mode == crate::shadow::ImageMode::On;
    (on || probe).then_some((on, probe))
}

/// The start thread, which runs once: waits for the host, makes the copy
/// queue and its two fences, runs the probe if asked and, for
/// `VICTORY_IMAGE=1`, checks what the image needs, makes the two pipelines
/// and the capture thread, waits for the apply pass and sets `IMAGE_READY`.
/// Any step that fails says once what was asked and why the image is off, and
/// leaves the layer on today's path.
fn started(on: bool, probe: bool) {
    // `host()` waits until `create()` has returned: this thread is started
    // from inside it.
    let Some(host) = crate::host::host() else {
        tracing::warn!("the image is off: there is no host device");
        return;
    };
    let Some(copy) = queue::ensure(&host.device) else {
        tracing::warn!("the image is off: its copy queue could not be made");
        return;
    };
    if probe {
        probe::run(host, copy);
    }
    if !on {
        return;
    }
    // What the image does not work with: it needs the relay's landing (the
    // pairs are written into title memory on the relay thread), and the
    // checks that read a copy's CPU side or compare it have no side to read.
    if !crate::host::late() || !crate::host::relay() {
        tracing::warn!(
            "the image is off: it needs the relay (VICTORY_LATE_WAIT and VICTORY_RELAY on)"
        );
        return;
    }
    if crate::host::upcheck::on() {
        tracing::warn!(
            "the image is off: VICTORY_UPCOPY_CHECK=1 reads the CPU side of a copy, which an imaged copy has none of"
        );
        return;
    }
    if crate::picked::on() {
        tracing::warn!(
            "the image is off: VICTORY_PICKED_WRITES is on and it finds writes by comparing a copy's CPU side"
        );
        return;
    }
    if passes::ensure(&host.device).is_none() {
        tracing::warn!("the image is off: its merge and gather passes could not be made");
        return;
    }
    if !ring::start(copy) {
        return;
    }
    // The apply pass is the one `send.rs` makes; with
    // `VICTORY_SEND_PASS_AWAY=1` it is made on another thread and is not
    // there yet. A minute is far longer than a pipeline takes.
    let began = std::time::Instant::now();
    while send::pass(host).is_none() {
        if began.elapsed() > std::time::Duration::from_secs(60) {
            tracing::warn!("the image is off: the apply pass was not made within 60 s");
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    // Until the submission is wired in (frame-build P8) nothing would use it.
    if !submit::WIRED {
        tracing::info!("the image is not wired in this build: the layer runs as before");
        return;
    }
    crate::shadow::IMAGE_READY.store(true, Ordering::Release);
    tracing::info!(
        ms = began.elapsed().as_millis() as u64,
        "the image is ready: copies made from now on are imaged"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// With neither switch set `start` has nothing to do: no thread, no queue.
    #[test]
    fn the_image_is_off_unless_asked_for() {
        use crate::shadow::ImageMode;
        assert_eq!(wanted(ImageMode::Off, false), None);
        assert_eq!(wanted(ImageMode::Check, false), None);
        assert_eq!(wanted(ImageMode::On, false), Some((true, false)));
        assert_eq!(wanted(ImageMode::Off, true), Some((false, true)));
        assert_eq!(wanted(ImageMode::On, true), Some((true, true)));
    }
}
