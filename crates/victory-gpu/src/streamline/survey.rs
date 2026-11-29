//! The G-buffer survey: whether the guide pass's reading of the title's
//! G-buffer ([`super::guides`]) holds in this run, told from numbers the
//! card counts, before Ray Reconstruction is let draw from it.
//!
//! Why. The reading comes from the title's shaders read offline
//! (docs/dlss.md). A wrong one would not fail anywhere: Ray Reconstruction
//! would take garbage normals and draw a picture that is wrong in ways no
//! log shows. So the reading is put to a test the run itself answers: the
//! normals the reading decodes are compared with the surface normals the
//! depth describes, in view space. If the reading is right, one rotation
//! (the camera's, for normals stored in world space; none for view space)
//! takes the one to the other; if it is wrong, no rotation does.
//!
//! The test. A compute pass ([`SOURCE`]) runs over the render, one thread an
//! 8x8 tile, and sums for the surface pixels: for three decodes of the
//! normals target (the reading's own and the other two layouts the reading
//! knows), the 3x3 sums M of the depth's normal g times the decoded normal d,
//! the six sums C of d times itself and the sums of d; and once the sums of
//! g. Two measures come from them:
//! - The rotation that best takes d to g is R = M * inverse(C) (least
//!   squares). Its columns are where the decoded axes land: a rotation has
//!   three of length one at right angles. Noise in the depth's normal
//!   averages out of M; noise in the decoded one (normal maps) shortens the
//!   columns a little, which the bounds allow for.
//! - The centred alignment ([`Fit::align`]): with the means of g and d taken
//!   off M, the sum of its singular values over the spread of g and of d (the
//!   Procrustes correlation). 1 for a rotation or a reflection, near 0 for
//!   normals unrelated to the depth's. The means are taken off because the
//!   depth's normals face the eye by construction: a decode that is a bias
//!   plus noise would score on M as it stands, and cannot on this. Strong
//!   normal maps on surfaces that face the eye bend R's columns past the
//!   bounds; the alignment still tells the stored decode from the other two
//!   by a wide margin.
//!
//! R's rows (view x, y and z) tell what a fit that is not a rotation is off
//! by: rows x and y alike and z apart, the field of view's scale is not the
//! picture's (the depth's rays are too wide or too narrow); x and y apart,
//! the aspect, or a horizontal angle read as a vertical one. Beside
//! those, the pass counts the sky by the depth's far value, how many
//! reflectance pixels are grey and how many of those are dielectric
//! (at or under code 40), a histogram of the roughness, the albedo's sums,
//! which bits target 0's alpha ever has set and clear, and per shading model
//! (target 0's alpha & 31) its surface pixels and how many of those have a
//! reflectance that is not grey: the log line's other numbers, for the docs,
//! for the guide pass's grey-reflectance models (`VICTORY_RR_GREY_F0`) and
//! for the next reading.
//!
//! The exception to "data the card made stays on the card" (AGENTS.md), and
//! the only read-back of the feature: 1 KB a sample, at most [`SAMPLES`]
//! samples a run that count and [`RECORDED_MOST`] in all, only with
//! `VICTORY_DLSS_RR` on and the survey not switched off. Know your copies:
//! 1. The bytes are on the card: the title's targets and the depth, read
//!    where they are; the pass writes 256 counters into a buffer of ours in
//!    card memory.
//! 2. One hop is added a sample: one buffer copy of 1 KB from that buffer to
//!    a read-back buffer in PC memory, recorded into the title's list behind
//!    the pass. Nothing goes the other way; no pixel leaves the card.
//! 3. The reader is us: a worker of ours (`victory-rr-survey`) maps the
//!    read-back buffer, reads the 1 KB, logs and decides the gate. Nothing
//!    is mapped on a recording thread, and nothing the title runs waits for
//!    it.
//!
//! The gate ([`gate`], [`STATE`]): unconfirmed, Ray Reconstruction does not
//! draw and Super Resolution takes the upscalings; a sample whose own decode
//! fits (a rotation by the bounds, or aligned and clearly ahead of the other
//! two) confirms the reading and Ray Reconstruction draws from the next
//! upscaling. Refuting it takes evidence: another decode clearly ahead of
//! the reading's refutes it at once (the warning names that decode, and the
//! switch that selects it); the reading's own decode unaligned with the
//! depth's surfaces refutes it only on [`REFUTING_IN_A_ROW`] samples in a
//! row, so one scene of glass or one cutscene does not switch Ray
//! Reconstruction off. Refuted, Ray Reconstruction is off for the run. A
//! sample that saw too little (too little surface, too few pixels fitted,
//! decoded normals all one way: a menu, a cutscene, the sky, the sea; or the
//! depth's own normals all one way: glass or a fence across the picture,
//! which the depth has in front of the G-buffer's surfaces) is not counted
//! against [`SAMPLES`] and leaves the refuting row as it was; at most
//! [`RECORDED_MOST`] are recorded a run, counted or not. An undecided sample
//! (a fit neither good nor bad) is taken again [`AGAIN`] upscalings later.
//! After the confirmation one more sample is
//! taken [`TURN`] upscalings later: if its R differs from the first by more
//! than [`TURNED`], the camera turned and the normals turned with it, so
//! they are stored in world space.
//!
//! `VICTORY_RR_SURVEY`: unset, the first sample is taken at the
//! [`FIRST_AT`]-th upscaling that has a G-buffer; `<n>`, at the n-th; `0`,
//! no survey: the reading is trusted and Ray Reconstruction draws at once. A
//! diagnostics switch; no F1 row.
//!
//! Threads. [`gate`] and [`record`] run where [`super::guides::make`] runs
//! (inside the work that records the upscaling into the title's list): a
//! few atomics, and one lock of the buffer pair when a sample is recorded.
//! The pass is compiled on the `victory-guides` worker ([`prepare`]), the
//! buffers are made on workers ahead of need, and the counters are read on
//! `victory-rr-survey`.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering::*};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use super::guides::{self, Normals, Pass, Reading};
use crate::host::HostList;

/// Samples a run at most.
const SAMPLES: u32 = 8;
/// The counters: 256 words of 32 bits.
const WORDS: usize = 256;
const BYTES: u64 = (WORDS * 4) as u64;
/// The upscaling with a G-buffer the first sample is taken at, by default.
const FIRST_AT: u64 = 60;
/// Upscalings after an undecided sample before the next.
const AGAIN: u64 = 300;
/// Upscalings after the confirmation before the sample that tells whether
/// the camera turned the fit.
const TURN: u64 = 1200;
/// How often the worker looks at the read-back buffer, and for how long.
const POLL: Duration = Duration::from_millis(100);
const WAIT: Duration = Duration::from_secs(30);
/// Fixed point of the sums: a product of two components times 64, rounded
/// per tile, two's complement.
const FIXED: f64 = 64.0;
/// Below this share of surface pixels a sample decides nothing (a menu, a
/// sky, a close wall).
const SURFACE_SHARE: f64 = 0.15;
/// The least pixels a fit is made from.
const FITTED_LEAST: u64 = 4096;
/// The smallest eigenvalue of C over its pixel count below which the decoded
/// normals do not span three directions (normals all one way leave a
/// rotation about that way untold). A floor and its walls give about 0.1.
const SPREAD: f64 = 0.02;
/// The R of the turn sample differs from the first by more than this
/// (Frobenius): the fit turned with the camera.
const TURNED: f64 = 0.15;
/// The spread of the depth's own normals over the pixels fitted (1 - |mean
/// g|^2, [`depth_spread`]) under which the depth's surfaces are all one way
/// and the sample saw too little to tell a rotation: glass or a fence across
/// the picture, which the depth has in front of the G-buffer's surfaces, so
/// that no decode is aligned with it. Set from the runs of 28 November 2026
/// (docs/dlss.md, "The first runs with Ray Reconstruction drawing"): the two
/// shots through a fence at the start of the world gave 0.039 and 0.048,
/// every other sample 0.374 to 0.504; halfway is 0.21.
const DEPTH_SPREAD: f64 = 0.21;
/// The centred alignment ([`Fit::align`]) at or over which a decode is
/// aligned with the depth's surfaces, and how far ahead of the best of the
/// other two decodes it must be to be clearly the stored one. Set from the
/// raw-sums lines of the runs of 28 November 2026 (victory-nvidia-play-
/// 20261128-112359-28840.log at 2560x1440, -112906-36520 at 5120x1440,
/// -113346-39044 at 2560x1440 with target dumps, and -113917-9856 with the
/// octahedral reading; the samples are in the tests below): in the samples
/// that count, the stored decode (oct24) gave 0.715 to 0.813 and the wrong
/// decodes 0.148 to 0.298, so ALIGNED sits halfway, 0.51; the stored decode
/// led the best wrong one by 0.474 at the least, and one decode unrelated to
/// the depth led another by 0.122 at the most (the fence shot of the
/// 5120x1440 run), so the margin sits halfway, 0.30.
const ALIGNED: f64 = 0.51;
const ALIGN_MARGIN: f64 = 0.30;
/// Under this alignment a decode has nothing to do with the depth's
/// surfaces. The same samples put that line, halfway between the stored
/// decode's lowest (0.715) and the wrong decodes' highest (0.298), where
/// they put [`ALIGNED`]: one level splits the related from the unrelated,
/// and what is left undecided is told by R's shape alone.
const UNALIGNED: f64 = ALIGNED;
/// Samples in a row whose own decode is unaligned, with no other decode
/// clearly ahead, that refute the reading.
const REFUTING_IN_A_ROW: u32 = 2;
/// Samples recorded a run at most, the ones that saw too little (not
/// counted against [`SAMPLES`]) included.
const RECORDED_MOST: u32 = 4 * SAMPLES;
/// Why Super Resolution takes the upscaling while the gate is shut.
pub(super) const NOT_CONFIRMED: &str = "the G-buffer reading is not confirmed yet (the survey line says when)";

// Where each counter is in the 256 words; the shader is given the same
// numbers as defines ([`layout`]).
const W_TILES: usize = 0;
const W_SURFACE: usize = 1;
const W_SKY: usize = 2;
const W_FITTED: usize = 3;
/// Reflectance pixels with r, g and b within one code, and of those the ones
/// at or under code 40.
const W_GREY: usize = 4;
const W_DARK: usize = 5;
/// Target 0's alpha bits ever set, and ever clear (OR of the complement).
const W_ALPHA_SET: usize = 6;
const W_ALPHA_CLEAR: usize = 7;
/// Eight bins of the roughness as read.
const W_ROUGHNESS: usize = 8;
/// The albedo's r, g, b sums, in codes (times 255).
const W_ALBEDO: usize = 16;
/// The three decodes' sums, [`FIT_WORDS`] each: M row by row (9), then C's
/// xx, yy, zz, xy, xz, yz.
const W_FIT: usize = 32;
const FIT_WORDS: usize = 16;
/// The sums of the depth's normals g (3), then of the decoded normals d of
/// decodes 0, 1 and 2 (3 each), 12 words in the same fixed point: the means
/// the centred alignment takes off M.
const W_MEANS: usize = 80;
/// Surface pixels per shading model (target 0's alpha & 31), 32 words.
const W_MODELS: usize = 96;
/// Of those, per model, the pixels whose reflectance's r, g and b are not
/// within one code (counted only with a reflectance target), 32 words. A
/// model the title's lighting takes red alone for as its reflectance stores
/// something else in green and blue, and shows here as nearly all tinted.
const W_TINTED: usize = 128;
/// The models a sample's line lists: at least this share of the surface.
const MODEL_SHARE: f64 = 0.005;

/// The gate's states ([`STATE`]).
const UNCONFIRMED: u8 = 0;
const CONFIRMED: u8 = 1;
const REFUTED: u8 = 2;
/// Whether Ray Reconstruction may draw from the reading.
static STATE: AtomicU8 = AtomicU8::new(UNCONFIRMED);
/// Upscalings that had a G-buffer, counted by [`gate`].
static SEEN: AtomicU64 = AtomicU64::new(0);
/// The [`SEEN`] count from which the next sample is due (`u64::MAX`: none).
static DUE: AtomicU64 = AtomicU64::new(u64::MAX);
/// A sample is recorded and its counters are not read yet.
static BUSY: AtomicBool = AtomicBool::new(false);
/// Samples counted so far: the recorded ones less those that saw too
/// little.
static TAKEN: AtomicU32 = AtomicU32::new(0);
/// Samples recorded so far, counted or not ([`RECORDED_MOST`]).
static RECORDED: AtomicU32 = AtomicU32::new(0);
/// Samples in a row refuted only by their own decode's low alignment
/// ([`REFUTING_IN_A_ROW`]); any other outcome that counts sets it back to 0.
static REFUTING: AtomicU32 = AtomicU32::new(0);
/// The survey pass (None: it could not be built).
static PASS: OnceLock<Option<Pass>> = OnceLock::new();
/// The order of the three decodes, the reading's own first.
static DECODES: OnceLock<[Normals; 3]> = OnceLock::new();
/// The next sample's buffers, made ahead on a worker, and whether a worker
/// is making them.
static PAIR: Mutex<Option<Pair>> = Mutex::new(None);
static MAKING: AtomicBool = AtomicBool::new(false);
/// The R of the confirming sample, for the turn sample.
static FIRST: Mutex<Option<M3>> = Mutex::new(None);

/// A fresh counter buffer in card memory (zeroed when made, in the common
/// state) and the read-back buffer its counters are copied to.
struct Pair {
    counters: ID3D12Resource,
    read_back: ID3D12Resource,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pair {}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// `VICTORY_RR_SURVEY`'s value: the upscaling the first sample is taken at,
/// or None for no survey (`0`). Unset or empty is [`FIRST_AT`].
fn parse_switch(value: Option<&str>) -> Result<Option<u64>, String> {
    match value.map(str::trim).filter(|v| !v.is_empty()) {
        None => Ok(Some(FIRST_AT)),
        Some("0") => Ok(None),
        Some(v) => v.parse::<u64>().map(Some).map_err(|_| format!("VICTORY_RR_SURVEY={v}")),
    }
}

/// The three decodes for a reading's layout: its own first, then the other
/// two the reading knows, so that a refuted reading can name the one that
/// fits.
fn decodes(own: Normals) -> [Normals; 3] {
    match own {
        Normals::Oct24 => [Normals::Oct24, Normals::Xyz, Normals::Octahedral],
        Normals::Octahedral => [Normals::Octahedral, Normals::Oct24, Normals::Xyz],
        Normals::Xyz => [Normals::Xyz, Normals::Oct24, Normals::Octahedral],
    }
}

/// The `VICTORY_RR_NORMALS` value that selects a layout.
fn name(n: Normals) -> &'static str {
    match n {
        Normals::Oct24 => "oct24",
        Normals::Octahedral => "octahedral",
        Normals::Xyz => "xyz",
    }
}

/// The survey's own lines in front of its source: the three decodes in
/// order and the counters' places.
fn layout(order: [Normals; 3]) -> String {
    let decode = |n: Normals| match n {
        Normals::Oct24 => "decode_oct24",
        Normals::Octahedral => "decode_octahedral",
        Normals::Xyz => "decode_xyz",
    };
    let mut out = String::new();
    for (i, n) in order.into_iter().enumerate() {
        out.push_str(&format!("#define DECODE_{i} {}\n", decode(n)));
    }
    for (name, at) in [
        ("W_TILES", W_TILES),
        ("W_SURFACE", W_SURFACE),
        ("W_SKY", W_SKY),
        ("W_FITTED", W_FITTED),
        ("W_GREY", W_GREY),
        ("W_DARK", W_DARK),
        ("W_ALPHA_SET", W_ALPHA_SET),
        ("W_ALPHA_CLEAR", W_ALPHA_CLEAR),
        ("W_ROUGHNESS", W_ROUGHNESS),
        ("W_ALBEDO", W_ALBEDO),
        ("W_FIT", W_FIT),
        ("FIT_WORDS", FIT_WORDS),
        ("W_MEANS", W_MEANS),
        ("W_MODELS", W_MODELS),
        ("W_TINTED", W_TINTED),
    ] {
        out.push_str(&format!("#define {name} {at}u\n"));
    }
    out
}

/// The whole survey pass for a reading: the guide pass's defines for it,
/// the survey's own, the shared view-space surface code, then the entry.
fn source(r: &Reading) -> String {
    format!("{}{}{}{SOURCE}", guides::defines(r), layout(decodes(r.normals)), guides::VIEW_SURFACE)
}

/// The guide pass is built (the `victory-guides` worker, right after it):
/// reads the switch, compiles the survey pass and makes the first sample's
/// buffers, all on that worker.
pub(super) fn prepare(r: &Reading) {
    let first = match parse_switch(std::env::var("VICTORY_RR_SURVEY").ok().as_deref()) {
        Ok(first) => first,
        Err(e) => {
            tracing::warn!("DLSS Ray Reconstruction: G-buffer survey: {e} is not understood; the first sample is taken at upscaling {FIRST_AT}");
            Some(FIRST_AT)
        }
    };
    let Some(first) = first else {
        // trusted: the gate is open from the start and nothing is sampled
        STATE.store(CONFIRMED, Release);
        let _ = PASS.set(None);
        tracing::info!("DLSS Ray Reconstruction: G-buffer survey off (VICTORY_RR_SURVEY=0): the reading is trusted and Ray Reconstruction draws at once");
        return;
    };
    let order = decodes(r.normals);
    let _ = DECODES.set(order);
    match guides::pipeline(&source(r)) {
        Ok(pass) => {
            let _ = PASS.set(Some(pass));
            fill_pair();
            DUE.store(first.max(1), Release);
            tracing::info!(
                "DLSS Ray Reconstruction: G-buffer survey: the pass is built; the first sample is taken at upscaling {} with a G-buffer, and until a sample confirms the reading Super Resolution draws (VICTORY_RR_SURVEY=0 trusts it)",
                first.max(1)
            );
        }
        Err(e) => {
            let _ = PASS.set(None);
            tracing::warn!(error = %e, "DLSS Ray Reconstruction: G-buffer survey: the pass could not be built, so the reading cannot be confirmed and Super Resolution does every upscaling (VICTORY_RR_SURVEY=0 trusts the reading)");
        }
    }
}

/// An upscaling has a G-buffer (where [`super::guides::make`] runs): counts
/// it, and says whether Ray Reconstruction may draw from the reading and
/// whether a sample is due. A few atomic operations, no lock.
pub(super) fn gate() -> (bool, bool) {
    let seen = SEEN.fetch_add(1, Relaxed) + 1;
    let draw = STATE.load(Acquire) == CONFIRMED;
    let sample = seen >= DUE.load(Acquire)
        && !BUSY.load(Acquire)
        && TAKEN.load(Relaxed) < SAMPLES
        && RECORDED.load(Relaxed) < RECORDED_MOST
        && PASS.get().is_some_and(Option::is_some);
    (draw, sample)
}

/// Makes the next sample's buffers here (a worker): a counter buffer of the
/// host's own unordered-access kind (new, zeroed, its memory there) and a
/// read-back buffer, both 1 KB.
fn fill_pair() {
    if MAKING.swap(true, AcqRel) {
        return;
    }
    if lock(&PAIR).is_none() {
        let made = crate::host::host().and_then(|h| Some(Pair { counters: h.uav_buffer(BYTES)?, read_back: h.read_back_buffer(BYTES)? }));
        match made {
            Some(pair) => *lock(&PAIR) = Some(pair),
            None => tracing::warn!("DLSS Ray Reconstruction: G-buffer survey: no buffers for the next sample (tried again when one is due)"),
        }
    }
    MAKING.store(false, Release);
}

/// [`fill_pair`] on a worker, for a thread the title may wait on.
fn make_pair() {
    if MAKING.load(Acquire) {
        return;
    }
    let spawned = std::thread::Builder::new().name("victory-rr-survey-buffers".into()).spawn(fill_pair);
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "DLSS Ray Reconstruction: G-buffer survey: no thread to make its buffers");
    }
}

/// Records a sample into `host`, the title's list, whose descriptor heap is
/// the guide pass's already: the survey pass over `size` with the eight
/// constants of the guide pass (`words`) and its set of the title's targets
/// and the depth (`table`, t0..t4), a barrier, the copy of the counters to
/// the read-back buffer; then a worker waits for them. `albedo` is how the
/// guide pass reads the albedo (through an sRGB view, decoded by the shader),
/// for the line. Whether it recorded (the caller replays the list's state
/// either way, as the heap is ours).
pub(super) fn record(host: &HostList, table: D3D12_GPU_DESCRIPTOR_HANDLE, words: &[u32; 8], size: [u32; 2], albedo: [bool; 2]) -> bool {
    let Some(pass) = PASS.get().and_then(Option::as_ref) else { return false };
    if size.contains(&0) {
        return false;
    }
    if BUSY.swap(true, AcqRel) {
        return false;
    }
    let Some(pair) = lock(&PAIR).take() else {
        // not made yet (or the last try failed): made off this thread, and
        // the sample stays due
        BUSY.store(false, Release);
        make_pair();
        return false;
    };
    let tiles = [size[0].div_ceil(8), size[1].div_ceil(8)];
    let sample = TAKEN.fetch_add(1, Relaxed) + 1;
    // every recorded sample, counted or not, against the run's bound; its
    // number there is logged beside the counted one, which a sample that saw
    // too little gives back (so two lines can share a counted number, never
    // a recorded one)
    let record = RECORDED.fetch_add(1, Relaxed) + 1;
    let l = &host.list;
    let states = |from, to| [crate::host::transition(&pair.counters, from, to)];
    // SAFETY: an open list; the heap set by the caller holds the table; the
    // root signature declares the eight constants, the table and the root
    // unordered-access view set here; both buffers are held by the list.
    unsafe {
        l.SetComputeRootSignature(&pass.root);
        l.SetPipelineState(&pass.pipeline);
        l.SetComputeRoot32BitConstants(0, words.len() as u32, words.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(1, table);
        // a new buffer is in the common state (and every buffer is again at
        // the end of a submission)
        l.ResourceBarrier(&states(D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS));
        l.SetComputeRootUnorderedAccessView(2, pair.counters.GetGPUVirtualAddress());
        l.Dispatch(tiles[0], tiles[1], 1);
        l.ResourceBarrier(&states(D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE));
        l.CopyBufferRegion(&pair.read_back, 0, &pair.counters, 0, BYTES);
    }
    host.keep(&pair.counters);
    host.keep(&pair.read_back);
    let expected = u64::from(tiles[0]) * u64::from(tiles[1]);
    let read_back = pair.read_back;
    let spawned = std::thread::Builder::new()
        .name("victory-rr-survey".into())
        .spawn(move || collect(read_back, Sample { index: sample, record, size, expected, albedo }));
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "DLSS Ray Reconstruction: G-buffer survey: no thread to read the sample; the next is taken {AGAIN} upscalings later");
        DUE.store(SEEN.load(Relaxed).saturating_add(AGAIN), Release);
        BUSY.store(false, Release);
    }
    true
}

/// What the worker knows of the sample it waits for.
struct Sample {
    /// The counted number (of [`SAMPLES`]), given back if the sample saw too
    /// little.
    index: u32,
    /// The recorded number (of [`RECORDED_MOST`]), never given back: what
    /// pairs a sample's lines in a log.
    record: u32,
    size: [u32; 2],
    /// Tiles the pass runs over: the count it adds when it is done.
    expected: u64,
    albedo: [bool; 2],
}

/// The 256 counters as they are in `read_back` now: mapped, copied out (1
/// KB), unmapped. None when it cannot be mapped.
fn read(read_back: &ID3D12Resource) -> Option<[u32; WORDS]> {
    let mut at = std::ptr::null_mut();
    let range = D3D12_RANGE { Begin: 0, End: BYTES as usize };
    // SAFETY: a read-back buffer of BYTES bytes; the mapped range is read
    // whole as 256 words (unaligned-safe), and nothing is written to it.
    unsafe {
        read_back.Map(0, Some(&range), Some(&mut at)).ok()?;
        if at.is_null() {
            read_back.Unmap(0, Some(&D3D12_RANGE::default()));
            return None;
        }
        let words = std::ptr::read_unaligned(at.cast::<[u32; WORDS]>());
        read_back.Unmap(0, Some(&D3D12_RANGE::default()));
        Some(words)
    }
}

/// The worker of a sample: waits for its counters (the tile count equal to
/// the expected one on two reads in a row), then logs and decides.
fn collect(read_back: ID3D12Resource, sample: Sample) {
    let until = Instant::now() + WAIT;
    let mut before = None;
    let words = loop {
        std::thread::sleep(POLL);
        let Some(words) = read(&read_back) else { break None };
        let tiles = u64::from(words[W_TILES]);
        if tiles == sample.expected && before == Some(tiles) {
            break Some(words);
        }
        before = Some(tiles);
        if Instant::now() >= until {
            break None;
        }
    };
    drop(read_back);
    match words {
        Some(words) => conclude(&words, &sample),
        None => {
            tracing::info!(
                "DLSS Ray Reconstruction: G-buffer survey sample {} (record {}/{RECORDED_MOST}): its counters did not arrive in {} s (the list may not have run, or ran twice); the next is taken {AGAIN} upscalings later",
                sample.index,
                sample.record,
                WAIT.as_secs()
            );
            again();
        }
    }
    finish();
}

/// The next sample [`AGAIN`] upscalings from now.
fn again() {
    DUE.store(SEEN.load(Relaxed).saturating_add(AGAIN), Release);
}

/// A sample is over: says so when none is left, frees the gate for the next
/// and makes its buffers.
fn finish() {
    let due = DUE.load(Acquire);
    // none left: the counted samples are used up, or the recorded ones
    // (those that saw too little included)
    let recorded = RECORDED.load(Relaxed);
    if due != u64::MAX && (TAKEN.load(Relaxed) >= SAMPLES || recorded >= RECORDED_MOST) {
        DUE.store(u64::MAX, Release);
        if STATE.load(Acquire) == UNCONFIRMED {
            tracing::warn!(
                "DLSS Ray Reconstruction: G-buffer survey: no sample of {SAMPLES} decided ({recorded} of at most {RECORDED_MOST} recorded, the ones that saw too little not counted); the reading stays unconfirmed and Super Resolution draws for this run (VICTORY_RR_SURVEY=0 trusts the reading)"
            );
        }
    }
    let more = DUE.load(Acquire) != u64::MAX;
    BUSY.store(false, Release);
    if more {
        fill_pair();
    }
}

type M3 = [[f64; 3]; 3];

/// A fixed-point sum as the pass adds it.
fn fixed(word: u32) -> f64 {
    f64::from(word as i32) / FIXED
}

/// M and C of decode `k` from the counters.
fn sums(words: &[u32; WORDS], k: usize) -> (M3, M3) {
    let at = W_FIT + k * FIT_WORDS;
    let w = |i: usize| fixed(words[at + i]);
    let m = [[w(0), w(1), w(2)], [w(3), w(4), w(5)], [w(6), w(7), w(8)]];
    let (xx, yy, zz, xy, xz, yz) = (w(9), w(10), w(11), w(12), w(13), w(14));
    (m, [[xx, xy, xz], [xy, yy, yz], [xz, yz, zz]])
}

/// The sum of the depth's normals g and that of decode `k`'s normals d, from
/// the counters.
fn means(words: &[u32; WORDS], k: usize) -> ([f64; 3], [f64; 3]) {
    let w = |i: usize| fixed(words[W_MEANS + i]);
    let at = 3 + 3 * k;
    ([w(0), w(1), w(2)], [w(at), w(at + 1), w(at + 2)])
}

fn det(a: &M3) -> f64 {
    a[0][0] * (a[1][1] * a[2][2] - a[1][2] * a[2][1]) - a[0][1] * (a[1][0] * a[2][2] - a[1][2] * a[2][0])
        + a[0][2] * (a[1][0] * a[2][1] - a[1][1] * a[2][0])
}

fn inverse(a: &M3) -> Option<M3> {
    let d = det(a);
    if !(d.is_finite() && d.abs() > 1e-12) {
        return None;
    }
    let c = |r0: usize, c0: usize, r1: usize, c1: usize| a[r0][c0] * a[r1][c1] - a[r0][c1] * a[r1][c0];
    Some([
        [c(1, 1, 2, 2) / d, -c(0, 1, 2, 2) / d, c(0, 1, 1, 2) / d],
        [-c(1, 0, 2, 2) / d, c(0, 0, 2, 2) / d, -c(0, 0, 1, 2) / d],
        [c(1, 0, 2, 1) / d, -c(0, 0, 2, 1) / d, c(0, 0, 1, 1) / d],
    ])
}

fn product(a: &M3, b: &M3) -> M3 {
    std::array::from_fn(|i| std::array::from_fn(|j| (0..3).map(|k| a[i][k] * b[k][j]).sum()))
}

fn transpose(a: &M3) -> M3 {
    std::array::from_fn(|i| std::array::from_fn(|j| a[j][i]))
}

/// u v^T.
fn outer(u: &[f64; 3], v: &[f64; 3]) -> M3 {
    std::array::from_fn(|i| std::array::from_fn(|j| u[i] * v[j]))
}

/// The three eigenvalues of a symmetric 3x3 (the closed form by angles), in
/// no particular order; a diagonal one's are its diagonal.
fn eigenvalues(a: &M3) -> [f64; 3] {
    let diagonal = [a[0][0], a[1][1], a[2][2]];
    let p1 = a[0][1] * a[0][1] + a[0][2] * a[0][2] + a[1][2] * a[1][2];
    if p1 == 0.0 {
        return diagonal;
    }
    let q = (a[0][0] + a[1][1] + a[2][2]) / 3.0;
    let p2 = (a[0][0] - q).powi(2) + (a[1][1] - q).powi(2) + (a[2][2] - q).powi(2) + 2.0 * p1;
    let p = (p2 / 6.0).sqrt();
    // p1 too small to square (or not a number): as good as diagonal
    if !(p > 0.0 && p.is_finite()) {
        return diagonal;
    }
    let b: M3 = std::array::from_fn(|i| std::array::from_fn(|j| (a[i][j] - if i == j { q } else { 0.0 }) / p));
    let r = (det(&b) / 2.0).clamp(-1.0, 1.0);
    let phi = r.acos() / 3.0;
    // k = 0 is the largest, k = 1 the smallest, k = 2 the one between
    [0.0, 1.0, 2.0].map(|k: f64| q + 2.0 * p * (phi + 2.0 * std::f64::consts::PI * k / 3.0).cos())
}

/// The spread of the depth's normals about their mean over `n` pixels whose
/// normals sum to `gsum`: 1 - |mean g|^2, the trace of their covariance, as
/// each g is a unit vector. Near 0 when they are all one way (one plane
/// across the picture), up to 1 for normals every way; 0 for no pixels.
fn depth_spread(gsum: &[f64; 3], n: f64) -> f64 {
    if !(n >= 1.0) {
        return 0.0;
    }
    let mean = gsum.map(|v| v / n);
    let s = 1.0 - (mean[0] * mean[0] + mean[1] * mean[1] + mean[2] * mean[2]);
    if s.is_finite() { s.clamp(0.0, 1.0) } else { 0.0 }
}

/// The smallest eigenvalue of a symmetric 3x3.
fn least_eigenvalue(a: &M3) -> f64 {
    eigenvalues(a).into_iter().fold(f64::INFINITY, f64::min)
}

/// The centred alignment of g and d over `n` pixels (the Procrustes
/// correlation): with the means taken off M (the sum of (g - mean g)(d -
/// mean d)^T is M - sum g sum d^T / n), the sum of its singular values over
/// the square root of g's spread about its mean times d's. In [0, 1]: 1 when
/// one rotation or reflection takes d to g, near 0 for unrelated normals,
/// and nothing for a decode that is only a bias. 0 when either spread is
/// nil.
fn alignment(m: &M3, c: &M3, n: f64, gsum: &[f64; 3], dsum: &[f64; 3]) -> f64 {
    if !(n >= 1.0) {
        return 0.0;
    }
    let mean = outer(gsum, dsum);
    let centred: M3 = std::array::from_fn(|i| std::array::from_fn(|j| m[i][j] - mean[i][j] / n));
    // the spreads: g's is n (1 - |mean g|^2), as every g is a unit vector;
    // d's comes from C's trace, which is n for the unit decodes too
    let square = |v: &[f64; 3]| v[0] * v[0] + v[1] * v[1] + v[2] * v[2];
    let g_spread = n - square(gsum) / n;
    let d_spread = c[0][0] + c[1][1] + c[2][2] - square(dsum) / n;
    if !(g_spread / n >= 1e-9 && d_spread / n >= 1e-9) {
        return 0.0;
    }
    // the singular values: square roots of the eigenvalues of its M^T M
    let singular: f64 = eigenvalues(&product(&transpose(&centred), &centred)).iter().map(|e| e.max(0.0).sqrt()).sum();
    let a = singular / (g_spread * d_spread).sqrt();
    if a.is_finite() { a.clamp(0.0, 1.0) } else { 0.0 }
}

/// What a fit says of a decode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Says {
    Fits,
    DoesNotFit,
    Undecided,
}

impl Says {
    fn text(self) -> &'static str {
        match self {
            Says::Fits => "fits",
            Says::DoesNotFit => "does not fit",
            Says::Undecided => "undecided",
        }
    }
}

/// The best rotation from a decode's normals to the depth's, and how much of
/// a rotation it is.
#[derive(Clone, Copy, Debug)]
struct Fit {
    r: M3,
    /// Its columns' lengths, and the cosines between columns 0-1, 0-2, 1-2.
    lengths: [f64; 3],
    cosines: [f64; 3],
    det: f64,
    /// The smallest eigenvalue of C over the pixel count ([`SPREAD`]).
    spread: f64,
    /// The spread of the depth's normals ([`depth_spread`], [`DEPTH_SPREAD`]):
    /// the sample's, the same for the three decodes.
    depth: f64,
    /// The centred alignment of d with g ([`alignment`]), in [0, 1].
    align: f64,
    /// The lengths of R's rows, view x, y and z: x and y alike and z apart,
    /// the field of view's scale is off; x and y apart, the aspect is.
    rows: [f64; 3],
}

/// R = M * inverse(C) and its measures, for `fitted` pixels whose normals
/// sum to `gsum` (the depth's) and `dsum` (the decode's). None when C cannot
/// be inverted (no normals, or all in one plane).
fn fit(m: &M3, c: &M3, fitted: u64, gsum: &[f64; 3], dsum: &[f64; 3]) -> Option<Fit> {
    let r = product(m, &inverse(c)?);
    let column = |j: usize| [r[0][j], r[1][j], r[2][j]];
    let length = |v: [f64; 3]| (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    let lengths = [0, 1, 2].map(|j| length(column(j)));
    let cosine = |a: usize, b: usize| {
        let (u, v) = (column(a), column(b));
        let d = u[0] * v[0] + u[1] * v[1] + u[2] * v[2];
        let l = lengths[a] * lengths[b];
        if l > 1e-12 { d / l } else { 0.0 }
    };
    let n = fitted.max(1) as f64;
    let scaled: M3 = c.map(|row| row.map(|v| v / n));
    let all_finite = r.iter().flatten().all(|v| v.is_finite());
    all_finite.then(|| Fit {
        r,
        lengths,
        cosines: [cosine(0, 1), cosine(0, 2), cosine(1, 2)],
        det: det(&r),
        spread: least_eigenvalue(&scaled),
        depth: depth_spread(gsum, n),
        align: alignment(m, c, n, gsum, dsum),
        rows: r.map(length),
    })
}

/// Whether alignment `a` is clearly the stored decode's against `b`, the
/// best of the other decodes': aligned, and ahead by the margin.
fn ahead(a: f64, b: f64) -> bool {
    a >= ALIGNED && a - b >= ALIGN_MARGIN
}

/// The bounds on a fit (R's shape as first set; the alignment's levels from
/// the runs' numbers, at [`ALIGNED`]), with `others` the best
/// alignment of the other two decodes (0 for one with no fit). It fits when
/// R has a rotation's columns, shortened a little by noise, at nearly right
/// angles, or when the decode is aligned and clearly ahead of the others. It
/// does not fit when another decode is clearly ahead of it, or when it is
/// unaligned and its columns are too short or too close to be any rotation.
fn judge(f: &Fit, others: f64) -> Says {
    let rotation = f.lengths.iter().all(|l| (0.6..=1.15).contains(l)) && f.cosines.iter().all(|c| c.abs() <= 0.25);
    let no_rotation = f.lengths.iter().any(|l| *l < 0.3) || f.cosines.iter().any(|c| c.abs() > 0.6);
    if rotation || ahead(f.align, others) {
        Says::Fits
    } else if ahead(others, f.align) || (f.align < UNALIGNED && no_rotation) {
        Says::DoesNotFit
    } else {
        Says::Undecided
    }
}

/// Whether a sample saw enough to say anything of a decode: enough of the
/// picture is surface, enough pixels went into the fit, the decoded normals
/// span three directions and the depth's own are not all one way.
fn saw_enough(share: f64, fitted: u64, f: Option<&Fit>) -> bool {
    f.is_some_and(|f| share >= SURFACE_SHARE && fitted >= FITTED_LEAST && f.spread >= SPREAD && f.depth >= DEPTH_SPREAD)
}

/// What a sample says of a decode: undecided when it did not see enough
/// ([`saw_enough`]); otherwise what the fit says against `others`, the best
/// alignment of the other two decodes.
fn verdict(share: f64, fitted: u64, f: Option<&Fit>, others: f64) -> Says {
    match f {
        Some(f) if saw_enough(share, fitted, Some(f)) => judge(f, others),
        _ => Says::Undecided,
    }
}

/// A sample says the reading's decode does not fit: whether that turns Ray
/// Reconstruction off now. At once when another decode is clearly ahead
/// (`by_other`); when only the reading's own alignment is low, on the
/// [`REFUTING_IN_A_ROW`]-th such sample in a row (`refuting` counts them).
fn refutes_now(by_other: bool, refuting: &AtomicU32) -> bool {
    if by_other {
        refuting.store(0, Relaxed);
        return true;
    }
    refuting.fetch_add(1, Relaxed).saturating_add(1) >= REFUTING_IN_A_ROW
}

/// How far two fits' R are apart (Frobenius).
fn apart(a: &M3, b: &M3) -> f64 {
    a.iter().flatten().zip(b.iter().flatten()).map(|(x, y)| (x - y).powi(2)).sum::<f64>().sqrt()
}

fn show(r: &M3) -> String {
    let row = |r: &[f64; 3]| format!("[{:.2}, {:.2}, {:.2}]", r[0], r[1], r[2]);
    format!("[{}, {}, {}]", row(&r[0]), row(&r[1]), row(&r[2]))
}

/// The survey line's part for the shading models: each model (target 0's
/// alpha & 31) with at least [`MODEL_SHARE`] of the surface, its share of the
/// surface and the share of its pixels whose reflectance is not grey (0 with
/// no reflectance target), most pixels first; "none" when no model has that
/// much (or nothing was surface).
fn models(words: &[u32; WORDS]) -> String {
    let surface = u64::from(words[W_SURFACE]);
    if surface == 0 {
        return "none".to_string();
    }
    // the models over the share, as (model, pixels, tinted)
    let mut listed: Vec<(usize, u64, u64)> = (0..32)
        .map(|m| (m, u64::from(words[W_MODELS + m]), u64::from(words[W_TINTED + m])))
        .filter(|&(_, n, _)| n as f64 >= MODEL_SHARE * surface as f64 && n != 0)
        .collect();
    if listed.is_empty() {
        return "none".to_string();
    }
    // most pixels first, the lower model first on a tie
    listed.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    listed
        .iter()
        .map(|&(m, n, t)| {
            // a tinted count over its model's (a bad read cannot make it more)
            let tinted = t.min(n) as f64 * 100.0 / n as f64;
            format!("{m} {:.1}% {:.0}%", n as f64 * 100.0 / surface as f64, tinted)
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// A sample's counters are in: the line, then the gate.
fn conclude(words: &[u32; WORDS], sample: &Sample) {
    let order = DECODES.get().copied().unwrap_or([Normals::Oct24, Normals::Xyz, Normals::Octahedral]);
    let pixels = (u64::from(sample.size[0]) * u64::from(sample.size[1])).max(1) as f64;
    let (surface, sky, fitted) = (u64::from(words[W_SURFACE]), u64::from(words[W_SKY]), u64::from(words[W_FITTED]));
    let share = surface as f64 / pixels;
    // the depth's normals' sum is one for all three decodes
    let (gsum, _) = means(words, 0);
    let fits: [Option<Fit>; 3] = std::array::from_fn(|k| {
        let (m, c) = sums(words, k);
        fit(&m, &c, fitted, &gsum, &means(words, k).1)
    });
    // each decode against the best alignment of the other two (0 for one
    // with no fit)
    let align = |k: usize| fits[k].as_ref().map_or(0.0, |f| f.align);
    let others: [f64; 3] = std::array::from_fn(|k| (0..3).filter(|&j| j != k).map(align).fold(0.0, f64::max));
    let says: [Says; 3] = std::array::from_fn(|k| verdict(share, fitted, fits[k].as_ref(), others[k]));
    // the best of the other two decodes, and whether it is clearly ahead of
    // the reading's: then the stored layout is that one
    let best = if align(2) > align(1) { 2 } else { 1 };
    let by_other = ahead(others[0], align(0));
    // whether the sample saw enough to count: the verdict's own conditions
    // on the reading's decode
    let saw_enough = saw_enough(share, fitted, fits[0].as_ref());
    // one decode's part of the line
    let part = |k: usize| match &fits[k] {
        Some(f) => format!(
            "{}{} {}: align {:.2}, rows [{:.2}, {:.2}, {:.2}], lengths [{:.2}, {:.2}, {:.2}], cosines [{:.2}, {:.2}, {:.2}], determinant {}, spread {:.3}",
            name(order[k]),
            if k == 0 { " (the reading's)" } else { "" },
            says[k].text(),
            f.align,
            f.rows[0],
            f.rows[1],
            f.rows[2],
            f.lengths[0],
            f.lengths[1],
            f.lengths[2],
            f.cosines[0],
            f.cosines[1],
            f.cosines[2],
            if f.det >= 0.0 { "+" } else { "-" },
            f.spread
        ),
        None => format!("{}{} undecided: no fit (no normals that span)", name(order[k]), if k == 0 { " (the reading's)" } else { "" }),
    };
    let percent = |n: u64, of: u64| if of == 0 { 0.0 } else { n as f64 * 100.0 / of as f64 };
    let (grey, dark) = (u64::from(words[W_GREY]), u64::from(words[W_DARK]));
    let roughness: Vec<String> = (0..8).map(|i| format!("{:.0}", percent(u64::from(words[W_ROUGHNESS + i]), surface))).collect();
    let mean = |i: usize| if surface == 0 { 0.0 } else { f64::from(words[W_ALBEDO + i]) / 255.0 / surface as f64 };
    let r = fits[0].as_ref().map_or_else(|| "none".to_string(), |f| show(&f.r));
    tracing::info!(
        "DLSS Ray Reconstruction: G-buffer survey sample {}/{SAMPLES} (record {}/{RECORDED_MOST}): {}x{}, surface {:.1}% (sky {:.1}%), {fitted} pixels fitted, the depth's normals' spread {:.3}; {}; {}; {}; reflectance grey within a code {:.1}% of the surface, {:.1}% of those at or under code 40; roughness by eighths {}%; albedo mean [{:.3}, {:.3}, {:.3}] (linear; through an sRGB view {}, decoded by the shader {}); target 0 alpha bits ever set {:#04x}, ever clear {:#04x}; models (target 0 alpha & 31: share of surface, share of those with a reflectance not grey) {}; R {r}",
        sample.index,
        sample.record,
        sample.size[0],
        sample.size[1],
        share * 100.0,
        sky as f64 * 100.0 / pixels,
        depth_spread(&gsum, fitted as f64),
        part(0),
        part(1),
        part(2),
        percent(grey, surface),
        percent(dark, grey),
        roughness.join("/"),
        mean(0),
        mean(1),
        mean(2),
        sample.albedo[0],
        sample.albedo[1],
        words[W_ALPHA_SET] & 0xff,
        words[W_ALPHA_CLEAR] & 0xff,
        models(words),
    );
    // the raw sums, as the pass left them less the fixed point, so that any
    // run's numbers can be worked again offline
    let list = |v: &[f64]| v.iter().map(f64::to_string).collect::<Vec<_>>().join(", ");
    let raw = |k: usize| {
        let (m, c) = sums(words, k);
        format!(
            "{}: M [[{}], [{}], [{}]], C xx, yy, zz, xy, xz, yz [{}], sum d [{}]",
            name(order[k]),
            list(&m[0]),
            list(&m[1]),
            list(&m[2]),
            list(&[c[0][0], c[1][1], c[2][2], c[0][1], c[0][2], c[1][2]]),
            list(&means(words, k).1)
        )
    };
    tracing::info!(
        "DLSS Ray Reconstruction: G-buffer survey sample {} (record {}/{RECORDED_MOST}) raw sums: {}x{}, {surface} surface pixels, {sky} sky, {fitted} fitted; sum g [{}]; {}; {}; {}",
        sample.index,
        sample.record,
        sample.size[0],
        sample.size[1],
        list(&gsum),
        raw(0),
        raw(1),
        raw(2),
    );
    let state = STATE.load(Acquire);
    // a refutation is counted toward its row once, here, before the gate
    let refutes = state == UNCONFIRMED && says[0] == Says::DoesNotFit && refutes_now(by_other, &REFUTING);
    match (state, says[0]) {
        (UNCONFIRMED, Says::Fits) => {
            REFUTING.store(0, Relaxed);
            *lock(&FIRST) = fits[0].map(|f| f.r);
            STATE.store(CONFIRMED, Release);
            DUE.store(SEEN.load(Relaxed).saturating_add(TURN), Release);
            tracing::info!(
                "DLSS Ray Reconstruction: G-buffer survey: the normals layout (VICTORY_RR_NORMALS) is confirmed; Ray Reconstruction draws from here (one more sample {TURN} upscalings later tells whether the normals are in world space)"
            );
        }
        (UNCONFIRMED, Says::DoesNotFit) if !refutes => {
            // only the reading's own alignment is low, and only in this
            // sample: one scene of glass or one cutscene is not evidence
            again();
            tracing::info!(
                "DLSS Ray Reconstruction: G-buffer survey: the reading's normals ({}) are not aligned with the depth's surfaces in this sample (align {:.2}) and no other decode is clearly ahead; one such sample does not refute the reading, so Super Resolution draws on and the next sample is taken {AGAIN} upscalings later",
                name(order[0]),
                align(0)
            );
        }
        (UNCONFIRMED, Says::DoesNotFit) => {
            STATE.store(REFUTED, Release);
            DUE.store(u64::MAX, Release);
            super::RR_OFF.store(true, Relaxed);
            // the decode clearly ahead, or else one whose own fit holds
            let other = if by_other { Some(best) } else { (1..3).find(|&k| says[k] == Says::Fits) };
            match other {
                Some(k) => tracing::warn!(
                    "DLSS Ray Reconstruction: G-buffer survey: the reading's normals ({}, align {:.2}) do not fit the depth's surfaces, {} (align {:.2}) does (VICTORY_RR_NORMALS={}); Ray Reconstruction is off for this run and Super Resolution draws every upscaling",
                    name(order[0]),
                    align(0),
                    name(order[k]),
                    align(k),
                    name(order[k])
                ),
                None => tracing::warn!(
                    "DLSS Ray Reconstruction: G-buffer survey: the reading's normals ({}) do not fit the depth's surfaces in {REFUTING_IN_A_ROW} samples in a row, and neither do {} nor {}; Ray Reconstruction is off for this run and Super Resolution draws every upscaling",
                    name(order[0]),
                    name(order[1]),
                    name(order[2])
                ),
            }
        }
        (UNCONFIRMED, Says::Undecided) if !saw_enough => {
            // not counted: it gives its count back, and leaves the refuting
            // row as it was (it is no evidence either way)
            let _ = TAKEN.fetch_update(Relaxed, Relaxed, |t| t.checked_sub(1));
            again();
            tracing::info!(
                "DLSS Ray Reconstruction: G-buffer survey: too little of the picture is surface, or its normals or the depth's are all one way (a menu, a cutscene, the sky, the sea, glass or a fence across the picture); not counted, the next sample is taken {AGAIN} upscalings later"
            );
        }
        (UNCONFIRMED, Says::Undecided) => {
            REFUTING.store(0, Relaxed);
            again();
            tracing::info!(
                "DLSS Ray Reconstruction: G-buffer survey: undecided; Super Resolution draws on, and the next sample is taken {AGAIN} upscalings later"
            );
        }
        (CONFIRMED, Says::Fits) => {
            DUE.store(u64::MAX, Release);
            let first = *lock(&FIRST);
            match (first, fits[0]) {
                (Some(a), Some(b)) => {
                    let d = apart(&a, &b.r);
                    if d > TURNED {
                        tracing::info!(
                            "DLSS Ray Reconstruction: G-buffer survey: the fit turned by {d:.2} since the confirmation: the normals are stored in world space (the camera turned them); Ray Reconstruction draws on"
                        );
                    } else {
                        tracing::info!(
                            "DLSS Ray Reconstruction: G-buffer survey: the fit moved by {d:.2} since the confirmation: the normals are in view space, or the camera did not turn; Ray Reconstruction draws on"
                        );
                    }
                }
                _ => tracing::info!("DLSS Ray Reconstruction: G-buffer survey: the turn sample fits; Ray Reconstruction draws on"),
            }
        }
        (CONFIRMED, says) => {
            // the gate stays open: one scene the fit does not hold in is not
            // the reading's fault; the line above has its numbers
            again();
            tracing::info!(
                "DLSS Ray Reconstruction: G-buffer survey: the turn sample is {}; Ray Reconstruction draws on, and the turn sample is taken again {AGAIN} upscalings later",
                says.text()
            );
        }
        _ => {}
    }
}

/// The survey pass, after the guide pass's defines for the reading, the
/// survey's own ([`layout`]) and [`guides::VIEW_SURFACE`]. Its root
/// signature takes the guide pass's eight constants and the first five of
/// its descriptors (the title's four targets and the depth), and the counters
/// as a root unordered-access view.
///
/// One thread a tile of 8x8 pixels sums its pixels in registers and adds
/// each counter once (an atomic add, a few dozen a tile). A surface pixel's
/// depth normal is the cross product of its neighbours' differences across
/// it; one at the picture's edge, beside the sky or at a depth step (the two
/// differences on an axis far apart: an edge or a crease) is left out of the
/// fits, so a silhouette does not stand for a surface.
const SOURCE: &str = r#"
#define RS_SURVEY "RootConstants(num32BitConstants=8, b0), DescriptorTable(SRV(t0, numDescriptors=5)), UAV(u0)"
cbuffer Set : register(b0) {
    uint width; uint height; float ray_x; float ray_y; uint inverted; uint decode_srgb; float depth_a; float depth_b;
};
Texture2D<float4> target0 : register(t0);
Texture2D<float4> target1 : register(t1);
Texture2D<float4> target2 : register(t2);
Texture2D<float4> target3 : register(t3);
Texture2D<float> depth : register(t4);
RWStructuredBuffer<uint> sums : register(u0);

// the three layouts a normals target may hold, each to a unit vector
float3 survey_unit(float3 n) { return dot(n, n) > 1e-6 ? normalize(n) : float3(0, 0, 1); }
float3 survey_fold(float2 f) {
    float3 n = float3(f, 1.0 - abs(f.x) - abs(f.y));
    float w = saturate(-n.z);
    n.xy += (n.xy >= 0.0) ? -w : w;
    return survey_unit(n);
}
float3 decode_oct24(float4 t) {
    uint3 bytes = min(uint3(t.gba * 255.0 + 0.5), 255u);
    uint word = bytes.x | (bytes.y << 8) | (bytes.z << 16);
    return survey_fold(float2(word & 4095u, word >> 12) / 2047.5 - 1.0);
}
float3 decode_octahedral(float4 t) { return survey_fold(t.xy * 2.0 - 1.0); }
float3 decode_xyz(float4 t) { return survey_unit(t.xyz * 2.0 - 1.0); }
// the albedo as the guide pass reads it
float3 survey_albedo(float4 t) {
    if (decode_srgb == 0) return t.rgb;
    float3 lo = t.rgb / 12.92;
    float3 hi = pow(max((t.rgb + 0.055) / 1.055, 0.0), 2.4);
    return lerp(lo, hi, step(0.04045, t.rgb));
}

// the depth's surface normal at q in view space, facing the eye; false at
// the picture's edge, where a neighbour is sky, and at a depth step
bool surface_normal(int2 q, out float3 g) {
    g = float3(0, 0, 0);
    if (q.x <= 0 || q.y <= 0 || q.x >= int(width) - 1 || q.y >= int(height) - 1) return false;
    float2 size = float2(width, height);
    float2 rays = float2(ray_x, ray_y);
    float3 c, l, r, u, w;
    if (!view_point(depth, q, size, rays, depth_a, depth_b, inverted, c)) return false;
    if (!view_point(depth, q + int2(-1, 0), size, rays, depth_a, depth_b, inverted, l)) return false;
    if (!view_point(depth, q + int2(1, 0), size, rays, depth_a, depth_b, inverted, r)) return false;
    if (!view_point(depth, q + int2(0, -1), size, rays, depth_a, depth_b, inverted, u)) return false;
    if (!view_point(depth, q + int2(0, 1), size, rays, depth_a, depth_b, inverted, w)) return false;
    // on a surface the step before the pixel and the one after it match
    float3 x0 = c - l, x1 = r - c, y0 = c - u, y1 = w - c;
    if (length(x0 - x1) > 0.25 * max(length(x0), length(x1))) return false;
    if (length(y0 - y1) > 0.25 * max(length(y0), length(y1))) return false;
    // the same turn of the cross product as view_nov's
    float3 n = cross(w - u, r - l);
    float len2 = dot(n, n);
    if (!(len2 > 1e-30) || !all(isfinite(n))) return false;
    n *= rsqrt(len2);
    g = dot(n, -c) < 0.0 ? -n : n;
    return true;
}

// one decode's sums: M = g d^T row by row, C's diagonal and its xy, xz, yz
void accumulate(float3 g, float3 d, inout float3x3 m, inout float3 diag, inout float3 off) {
    m += float3x3(g.x * d, g.y * d, g.z * d);
    diag += d * d;
    off += float3(d.x * d.y, d.x * d.z, d.y * d.z);
}
// a sum in fixed point (times 64, two's complement), added once
void add_fixed(uint at, float v) {
    int f = int(round(v * 64.0));
    if (f != 0) InterlockedAdd(sums[at], asuint(f));
}
// three sums in fixed point, at at, at + 1 and at + 2
void add_fixed3(uint at, float3 v) {
    add_fixed(at, v.x);
    add_fixed(at + 1, v.y);
    add_fixed(at + 2, v.z);
}
void add_count(uint at, uint v) {
    if (v != 0) InterlockedAdd(sums[at], v);
}
void add_fit(uint at, float3x3 m, float3 diag, float3 off) {
    [unroll] for (uint i = 0; i < 3; i++) {
        [unroll] for (uint j = 0; j < 3; j++) add_fixed(at + i * 3 + j, m[i][j]);
    }
    add_fixed(at + 9, diag.x);
    add_fixed(at + 10, diag.y);
    add_fixed(at + 11, diag.z);
    add_fixed(at + 12, off.x);
    add_fixed(at + 13, off.y);
    add_fixed(at + 14, off.z);
}

[RootSignature(RS_SURVEY)]
[numthreads(1, 1, 1)]
void main(uint3 tile : SV_DispatchThreadID) {
    uint2 origin = tile.xy * 8;
    uint surface = 0, sky = 0, fitted = 0, grey = 0, dark = 0, alpha_set = 0, alpha_clear = 0;
    uint hist[8] = { 0, 0, 0, 0, 0, 0, 0, 0 };
    // per shading model (target 0's alpha & 31): surface pixels, and of
    // those the ones whose reflectance is not grey
    uint models[32];
    uint tinted[32];
    [unroll] for (uint k = 0; k < 32; k++) { models[k] = 0; tinted[k] = 0; }
    float3 albedo = float3(0, 0, 0);
    float3x3 m0 = (float3x3)0, m1 = (float3x3)0, m2 = (float3x3)0;
    float3 diag0 = 0, diag1 = 0, diag2 = 0, off0 = 0, off1 = 0, off2 = 0;
    // the sums of the depth's normals and of each decode's, for the means
    float3 gsum = 0, dsum0 = 0, dsum1 = 0, dsum2 = 0;
    for (uint i = 0; i < 64; i++) {
        uint2 q = origin + uint2(i % 8, i / 8);
        if (q.x >= width || q.y >= height) continue;
        int3 p = int3(q, 0);
        float z = depth.Load(p);
        // the sky: the depth's far end, as the guide pass tells it
        bool empty = inverted != 0 ? z <= 0.0 : z >= 1.0;
        if (empty) { sky++; continue; }
        surface++;
        uint a = min(uint(target0.Load(p).a * 255.0 + 0.5), 255u);
        alpha_set |= a;
        alpha_clear |= ~a & 255u;
        // the model's number is in target 0 whichever target holds the albedo
        uint model = a & 31u;
        models[model]++;
        float rough = saturate(ROUGHNESS(p));
        hist[min(uint(rough * 8.0), 7u)]++;
        albedo += saturate(survey_albedo(ALBEDO_TARGET.Load(p)));
#ifdef F0_TARGET
        // grey reflectance (r, g, b within a code), and how much of it is a
        // dielectric's (code 36 is 4%)
        uint3 e = min(uint3(F0_TARGET.Load(p).rgb * 255.0 + 0.5), 255u);
        uint hi = max(e.r, max(e.g, e.b));
        uint lo = min(e.r, min(e.g, e.b));
        if (hi - lo <= 1u) { grey++; if (hi <= 40u) dark++; }
        else tinted[model]++;
#endif
        float3 g;
        if (!surface_normal(int2(q), g)) continue;
        fitted++;
        float4 t = NORMAL_TARGET.Load(p);
        float3 d0 = DECODE_0(t), d1 = DECODE_1(t), d2 = DECODE_2(t);
        accumulate(g, d0, m0, diag0, off0);
        accumulate(g, d1, m1, diag1, off1);
        accumulate(g, d2, m2, diag2, off2);
        gsum += g;
        dsum0 += d0;
        dsum1 += d1;
        dsum2 += d2;
    }
    add_count(W_SURFACE, surface);
    add_count(W_SKY, sky);
    add_count(W_FITTED, fitted);
    add_count(W_GREY, grey);
    add_count(W_DARK, dark);
    if (alpha_set != 0) InterlockedOr(sums[W_ALPHA_SET], alpha_set);
    if (alpha_clear != 0) InterlockedOr(sums[W_ALPHA_CLEAR], alpha_clear);
    [unroll] for (uint b = 0; b < 8; b++) add_count(W_ROUGHNESS + b, hist[b]);
    // the models, once a tile each (add_count leaves out the empty ones)
    [unroll] for (uint mi = 0; mi < 32; mi++) {
        add_count(W_MODELS + mi, models[mi]);
        add_count(W_TINTED + mi, tinted[mi]);
    }
    add_count(W_ALBEDO, uint(round(albedo.r * 255.0)));
    add_count(W_ALBEDO + 1, uint(round(albedo.g * 255.0)));
    add_count(W_ALBEDO + 2, uint(round(albedo.b * 255.0)));
    if (fitted != 0) {
        add_fit(W_FIT, m0, diag0, off0);
        add_fit(W_FIT + FIT_WORDS, m1, diag1, off1);
        add_fit(W_FIT + 2 * FIT_WORDS, m2, diag2, off2);
        add_fixed3(W_MEANS, gsum);
        add_fixed3(W_MEANS + 3, dsum0);
        add_fixed3(W_MEANS + 6, dsum1);
        add_fixed3(W_MEANS + 9, dsum2);
    }
    // last: the worker takes the sample once every tile has counted itself
    InterlockedAdd(sums[W_TILES], 1u);
}
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::s;

    /// A small generator of numbers, the same every run.
    struct Noise(u64);
    impl Noise {
        fn next(&mut self) -> f64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 11) as f64 / (1u64 << 53) as f64 * 2.0 - 1.0
        }
        fn unit(&mut self) -> [f64; 3] {
            loop {
                let v = [self.next(), self.next(), self.next()];
                let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
                if l > 0.1 && l <= 1.0 {
                    return v.map(|c| c / l);
                }
            }
        }
    }

    fn normalized(v: [f64; 3]) -> [f64; 3] {
        let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
        v.map(|c| c / l)
    }

    /// The counters a pass would leave for `pairs` of (depth normal, decoded
    /// normal) as the decode at slot 0, in its fixed point.
    fn counters(pairs: &[([f64; 3], [f64; 3])]) -> [u32; WORDS] {
        let mut m = [[0.0; 3]; 3];
        let mut c = [0.0; 6];
        let (mut gsum, mut dsum) = ([0.0; 3], [0.0; 3]);
        for (g, d) in pairs {
            for i in 0..3 {
                for j in 0..3 {
                    m[i][j] += g[i] * d[j];
                }
                gsum[i] += g[i];
                dsum[i] += d[i];
            }
            c[0] += d[0] * d[0];
            c[1] += d[1] * d[1];
            c[2] += d[2] * d[2];
            c[3] += d[0] * d[1];
            c[4] += d[0] * d[2];
            c[5] += d[1] * d[2];
        }
        let to = |v: f64| (v * FIXED).round() as i32 as u32;
        let mut words = [0u32; WORDS];
        for i in 0..3 {
            for j in 0..3 {
                words[W_FIT + i * 3 + j] = to(m[i][j]);
            }
        }
        for (k, v) in c.into_iter().enumerate() {
            words[W_FIT + 9 + k] = to(v);
        }
        // the means' sums: g's, then slot 0's d
        for i in 0..3 {
            words[W_MEANS + i] = to(gsum[i]);
            words[W_MEANS + 3 + i] = to(dsum[i]);
        }
        words[W_FITTED] = pairs.len() as u32;
        words
    }

    fn fit_of(pairs: &[([f64; 3], [f64; 3])]) -> Option<Fit> {
        let words = counters(pairs);
        let (m, c) = sums(&words, 0);
        let (gsum, dsum) = means(&words, 0);
        fit(&m, &c, u64::from(words[W_FITTED]), &gsum, &dsum)
    }

    /// A depth normal that faces the eye (+z in view space), as every one
    /// the pass makes does: most of them near the view direction.
    fn facing(noise: &mut Noise) -> [f64; 3] {
        let u = noise.unit();
        normalized([u[0], u[1], u[2] + 1.2])
    }

    /// A rotation: about z by 0.7, then about x by -0.4 (a camera looking
    /// down a little).
    fn camera() -> M3 {
        let (a, b) = (0.7f64, -0.4f64);
        let z = [[a.cos(), -a.sin(), 0.0], [a.sin(), a.cos(), 0.0], [0.0, 0.0, 1.0]];
        let x = [[1.0, 0.0, 0.0], [0.0, b.cos(), -b.sin()], [0.0, b.sin(), b.cos()]];
        product(&x, &z)
    }

    fn apply(r: &M3, v: [f64; 3]) -> [f64; 3] {
        std::array::from_fn(|i| (0..3).map(|k| r[i][k] * v[k]).sum())
    }

    #[test]
    fn the_fixed_point_comes_back() {
        assert_eq!(fixed(64), 1.0);
        assert_eq!(fixed((-64i32) as u32), -1.0);
        assert_eq!(fixed((-5i32) as u32), -5.0 / 64.0);
        assert_eq!(fixed(0), 0.0);
        // a large negative sum, as many tiles add it
        assert_eq!(fixed((-3_000_000i32 * 64) as u32), -3_000_000.0);
    }

    #[test]
    fn a_rotation_with_noise_fits() {
        let mut noise = Noise(0x9e37_79b9_7f4a_7c15);
        let v = camera();
        let pairs: Vec<_> = (0..20_000)
            .map(|_| {
                let d = noise.unit();
                // the depth's normal is the rotated one, noisy; the decoded
                // one is a little off its surface too (a normal map)
                let g = apply(&v, d);
                let g = normalized([g[0] + 0.3 * noise.next(), g[1] + 0.3 * noise.next(), g[2] + 0.3 * noise.next()]);
                let d = normalized([d[0] + 0.15 * noise.next(), d[1] + 0.15 * noise.next(), d[2] + 0.15 * noise.next()]);
                (g, d)
            })
            .collect();
        let f = fit_of(&pairs).expect("a fit");
        assert_eq!(judge(&f, 0.0), Says::Fits, "{f:?}");
        assert_eq!(verdict(0.6, pairs.len() as u64, Some(&f), 0.0), Says::Fits);
        assert!(f.det > 0.0);
        // and it is near the rotation that made it
        assert!(apart(&f.r, &v) < 0.2, "{f:?}");
        // the same normals stored mirrored (a left-handed store) fit too,
        // with the determinant's sign the other way
        let mirrored: Vec<_> = pairs.iter().map(|(g, d)| (*g, [d[0], d[1], -d[2]])).collect();
        let f = fit_of(&mirrored).expect("a fit");
        assert_eq!(judge(&f, 0.0), Says::Fits, "{f:?}");
        assert!(f.det < 0.0);
    }

    #[test]
    fn a_rotation_is_aligned_one() {
        let mut noise = Noise(0x7f4a_7c15_9e37_79b9);
        let v = camera();
        let pairs: Vec<_> = (0..20_000)
            .map(|_| {
                let d = noise.unit();
                (apply(&v, d), d)
            })
            .collect();
        let f = fit_of(&pairs).expect("a fit");
        assert!(f.align > 0.99, "{f:?}");
        assert!(f.rows.iter().all(|l| (l - 1.0).abs() < 0.01), "{f:?}");
        // a reflection is aligned as well as a rotation
        let mirrored: Vec<_> = pairs.iter().map(|(g, d)| (*g, [d[0], d[1], -d[2]])).collect();
        let f = fit_of(&mirrored).expect("a fit");
        assert!(f.align > 0.99, "{f:?}");
    }

    #[test]
    fn strong_normal_maps_fit_by_alignment() {
        let mut noise = Noise(0x3c6e_f372_fe94_f82b);
        let v = camera();
        // surfaces that face the eye, stored in world space, with a strong
        // normal map: the decoded normal bent far along its surface (0.9 a
        // component in its tangent plane)
        let tangent = |d: [f64; 3], noise: &mut Noise| {
            let e = [0.9 * noise.next(), 0.9 * noise.next(), 0.9 * noise.next()];
            let along = e[0] * d[0] + e[1] * d[1] + e[2] * d[2];
            normalized([d[0] + e[0] - along * d[0], d[1] + e[1] - along * d[1], d[2] + e[2] - along * d[2]])
        };
        let pairs: Vec<_> = (0..20_000)
            .map(|_| {
                let g = facing(&mut noise);
                // the world normal is the view one turned back
                let d = apply(&transpose(&v), g);
                (g, tangent(d, &mut noise))
            })
            .collect();
        let f = fit_of(&pairs).expect("a fit");
        // the bounds alone do not say it fits (with no decode ahead or behind)
        assert_ne!(judge(&f, f.align), Says::Fits, "{f:?}");
        assert!(f.align >= ALIGNED, "{f:?}");
        // a decode of the same pixels that has nothing to do with them
        let unrelated: Vec<_> = pairs.iter().map(|(g, _)| (*g, noise.unit())).collect();
        let u = fit_of(&unrelated).expect("a fit");
        assert!(u.align < UNALIGNED, "{u:?}");
        // against it, the stored decode is clearly ahead, and it is the
        // unrelated one that does not fit
        assert_eq!(judge(&f, u.align), Says::Fits, "{f:?}");
        assert_eq!(verdict(0.6, pairs.len() as u64, Some(&f), u.align), Says::Fits);
        assert_eq!(judge(&u, f.align), Says::DoesNotFit, "{u:?}");
    }

    #[test]
    fn a_decode_with_a_mean_but_no_relation_is_not_aligned() {
        let mut noise = Noise(0xdead_beef_0bad_f00d);
        // the depth's normals face the eye; the decode is a constant bias
        // plus noise, unrelated to them
        let pairs: Vec<_> = (0..20_000)
            .map(|_| {
                let g = facing(&mut noise);
                let d = normalized([0.3 + 0.5 * noise.next(), -0.2 + 0.5 * noise.next(), 0.8 + 0.5 * noise.next()]);
                (g, d)
            })
            .collect();
        let f = fit_of(&pairs).expect("a fit");
        assert!(f.align < 0.2, "{f:?}");
        assert_ne!(judge(&f, 0.0), Says::Fits, "{f:?}");
    }

    #[test]
    fn a_field_of_view_off_shows_in_the_rows() {
        let mut noise = Noise(0x6a09_e667_f3bc_c908);
        let v = camera();
        // the depth's rays half again too wide: its normals' x and y come out
        // too short against z
        let scaled = |s: [f64; 3], noise: &mut Noise| -> Vec<([f64; 3], [f64; 3])> {
            (0..20_000)
                .map(|_| {
                    let d = noise.unit();
                    let g = apply(&v, d);
                    (normalized([g[0] * s[0], g[1] * s[1], g[2] * s[2]]), d)
                })
                .collect()
        };
        let f = fit_of(&scaled([1.0 / 1.5, 1.0 / 1.5, 1.0], &mut noise)).expect("a fit");
        assert!(f.rows[0] < 0.9 * f.rows[2] && f.rows[1] < 0.9 * f.rows[2], "{f:?}");
        // x alone: the aspect, or a horizontal angle read as a vertical one
        let f = fit_of(&scaled([1.0 / 1.5, 1.0, 1.0], &mut noise)).expect("a fit");
        assert!(f.rows[0] < 0.9 * f.rows[1], "{f:?}");
    }

    #[test]
    fn one_low_sample_does_not_refute() {
        let row = AtomicU32::new(0);
        // the first low sample alone does not, the second in a row does
        assert!(!refutes_now(false, &row));
        assert!(refutes_now(false, &row));
        // set back by another outcome, one alone does not again
        row.store(0, Relaxed);
        assert!(!refutes_now(false, &row));
        // another decode clearly ahead refutes at once, and clears the row
        assert!(refutes_now(true, &row));
        assert_eq!(row.load(Relaxed), 0);
        assert!(refutes_now(true, &AtomicU32::new(0)));
    }

    #[test]
    fn normals_that_have_nothing_to_do_with_the_depth_do_not_fit() {
        let mut noise = Noise(0x2545_f491_4f6c_dd1d);
        let pairs: Vec<_> = (0..20_000).map(|_| (noise.unit(), noise.unit())).collect();
        let f = fit_of(&pairs).expect("a fit");
        assert_eq!(judge(&f, 0.0), Says::DoesNotFit, "{f:?}");
        assert_eq!(verdict(0.6, pairs.len() as u64, Some(&f), 0.0), Says::DoesNotFit);
    }

    #[test]
    fn normals_all_one_way_decide_nothing() {
        let mut noise = Noise(0x1234_5678_9abc_def1);
        let v = camera();
        // a floor, seen from above: every decoded normal is up
        let pairs: Vec<_> = (0..20_000)
            .map(|_| {
                let d = normalized([0.01 * noise.next(), 0.01 * noise.next(), 1.0]);
                (apply(&v, d), d)
            })
            .collect();
        let f = fit_of(&pairs);
        assert_eq!(verdict(0.6, pairs.len() as u64, f.as_ref(), 0.0), Says::Undecided, "{f:?}");
        // no normals at all: no fit
        assert!(fit_of(&[]).is_none());
        assert_eq!(verdict(0.6, 0, None, 0.0), Says::Undecided);
    }

    #[test]
    fn too_little_surface_decides_nothing() {
        let mut noise = Noise(0x0bad_cafe_dead_beef);
        let v = camera();
        let pairs: Vec<_> = (0..20_000)
            .map(|_| {
                let d = noise.unit();
                (apply(&v, d), d)
            })
            .collect();
        let f = fit_of(&pairs).expect("a fit");
        assert_eq!(verdict(0.6, pairs.len() as u64, Some(&f), 0.0), Says::Fits);
        assert_eq!(verdict(0.1, pairs.len() as u64, Some(&f), 0.0), Says::Undecided);
        assert_eq!(verdict(0.6, 100, Some(&f), 0.0), Says::Undecided);
    }

    #[test]
    fn a_turned_camera_turns_the_fit() {
        let mut noise = Noise(0x5151_5151_5151_5151);
        let v = camera();
        let turn = |a: f64| [[a.cos(), -a.sin(), 0.0], [a.sin(), a.cos(), 0.0], [0.0, 0.0, 1.0]];
        let sample = |r: &M3, noise: &mut Noise| {
            let pairs: Vec<_> = (0..5_000)
                .map(|_| {
                    let d = noise.unit();
                    (apply(r, d), d)
                })
                .collect();
            fit_of(&pairs).expect("a fit").r
        };
        let first = sample(&v, &mut noise);
        let same = sample(&v, &mut noise);
        let turned = sample(&product(&v, &turn(0.5)), &mut noise);
        assert!(apart(&first, &same) < TURNED);
        assert!(apart(&first, &turned) > TURNED);
    }

    /// One sample's raw-sums line as a run logged it: the pixel count of the
    /// render, the surface pixels, the pixels fitted, the sum of the depth's
    /// normals, and per decode (the reading's first) its name, M, C (xx, yy,
    /// zz, xy, xz, yz) and the sum of its normals.
    struct Logged {
        name: &'static str,
        pixels: [u64; 2],
        surface: u64,
        fitted: u64,
        g: [f64; 3],
        decodes: [(&'static str, M3, [f64; 6], [f64; 3]); 3],
    }

    /// The samples of the runs of 28 November 2026 (docs/dlss.md, "The first
    /// runs with Ray Reconstruction drawing"), as their raw-sums lines give
    /// them: A at 2560x1440 (victory-nvidia-play-20261128-112359-28840.log),
    /// B at 5120x1440 (-112906-36520), C at 2560x1440 with target dumps
    /// (-113346-39044) and D with the octahedral reading (-113917-9856). A 1
    /// and B 1 are the shot through a fence the world starts with.
    fn logged() -> Vec<Logged> {
        vec![
            Logged {
                name: "A 1",
                pixels: [1484, 835],
                surface: 1239140,
                fitted: 1220655,
                g: [394971.21875, -57535.390625, -1128366.859375],
                decodes: [
                    ("oct24", [[130235.046875, 194408.421875, 29797.46875], [-23005.25, -28585.484375, -4278.28125], [-416938.5, -518491.390625, 5230.421875]], [484261.09375, 523861.640625, 212528.453125, 29910.65625, 6325.625, 31696.015625], [436642.859375, 564129.0625, 397.25]),
                    ("xyz", [[-44905.96875, 51355.984375, 8962.140625], [7273.40625, -7493.109375, -1425.234375], [179097.28125, -88115.578125, 22099.328125]], [262618.421875, 582736.9375, 375284.234375, 39784.234375, 27137.6875, 44299.21875], [-198382.390625, 96503.71875, -20598.765625]),
                    ("octahedral", [[-44980.8125, 49058.015625, 11628.484375], [7198.859375, -7220.984375, -1114.65625], [129905.15625, -131101.140625, 62233.1875]], [196132.6875, 599980.484375, 424540.46875, -2931.953125, 50947.03125, 6765.421875], [-148012.796875, 138903.5625, -65900.609375]),
                ],
            },
            Logged {
                name: "A 2",
                pixels: [1484, 835],
                surface: 690246,
                fitted: 536590,
                g: [796.6875, 6943.53125, -377931.578125],
                decodes: [
                    ("oct24", [[86926.375, -20805.671875, 1797.75], [-833.171875, 18440.375, 92374.21875], [-23202.640625, 264750.78125, 53014.359375]], [90752.34375, 266398.90625, 179434.03125, -23185.765625, 2755.25, -16641.671875], [4081.375, -291490.171875, -37264.296875]),
                    ("xyz", [[-19686.125, 1681.03125, -3765.015625], [-17925.546875, -4842.96875, 3583.546875], [180326.875, 96856.25, 90013.65625]], [180732.984375, 185909.890625, 169926.90625, 33964.6875, 37191.953125, 53420.171875], [-190363.75, -71544.609375, -104961.609375]),
                    ("octahedral", [[-21697.9375, -5222.734375, -6093.109375], [2086.734375, -15772.9375, -22863.84375], [107952.875, 73319.453125, 130405.234375]], [121187.1875, 160735.15625, 254667.3125, 22844.140625, 52412.765625, -4859.890625], [-99879.015625, -58258.96875, -139318.46875]),
                ],
            },
            Logged {
                name: "A 3",
                pixels: [1484, 835],
                surface: 1239140,
                fitted: 1020957,
                g: [92050.484375, 46147.46875, -801423.234375],
                decodes: [
                    ("oct24", [[157467.46875, -190619.140625, -33915.625], [-21325.859375, -27396.1875, 64973.8125], [72715.578125, 605519.703125, 45883.578125]], [192660.890625, 632371.734375, 195921.09375, 11186.625, -19911.6875, -15759.359375], [-173836.265625, -651588.1875, -38237.0]),
                    ("xyz", [[-33118.6875, 46317.4375, -7079.125], [-40366.03125, -4283.890625, -447.171875], [227536.6875, 72204.390625, 31478.9375]], [260564.78125, 437460.625, 322913.875, 36057.453125, 41033.78125, 12414.890625], [-294660.109375, -101889.296875, -34192.46875]),
                    ("octahedral", [[-16590.921875, 68330.421875, 2041.0], [-32543.9375, -4028.46875, -29466.265625], [155969.921875, 30657.421875, 69488.84375]], [193677.546875, 436960.328125, 390319.71875, 3944.421875, 18868.109375, 3498.5], [-211795.65625, -61991.71875, -102341.3125]),
                ],
            },
            Logged {
                name: "B 1",
                pixels: [2969, 835],
                surface: 2479115,
                fitted: 2440847,
                g: [760699.25, -118377.8125, -2253262.875],
                decodes: [
                    ("oct24", [[93866.8125, 583734.953125, 31662.5], [-23251.265625, -88192.578125, -4692.296875], [-408695.671875, -1556984.578125, 83255.453125]], [512051.265625, 1628475.546875, 300317.875, 20783.109375, 5811.8125, 35384.421875], [440495.984375, 1679004.734375, -77311.359375]),
                    ("xyz", [[-177667.3125, 74703.5, 10890.25], [29344.28125, -11712.9375, -1985.453125], [613041.125, -110747.484375, 60948.5]], [506909.40625, 1039188.953125, 894721.125, 60524.828125, 53685.859375, 67836.34375], [-671430.546875, 125617.5, -58305.4375]),
                    ("octahedral", [[-169688.828125, 75269.375, 161563.640625], [27894.6875, -11841.9375, -23166.421875], [491642.9375, -208986.859375, -244411.265625]], [398533.03125, 1093088.125, 949226.796875, -11831.265625, -76563.921875, 25331.296875], [-546319.296875, 223824.53125, 265863.34375]),
                ],
            },
            Logged {
                name: "B 2",
                pixels: [2969, 835],
                surface: 2479115,
                fitted: 2182141,
                g: [209304.0, 1078738.96875, -1289898.796875],
                decodes: [
                    ("oct24", [[119527.640625, -217956.21875, 53816.03125], [20130.0625, 22180.03125, 1149257.03125], [153490.65625, 321380.703125, -624568.8125]], [211222.09375, 381789.578125, 1589104.875, 22743.84375, -51721.859375, -120707.4375], [-150217.390625, -466668.078125, 1332766.875]),
                    ("xyz", [[-106892.859375, 9397.140625, -14233.4375], [226657.28125, 268049.796875, 17734.953125], [119358.203125, -33454.421875, 77639.5]], [698364.609375, 924375.796875, 559368.640625, 206829.453125, 69529.40625, 32593.890625], [-26721.734375, 193154.109375, -66481.734375]),
                    ("octahedral", [[-98223.09375, 966.796875, -5222.015625], [44436.9375, 248474.109375, -588134.796875], [122174.328125, -128217.546875, 537926.828125]], [509432.859375, 784735.390625, 887972.703125, 72066.328125, -73368.5, -180972.890625], [-142925.359375, 273413.578125, -884312.609375]),
                ],
            },
            Logged {
                name: "C 1",
                pixels: [1484, 835],
                surface: 1216484,
                fitted: 1014488,
                g: [137820.953125, 151670.34375, -765726.96875],
                decodes: [
                    ("oct24", [[230325.71875, 214219.4375, 1925.53125], [121049.21875, -13440.65625, 80136.328125], [-551511.671875, 42624.0, 55797.078125]], [619631.8125, 223416.078125, 171438.875, 31504.765625, 34071.734375, -6423.65625], [697608.0, -91681.40625, -30796.796875]),
                    ("xyz", [[-53406.953125, 55424.96875, 23762.4375], [-89815.328125, 13175.296875, 4197.875], [262611.9375, 15413.40625, 17309.84375]], [323719.21875, 342098.640625, 348655.859375, 25264.453125, 20654.96875, 38148.578125], [-348484.890625, -26521.296875, -11615.703125]),
                    ("octahedral", [[-54666.953125, 61080.234375, -20856.609375], [-87646.578125, 14351.140625, -20425.15625], [210521.96875, -39052.203125, 56311.3125]], [315543.578125, 331635.171875, 367310.34375, 707.859375, 34341.71875, 7707.03125], [-293194.40625, 28088.328125, -54667.078125]),
                ],
            },
            Logged {
                name: "C 2",
                pixels: [1484, 835],
                surface: 1239140,
                fitted: 1009531,
                g: [202386.671875, 28884.375, -727020.359375],
                decodes: [
                    ("oct24", [[159236.125, -277874.203125, -51939.5], [-24032.453125, 6341.859375, 84689.125], [152785.0, 443790.6875, 18626.375]], [244560.5, 517922.9375, 247046.015625, 22189.546875, -32336.625, -18391.75], [-255640.421875, -537091.515625, 1016.046875]),
                    ("xyz", [[-78189.015625, 35799.375, -24476.109375], [-34032.375, 7616.046875, 2358.421875], [229589.46875, 89211.5, 47876.078125]], [279117.109375, 428838.140625, 301552.546875, 40705.671875, 44353.171875, 26867.703125], [-312429.671875, -124014.5625, -60235.390625]),
                    ("octahedral", [[-40144.4375, 76574.359375, -51439.8125], [-29973.953125, 5690.71875, -29949.578125], [154081.671875, 45045.9375, 127989.3125]], [204513.4375, 415060.453125, 389956.78125, 1010.046875, 39238.875, -2926.625], [-216459.90625, -73129.828125, -174965.3125]),
                ],
            },
            Logged {
                name: "D 1",
                pixels: [1484, 835],
                surface: 1239140,
                fitted: 1060352,
                g: [101934.015625, 446221.6875, -610969.25],
                decodes: [
                    ("octahedral", [[-71079.703125, 262.84375, -6138.34375], [44518.328125, -46610.3125, -122042.984375], [40551.296875, 33321.765625, 139236.453125]], [211948.5, 579228.65625, 269174.703125, -2338.71875, -4633.71875, 10847.203125], [-61931.4375, -73068.953125, -199107.8125]),
                    ("oct24", [[64581.078125, -123570.296875, 60.390625], [9085.078125, 40240.703125, 526200.953125], [74170.953125, 157701.84375, -265614.578125]], [103998.5, 206884.421875, 749431.96875, 8622.4375, -25970.765625, -31846.578125], [-76804.78125, -246156.421875, 587231.25]),
                    ("xyz", [[-72354.3125, -16.375, -15326.578125], [90455.109375, -38705.75, 70375.90625], [67252.90625, 71961.15625, 9325.203125]], [244337.234375, 519597.875, 296401.1875, 22547.40625, 57841.125, 2766.109375], [-58841.609375, -103835.765625, 29313.0625]),
                ],
            },
        ]
    }

    /// What the survey makes of a logged sample: each decode's fit and its
    /// verdict against the best alignment of the other two, as `conclude`.
    fn worked(s: &Logged) -> ([Fit; 3], [Says; 3], f64) {
        let fits: [Fit; 3] = std::array::from_fn(|k| {
            let (_, m, c, d) = &s.decodes[k];
            let c = [[c[0], c[3], c[4]], [c[3], c[1], c[5]], [c[4], c[5], c[2]]];
            fit(m, &c, s.fitted, &s.g, d).expect("a fit")
        });
        let share = s.surface as f64 / (s.pixels[0] * s.pixels[1]) as f64;
        let others: [f64; 3] = std::array::from_fn(|k| (0..3).filter(|&j| j != k).map(|j| fits[j].align).fold(0.0, f64::max));
        let says = std::array::from_fn(|k| verdict(share, s.fitted, Some(&fits[k]), others[k]));
        (fits, says, share)
    }

    /// Whether a logged sample is one of the two shots through a fence.
    fn fence(s: &Logged) -> bool {
        s.name == "A 1" || s.name == "B 1"
    }

    /// The runs' numbers hold the margins the constants were set from: in the
    /// samples that count, the stored decode (oct24) is aligned and clearly
    /// ahead and fits, the other two are unaligned and do not fit; the fence
    /// shots, whose depth is all one way, are not counted.
    #[test]
    fn the_runs_numbers_hold_their_margins() {
        let samples = logged();
        assert_eq!(samples.len(), 8);
        for s in &samples {
            let (fits, says, share) = worked(s);
            let stored = s.decodes.iter().position(|d| d.0 == "oct24").expect("oct24 among the decodes");
            if fence(s) {
                // the depth all one way: not counted, whatever the decodes say
                assert!(fits[0].depth < DEPTH_SPREAD, "{}: {:?}", s.name, fits[0]);
                assert!(!saw_enough(share, s.fitted, Some(&fits[0])), "{}", s.name);
                assert!(says.iter().all(|v| *v == Says::Undecided), "{}: {says:?}", s.name);
                // and no decode is clearly ahead there
                let mut a: Vec<f64> = fits.iter().map(|f| f.align).collect();
                a.sort_by(|x, y| y.total_cmp(x));
                assert!(a[0] - a[1] < ALIGN_MARGIN && a[0] < ALIGNED, "{}: {a:?}", s.name);
                continue;
            }
            assert!(fits[0].depth >= DEPTH_SPREAD, "{}: {:?}", s.name, fits[0]);
            for (k, f) in fits.iter().enumerate() {
                if k == stored {
                    assert!(f.align >= ALIGNED, "{}: {f:?}", s.name);
                    assert_eq!(says[k], Says::Fits, "{}", s.name);
                } else {
                    assert!(f.align < UNALIGNED, "{}: {f:?}", s.name);
                    assert!(fits[stored].align - f.align >= ALIGN_MARGIN, "{}: {f:?}", s.name);
                    assert_eq!(says[k], Says::DoesNotFit, "{}", s.name);
                }
            }
        }
        // the measured ends the constants sit halfway between
        let counted: Vec<_> = samples.iter().filter(|s| !fence(s)).map(worked).collect();
        let stored_least = counted.iter().map(|(f, _, _)| f.iter().map(|f| f.align).fold(0.0, f64::max)).fold(1.0, f64::min);
        let wrong_most = counted
            .iter()
            .map(|(f, _, _)| {
                let best = f.iter().map(|f| f.align).fold(0.0, f64::max);
                f.iter().map(|f| f.align).filter(|a| *a < best).fold(0.0, f64::max)
            })
            .fold(0.0, f64::max);
        assert!((stored_least - 0.715).abs() < 0.001, "{stored_least}");
        assert!((wrong_most - 0.298).abs() < 0.001, "{wrong_most}");
        assert!((ALIGNED - (stored_least + wrong_most) / 2.0).abs() < 0.005);
        assert!((ALIGN_MARGIN - (0.474 + 0.122) / 2.0).abs() < 0.005);
        assert!((DEPTH_SPREAD - (0.048 + 0.374) / 2.0).abs() < 0.005);
    }

    /// Run D's reading (octahedral) is refuted by its first sample at once:
    /// oct24 is clearly ahead of it, and the warning names oct24.
    #[test]
    fn a_wrong_reading_is_refuted_by_the_stored_decode() {
        let samples = logged();
        let d = samples.iter().find(|s| s.name == "D 1").expect("run D's sample");
        assert_eq!(d.decodes[0].0, "octahedral");
        let (fits, says, _) = worked(d);
        assert_eq!(says[0], Says::DoesNotFit);
        let others = fits[1].align.max(fits[2].align);
        assert!(ahead(others, fits[0].align), "{fits:?}");
        assert!(refutes_now(true, &AtomicU32::new(0)));
        assert_eq!(says[1], Says::Fits);
    }

    #[test]
    fn the_depth_spread() {
        // all one way: none; evenly every way: about 1
        assert_eq!(depth_spread(&[0.0, 0.0, -100.0], 100.0), 0.0);
        assert!((depth_spread(&[0.0, 0.0, 0.0], 100.0) - 1.0).abs() < 1e-12);
        assert_eq!(depth_spread(&[1.0, 2.0, 3.0], 0.0), 0.0);
        assert_eq!(depth_spread(&[f64::NAN, 0.0, 0.0], 10.0), 0.0);
    }

    #[test]
    fn the_least_eigenvalue() {
        assert!((least_eigenvalue(&[[3.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 2.0]]) - 1.0).abs() < 1e-12);
        // eigenvalues 1 and 3 of [[2,1],[1,2]], and 5
        let e = least_eigenvalue(&[[2.0, 1.0, 0.0], [1.0, 2.0, 0.0], [0.0, 0.0, 5.0]]);
        assert!((e - 1.0).abs() < 1e-9, "{e}");
    }

    #[test]
    fn the_switch() {
        assert_eq!(parse_switch(None), Ok(Some(FIRST_AT)));
        assert_eq!(parse_switch(Some(" ")), Ok(Some(FIRST_AT)));
        assert_eq!(parse_switch(Some("0")), Ok(None));
        assert_eq!(parse_switch(Some("240")), Ok(Some(240)));
        assert!(parse_switch(Some("soon")).is_err());
    }

    #[test]
    fn the_reading_is_first_of_the_decodes() {
        for own in [Normals::Oct24, Normals::Octahedral, Normals::Xyz] {
            let order = decodes(own);
            assert_eq!(order[0], own);
            // all three layouts, once each
            for n in [Normals::Oct24, Normals::Octahedral, Normals::Xyz] {
                assert_eq!(order.iter().filter(|o| **o == n).count(), 1);
            }
        }
    }

    #[test]
    fn the_counters_fit_in_their_words() {
        assert!(W_ROUGHNESS + 8 <= W_ALBEDO);
        assert!(W_ALBEDO + 3 <= W_FIT);
        assert!(W_FIT + 3 * FIT_WORDS <= W_MEANS);
        // g's three, then three for each decode
        assert!(W_MEANS + 3 + 3 * 3 <= W_MODELS);
        assert!(15 <= FIT_WORDS);
        // a word for each of the 32 models, twice
        assert!(W_MODELS + 32 <= W_TINTED);
        assert!(W_TINTED + 32 <= WORDS);
    }

    #[test]
    fn the_models_part_lists_the_ones_with_enough_surface() {
        let mut words = [0u32; WORDS];
        // nothing was surface
        assert_eq!(models(&words), "none");
        words[W_SURFACE] = 10_000;
        // 21 has 12.3% of the surface and nearly all of it tinted, 0 most of
        // the rest and none tinted, 5 is under half a percent
        words[W_MODELS + 21] = 1_230;
        words[W_TINTED + 21] = 1_206;
        words[W_MODELS] = 8_000;
        words[W_MODELS + 5] = 40;
        words[W_TINTED + 5] = 40;
        assert_eq!(models(&words), "0 80.0% 0%, 21 12.3% 98%");
        // a tinted count past its model's is read as all of it
        words[W_TINTED] = 9_000;
        assert_eq!(models(&words), "0 80.0% 100%, 21 12.3% 98%");
        // with none over the share
        let mut few = [0u32; WORDS];
        few[W_SURFACE] = 10_000;
        few[W_MODELS + 3] = 49;
        assert_eq!(models(&few), "none");
    }

    #[test]
    fn the_eigenvalues() {
        // a diagonal one's are its diagonal
        assert_eq!(eigenvalues(&[[3.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 2.0]]), [3.0, 1.0, 2.0]);
        // 1 and 3 of [[2,1],[1,2]], and 5: all three, in some order
        let mut e = eigenvalues(&[[2.0, 1.0, 0.0], [1.0, 2.0, 0.0], [0.0, 0.0, 5.0]]);
        e.sort_by(f64::total_cmp);
        for (got, want) in e.into_iter().zip([1.0, 3.0, 5.0]) {
            assert!((got - want).abs() < 1e-9, "{e:?}");
        }
    }

    #[test]
    fn the_survey_compiles() {
        // the shader compiler needs no device
        for r in guides::test_readings() {
            let code = crate::host::compile(&source(&r), s!("main"), s!("cs_5_1"));
            assert!(code.as_ref().is_ok_and(|c| !c.is_empty()), "{r:?}: {:?}", code.err());
        }
    }
}
