//! Check mode: a program of ours and the title's on the same inputs, compared
//! on the card (`VICTORY_OURS_<NAME>=check`).
//!
//! What a checked dispatch does, in the order it is recorded (the seam is in
//! `State::dispatch` and `State::execute_indirect`, the passes are here):
//!
//! 1. Every slot of the entry that writes (`Access::Write`, `ReadWrite`) has a
//!    **shadow**: a resource of ours with the same description as the one the
//!    title bound there, made on the worker `victory-ours-check` and viewed
//!    through a slot of the title's own host view heap (one dynamic slot per
//!    shadow and heap, held for the heap's life, as `rt.rs` holds its run of
//!    views).
//! 2. A **seed** pass copies the title's bytes into the shadow, so that ours
//!    starts from the bytes the title's program starts from (a program that
//!    writes only part of an image leaves the rest as it was in both). A slot
//!    that keeps a history (`Keeps::Feedback`) is seeded once and then left
//!    alone: ours free-runs on its own history beside the title's, and the
//!    compare shows the settled difference, not one step's. An entry with such
//!    a slot runs ours every frame for that reason, and compares on the
//!    sampled ones.
//! 3. Ours dispatches first, its places pointing at the shadows for the slots
//!    it writes (the views it only reads are the title's own). Then the
//!    title's program runs as before into the real outputs, so the frame the
//!    player sees is the title's.
//! 4. A **compare** pass per written slot reads the real view and the shadow
//!    (typed, in the format of the view: decoded as float, unsigned or signed
//!    by [`Class`], buffers as words) and adds to a record of the counters
//!    buffer: elements compared, differing, over the threshold, the greatest
//!    and the summed error. A buffer of records whose order comes from atomics
//!    (`Keeps::Set`) is compared as a set: a count and a sum and an xor of a
//!    hash per record, one group.
//! 5. The compare runs one frame in eight (`VICTORY_OURS_CHECK_EVERY`).
//!
//! How a slot is compared follows from what it keeps and how it is read
//! ([`compare_of`]): integer formats and buffers by bits (a packed encoding in
//! `R32_UINT` has to be exact), a float image the title's CPU reads by bits,
//! any other float image within [`SETTLED`], a set as a set.
//!
//! Where the bytes are: the real views are the title's own host copies on the
//! card, in the state `bind` put them in for the title's program; the shadows
//! are default-heap resources of ours, in the unordered access state for good,
//! so nothing is transitioned: every pass reads and writes through unordered
//! views and a UAV barrier orders them. The seeds and the compares are
//! compute passes on the card, no byte goes through the CPU. The counters are
//! one small buffer (card memory the CPU maps where the system offers it, PC
//! memory the card writes otherwise), read where they are on the stats thread
//! every ten seconds.
//!
//! Threads. [`prepare`], [`Ready::steps`], [`record_before`] and
//! [`record_after`] run on the thread that records the dispatch: a plan over
//! small lists, a lookup under a short lock, descriptor writes, and root
//! constants and dispatches into the list. Shadows, the counters and the
//! pipeline states of the passes are made on worker threads (`victory-ours-check`
//! here, `victory-ours-twin` for the passes' pipelines, [`super::twin::Seam::pass`]);
//! until all of them exist the dispatch is not checked and the title's runs,
//! which is always right. The summary is read on the thread that prints the
//! entry's line.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::code::Program;
use super::places::{
    Access, DWORDS, Keeps, Kind, Miss, Resolved, SLOTS, Seen, Shape, Slot, Source, Titles,
};
use super::twin::{Cell, Choice, Seam, Twin, choice};
use super::{COUNT, Entry, entry};

// -- switches -----------------------------------------------------------------

/// Frames between two compares (`VICTORY_OURS_CHECK_EVERY`, a whole number of at least 1); eight by default, as the design says.
pub(crate) const EVERY: u64 = 8;

/// `value` (the text of `VICTORY_OURS_CHECK_EVERY`) as a number of frames: anything that is not a whole number of at least 1 is [`EVERY`].
fn parse_every(value: Option<&str>) -> u64 {
    value
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&n| n >= 1)
        .unwrap_or(EVERY)
}

/// The frames between two compares: `VICTORY_OURS_CHECK_EVERY`, read once from the environment on whichever thread asks first and fixed for the run. With the master (`VICTORY_OURS`) unset nothing here is asked.
pub(crate) fn every() -> u64 {
    static EVERY_FRAMES: OnceLock<u64> = OnceLock::new();
    *EVERY_FRAMES
        .get_or_init(|| parse_every(std::env::var("VICTORY_OURS_CHECK_EVERY").ok().as_deref()))
}

/// Whether frame `frame` is one the compare runs in, one in `every` (every frame for 1).
pub(crate) fn sampled(frame: u64, every: u64) -> bool {
    every <= 1 || frame.is_multiple_of(every)
}

// -- how a view is compared -------------------------------------------------------

/// How the elements of a typed view are decoded for the compare: the type the view is loaded as.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) enum Class {
    /// Floating point, normalised or not: loaded as `float4` (`FLOAT`, `UNORM`, `R11G11B10_FLOAT`; not `SNORM`, whose load and store are not bit-exact: -128 and -127 both load as -1.0).
    Float,
    /// Unsigned integers: loaded as `uint4`.
    Uint,
    /// Signed integers: loaded as `int4`.
    Sint,
}

/// The class of the host view format `format` (a `DXGI_FORMAT` as `Seen::format` has it), or None where the compare has no decoding for it (typeless, depth, block-compressed, shared exponent).
pub(crate) fn class_of(format: u32) -> Option<Class> {
    let format = DXGI_FORMAT(i32::try_from(format).ok()?);
    Some(match format {
        DXGI_FORMAT_R32G32B32A32_UINT
        | DXGI_FORMAT_R32G32B32_UINT
        | DXGI_FORMAT_R16G16B16A16_UINT
        | DXGI_FORMAT_R32G32_UINT
        | DXGI_FORMAT_R10G10B10A2_UINT
        | DXGI_FORMAT_R8G8B8A8_UINT
        | DXGI_FORMAT_R16G16_UINT
        | DXGI_FORMAT_R32_UINT
        | DXGI_FORMAT_R8G8_UINT
        | DXGI_FORMAT_R16_UINT
        | DXGI_FORMAT_R8_UINT => Class::Uint,
        DXGI_FORMAT_R32G32B32A32_SINT
        | DXGI_FORMAT_R32G32B32_SINT
        | DXGI_FORMAT_R16G16B16A16_SINT
        | DXGI_FORMAT_R32G32_SINT
        | DXGI_FORMAT_R8G8B8A8_SINT
        | DXGI_FORMAT_R16G16_SINT
        | DXGI_FORMAT_R32_SINT
        | DXGI_FORMAT_R8G8_SINT
        | DXGI_FORMAT_R16_SINT
        | DXGI_FORMAT_R8_SINT => Class::Sint,
        DXGI_FORMAT_R32G32B32A32_FLOAT
        | DXGI_FORMAT_R32G32B32_FLOAT
        | DXGI_FORMAT_R16G16B16A16_FLOAT
        | DXGI_FORMAT_R16G16B16A16_UNORM
        | DXGI_FORMAT_R32G32_FLOAT
        | DXGI_FORMAT_R10G10B10A2_UNORM
        | DXGI_FORMAT_R11G11B10_FLOAT
        | DXGI_FORMAT_R8G8B8A8_UNORM
        | DXGI_FORMAT_R16G16_FLOAT
        | DXGI_FORMAT_R16G16_UNORM
        | DXGI_FORMAT_R32_FLOAT
        | DXGI_FORMAT_R8G8_UNORM
        | DXGI_FORMAT_R16_FLOAT
        | DXGI_FORMAT_R16_UNORM
        | DXGI_FORMAT_R8_UNORM
        | DXGI_FORMAT_A8_UNORM
        | DXGI_FORMAT_B8G8R8A8_UNORM => Class::Float,
        _ => return None,
    })
}

/// The relative difference above which a float element counts as over the threshold in a settled or seen compare. The thresholds of the design are proposals (2 %); the counters also hold the greatest and the summed error, so a run can be read against another figure.
pub(crate) const SETTLED: f32 = 0.02;

/// How a written slot's elements are compared.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Compare {
    /// Bit for bit (decoded elements whose bits are the same; a buffer's words).
    Bits,
    /// Relative difference within this fraction (`SETTLED`): an element differs when its decoded value does and is over the threshold when the relative difference passes the fraction.
    Within(f32),
    /// A buffer of records of this many words compared as a set: the same count of non-empty records, the same sum and xor of their hashes.
    Set { record_words: u32 },
}

/// Largest record of a set compare, in words: the compare pass reads each record in a loop.
const RECORD_WORDS_MOST: u32 = 64;

/// How the written slot `slot` is compared, from what it keeps and, for an image, the class of its format; None where it cannot be (a set whose records are not whole words, or a record bigger than [`RECORD_WORDS_MOST`]).
///
/// * A buffer: [`Keeps::Set`] as a set of its records; [`Keeps::Feedback`] within [`SETTLED`], its words read as floats; anything else by bits.
/// * An image of integers: by bits (packed encodings must be exact, whatever they keep).
/// * An image of floats: by bits when the title's CPU reads it ([`Keeps::Cpu`]), else within [`SETTLED`].
pub(crate) fn compare_of(slot: &Slot, class: Option<Class>) -> Option<Compare> {
    match slot.shape {
        Shape::Raw | Shape::Structured(_) => match slot.keeps {
            Keeps::Set => match slot.shape {
                Shape::Structured(stride)
                    if stride >= 4 && stride % 4 == 0 && stride / 4 <= RECORD_WORDS_MOST =>
                {
                    Some(Compare::Set {
                        record_words: stride / 4,
                    })
                }
                _ => None,
            },
            Keeps::Feedback => Some(Compare::Within(SETTLED)),
            Keeps::Frame | Keeps::Cpu => Some(Compare::Bits),
        },
        Shape::Tex2D | Shape::Tex3D => match (class?, slot.keeps) {
            (Class::Uint | Class::Sint, _) | (Class::Float, Keeps::Cpu) => Some(Compare::Bits),
            (Class::Float, _) => Some(Compare::Within(SETTLED)),
        },
        Shape::Cube | Shape::Words(_) => None,
    }
}

// -- what is checked ----------------------------------------------------------------

/// A texture's description, the part a shadow copies: plain data, so a plan can be made and tested without a device.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) struct TexDesc {
    /// `D3D12_RESOURCE_DIMENSION`: 3 for a 2D texture, 4 for a volume.
    pub(crate) dimension: i32,
    pub(crate) width: u64,
    pub(crate) height: u32,
    /// Array size, or depth for a volume.
    pub(crate) depth: u16,
    pub(crate) mips: u16,
    /// The resource's own format (what the host made it as), which may be typeless: the views carry the typed one.
    pub(crate) format: i32,
    pub(crate) samples: u32,
}

impl TexDesc {
    /// The description of `d`, a resource the host made.
    pub(crate) fn of(d: &D3D12_RESOURCE_DESC) -> TexDesc {
        TexDesc {
            dimension: d.Dimension.0,
            width: d.Width,
            height: d.Height,
            depth: d.DepthOrArraySize,
            mips: d.MipLevels,
            format: d.Format.0,
            samples: d.SampleDesc.Count,
        }
    }

    /// The description of a shadow of this texture: the same size, levels and format, one sample, unordered access allowed, no other flag (a shadow is never a target, never depth).
    fn resource_desc(&self) -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION(self.dimension),
            Alignment: 0,
            Width: self.width,
            Height: self.height,
            DepthOrArraySize: self.depth,
            MipLevels: self.mips,
            Format: DXGI_FORMAT(self.format),
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        }
    }
}

/// What the unordered view of a slot looks at, as [`Titles::target`] reports it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Target {
    /// A texture the host made for the title's: its description, the title's view record (its 10 words as `descriptor::host::uav_desc` reads them; None: the texture's own view) and an identity (the host resource's address) that tells two textures of one description apart.
    Texture {
        desc: TexDesc,
        words: Option<[u32; 10]>,
        id: u64,
    },
    /// A buffer: the bytes the view covers, and an identity (the title's address of it).
    Buffer { bytes: u64, id: u64 },
}

/// How a slot's view is read by the passes.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) enum Layout {
    /// A 2D image read as the class's type.
    Tex2D(Class),
    /// A volume read as the class's type.
    Tex3D(Class),
    /// A buffer read as raw words.
    Words,
}

/// One written slot of a dispatch, planned: what is compared and how, before any device object is looked at.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct Spec {
    /// The slot's index in the entry's list.
    pub(crate) slot: usize,
    /// Its index in the places block.
    pub(crate) place: usize,
    /// The heap index of the title's view of it.
    pub(crate) real: u32,
    pub(crate) layout: Layout,
    pub(crate) compare: Compare,
    pub(crate) keeps: Keeps,
    /// Texels (width, height, depth) of the view's first level, or the words of a buffer in the first.
    pub(crate) dims: [u32; 3],
    pub(crate) target: Target,
}

/// Why a dispatch of an entry in check mode is not checked (the title's program ran alone). Counted for the entry's line; the first of each is logged with its detail.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Skip {
    /// The entry has no slot that writes: nothing to compare.
    Nothing,
    /// The twin is not made yet or will not be.
    Twin,
    /// The contract of the dispatch does not hold ([`Miss`]): a view, a size, a count of groups.
    Contract,
    /// A written slot is a shape the passes do not read (a cube), a view the title's table does not describe, or a set whose records are not whole words.
    Shape,
    /// A written image has a format the compare has no decoding for.
    Format,
    /// A written view's extent is not known or does not fit the passes.
    Size,
    /// A shadow is not made yet, will not be, or the shadows are at their limit.
    Shadow,
    /// The counters are not made yet or cannot be.
    Counters,
    /// The host view heap has no slot for a view of ours.
    View,
    /// The pipeline state of a pass is not made yet or will not be.
    Pass,
}

impl Skip {
    const ALL: [Skip; 10] = [
        Skip::Nothing,
        Skip::Twin,
        Skip::Contract,
        Skip::Shape,
        Skip::Format,
        Skip::Size,
        Skip::Shadow,
        Skip::Counters,
        Skip::View,
        Skip::Pass,
    ];

    pub(crate) fn text(self) -> &'static str {
        match self {
            Skip::Nothing => "no slot that writes",
            Skip::Twin => "twin not ready",
            Skip::Contract => "contract not met",
            Skip::Shape => "shape not comparable",
            Skip::Format => "format not comparable",
            Skip::Size => "extent not known",
            Skip::Shadow => "shadow not ready",
            Skip::Counters => "counters not ready",
            Skip::View => "no view slot",
            Skip::Pass => "pass not ready",
        }
    }
}

/// Plans the compare of a dispatch: for every slot of `slots` that writes, from where `resolved` found it, what the title bound there (`titles`) and how it is to be compared. Pure over `titles`: no device object is made or asked. A slot that cannot be compared refuses the dispatch with the reason; one that is not written is not looked at. On the thread that records the dispatch.
pub(crate) fn plan(
    slots: &[Slot],
    resolved: &Resolved,
    titles: &impl Titles,
) -> Result<Vec<Spec>, Skip> {
    let mut specs = Vec::new();
    for b in &resolved.bound {
        let Some(slot) = slots.get(b.slot) else {
            return Err(Skip::Shape);
        };
        if !slot.access.writes() {
            continue;
        }
        // A history written but not read through the same view (a ping-pong reads the previous frame through another slot) cannot free-run: `record_before` swaps only the places of written slots, so ours would read the title's real history and every compare would be one step from it, which proves nothing in a feedback loop. Only a read-write history is kept in place.
        if slot.keeps == Keeps::Feedback && slot.access == Access::Write {
            return Err(Skip::Shape);
        }
        let Source::Table { root, dword } = b.from else {
            return Err(Skip::Shape);
        };
        let (Some(seen), Some(target)) = (titles.view(root, dword), titles.target(root, dword))
        else {
            return Err(Skip::Shape);
        };
        if seen.kind != Kind::Uav {
            return Err(Skip::Shape);
        }
        let (layout, dims, class) = layout_of(slot, &seen, &target, titles)?;
        let Some(compare) = compare_of(slot, class) else {
            return Err(Skip::Shape);
        };
        specs.push(Spec {
            slot: b.slot,
            place: usize::from(b.index),
            real: seen.index,
            layout,
            compare,
            keeps: slot.keeps,
            dims,
            target,
        });
    }
    if specs.is_empty() {
        return Err(Skip::Nothing);
    }
    Ok(specs)
}

/// How the passes read the view `seen` of `slot` whose target is `target`: the layout, the texels or words it covers, and for an image the class of its format.
fn layout_of(
    slot: &Slot,
    seen: &Seen,
    target: &Target,
    titles: &impl Titles,
) -> Result<(Layout, [u32; 3], Option<Class>), Skip> {
    let extent = |axes: usize| -> Result<[u32; 3], Skip> {
        let e = seen.extent.ok_or(Skip::Size)?;
        let mut dims = [1u32; 3];
        for (to, from) in dims.iter_mut().zip(e).take(axes) {
            *to = u32::try_from(from)
                .ok()
                .filter(|&n| n > 0)
                .ok_or(Skip::Size)?;
        }
        Ok(dims)
    };
    match (slot.shape, target) {
        (Shape::Tex2D | Shape::Tex3D, Target::Texture { desc, .. }) => {
            // a multisampled texture has no typed unordered view to read
            if desc.samples > 1 {
                return Err(Skip::Shape);
            }
            let class = class_of(seen.format).ok_or(Skip::Format)?;
            // the passes load typed from the view, which is undefined where the device cannot
            if !titles.typed_load(seen.format) {
                return Err(Skip::Format);
            }
            if slot.shape == Shape::Tex2D {
                Ok((Layout::Tex2D(class), extent(2)?, Some(class)))
            } else {
                Ok((Layout::Tex3D(class), extent(3)?, Some(class)))
            }
        }
        (Shape::Raw | Shape::Structured(_), Target::Buffer { bytes, .. }) => {
            let words = u32::try_from(bytes / 4)
                .ok()
                .filter(|&n| n > 0)
                .ok_or(Skip::Size)?;
            Ok((Layout::Words, [words, 1, 1], None))
        }
        _ => Err(Skip::Shape),
    }
}

// -- the passes -------------------------------------------------------------------------

/// A pass of check mode.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) enum Pass {
    /// Copies the title's view into the shadow's.
    Seed(Layout),
    /// Compares the title's view with the shadow's, element by element.
    Compare(Layout),
    /// Compares two buffers as sets of records.
    CompareSet,
}

/// The HLSL of every pass, after the header every program of ours starts with ([`super::code::HEADER`]), which supplies `PLACE(k)` and the views. The twin's root signature (the title's with the places block) serves the passes too: nothing here has a root signature of its own, so a pass runs in the list as the twin does, with every root argument the title set standing. The 16 dwords of the block are read as plain numbers by `PLACE(0)` to `PLACE(11)`:
///
/// ```text
///  0 heap index of the title's view      1 heap index of the shadow's view
///  2 heap index of the counters          3 byte offset of the slot's record in them
///  4 width, or words of a buffer         5 height          6 depth
///  7 mode: 0 bits, 1 within              8 tolerance (float bits)
///  9 record words of a set
/// ```
///
/// A record of the counters is 16 words (`RECORD_WORDS`): 0 compared, 1 differing, 2 over the threshold, 3 greatest error (the float's bits), 4 and 5 the summed error in 1/256 as a 64-bit number (low word, high word), 6 passes, 7 and 8 the records of the title's and of the shadow's buffer in the last set compare, 9, 10 and 11 the high words of compared, differing and over (each carries into its high word the way the sum does).
const SOURCE: &str = r#"
#if SHAPE != 0
#if CLASS == 0
#define V float4
#define BITSDIFF(a, b) any(asuint(a) != asuint(b))
#elif CLASS == 1
#define V uint4
#define BITSDIFF(a, b) any((a) != (b))
#else
#define V int4
#define BITSDIFF(a, b) any((a) != (b))
#endif
#endif

#if SHAPE == 3
RWTexture3D<V> VOL(uint k) { return ResourceDescriptorHeap[PLACE(k)]; }
#endif

// a flat index over the groups of a buffer dispatch: 32768 groups of 64 threads a row
uint flat(uint3 id) { return id.y * 2097152u + id.x; }

// what one wave adds to the slot's record: lane 0 does the atomics
void note(bool valid, bool diff, bool over, float err, bool first) {
    uint n = WaveActiveCountBits(valid);
    uint d = WaveActiveCountBits(valid && diff);
    uint o = WaveActiveCountBits(valid && over);
    uint m = WaveActiveMax(valid ? asuint(err) : 0u);
    uint s = WaveActiveSum(valid ? (uint)(err * 256.0f) : 0u);
    if (WaveIsFirstLane()) {
        RWByteAddressBuffer c = RWRAW(2);
        uint at = PLACE(3);
        uint was;
        if (n != 0u) {
            c.InterlockedAdd(at, n, was);
            if (was + n < was) c.InterlockedAdd(at + 36u, 1u, was);
        }
        if (d != 0u) {
            c.InterlockedAdd(at + 4u, d, was);
            if (was + d < was) c.InterlockedAdd(at + 40u, 1u, was);
        }
        if (o != 0u) {
            c.InterlockedAdd(at + 8u, o, was);
            if (was + o < was) c.InterlockedAdd(at + 44u, 1u, was);
        }
        if (m != 0u) c.InterlockedMax(at + 12u, m, was);
        if (s != 0u) {
            c.InterlockedAdd(at + 16u, s, was);
            if (was + s < was) c.InterlockedAdd(at + 20u, 1u, was);
        }
        if (first) c.InterlockedAdd(at + 24u, 1u, was);
    }
}

// the error of a worst component (NaN and huge values count as 65535) and whether it is over the threshold
float clampErr(float e) { return (e != e || e > 65535.0f) ? 65535.0f : e; }

#if SHAPE != 0
void judge(V a, V b, out bool diff, out bool over, out float err) {
    float4 fa = float4(a);
    float4 fb = float4(b);
    float4 d = abs(fa - fb);
    float worst = max(max(d.x, d.y), max(d.z, d.w));
    err = clampErr(worst);
    diff = BITSDIFF(a, b);
    if (PLACE(7) == 0u) {
        over = diff;
    } else {
        float4 scale = max(max(abs(fa), abs(fb)), 1.0e-4f);
        float4 rel = d / scale;
        float r = max(max(rel.x, rel.y), max(rel.z, rel.w));
        over = diff && (r != r || r > asfloat(PLACE(8)));
    }
}
#endif

#if SHAPE == 2
[numthreads(8, 8, 1)]
void seed(uint3 id : SV_DispatchThreadID) {
    if (id.x >= PLACE(4) || id.y >= PLACE(5)) return;
    RWTexture2D<V> from = RWTEX2D<V>(0);
    RWTexture2D<V> to = RWTEX2D<V>(1);
    to[id.xy] = from[id.xy];
}

[numthreads(8, 8, 1)]
void compare(uint3 id : SV_DispatchThreadID) {
    bool valid = id.x < PLACE(4) && id.y < PLACE(5);
    bool diff = false;
    bool over = false;
    float err = 0.0f;
    if (valid) {
        RWTexture2D<V> real = RWTEX2D<V>(0);
        RWTexture2D<V> mine = RWTEX2D<V>(1);
        judge(real[id.xy], mine[id.xy], diff, over, err);
    }
    note(valid, diff, over, err, all(id == uint3(0, 0, 0)));
}
#elif SHAPE == 3
[numthreads(8, 8, 1)]
void seed(uint3 id : SV_DispatchThreadID) {
    if (id.x >= PLACE(4) || id.y >= PLACE(5) || id.z >= PLACE(6)) return;
    RWTexture3D<V> from = VOL(0);
    RWTexture3D<V> to = VOL(1);
    to[id] = from[id];
}

[numthreads(8, 8, 1)]
void compare(uint3 id : SV_DispatchThreadID) {
    bool valid = id.x < PLACE(4) && id.y < PLACE(5) && id.z < PLACE(6);
    bool diff = false;
    bool over = false;
    float err = 0.0f;
    if (valid) {
        RWTexture3D<V> real = VOL(0);
        RWTexture3D<V> mine = VOL(1);
        judge(real[id], mine[id], diff, over, err);
    }
    note(valid, diff, over, err, all(id == uint3(0, 0, 0)));
}
#else
[numthreads(64, 1, 1)]
void seed(uint3 id : SV_DispatchThreadID) {
    uint i = flat(id);
    if (i >= PLACE(4)) return;
    RWRAW(1).Store(i * 4u, RWRAW(0).Load(i * 4u));
}

[numthreads(64, 1, 1)]
void compare(uint3 id : SV_DispatchThreadID) {
    uint i = flat(id);
    bool valid = i < PLACE(4);
    bool diff = false;
    bool over = false;
    float err = 0.0f;
    if (valid) {
        uint a = RWRAW(0).Load(i * 4u);
        uint b = RWRAW(1).Load(i * 4u);
        diff = a != b;
        if (PLACE(7) == 0u) {
            // words by bits: the error is the number of bits that differ
            err = (float)countbits(a ^ b);
            over = diff;
        } else {
            float fa = asfloat(a);
            float fb = asfloat(b);
            float d = abs(fa - fb);
            err = clampErr(d);
            float rel = d / max(max(abs(fa), abs(fb)), 1.0e-4f);
            over = diff && (rel != rel || rel > asfloat(PLACE(8)));
        }
    }
    note(valid, diff, over, err, i == 0u && valid);
}

// a set compare is one group: every record of each buffer is hashed, and the count, the sum and the xor of the hashes of the non-empty ones are what is compared
groupshared uint set_count[2];
groupshared uint set_sum[2];
groupshared uint set_xor[2];

uint mix(uint h) {
    h ^= h >> 16;
    h *= 0x7feb352du;
    h ^= h >> 15;
    h *= 0x846ca68bu;
    h ^= h >> 16;
    return h;
}

[numthreads(256, 1, 1)]
void compare_set(uint3 t : SV_GroupThreadID) {
    uint stride = max(PLACE(9), 1u);
    uint records = PLACE(4) / stride;
    if (t.x < 2u) {
        set_count[t.x] = 0u;
        set_sum[t.x] = 0u;
        set_xor[t.x] = 0u;
    }
    GroupMemoryBarrierWithGroupSync();
    for (uint side = 0u; side < 2u; side++) {
        RWByteAddressBuffer buf = RWRAW(side);
        uint count = 0u;
        uint sum = 0u;
        uint x = 0u;
        for (uint r = t.x; r < records; r += 256u) {
            uint h = 2166136261u;
            uint any_word = 0u;
            for (uint w = 0u; w < stride; w++) {
                uint v = buf.Load((r * stride + w) * 4u);
                any_word |= v;
                h = (h ^ v) * 16777619u;
            }
            if (any_word != 0u) {
                h = mix(h);
                count++;
                sum += h;
                x ^= h;
            }
        }
        uint was;
        InterlockedAdd(set_count[side], count, was);
        InterlockedAdd(set_sum[side], sum, was);
        InterlockedXor(set_xor[side], x, was);
    }
    GroupMemoryBarrierWithGroupSync();
    if (t.x == 0u) {
        bool differ = set_count[0] != set_count[1] || set_sum[0] != set_sum[1] || set_xor[0] != set_xor[1];
        RWByteAddressBuffer c = RWRAW(2);
        uint at = PLACE(3);
        uint was;
        c.InterlockedAdd(at, 1u, was);
        if (was == 0xFFFFFFFFu) c.InterlockedAdd(at + 36u, 1u, was);
        c.InterlockedAdd(at + 24u, 1u, was);
        if (differ) {
            c.InterlockedAdd(at + 4u, 1u, was);
            if (was == 0xFFFFFFFFu) c.InterlockedAdd(at + 40u, 1u, was);
            c.InterlockedAdd(at + 8u, 1u, was);
            if (was == 0xFFFFFFFFu) c.InterlockedAdd(at + 44u, 1u, was);
        }
        c.Store(at + 28u, set_count[0]);
        c.Store(at + 32u, set_count[1]);
    }
}
#endif
"#;

/// The number of programs: a seed and a compare for each of seven layouts (2D and 3D images of each class, buffers), and the set compare.
const PROGRAM_COUNT: usize = 15;

macro_rules! pass_program {
    ($name:literal, $entry:literal, $shape:literal, $class:literal) => {
        Program {
            name: $name,
            source: SOURCE,
            entry: $entry,
            defines: &[("SHAPE", $shape), ("CLASS", $class)],
            half: false,
        }
    };
}

/// Every program of check mode: the seeds of the seven layouts, then the compares, then the set compare. [`index`] says which is which.
static PROGRAMS: [Program; PROGRAM_COUNT] = [
    pass_program!("check seed 2d float", "seed", "2", "0"),
    pass_program!("check seed 2d uint", "seed", "2", "1"),
    pass_program!("check seed 2d sint", "seed", "2", "2"),
    pass_program!("check seed 3d float", "seed", "3", "0"),
    pass_program!("check seed 3d uint", "seed", "3", "1"),
    pass_program!("check seed 3d sint", "seed", "3", "2"),
    pass_program!("check seed words", "seed", "0", "0"),
    pass_program!("check compare 2d float", "compare", "2", "0"),
    pass_program!("check compare 2d uint", "compare", "2", "1"),
    pass_program!("check compare 2d sint", "compare", "2", "2"),
    pass_program!("check compare 3d float", "compare", "3", "0"),
    pass_program!("check compare 3d uint", "compare", "3", "1"),
    pass_program!("check compare 3d sint", "compare", "3", "2"),
    pass_program!("check compare words", "compare", "0", "0"),
    pass_program!("check compare set", "compare_set", "0", "0"),
];

/// Where a layout's program is among the seven of a kind of pass.
fn layout_index(layout: Layout) -> usize {
    let class = |c| match c {
        Class::Float => 0,
        Class::Uint => 1,
        Class::Sint => 2,
    };
    match layout {
        Layout::Tex2D(c) => class(c),
        Layout::Tex3D(c) => 3 + class(c),
        Layout::Words => 6,
    }
}

/// The place of `pass`'s program in [`PROGRAMS`].
pub(crate) fn index(pass: Pass) -> usize {
    match pass {
        Pass::Seed(layout) => layout_index(layout),
        Pass::Compare(layout) => 7 + layout_index(layout),
        Pass::CompareSet => 14,
    }
}

/// The program of `pass`.
pub(crate) fn program(pass: Pass) -> &'static Program {
    &PROGRAMS[index(pass)]
}

/// Every program of check mode, for the tests that compile them all.
#[cfg(test)]
pub(crate) fn programs() -> &'static [Program] {
    &PROGRAMS
}

/// The group counts of a pass over `dims` (texels, or words of a buffer in the first).
pub(crate) fn groups(pass: Pass, layout: Layout, dims: [u32; 3]) -> [u32; 3] {
    if pass == Pass::CompareSet {
        return [1, 1, 1];
    }
    match layout {
        Layout::Tex2D(_) => [dims[0].div_ceil(8), dims[1].div_ceil(8), 1],
        Layout::Tex3D(_) => [dims[0].div_ceil(8), dims[1].div_ceil(8), dims[2]],
        Layout::Words => {
            // 64 threads a group, 32768 groups a row (the shader's `flat`)
            let all = dims[0].div_ceil(64);
            [all.min(32768), all.div_ceil(32768), 1]
        }
    }
}

// -- the counters -------------------------------------------------------------------------------

/// Words of one slot's record of the counters (see [`SOURCE`]).
pub(crate) const RECORD_WORDS: usize = 16;
/// Bytes of one record.
pub(crate) const RECORD_BYTES: u64 = RECORD_WORDS as u64 * 4;
/// Bytes of the counters: a record for each slot of each entry (at least one record, so that there is a buffer to make).
pub(crate) const COUNTER_BYTES: u64 =
    (if COUNT == 0 { 1 } else { COUNT }) as u64 * SLOTS as u64 * RECORD_BYTES;

/// The byte offset of the record of slot `slot` of entry `entry` in the counters.
pub(crate) fn record_offset(entry: u8, slot: usize) -> u32 {
    ((usize::from(entry) * SLOTS + slot) as u64 * RECORD_BYTES) as u32
}

/// A record of the counters, decoded.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub(crate) struct Record {
    pub(crate) compared: u64,
    pub(crate) differing: u64,
    pub(crate) over: u64,
    /// The greatest error of one element: the largest relative-free difference of a decoded component, or the most bits of a word that differ.
    pub(crate) greatest: f32,
    /// The summed error of all elements.
    pub(crate) sum: f64,
    /// Compare passes recorded for the slot.
    pub(crate) passes: u64,
    /// The records of the title's and the shadow's buffer in the last set compare.
    pub(crate) sets: (u32, u32),
}

impl Record {
    /// Decodes the 16 words the card wrote.
    pub(crate) fn of(w: &[u32; RECORD_WORDS]) -> Record {
        Record {
            // 64-bit counts: low word first, the carries are in words 9 to 11
            compared: (u64::from(w[9]) << 32) | u64::from(w[0]),
            differing: (u64::from(w[10]) << 32) | u64::from(w[1]),
            over: (u64::from(w[11]) << 32) | u64::from(w[2]),
            greatest: f32::from_bits(w[3]),
            // 1/256 units, in two words
            sum: ((u64::from(w[5]) << 32) | u64::from(w[4])) as f64 / 256.0,
            passes: u64::from(w[6]),
            sets: (w[7], w[8]),
        }
    }

    /// The mean error of an element, 0 before anything is compared.
    pub(crate) fn mean(&self) -> f64 {
        if self.compared == 0 {
            0.0
        } else {
            self.sum / self.compared as f64
        }
    }

    /// The slot's row of the entry's line.
    pub(crate) fn text(&self, name: &str, compare: Option<Compare>) -> String {
        if matches!(compare, Some(Compare::Set { .. })) {
            return format!(
                "{name}: {} set compares, {} differing (records last {} and {})",
                self.compared, self.differing, self.sets.0, self.sets.1
            );
        }
        format!(
            "{name}: {} compares, {} elements, {} differing, {} over, greatest {:.4}, mean {:.6}",
            self.passes,
            self.compared,
            self.differing,
            self.over,
            self.greatest,
            self.mean()
        )
    }
}

/// The counters: one buffer, held for the run.
pub(crate) struct Counters {
    /// Held so that the views of it stay valid.
    pub(crate) buffer: ID3D12Resource,
    /// The mapping, as an address (read with volatile loads only).
    data: usize,
}

// SAFETY: a D3D12 resource is free-threaded and the mapping is only read with volatile loads of whole words.
unsafe impl Send for Counters {}
// SAFETY: as above.
unsafe impl Sync for Counters {}

impl Counters {
    /// The record of slot `slot` of entry `entry`: its words as the card has added to them so far (the 64-bit numbers' two words are read again until the high one holds still, so a carry in the middle of a read does not show).
    fn read(&self, entry: u8, slot: usize) -> Option<[u32; RECORD_WORDS]> {
        // outside the mapping: no record
        if usize::from(entry) >= COUNT || slot >= SLOTS {
            return None;
        }
        let at = record_offset(entry, slot) as usize;
        let words = (self.data as *const u8).wrapping_add(at).cast::<u32>();
        let read = |w: usize| {
            // SAFETY: inside the mapping (an entry and a slot below their counts, 16 words a record); the card writes whole dwords.
            unsafe { words.add(w).read_volatile() }
        };
        let mut out = [0u32; RECORD_WORDS];
        for (w, to) in out.iter_mut().enumerate() {
            *to = read(w);
        }
        // each 64-bit number is (high word, low word): the pair is read again until the high one holds still
        for (low_at, high_at) in [(4, 5), (0, 9), (1, 10), (2, 11)] {
            for _ in 0..4 {
                let (high, low, again) = (read(high_at), read(low_at), read(high_at));
                if high == again {
                    out[low_at] = low;
                    out[high_at] = high;
                    break;
                }
            }
        }
        Some(out)
    }
}

/// The counters once made on the worker: unset until then, `Some(None)` when they cannot be.
static COUNTERS: OnceLock<Option<Counters>> = OnceLock::new();
/// The counters were asked for (the worker is making them).
static COUNTERS_ASKED: AtomicBool = AtomicBool::new(false);

/// Makes the counters on `device`'s host: card memory the CPU maps where the system offers it (the card adds to it a wave at a time, and a read of the mapping every ten seconds crosses the bus a word at a time), else PC memory the card writes (as `rt.rs`'s check counts); an allocation of its own either way, so that a view of it starts at byte 0. Zeroed before anything is bound to it. On the worker.
fn make_counters() -> Option<Counters> {
    let host = crate::host::host()?;
    let (buffer, data) = host
        .mapped_card_buffer(COUNTER_BYTES, true)
        .or_else(|| host.shared_buffer_own(COUNTER_BYTES))
        .filter(|(_, data)| !data.is_null())?;
    crate::host::name(&buffer, || "ours check counters".into());
    // SAFETY: `COUNTER_BYTES` mapped bytes of ours, written before anything is bound to the buffer.
    unsafe { data.write_bytes(0, COUNTER_BYTES as usize) };
    Some(Counters {
        buffer,
        data: data as usize,
    })
}

/// How the counters stand: made, asked for and not yet, or refused.
enum CountersNow {
    Made(&'static Counters),
    NotReady,
    Refused,
}

/// The counters; the first ask sends their making to the worker and says not ready. One load afterwards.
fn counters() -> CountersNow {
    match COUNTERS.get() {
        Some(Some(c)) => CountersNow::Made(c),
        Some(None) => CountersNow::Refused,
        None => {
            if !COUNTERS_ASKED.swap(true, Relaxed) {
                send(Task::Counters);
            }
            CountersNow::NotReady
        }
    }
}

// -- shadows ----------------------------------------------------------------------------------------

/// What a shadow looks like: a texture of this description, or this many bytes.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) enum Form {
    Texture(TexDesc),
    Buffer(u64),
}

/// A shadow's identity: one per entry, slot and form, and for a slot that keeps a history one per title resource (`history`: the title resource's identity; 0 otherwise), so two history textures of one description do not share one history.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) struct ShadowKey {
    pub(crate) entry: u8,
    pub(crate) slot: u8,
    pub(crate) form: Form,
    pub(crate) history: u64,
}

impl ShadowKey {
    /// The key of the shadow of `spec`, a slot of entry `entry`.
    pub(crate) fn of(entry: u8, spec: &Spec) -> ShadowKey {
        let (form, id) = match spec.target {
            Target::Texture { desc, id, .. } => (Form::Texture(desc), id),
            Target::Buffer { bytes, id } => (Form::Buffer(bytes), id),
        };
        ShadowKey {
            entry,
            slot: spec.slot as u8,
            form,
            history: if spec.keeps == Keeps::Feedback { id } else { 0 },
        }
    }
}

/// A shadow: a resource of ours the size of what the title bound, in the unordered access state for good.
pub(crate) struct Shadow {
    pub(crate) resource: ID3D12Resource,
    /// Tells it from the others in the maps of views.
    pub(crate) id: u64,
    /// A seed has been recorded into it.
    seeded: AtomicBool,
}

impl Shadow {
    /// Whether the seed of this shadow is recorded now, and notes it: always for a slot that keeps nothing past the frame, once for one that keeps a history ([`Keeps::Feedback`]).
    pub(crate) fn take_seed(&self, keeps: Keeps) -> bool {
        needs_seed(keeps, self.seeded.swap(true, Relaxed))
    }
}

/// The rule of [`Shadow::take_seed`]: a seed unless the slot keeps a history and has been seeded already.
pub(crate) fn needs_seed(keeps: Keeps, seeded: bool) -> bool {
    !(keeps == Keeps::Feedback && seeded)
}

/// Makes the shadow of `form` on `device`: a committed resource in the default heap in the unordered access state (a texture only enters that state by being made in it; it never leaves). Not on a thread that records.
pub(crate) fn make_shadow(device: &ID3D12Device, form: Form, id: u64) -> Option<Shadow> {
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        ..Default::default()
    };
    let desc = match form {
        Form::Texture(t) => {
            if t.samples > 1 || t.width == 0 || t.height == 0 || t.depth == 0 {
                return None;
            }
            t.resource_desc()
        }
        Form::Buffer(bytes) => {
            if bytes < 4 {
                return None;
            }
            D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: bytes,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                ..Default::default()
            }
        }
    };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation of a resource on a live device; the description is ours.
    let created = unsafe {
        device.CreateCommittedResource(
            &heap,
            D3D12_HEAP_FLAG_NONE,
            &desc,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            None,
            &mut made,
        )
    };
    if let Err(e) = created {
        tracing::warn!(error = %e, ?form, "ours check: no shadow");
        return None;
    }
    Some(Shadow {
        resource: made?,
        id,
        seeded: AtomicBool::new(false),
    })
}

/// Shadows the registry may hold: a history texture a title ping-pongs between takes one each, and each is held for the run.
const SHADOWS_MOST: usize = 128;

type ShadowCell = Arc<OnceLock<Option<Arc<Shadow>>>>;

/// A shadow's place in the registry: its cell and the frame a dispatch last asked for it.
struct ShadowSlot {
    cell: ShadowCell,
    last: u64,
}

/// Frames a shadow may go unasked for before a new form of its entry and slot (a render size, a history texture the title made again), or a full registry, retires it. A ping-pong's two histories are asked for every frame, so neither is retired by the other.
const SHADOW_STALE: u64 = 300;

/// The shadows made or being made, by key.
static SHADOWS: Mutex<Option<HashMap<ShadowKey, ShadowSlot>>> = Mutex::new(None);
/// The identities of the shadows retired, in order: a heap gives back their views once ([`release_retired_views`]).
static RETIRED: Mutex<Vec<u64>> = Mutex::new(Vec::new());
/// How many of [`RETIRED`] each view heap (by its identity) has given back the views of.
static RETIRED_GIVEN: Mutex<Option<HashMap<u64, usize>>> = Mutex::new(None);
/// The next shadow's identity.
static NEXT_SHADOW: AtomicU64 = AtomicU64::new(1);

/// How a shadow stands.
enum ShadowNow {
    Made(Arc<Shadow>),
    NotReady,
    Refused,
}

/// The shadow for `key`: the first ask sends its making to the worker and says not ready. A short lock for the lookup; any thread that records a dispatch.
fn shadow(key: ShadowKey) -> ShadowNow {
    let frame = crate::frame::current();
    let cell = {
        let mut shadows = SHADOWS.lock().unwrap_or_else(|e| e.into_inner());
        let map = shadows.get_or_insert_with(HashMap::new);
        match map.get_mut(&key) {
            Some(slot) => {
                slot.last = frame;
                slot.cell.clone()
            }
            None => {
                retire_stale(map, &key, frame);
                if map.len() >= SHADOWS_MOST {
                    return ShadowNow::Refused;
                }
                let cell: ShadowCell = Arc::new(OnceLock::new());
                map.insert(
                    key,
                    ShadowSlot {
                        cell: cell.clone(),
                        last: frame,
                    },
                );
                send(Task::Shadow(key, cell.clone()));
                return ShadowNow::NotReady;
            }
        }
    };
    match cell.get() {
        Some(Some(s)) => ShadowNow::Made(s.clone()),
        Some(None) => ShadowNow::Refused,
        None => ShadowNow::NotReady,
    }
}

/// Retires the shadows that `key`, new to the registry, replaces: those of its entry and slot (another form or history texture) not asked for in [`SHADOW_STALE`] frames, and, with the registry full, any that are not. A retired shadow leaves the registry (its card memory goes when the lists that use it are done) and its identity is queued for its views to be given back. Under the registry's lock.
fn retire_stale(map: &mut HashMap<ShadowKey, ShadowSlot>, key: &ShadowKey, frame: u64) {
    let full = map.len() >= SHADOWS_MOST;
    let stale: Vec<ShadowKey> = map
        .iter()
        .filter(|(k, v)| {
            frame.saturating_sub(v.last) > SHADOW_STALE
                && (full || (k.entry == key.entry && k.slot == key.slot))
        })
        .map(|(k, _)| *k)
        .collect();
    if stale.is_empty() {
        return;
    }
    let mut retired = RETIRED.lock().unwrap_or_else(|e| e.into_inner());
    for k in stale {
        if let Some(slot) = map.remove(&k)
            && let Some(Some(made)) = slot.cell.get()
        {
            retired.push(made.id);
        }
    }
}

/// Gives back, in `heap`, the view slots of the shadows retired since it last did: the slot's resource goes to the retirement of the submissions that may still use it. On the thread that records a dispatch.
fn release_retired_views(heap: &crate::descriptor::host::HostHeap) {
    let ids: Vec<u64> = {
        let retired = RETIRED.lock().unwrap_or_else(|e| e.into_inner());
        let mut given = RETIRED_GIVEN.lock().unwrap_or_else(|e| e.into_inner());
        let done = given
            .get_or_insert_with(HashMap::new)
            .entry(heap.id())
            .or_insert(0);
        if *done >= retired.len() {
            return;
        }
        let ids = retired[*done..].to_vec();
        *done = retired.len();
        ids
    };
    let mut views = VIEWS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(map) = views.as_mut() else {
        return;
    };
    for id in ids {
        if let Some(index) = map.remove(&(heap.id(), id))
            && index != VIEW_REFUSED
        {
            heap.release(heap.id(), index, 1, true);
        }
    }
}

// -- the worker ------------------------------------------------------------------------------------------

/// What the worker makes.
enum Task {
    Counters,
    Shadow(ShadowKey, ShadowCell),
}

/// The queue to the worker, made with it by the first send; None when no thread could be started.
static QUEUE: OnceLock<Option<Mutex<Sender<Task>>>> = OnceLock::new();

/// Hands `task` to the worker on the thread `victory-ours-check` and returns at once; any thread. A task that cannot be sent is settled as refused, so nothing waits for it.
fn send(task: Task) {
    let queue = QUEUE.get_or_init(|| {
        let (sender, receiver) = channel::<Task>();
        let spawned = std::thread::Builder::new().name("victory-ours-check".into()).spawn(move || {
            for task in receiver {
                run(task);
            }
        });
        match spawned {
            Ok(_) => Some(Mutex::new(sender)),
            Err(e) => {
                tracing::warn!(error = %e, "ours check: no thread for making shadows; entries in check run the title's program alone");
                None
            }
        }
    });
    let Some(queue) = queue else {
        settle_refused(task);
        return;
    };
    // a sender is not `Sync` on every toolchain: held under a lock for the one send
    let sent = queue.lock().unwrap_or_else(|e| e.into_inner()).send(task);
    if let Err(e) = sent {
        settle_refused(e.0);
    }
}

/// Settles `task` as refused.
fn settle_refused(task: Task) {
    match task {
        Task::Counters => {
            let _ = COUNTERS.set(None);
        }
        Task::Shadow(_, cell) => {
            let _ = cell.set(None);
        }
    }
}

/// Makes what `task` asks, on the worker.
fn run(task: Task) {
    match task {
        Task::Counters => {
            let made = make_counters();
            if made.is_none() {
                tracing::warn!(
                    "ours check: no counters; entries in check run the title's program alone"
                );
            }
            let _ = COUNTERS.set(made);
        }
        Task::Shadow(key, cell) => {
            let id = NEXT_SHADOW.fetch_add(1, Relaxed);
            let made = crate::host::host().and_then(|h| make_shadow(&h.device, key.form, id));
            if made.is_some() {
                tracing::info!(
                    "our program {}: a shadow made for slot {} ({:?})",
                    entry(key.entry).map_or("?", Entry::name),
                    key.slot,
                    key.form
                );
            }
            let _ = cell.set(made.map(Arc::new));
        }
    }
}

// -- views in the title's heap ------------------------------------------------------------------------------

/// Views of ours in a title's host view heap: by the heap's identity and the object's, the slot that holds the view (made once, held for the heap's life as `rt.rs` holds its run). Slot count is bounded.
static VIEWS: Mutex<Option<HashMap<(u64, u64), u32>>> = Mutex::new(None);

/// Views of ours at most, over all heaps.
const VIEWS_MOST: usize = 4096;

/// What [`VIEWS`] holds for a view that `make` refused (no heap has so many slots).
const VIEW_REFUSED: u32 = u32::MAX;

/// The identity the counters' views go by in [`VIEWS`] (a shadow's is its own id, from 1).
const COUNTERS_VIEW: u64 = 0;

/// The slot of `heap` that holds a view for `(heap, what)`, made by `make` the first time; None when the heap has no free slot or `make` refuses. One lock for the lookup and, once, the descriptor write.
fn view_in(
    heap: &crate::descriptor::host::HostHeap,
    what: u64,
    make: impl FnOnce(u32) -> bool,
) -> Option<u32> {
    let mut views = VIEWS.lock().unwrap_or_else(|e| e.into_inner());
    let map = views.get_or_insert_with(HashMap::new);
    let id = heap.id();
    if let Some(&index) = map.get(&(id, what)) {
        // a view `make` refused stays refused: it is not asked for again
        return (index != VIEW_REFUSED).then_some(index);
    }
    if map.len() >= VIEWS_MOST {
        return None;
    }
    let index = heap.dynamic(1)?;
    if !make(index) {
        // the slot goes back to the title's tables and the refusal is remembered
        heap.release(id, index, 1, false);
        map.insert((id, what), VIEW_REFUSED);
        return None;
    }
    map.insert((id, what), index);
    Some(index)
}

/// The slot of `heap` that holds the unordered view of `shadow` for the slot a title view `target` describes: a raw view of all of a buffer, a typed view of a texture as the title's view of the real texture is described.
fn shadow_view(
    heap: &crate::descriptor::host::HostHeap,
    shadow: &Shadow,
    target: &Target,
) -> Option<u32> {
    view_in(heap, shadow.id, |index| match target {
        Target::Buffer { bytes, .. } => {
            heap.raw_uav_at(index, &shadow.resource, 0, *bytes & !3);
            true
        }
        Target::Texture { words, .. } => {
            heap.texture_uav_at(index, &shadow.resource, words.as_ref())
        }
    })
}

/// The slot of `heap` that holds the raw unordered view of the counters.
fn counters_view(heap: &crate::descriptor::host::HostHeap, counters: &Counters) -> Option<u32> {
    view_in(heap, COUNTERS_VIEW, |index| {
        heap.raw_uav_at(index, &counters.buffer, 0, COUNTER_BYTES);
        true
    })
}

// -- a dispatch's check ---------------------------------------------------------------------------------------

/// One written slot of a checked dispatch, with everything it needs made: the shadow and its view, and the pipeline states of its passes.
pub(crate) struct Piece {
    spec: Spec,
    record: u32,
    shadow: Arc<Shadow>,
    shadow_view: u32,
    seed: Cell,
    compare: Cell,
}

/// A dispatch ready to be checked: every shadow, view, pass and the counters exist.
pub(crate) struct Ready {
    pieces: Vec<Piece>,
    /// The heap index of the counters' view.
    counters: u32,
}

/// The seed or compare of one piece as it is recorded.
pub(crate) struct Step<'a> {
    /// The slot's index in the places block: where the shadow's view goes for ours.
    pub(crate) place: usize,
    pub(crate) real: u32,
    pub(crate) shadow: u32,
    pub(crate) layout: Layout,
    pub(crate) compare: Compare,
    pub(crate) dims: [u32; 3],
    /// The byte offset of the slot's record in the counters.
    pub(crate) record: u32,
    /// The seed's pipeline state, when this dispatch seeds the shadow.
    pub(crate) seed: Option<&'a Twin>,
    /// The compare's pipeline state, when this frame compares.
    pub(crate) test: Option<&'a Twin>,
}

/// The pipeline state a made cell holds.
fn made(cell: &Cell) -> Option<&Twin> {
    match cell.get() {
        Some(Some(twin)) => Some(twin),
        _ => None,
    }
}

impl Ready {
    /// The steps of this dispatch: each piece's seed, if the shadow is to be seeded now (taken, so a history is seeded once), and its compare when `compare` (this frame is a sampled one). Call once per dispatch.
    pub(crate) fn steps(&self, compare: bool) -> Vec<Step<'_>> {
        self.pieces
            .iter()
            .map(|p| Step {
                place: p.spec.place,
                real: p.spec.real,
                shadow: p.shadow_view,
                layout: p.spec.layout,
                compare: p.spec.compare,
                dims: p.spec.dims,
                record: p.record,
                seed: p
                    .shadow
                    .take_seed(p.spec.keeps)
                    .then(|| made(&p.seed))
                    .flatten(),
                test: compare.then(|| made(&p.compare)).flatten(),
            })
            .collect()
    }

    /// The heap index of the counters' view.
    pub(crate) fn counters(&self) -> u32 {
        self.counters
    }
}

/// Whether the entry's slots hold a history that is kept in place (read-write: a write-only one is refused by [`plan`]): its dispatches run ours every frame in check mode, whether or not the shadows are made yet.
pub(crate) fn entry_feeds_back(entry: &Entry) -> bool {
    entry
        .slots
        .iter()
        .any(|s| s.access == Access::ReadWrite && s.keeps == Keeps::Feedback)
}

/// Makes ready the check of a dispatch of entry `index`: plans it ([`plan`]), then for each written slot finds its shadow and the view of it in `heap`, and the pipeline states of the passes over `root` (through `seam`, which makes them on the worker the first time), and the counters and their view. Any of them missing, or a slot that cannot be compared, is the reason the dispatch is not checked; everything missing is asked for, so a later dispatch finds it. `compare`: this frame compares, so the compare's passes are needed too. Nothing is allocated on the card here, nothing is waited for. On the thread that records the dispatch.
#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare(
    index: u8,
    resolved: &Resolved,
    titles: &impl Titles,
    heap: &crate::descriptor::host::HostHeap,
    seam: &Seam,
    root: &ID3D12RootSignature,
    label: &str,
    compare: bool,
) -> Result<Ready, Skip> {
    let Some(e) = entry(index) else {
        return Err(Skip::Shape);
    };
    let specs = plan(e.slots, resolved, titles)?;
    let counters = match counters() {
        CountersNow::Made(c) => c,
        CountersNow::NotReady | CountersNow::Refused => return Err(Skip::Counters),
    };
    release_retired_views(heap);
    let counters_at = counters_view(heap, counters).ok_or(Skip::View)?;
    let mut pieces = Vec::with_capacity(specs.len());
    // everything missing is asked for before the first refusal is returned, so that one frame of waiting is enough
    let mut missing = None;
    for spec in specs {
        let shadow = match shadow(ShadowKey::of(index, &spec)) {
            ShadowNow::Made(s) => s,
            ShadowNow::NotReady | ShadowNow::Refused => {
                missing = Some(Skip::Shadow);
                continue;
            }
        };
        let Some(shadow_view) = shadow_view(heap, &shadow, &spec.target) else {
            missing = Some(Skip::View);
            continue;
        };
        let compare_pass = match spec.compare {
            Compare::Set { .. } => Pass::CompareSet,
            _ => Pass::Compare(spec.layout),
        };
        let seed = seam.pass(Pass::Seed(spec.layout), root, label);
        let test = seam.pass(compare_pass, root, label);
        if !matches!(choice(&seed), Choice::Made(_))
            || (compare && !matches!(choice(&test), Choice::Made(_)))
        {
            missing = Some(Skip::Pass);
            continue;
        }
        pieces.push(Piece {
            record: record_offset(index, spec.slot),
            spec,
            shadow,
            shadow_view,
            seed,
            compare: test,
        });
    }
    match missing {
        Some(why) => Err(why),
        None => Ok(Ready {
            pieces,
            counters: counters_at,
        }),
    }
}

// -- recording ---------------------------------------------------------------------------------------------------------

/// The 16 root constants of a pass over `step`: see [`SOURCE`] for what each dword is.
pub(crate) fn constants(step: &Step, counters: u32) -> [u32; DWORDS] {
    let mut block = [0u32; DWORDS];
    block[0] = step.real;
    block[1] = step.shadow;
    block[2] = counters;
    block[3] = step.record;
    block[4..7].copy_from_slice(&step.dims);
    match step.compare {
        Compare::Bits => {}
        Compare::Within(tolerance) => {
            block[7] = 1;
            block[8] = tolerance.to_bits();
        }
        Compare::Set { record_words } => block[9] = record_words,
    }
    block
}

/// A barrier on all unordered access: every pass before it is finished, and every access of the ones before it is done, before one after it starts.
pub(crate) fn uav_barrier(list: &ID3D12GraphicsCommandList) {
    let barrier = D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        ..Default::default()
    };
    // SAFETY: an open list; the barrier names no resource.
    unsafe { crate::barstat::rb(list, &[barrier]) };
}

/// Records one pass: its pipeline state and constants, then the dispatch. `param` is the places parameter of the root signature the list has set.
fn pass(
    list: &ID3D12GraphicsCommandList,
    param: u32,
    twin: &Twin,
    block: &[u32; DWORDS],
    groups: [u32; 3],
) {
    twin.set(list, param, block);
    // SAFETY: an open list with the pipeline state and the root constants just set, over a root signature that holds the heap the views name.
    unsafe { list.Dispatch(groups[0], groups[1], groups[2]) };
}

/// Before the title's dispatch, after `bind` set its pipeline state and every root argument and the view heap: the seeds, and then the places for ours: `places` (the block of the dispatch, with the title's own views) gets the shadows' views where ours writes. Ends with a barrier when anything was recorded, so ours and the title's program start after the seeds read the real views. The caller then records ours with `places`, a barrier, the title's pipeline state again and the title's dispatch. On the thread that records the dispatch.
pub(crate) fn record_before(
    list: &ID3D12GraphicsCommandList,
    param: u32,
    counters: u32,
    steps: &[Step],
    places: &mut [u32; DWORDS],
) {
    let mut seeded = false;
    for step in steps {
        if let Some(place) = places.get_mut(super::places::place_dword(step.place)) {
            *place = step.shadow;
        }
        if let Some(twin) = step.seed {
            pass(
                list,
                param,
                twin,
                &constants(step, counters),
                groups(Pass::Seed(step.layout), step.layout, step.dims),
            );
            seeded = true;
        }
    }
    if seeded {
        uav_barrier(list);
    }
}

/// After the title's dispatch: the compares of the steps that have one, between two barriers (the title's writes before them, their reads of the real views before the next dispatch's writes). Says the pipeline state set last, as a raw address, or None when nothing was recorded, so the caller can name it for the next bind. On the thread that records the dispatch.
pub(crate) fn record_after(
    list: &ID3D12GraphicsCommandList,
    param: u32,
    counters: u32,
    steps: &[Step],
) -> Option<usize> {
    use windows::core::Interface;
    let mut last = None;
    for step in steps {
        let Some(twin) = step.test else { continue };
        if last.is_none() {
            uav_barrier(list);
        }
        let pass_id = match step.compare {
            Compare::Set { .. } => Pass::CompareSet,
            _ => Pass::Compare(step.layout),
        };
        pass(
            list,
            param,
            twin,
            &constants(step, counters),
            groups(pass_id, step.layout, step.dims),
        );
        last = Some(twin.pso.as_raw() as usize);
    }
    if last.is_some() {
        uav_barrier(list);
    }
    last
}

// -- counts and the line ---------------------------------------------------------------------------------------------------

/// Dispatches checked, by entry.
static CHECKED: [AtomicU64; COUNT] = [const { AtomicU64::new(0) }; COUNT];
/// Dispatches that were not checked, by entry and reason.
static SKIPPED: [[AtomicU64; Skip::ALL.len()]; COUNT] =
    [const { [const { AtomicU64::new(0) }; Skip::ALL.len()] }; COUNT];
/// The first of each reason has been logged, by entry.
static LOGGED: [[AtomicBool; Skip::ALL.len()]; COUNT] =
    [const { [const { AtomicBool::new(false) }; Skip::ALL.len()] }; COUNT];

/// A dispatch of entry `index` was recorded with its check.
pub(crate) fn note_checked(index: u8) {
    if let Some(n) = CHECKED.get(usize::from(index)) {
        n.fetch_add(1, Relaxed);
    }
}

/// A dispatch of entry `index` was not checked, for `why`; the first of each reason for an entry is logged with `detail` (what the dispatch held that the check could not take). Any thread that records a dispatch.
pub(crate) fn note_skip(index: u8, why: Skip, detail: impl FnOnce() -> String) {
    let (Some(n), Some(logged)) = (
        SKIPPED
            .get(usize::from(index))
            .and_then(|r| r.get(why as usize)),
        LOGGED
            .get(usize::from(index))
            .and_then(|r| r.get(why as usize)),
    ) else {
        return;
    };
    n.fetch_add(1, Relaxed);
    // a twin or a shadow still being made is the first frames of every run and says nothing; the rest is logged once
    if !matches!(why, Skip::Twin | Skip::Shadow | Skip::Pass | Skip::Counters)
        && !logged.swap(true, Relaxed)
    {
        tracing::info!(
            "our program {}: a dispatch is not checked, {} ({})",
            entry(index).map_or("?", Entry::name),
            why.text(),
            detail()
        );
    }
}

/// A [`Miss`] that left the check of a dispatch out, as a detail for the log.
pub(crate) fn miss_text(miss: Miss) -> String {
    miss.text().to_owned()
}

/// The part of an entry's line about its check: dispatches checked, those not with the reasons, and a row for each slot that has been compared. Empty until something is counted. Read where the counters are, on the thread that prints the line.
pub(crate) fn summary(index: usize) -> String {
    let (Some(checked), Some(skipped)) = (CHECKED.get(index), SKIPPED.get(index)) else {
        return String::new();
    };
    let checked = checked.load(Relaxed);
    let skipped: Vec<String> = skipped
        .iter()
        .enumerate()
        .filter_map(|(i, n)| {
            let n = n.load(Relaxed);
            (n > 0).then(|| format!("{n} {}", Skip::ALL[i].text()))
        })
        .collect();
    let rows = rows(index);
    if checked == 0 && skipped.is_empty() && rows.is_empty() {
        return String::new();
    }
    let mut text = format!("check: {checked} dispatches checked");
    if !skipped.is_empty() {
        text += &format!(", not checked: {}", skipped.join(", "));
    }
    if !rows.is_empty() {
        text += &format!(" [{}]", rows.join("; "));
    }
    text
}

/// The rows of the counters of entry `index`: one for each slot that has had a compare.
fn rows(index: usize) -> Vec<String> {
    let (Some(Some(counters)), Ok(entry_index), Some(e)) =
        (COUNTERS.get(), u8::try_from(index), entry_at(index))
    else {
        return Vec::new();
    };
    let mut rows = Vec::new();
    // the counters hold SLOTS records an entry: a slot past them has no record
    for (slot, s) in e.slots.iter().enumerate().take(SLOTS) {
        if !s.access.writes() {
            continue;
        }
        let Some(words) = counters.read(entry_index, slot) else {
            continue;
        };
        let record = Record::of(&words);
        if record.passes == 0 {
            continue;
        }
        // how it was compared is its slot's rule again; the row says set or elements by it
        let compare = match s.shape {
            Shape::Structured(stride) if s.keeps == Keeps::Set => Some(Compare::Set {
                record_words: stride / 4,
            }),
            _ => None,
        };
        rows.push(record.text(s.name, compare));
    }
    rows
}

fn entry_at(index: usize) -> Option<&'static Entry> {
    u8::try_from(index).ok().and_then(entry)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ours::places::{Access, At, Bound, Size, place_dword, word_dword};
    use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
    use windows::Win32::Graphics::Direct3D::ID3DBlob;
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
    use windows::core::Interface;

    // -- pure: switches, classes, rules, plans ------------------------------------------

    #[test]
    fn the_frames_between_compares_come_from_a_whole_number_of_at_least_one() {
        assert_eq!(parse_every(None), EVERY);
        assert_eq!(parse_every(Some("")), EVERY);
        assert_eq!(parse_every(Some("0")), EVERY);
        assert_eq!(parse_every(Some("-3")), EVERY);
        assert_eq!(parse_every(Some("often")), EVERY);
        assert_eq!(parse_every(Some("2.5")), EVERY);
        assert_eq!(parse_every(Some(" 1 ")), 1);
        assert_eq!(parse_every(Some("30")), 30);
        assert_eq!(EVERY, 8);
    }

    #[test]
    fn one_frame_in_every_is_sampled() {
        let hits = |every: u64| (0..64).filter(|&f| sampled(f, every)).count();
        assert_eq!(hits(8), 8);
        assert_eq!(hits(1), 64);
        assert_eq!(hits(64), 1);
        assert!(sampled(0, 8) && sampled(16, 8) && !sampled(17, 8));
        // a zero cannot divide: every frame
        assert!(sampled(5, 0));
    }

    #[test]
    fn a_format_is_decoded_as_float_unsigned_or_signed_and_the_rest_is_not_compared() {
        let class = |f: DXGI_FORMAT| class_of(f.0 as u32);
        assert_eq!(class(DXGI_FORMAT_R32_FLOAT), Some(Class::Float));
        assert_eq!(class(DXGI_FORMAT_R11G11B10_FLOAT), Some(Class::Float));
        assert_eq!(class(DXGI_FORMAT_R8G8B8A8_UNORM), Some(Class::Float));
        // SNORM is not bit-exact through a float load and store: refused
        assert_eq!(class(DXGI_FORMAT_R16_SNORM), None);
        assert_eq!(class(DXGI_FORMAT_R32_UINT), Some(Class::Uint));
        assert_eq!(class(DXGI_FORMAT_R10G10B10A2_UINT), Some(Class::Uint));
        assert_eq!(class(DXGI_FORMAT_R16G16_SINT), Some(Class::Sint));
        // typeless, depth, shared exponent, none, and a number that is no format
        assert_eq!(class(DXGI_FORMAT_R32_TYPELESS), None);
        assert_eq!(class(DXGI_FORMAT_D32_FLOAT), None);
        assert_eq!(class(DXGI_FORMAT_R9G9B9E5_SHAREDEXP), None);
        assert_eq!(class(DXGI_FORMAT_UNKNOWN), None);
        assert_eq!(class_of(u32::MAX), None);
        assert_eq!(class_of(100_000), None);
    }

    fn slot(shape: Shape, keeps: Keeps) -> Slot {
        Slot {
            name: "out",
            kind: Kind::Uav,
            shape,
            formats: &[],
            size: Size::Any,
            access: Access::Write,
            keeps,
            at: At::Only,
        }
    }

    #[test]
    fn what_a_slot_keeps_and_how_it_is_read_choose_how_it_is_compared() {
        let img = |keeps, class| compare_of(&slot(Shape::Tex2D, keeps), Some(class));
        // integers are bits, whatever they keep: a packed encoding has to be exact
        for keeps in [Keeps::Frame, Keeps::Feedback, Keeps::Cpu, Keeps::Set] {
            assert_eq!(img(keeps, Class::Uint), Some(Compare::Bits));
            assert_eq!(img(keeps, Class::Sint), Some(Compare::Bits));
        }
        // floats: bits where the title's CPU reads them, else settled
        assert_eq!(img(Keeps::Cpu, Class::Float), Some(Compare::Bits));
        assert_eq!(
            img(Keeps::Feedback, Class::Float),
            Some(Compare::Within(SETTLED))
        );
        assert_eq!(
            img(Keeps::Frame, Class::Float),
            Some(Compare::Within(SETTLED))
        );
        // an image with no decoding is not compared
        assert_eq!(compare_of(&slot(Shape::Tex2D, Keeps::Frame), None), None);
        assert_eq!(
            compare_of(&slot(Shape::Tex3D, Keeps::Cpu), Some(Class::Float)),
            Some(Compare::Bits)
        );
        // buffers
        let buf = |shape, keeps| compare_of(&slot(shape, keeps), None);
        assert_eq!(buf(Shape::Raw, Keeps::Frame), Some(Compare::Bits));
        assert_eq!(buf(Shape::Raw, Keeps::Cpu), Some(Compare::Bits));
        assert_eq!(
            buf(Shape::Raw, Keeps::Feedback),
            Some(Compare::Within(SETTLED))
        );
        assert_eq!(
            buf(Shape::Structured(16), Keeps::Set),
            Some(Compare::Set { record_words: 4 })
        );
        // a set needs whole-word records of a size the pass can loop over; a raw buffer has no records
        assert_eq!(buf(Shape::Structured(6), Keeps::Set), None);
        assert_eq!(buf(Shape::Structured(2), Keeps::Set), None);
        assert_eq!(
            buf(Shape::Structured(4 * (RECORD_WORDS_MOST + 1)), Keeps::Set),
            None
        );
        assert_eq!(buf(Shape::Raw, Keeps::Set), None);
        // a cube and a constant are never written
        assert_eq!(
            compare_of(&slot(Shape::Cube, Keeps::Frame), Some(Class::Float)),
            None
        );
        assert_eq!(compare_of(&slot(Shape::Words(4), Keeps::Frame), None), None);
    }

    /// The views of a hand-made table, for plans.
    #[derive(Default)]
    struct Fake {
        views: HashMap<(u8, u32), (Seen, Option<Target>)>,
    }

    impl Titles for Fake {
        fn view(&self, root: u8, dword: u32) -> Option<Seen> {
            self.views.get(&(root, dword)).map(|v| v.0)
        }
        fn constant(&self, _root: u8, _dword: u32) -> Option<u32> {
            None
        }
        fn target(&self, root: u8, dword: u32) -> Option<Target> {
            self.views.get(&(root, dword)).and_then(|v| v.1)
        }
    }

    fn texture(format: DXGI_FORMAT, w: u64, h: u32) -> (Seen, Option<Target>) {
        let desc = TexDesc {
            dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D.0,
            width: w,
            height: h,
            depth: 1,
            mips: 1,
            format: format.0,
            samples: 1,
        };
        (
            Seen {
                index: 40,
                kind: Kind::Uav,
                dimension: 4,
                format: format.0 as u32,
                extent: Some([w, u64::from(h), 1]),
            },
            Some(Target::Texture {
                desc,
                words: None,
                id: 7,
            }),
        )
    }

    fn bound(slot: usize, index: u8, dword: u32) -> Bound {
        Bound {
            slot,
            index,
            from: Source::Table { root: 0, dword },
        }
    }

    /// Titles whose device cannot load typed from any format.
    struct NoTypedLoad(Fake);

    impl Titles for NoTypedLoad {
        fn view(&self, root: u8, dword: u32) -> Option<Seen> {
            self.0.view(root, dword)
        }
        fn constant(&self, _root: u8, _dword: u32) -> Option<u32> {
            None
        }
        fn target(&self, root: u8, dword: u32) -> Option<Target> {
            self.0.target(root, dword)
        }
        fn typed_load(&self, _format: u32) -> bool {
            false
        }
    }

    #[test]
    fn a_plan_refuses_a_history_it_cannot_run_free_and_a_format_the_device_cannot_load() {
        let mut titles = Fake::default();
        titles
            .views
            .insert((0, 16), texture(DXGI_FORMAT_R32_FLOAT, 64, 32));
        let resolved = Resolved {
            bound: vec![bound(0, 0, 16)],
        };
        // a history written through its own slot is read through another: not kept in place
        let write_only = [slot(Shape::Tex2D, Keeps::Feedback)];
        assert_eq!(
            plan(&write_only, &resolved, &titles).unwrap_err(),
            Skip::Shape
        );
        let in_place = [Slot {
            access: Access::ReadWrite,
            ..slot(Shape::Tex2D, Keeps::Feedback)
        }];
        assert!(plan(&in_place, &resolved, &titles).is_ok());
        // an image the device cannot load typed from
        let frame = [slot(Shape::Tex2D, Keeps::Frame)];
        assert_eq!(
            plan(&frame, &resolved, &NoTypedLoad(titles)).unwrap_err(),
            Skip::Format
        );
    }

    #[test]
    fn a_stale_shadow_of_the_same_slot_is_retired_by_a_new_form() {
        let key = |slot: u8, history: u64| ShadowKey {
            entry: 0,
            slot,
            form: Form::Buffer(64),
            history,
        };
        let held = |_id: u64| {
            let cell: ShadowCell = Arc::new(OnceLock::new());
            let _ = cell.set(None);
            ShadowSlot { cell, last: 0 }
        };
        let mut map = HashMap::new();
        map.insert(key(0, 1), held(1));
        map.insert(key(1, 1), held(2));
        // not stale yet: nothing goes
        retire_stale(&mut map, &key(0, 2), SHADOW_STALE);
        assert_eq!(map.len(), 2);
        // stale, and of the same entry and slot: that one goes, not the other slot's
        retire_stale(&mut map, &key(0, 2), SHADOW_STALE + 1);
        assert!(!map.contains_key(&key(0, 1)));
        assert!(map.contains_key(&key(1, 1)));
    }

    #[test]
    fn a_plan_has_a_spec_for_each_written_slot_and_none_for_the_rest() {
        let slots = [
            Slot {
                access: Access::Read,
                kind: Kind::Srv,
                ..slot(Shape::Tex2D, Keeps::Frame)
            },
            slot(Shape::Tex2D, Keeps::Frame),
            slot(Shape::Structured(16), Keeps::Set),
        ];
        let mut titles = Fake::default();
        // the read slot's view is never looked at
        titles.views.insert(
            (0, 8),
            (
                Seen {
                    index: 3,
                    kind: Kind::Srv,
                    dimension: 4,
                    format: 0,
                    extent: None,
                },
                None,
            ),
        );
        titles
            .views
            .insert((0, 16), texture(DXGI_FORMAT_R32_FLOAT, 64, 32));
        let buffer = (
            Seen {
                index: 41,
                kind: Kind::Uav,
                dimension: 1,
                format: 0,
                extent: Some([4096, 1, 1]),
            },
            Some(Target::Buffer { bytes: 4096, id: 9 }),
        );
        titles.views.insert((0, 24), buffer);
        let resolved = Resolved {
            bound: vec![bound(0, 0, 8), bound(1, 1, 16), bound(2, 2, 24)],
        };
        let specs = plan(&slots, &resolved, &titles).unwrap();
        assert_eq!(specs.len(), 2);
        let (image, records) = (&specs[0], &specs[1]);
        assert_eq!((image.slot, image.place, image.real), (1, 1, 40));
        assert_eq!(image.layout, Layout::Tex2D(Class::Float));
        assert_eq!(image.compare, Compare::Within(SETTLED));
        assert_eq!(image.dims, [64, 32, 1]);
        assert_eq!((records.slot, records.place, records.real), (2, 2, 41));
        assert_eq!(records.layout, Layout::Words);
        assert_eq!(records.compare, Compare::Set { record_words: 4 });
        // a buffer is read in words
        assert_eq!(records.dims, [1024, 1, 1]);
    }

    #[test]
    fn a_plan_refuses_what_the_passes_cannot_read() {
        let one = |slot: Slot, view: (Seen, Option<Target>)| {
            let mut titles = Fake::default();
            titles.views.insert((0, 0), view);
            plan(
                &[slot],
                &Resolved {
                    bound: vec![bound(0, 0, 0)],
                },
                &titles,
            )
        };
        let ok = || texture(DXGI_FORMAT_R32_UINT, 8, 8);
        assert!(one(slot(Shape::Tex2D, Keeps::Frame), ok()).is_ok());
        // nothing is written: nothing to compare
        let read = Slot {
            access: Access::Read,
            ..slot(Shape::Tex2D, Keeps::Frame)
        };
        assert_eq!(one(read, ok()), Err(Skip::Nothing));
        // a view the table does not describe, or of the wrong kind
        let mut titles = Fake::default();
        let resolved = Resolved {
            bound: vec![bound(0, 0, 0)],
        };
        assert_eq!(
            plan(&[slot(Shape::Tex2D, Keeps::Frame)], &resolved, &titles),
            Err(Skip::Shape)
        );
        titles.views.insert(
            (0, 0),
            (
                Seen {
                    kind: Kind::Srv,
                    ..ok().0
                },
                ok().1,
            ),
        );
        assert_eq!(
            plan(&[slot(Shape::Tex2D, Keeps::Frame)], &resolved, &titles),
            Err(Skip::Shape)
        );
        // a cube, a multisampled texture, a format with no decoding, an extent that is not known, a buffer where an image is wanted
        assert_eq!(one(slot(Shape::Cube, Keeps::Frame), ok()), Err(Skip::Shape));
        let (seen, Some(Target::Texture { desc, words, id })) = ok() else {
            unreachable!()
        };
        let multi = (
            seen,
            Some(Target::Texture {
                desc: TexDesc { samples: 4, ..desc },
                words,
                id,
            }),
        );
        assert_eq!(
            one(slot(Shape::Tex2D, Keeps::Frame), multi),
            Err(Skip::Shape)
        );
        let typeless = texture(DXGI_FORMAT_R32_TYPELESS, 8, 8);
        assert_eq!(
            one(slot(Shape::Tex2D, Keeps::Frame), typeless),
            Err(Skip::Format)
        );
        let unknown = (
            Seen {
                extent: None,
                ..ok().0
            },
            ok().1,
        );
        assert_eq!(
            one(slot(Shape::Tex2D, Keeps::Frame), unknown),
            Err(Skip::Size)
        );
        let empty = (
            Seen {
                extent: Some([0, 8, 1]),
                ..ok().0
            },
            ok().1,
        );
        assert_eq!(
            one(slot(Shape::Tex2D, Keeps::Frame), empty),
            Err(Skip::Size)
        );
        let buffer = (
            Seen {
                index: 1,
                kind: Kind::Uav,
                dimension: 1,
                format: 0,
                extent: Some([64, 1, 1]),
            },
            Some(Target::Buffer { bytes: 64, id: 1 }),
        );
        assert_eq!(
            one(slot(Shape::Tex2D, Keeps::Frame), buffer),
            Err(Skip::Shape)
        );
        // a set whose record is not whole words
        assert_eq!(
            one(slot(Shape::Structured(6), Keeps::Set), buffer),
            Err(Skip::Shape)
        );
        // a buffer too small for one word
        let tiny = (buffer.0, Some(Target::Buffer { bytes: 3, id: 1 }));
        assert_eq!(one(slot(Shape::Raw, Keeps::Frame), tiny), Err(Skip::Size));
    }

    #[test]
    fn a_feedback_slot_has_a_shadow_for_each_title_resource() {
        let spec = |keeps, id| Spec {
            slot: 1,
            place: 1,
            real: 0,
            layout: Layout::Words,
            compare: Compare::Bits,
            keeps,
            dims: [4, 1, 1],
            target: Target::Buffer { bytes: 16, id },
        };
        // a frame's output is one shadow whichever resource it is
        assert_eq!(
            ShadowKey::of(0, &spec(Keeps::Frame, 1)),
            ShadowKey::of(0, &spec(Keeps::Frame, 2))
        );
        // a history is one per resource, so two ping-pong textures do not share one history
        assert_ne!(
            ShadowKey::of(0, &spec(Keeps::Feedback, 1)),
            ShadowKey::of(0, &spec(Keeps::Feedback, 2))
        );
        assert_eq!(
            ShadowKey::of(0, &spec(Keeps::Feedback, 1)),
            ShadowKey::of(0, &spec(Keeps::Feedback, 1))
        );
        assert_eq!(ShadowKey::of(0, &spec(Keeps::Frame, 1)).slot, 1);
    }

    #[test]
    fn a_history_is_seeded_once_and_anything_else_every_time() {
        assert!(needs_seed(Keeps::Feedback, false));
        assert!(!needs_seed(Keeps::Feedback, true));
        for keeps in [Keeps::Frame, Keeps::Cpu, Keeps::Set] {
            assert!(needs_seed(keeps, false));
            assert!(needs_seed(keeps, true));
        }
    }

    #[test]
    fn the_passes_are_each_their_own_program_with_their_own_name() {
        let mut passes = Vec::new();
        for class in [Class::Float, Class::Uint, Class::Sint] {
            for layout in [Layout::Tex2D(class), Layout::Tex3D(class)] {
                passes.push(Pass::Seed(layout));
                passes.push(Pass::Compare(layout));
            }
        }
        passes.extend([
            Pass::Seed(Layout::Words),
            Pass::Compare(Layout::Words),
            Pass::CompareSet,
        ]);
        assert_eq!(passes.len(), PROGRAM_COUNT);
        let mut at: Vec<usize> = passes.iter().map(|&p| index(p)).collect();
        at.sort_unstable();
        assert_eq!(at, (0..PROGRAM_COUNT).collect::<Vec<_>>());
        let mut names: Vec<&str> = passes.iter().map(|&p| program(p).name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), PROGRAM_COUNT);
        // the entry point a pass names is the one its source declares
        for &p in &passes {
            let program = program(p);
            assert!(
                SOURCE.contains(&format!("void {}(", program.entry)),
                "{}",
                program.name
            );
            assert!(
                program.defines.iter().any(|d| d.0 == "SHAPE")
                    && program.defines.iter().any(|d| d.0 == "CLASS")
            );
        }
        assert_eq!(program(Pass::CompareSet).entry, "compare_set");
    }

    #[test]
    fn the_groups_of_a_pass_cover_what_it_reads() {
        let tex = Layout::Tex2D(Class::Float);
        assert_eq!(groups(Pass::Seed(tex), tex, [16, 8, 1]), [2, 1, 1]);
        assert_eq!(groups(Pass::Compare(tex), tex, [17, 9, 1]), [3, 2, 1]);
        let vol = Layout::Tex3D(Class::Uint);
        assert_eq!(groups(Pass::Compare(vol), vol, [4, 4, 3]), [1, 1, 3]);
        // a buffer: 64 words a group, a row of 32768 groups, then the next row
        let words = Layout::Words;
        assert_eq!(groups(Pass::Compare(words), words, [1, 1, 1]), [1, 1, 1]);
        assert_eq!(groups(Pass::Compare(words), words, [64, 1, 1]), [1, 1, 1]);
        assert_eq!(groups(Pass::Compare(words), words, [65, 1, 1]), [2, 1, 1]);
        assert_eq!(
            groups(Pass::Compare(words), words, [64 * 32768, 1, 1]),
            [32768, 1, 1]
        );
        assert_eq!(
            groups(Pass::Compare(words), words, [64 * 32768 + 1, 1, 1]),
            [32768, 2, 1]
        );
        // a set is one group whatever it holds
        assert_eq!(groups(Pass::CompareSet, words, [1 << 20, 1, 1]), [1, 1, 1]);
    }

    #[test]
    fn the_constants_of_a_pass_are_laid_out_as_the_source_reads_them() {
        let step = |compare| Step {
            place: 0,
            real: 11,
            shadow: 12,
            layout: Layout::Words,
            compare,
            dims: [100, 2, 3],
            record: 192,
            seed: None,
            test: None,
        };
        let block = constants(&step(Compare::Bits), 5);
        assert_eq!(&block[..9], &[11, 12, 5, 192, 100, 2, 3, 0, 0]);
        assert!(block[9..].iter().all(|&w| w == 0));
        let block = constants(&step(Compare::Within(0.25)), 5);
        assert_eq!((block[7], block[8]), (1, 0.25f32.to_bits()));
        let block = constants(&step(Compare::Set { record_words: 4 }), 5);
        assert_eq!((block[7], block[9]), (0, 4));
        assert_eq!(block.len(), DWORDS);
    }

    #[test]
    fn a_record_decodes_the_words_the_card_adds_to() {
        let mut w = [0u32; RECORD_WORDS];
        assert_eq!(Record::of(&w), Record::default());
        assert_eq!(Record::of(&w).mean(), 0.0);
        w[0] = 100;
        w[1] = 4;
        w[2] = 3;
        w[3] = 2.5f32.to_bits();
        // 3 * 2^32 + 512 in 1/256: the carry of the low word is the high one
        w[4] = 512;
        w[5] = 3;
        w[6] = 7;
        let r = Record::of(&w);
        assert_eq!((r.compared, r.differing, r.over, r.passes), (100, 4, 3, 7));
        // the counts carry into their high words (9 to 11) the way the sum does
        let mut carried = w;
        (carried[9], carried[10], carried[11]) = (1, 2, 3);
        let c = Record::of(&carried);
        assert_eq!(
            (c.compared, c.differing, c.over),
            ((1 << 32) | 100, (2 << 32) | 4, (3 << 32) | 3)
        );
        assert_eq!(r.greatest, 2.5);
        assert_eq!(r.sum, (3u64 << 32) as f64 / 256.0 + 2.0);
        assert!((r.mean() - r.sum / 100.0).abs() < 1e-9);
        let text = r.text("out", None);
        assert!(
            text.starts_with("out: 7 compares, 100 elements, 4 differing, 3 over, greatest 2.5000"),
            "{text}"
        );
        w[7] = 40;
        w[8] = 41;
        let set = Record::of(&w).text("rec", Some(Compare::Set { record_words: 4 }));
        assert!(
            set.starts_with("rec: 100 set compares, 4 differing (records last 40 and 41)"),
            "{set}"
        );
    }

    #[test]
    fn the_counters_hold_a_record_for_every_slot_of_every_entry() {
        assert_eq!(RECORD_BYTES, 64);
        assert_eq!(record_offset(0, 0), 0);
        assert_eq!(record_offset(0, 1), 64);
        assert_eq!(
            u64::from(record_offset(0, SLOTS - 1)) + RECORD_BYTES,
            SLOTS as u64 * RECORD_BYTES
        );
        if COUNT > 1 {
            assert_eq!(u64::from(record_offset(1, 0)), SLOTS as u64 * RECORD_BYTES);
        }
        assert!(COUNTER_BYTES >= SLOTS as u64 * RECORD_BYTES);
        // the root constants of a pass hold the record's offset: it fits
        assert!(COUNTER_BYTES <= u64::from(u32::MAX));
    }

    #[test]
    fn the_line_counts_checks_skips_and_their_reasons() {
        // the test registry's one entry; the counts are for the whole run, so only what this test adds is looked for
        assert!(summary(usize::MAX).is_empty());
        note_checked(0);
        note_skip(0, Skip::Format, || "test".to_owned());
        note_skip(0, Skip::Format, || unreachable!("logged once"));
        note_skip(0, Skip::Shadow, || unreachable!("never logged"));
        // an entry that does not exist is ignored
        note_checked(200);
        note_skip(200, Skip::Format, || unreachable!("no such entry"));
        let line = summary(0);
        assert!(line.starts_with("check: "), "{line}");
        assert!(line.contains("dispatches checked"), "{line}");
        assert!(line.contains("format not comparable"), "{line}");
        assert!(line.contains("shadow not ready"), "{line}");
    }

    #[test]
    fn what_is_asked_of_the_check_with_the_master_unset_is_nothing() {
        // the passes run only from the seam, which asks `ours::pick` first: with the master unset it says none and no worker, shadow or counter is made
        if crate::ours::enabled() {
            return;
        }
        assert!(crate::ours::pick(Some(0)).is_none());
        assert!(QUEUE.get().is_none());
        assert!(COUNTERS.get().is_none());
        assert!(SHADOWS.lock().unwrap().is_none());
    }

    // -- on the card: the software adapter ---------------------------------------------------

    /// A device, a queue and what one run needs, on the software adapter only (never the card).
    struct Rig {
        device: ID3D12Device,
        queue: ID3D12CommandQueue,
        allocator: ID3D12CommandAllocator,
        list: ID3D12GraphicsCommandList,
        fence: ID3D12Fence,
        event: HANDLE,
        submitted: u64,
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            // SAFETY: our own event.
            unsafe {
                let _ = CloseHandle(self.event);
            }
        }
    }

    impl Rig {
        fn new() -> Option<Rig> {
            // SAFETY: plain object creation on a device of our own.
            unsafe {
                let adapter = crate::host::warp_adapter().ok()?;
                let mut device: Option<ID3D12Device> = None;
                D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device).ok()?;
                let device = device?;
                let mut model = D3D12_FEATURE_DATA_SHADER_MODEL {
                    HighestShaderModel: D3D_SHADER_MODEL_6_6,
                };
                device
                    .CheckFeatureSupport(
                        D3D12_FEATURE_SHADER_MODEL,
                        (&raw mut model).cast(),
                        size_of_val(&model) as u32,
                    )
                    .ok()?;
                if model.HighestShaderModel.0 < D3D_SHADER_MODEL_6_6.0 {
                    eprintln!("the software adapter has no shader model 6.6: not run");
                    return None;
                }
                let queue: ID3D12CommandQueue = device
                    .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                        Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                        ..Default::default()
                    })
                    .ok()?;
                let allocator: ID3D12CommandAllocator = device
                    .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                    .ok()?;
                let list: ID3D12GraphicsCommandList = device
                    .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)
                    .ok()?;
                let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).ok()?;
                let event = CreateEventW(None, false, false, None).ok()?;
                Some(Rig {
                    device,
                    queue,
                    allocator,
                    list,
                    fence,
                    event,
                    submitted: 0,
                })
            }
        }

        /// Records with `record` and waits for the card (the software adapter).
        fn run(&mut self, record: impl FnOnce(&ID3D12GraphicsCommandList)) {
            record(&self.list);
            self.submitted += 1;
            // SAFETY: our list, queue and fence; the allocator is reset only after the card finished.
            unsafe {
                self.list.Close().unwrap();
                let run: ID3D12CommandList = self.list.cast().unwrap();
                self.queue.ExecuteCommandLists(&[Some(run)]);
                self.queue.Signal(&self.fence, self.submitted).unwrap();
                self.fence
                    .SetEventOnCompletion(self.submitted, self.event)
                    .unwrap();
                assert_eq!(
                    WaitForSingleObject(self.event, 60_000),
                    WAIT_OBJECT_0,
                    "the software adapter did not finish"
                );
                let removed = self.device.GetDeviceRemovedReason();
                assert!(removed.is_ok(), "device lost: {removed:?}");
                self.allocator.Reset().unwrap();
                self.list.Reset(&self.allocator, None).unwrap();
            }
        }

        fn heap_buffer(
            &self,
            kind: D3D12_HEAP_TYPE,
            state: D3D12_RESOURCE_STATES,
            bytes: u64,
        ) -> ID3D12Resource {
            let heap = D3D12_HEAP_PROPERTIES {
                Type: kind,
                ..Default::default()
            };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: bytes,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            };
            let mut out: Option<ID3D12Resource> = None;
            // SAFETY: plain buffer creation.
            unsafe {
                self.device
                    .CreateCommittedResource(
                        &heap,
                        D3D12_HEAP_FLAG_NONE,
                        &desc,
                        state,
                        None,
                        &mut out,
                    )
                    .unwrap();
            }
            out.unwrap()
        }
    }

    /// `program` compiled and made a pipeline state over `root`; None, said, with no compiler here.
    fn make_pass(rig: &Rig, root: &ID3D12RootSignature, program: &Program) -> Option<Twin> {
        let code = match super::super::code::compile_for_test(program) {
            Ok(code) => code,
            Err(why) => {
                eprintln!("no DXC compiler here ({why}): not run");
                return None;
            }
        };
        let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            // SAFETY: a borrowed pointer the description never releases.
            pRootSignature: unsafe { std::mem::transmute_copy(root) },
            CS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: code.as_ptr().cast(),
                BytecodeLength: code.len(),
            },
            ..Default::default()
        };
        // SAFETY: the description points at live data.
        let pso = unsafe { rig.device.CreateComputePipelineState(&desc).unwrap() };
        Some(Twin {
            pso,
            name: program.name.to_owned(),
        })
    }

    /// The root signature of the lab: the places block at parameter 0, directly indexed heaps, as a twin's.
    fn places_root(device: &ID3D12Device) -> ID3D12RootSignature {
        let params = [super::super::twin::places_parameter()];
        let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
            Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
            Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
                Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                    NumParameters: 1,
                    pParameters: params.as_ptr(),
                    Flags: D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED
                        | D3D12_ROOT_SIGNATURE_FLAG_SAMPLER_HEAP_DIRECTLY_INDEXED,
                    ..Default::default()
                },
            },
        };
        // SAFETY: the description points at `params`, which lives through the call.
        unsafe {
            let mut blob: Option<ID3DBlob> = None;
            D3D12SerializeVersionedRootSignature(&desc, &mut blob, None).unwrap();
            let blob = blob.unwrap();
            let bytes = std::slice::from_raw_parts(
                blob.GetBufferPointer().cast::<u8>(),
                blob.GetBufferSize(),
            );
            device.CreateRootSignature(0, bytes).unwrap()
        }
    }

    /// Programs of the tests, standing for the title's and ours: each writes the view at `PLACE(0)`.
    ///
    /// `fill_*` writes a value of the texel (and an odd one at one texel, if `WORD(3)` says so); `bump_u` adds `WORD(0)` to what is there, so a run reads what it finds.
    const FILL_SOURCE: &str = "\
[numthreads(8, 8, 1)]
void fill_u(uint3 id : SV_DispatchThreadID) {
    if (id.x >= PLACE(4) || id.y >= PLACE(5)) return;
    uint v = id.x * 1000u + id.y + WORD(0);
    if (WORD(3) == 1u && id.x == WORD(1) && id.y == WORD(2)) v += 1u;
    RWTexture2D<uint> t = RWTEX2D<uint>(0);
    t[id.xy] = v;
}
[numthreads(8, 8, 1)]
void fill_f(uint3 id : SV_DispatchThreadID) {
    if (id.x >= PLACE(4) || id.y >= PLACE(5)) return;
    RWTexture2D<float> t = RWTEX2D<float>(0);
    t[id.xy] = (float)(id.x + id.y * 16u + 1u) * asfloat(WORD(0));
}
[numthreads(8, 8, 1)]
void bump_u(uint3 id : SV_DispatchThreadID) {
    if (id.x >= PLACE(4) || id.y >= PLACE(5)) return;
    RWTexture2D<uint> t = RWTEX2D<uint>(0);
    t[id.xy] = t[id.xy] + WORD(0);
}
RWTexture3D<uint> vol(uint k) { return ResourceDescriptorHeap[PLACE(k)]; }
[numthreads(8, 8, 1)]
void fill_v(uint3 id : SV_DispatchThreadID) {
    if (id.x >= PLACE(4) || id.y >= PLACE(5) || id.z >= PLACE(6)) return;
    uint v = id.x + id.y * 10u + id.z * 100u + WORD(0);
    if (WORD(3) == 1u && all(id == uint3(1, 1, 2))) v += 1u;
    RWTexture3D<uint> t = vol(0);
    t[id] = v;
}
";

    fn fill(entry: &'static str, name: &'static str) -> Program {
        Program {
            name,
            source: FILL_SOURCE,
            entry,
            defines: &[],
            half: false,
        }
    }

    /// A program that does nothing, for the dispatches whose bytes the test puts there itself.
    fn idle() -> Program {
        Program {
            name: "check test idle",
            source: "[numthreads(1, 1, 1)] void idle() {}",
            entry: "idle",
            defines: &[],
            half: false,
        }
    }

    /// The lab: a heap of 16 views, the counters at 0, a root signature with the places block.
    struct Lab {
        rig: Rig,
        root: ID3D12RootSignature,
        heap: ID3D12DescriptorHeap,
        counters: Shadow,
        readback: ID3D12Resource,
    }

    impl Lab {
        fn new() -> Option<Lab> {
            let Some(rig) = Rig::new() else {
                eprintln!("no software adapter: not run");
                return None;
            };
            let root = places_root(&rig.device);
            // SAFETY: plain heap creation on a device of our own.
            let heap: ID3D12DescriptorHeap = unsafe {
                rig.device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                        NumDescriptors: 16,
                        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                        NodeMask: 0,
                    })
                    .unwrap()
            };
            let counters = make_shadow(&rig.device, Form::Buffer(COUNTER_BYTES), 0).unwrap();
            let readback = rig.heap_buffer(
                D3D12_HEAP_TYPE_READBACK,
                D3D12_RESOURCE_STATE_COPY_DEST,
                COUNTER_BYTES,
            );
            let lab = Lab {
                rig,
                root,
                heap,
                counters,
                readback,
            };
            lab.buffer_view(0, &lab.counters.resource, COUNTER_BYTES);
            Some(lab)
        }

        fn at(&self, index: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
            // SAFETY: plain queries of our own heap.
            unsafe {
                let step = self
                    .rig
                    .device
                    .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
                    as usize;
                D3D12_CPU_DESCRIPTOR_HANDLE {
                    ptr: self.heap.GetCPUDescriptorHandleForHeapStart().ptr + index as usize * step,
                }
            }
        }

        /// A raw unordered view of `bytes` of `buffer` at heap index `index`.
        fn buffer_view(&self, index: u32, buffer: &ID3D12Resource, bytes: u64) {
            let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_UAV {
                        FirstElement: 0,
                        NumElements: (bytes / 4) as u32,
                        StructureByteStride: 0,
                        CounterOffsetInBytes: 0,
                        Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                    },
                },
            };
            // SAFETY: a live buffer and a slot of our heap.
            unsafe {
                self.rig.device.CreateUnorderedAccessView(
                    buffer,
                    None::<&ID3D12Resource>,
                    Some(&desc),
                    self.at(index),
                )
            };
        }

        /// A typed unordered view of a 2D texture or a volume at heap index `index`.
        fn image_view(&self, index: u32, texture: &Shadow, format: DXGI_FORMAT, depth: u32) {
            let mut desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: format,
                ..Default::default()
            };
            if depth > 1 {
                desc.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE3D;
                desc.Anonymous.Texture3D = D3D12_TEX3D_UAV {
                    MipSlice: 0,
                    FirstWSlice: 0,
                    WSize: depth,
                };
            } else {
                desc.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE2D;
                desc.Anonymous.Texture2D = D3D12_TEX2D_UAV {
                    MipSlice: 0,
                    PlaneSlice: 0,
                };
            }
            // SAFETY: a live texture and a slot of our heap.
            unsafe {
                self.rig.device.CreateUnorderedAccessView(
                    &texture.resource,
                    None::<&ID3D12Resource>,
                    Some(&desc),
                    self.at(index),
                )
            };
        }

        /// A texture of `format`, `w` by `h` (and `d` deep for a volume), in the unordered access state, as a shadow is made.
        fn texture(&self, format: DXGI_FORMAT, w: u64, h: u32, d: u16, id: u64) -> Shadow {
            let desc = TexDesc {
                dimension: if d > 1 {
                    D3D12_RESOURCE_DIMENSION_TEXTURE3D.0
                } else {
                    D3D12_RESOURCE_DIMENSION_TEXTURE2D.0
                },
                width: w,
                height: h,
                depth: d,
                mips: 1,
                format: format.0,
                samples: 1,
            };
            make_shadow(&self.rig.device, Form::Texture(desc), id).expect("a texture")
        }

        /// Records one frame of a check, as the seam does: the seeds, ours on the places (the shadows' views where it writes), a barrier, the title's program, the compares.
        fn frame(
            &mut self,
            steps: &[Step],
            ours: (&Twin, [u32; DWORDS]),
            title: (&Twin, [u32; DWORDS]),
            groups: [u32; 3],
        ) {
            let (heap, root) = (self.heap.clone(), self.root.clone());
            self.rig.run(|list| {
                // SAFETY: an open list; the heap, the root signature and the pipelines live through the run.
                unsafe {
                    list.SetDescriptorHeaps(&[Some(heap)]);
                    list.SetComputeRootSignature(&root);
                    let mut places = ours.1;
                    record_before(list, 0, 0, steps, &mut places);
                    ours.0.set(list, 0, &places);
                    list.Dispatch(groups[0], groups[1], groups[2]);
                    uav_barrier(list);
                    title.0.set(list, 0, &title.1);
                    list.Dispatch(groups[0], groups[1], groups[2]);
                    record_after(list, 0, 0, steps);
                }
            });
        }

        /// One dispatch of `twin` with `block`, alone.
        fn once(&mut self, twin: &Twin, block: [u32; DWORDS], groups: [u32; 3]) {
            let (heap, root) = (self.heap.clone(), self.root.clone());
            self.rig.run(|list| {
                // SAFETY: an open list; the heap, the root signature and the pipeline live through the run.
                unsafe {
                    list.SetDescriptorHeaps(&[Some(heap)]);
                    list.SetComputeRootSignature(&root);
                    twin.set(list, 0, &block);
                    list.Dispatch(groups[0], groups[1], groups[2]);
                    uav_barrier(list);
                }
            });
        }

        /// A buffer's bytes put in place from the PC, through an upload buffer and the copy engine (the buffer is back in the unordered access state after).
        fn upload(&mut self, buffer: &Shadow, words: &[u32]) {
            let bytes = words.len() as u64 * 4;
            let up = self.rig.heap_buffer(
                D3D12_HEAP_TYPE_UPLOAD,
                D3D12_RESOURCE_STATE_GENERIC_READ,
                bytes,
            );
            // SAFETY: a mapped upload buffer of `bytes` bytes.
            unsafe {
                let mut at = std::ptr::null_mut();
                up.Map(0, None, Some(&mut at)).unwrap();
                std::ptr::copy_nonoverlapping(words.as_ptr(), at.cast::<u32>(), words.len());
                up.Unmap(0, None);
            }
            self.move_buffer(
                &buffer.resource,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COPY_DEST,
            );
            let dest = buffer.resource.clone();
            // SAFETY: live buffers of at least `bytes` bytes, the copy waited for.
            self.rig
                .run(|list| unsafe { list.CopyBufferRegion(&dest, 0, &up, 0, bytes) });
            self.move_buffer(
                &buffer.resource,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            );
        }

        fn move_buffer(
            &mut self,
            buffer: &ID3D12Resource,
            from: D3D12_RESOURCE_STATES,
            to: D3D12_RESOURCE_STATES,
        ) {
            let barrier = D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                        // SAFETY: a borrowed pointer the barrier never releases.
                        pResource: unsafe { std::mem::transmute_copy(buffer) },
                        Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                        StateBefore: from,
                        StateAfter: to,
                    }),
                },
            };
            // SAFETY: an open list and a live buffer in the state `from`.
            self.rig
                .run(|list| unsafe { list.ResourceBarrier(&[barrier]) });
        }

        /// The record of slot `slot` of entry 0 of the counters, as the card has it.
        fn record(&mut self, slot: usize) -> [u32; RECORD_WORDS] {
            let counters = self.counters.resource.clone();
            self.move_buffer(
                &counters,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            );
            let to = self.readback.clone();
            // SAFETY: live buffers of COUNTER_BYTES bytes.
            self.rig
                .run(|list| unsafe { list.CopyBufferRegion(&to, 0, &counters, 0, COUNTER_BYTES) });
            self.move_buffer(
                &counters,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            );
            let mut out = [0u32; RECORD_WORDS];
            // SAFETY: the read-back buffer holds the counters the list copied; the record is inside it.
            unsafe {
                let mut at = std::ptr::null_mut();
                self.readback.Map(0, None, Some(&mut at)).unwrap();
                let words = at.cast::<u32>().add(slot * RECORD_WORDS);
                std::ptr::copy_nonoverlapping(words, out.as_mut_ptr(), RECORD_WORDS);
                self.readback.Unmap(0, None);
            }
            out
        }
    }

    /// The block of a program of the tests: its view at place 0, the size of the image, and `WORD(0..)`.
    fn block(view: u32, dims: [u32; 3], words: [u32; 4]) -> [u32; DWORDS] {
        let mut block = [0u32; DWORDS];
        block[place_dword(0)] = view;
        block[4..7].copy_from_slice(&dims);
        for (k, w) in words.iter().enumerate() {
            block[word_dword(k)] = *w;
        }
        block
    }

    /// Everything a check of one 2D slot needs of a lab: the title's texture and the shadow, their views, the passes.
    struct Image {
        _real: Shadow,
        shadow: Shadow,
        seed: Twin,
        test: Twin,
    }

    /// The heap indices of the title's view and the shadow's.
    const REAL: u32 = 1;
    const MINE: u32 = 2;

    fn image(lab: &Lab, format: DXGI_FORMAT, w: u64, h: u32, class: Class) -> Option<Image> {
        let (real, shadow) = (
            lab.texture(format, w, h, 1, 100),
            lab.texture(format, w, h, 1, 101),
        );
        lab.image_view(REAL, &real, format, 1);
        lab.image_view(MINE, &shadow, format, 1);
        let layout = Layout::Tex2D(class);
        Some(Image {
            _real: real,
            shadow,
            seed: make_pass(&lab.rig, &lab.root, program(Pass::Seed(layout)))?,
            test: make_pass(&lab.rig, &lab.root, program(Pass::Compare(layout)))?,
        })
    }

    fn step(image: &Image, class: Class, compare: Compare, dims: [u32; 3], seed: bool) -> Step<'_> {
        Step {
            place: 0,
            real: REAL,
            shadow: MINE,
            layout: Layout::Tex2D(class),
            compare,
            dims,
            record: record_offset(0, 0),
            seed: seed.then_some(&image.seed),
            test: Some(&image.test),
        }
    }

    #[test]
    fn every_program_of_check_mode_compiles() {
        let mut ran = 0;
        for program in programs() {
            match super::super::code::compile_for_test(program) {
                Ok(code) => {
                    assert!(!code.is_empty(), "{}", program.name);
                    ran += 1;
                }
                Err(why) => {
                    // no compiler on this PC: the same message the tree's other compiler tests give
                    eprintln!("no DXC compiler here ({why}): not run");
                    return;
                }
            }
        }
        assert_eq!(ran, PROGRAM_COUNT);
    }

    /// Equal twins give zero differing, and a twin off by one in one texel gives exactly one (an image of integers, by bits).
    #[test]
    fn equal_twins_differ_nowhere_and_one_texel_off_differs_once() {
        let Some(mut lab) = Lab::new() else { return };
        let Some(img) = image(&lab, DXGI_FORMAT_R32_UINT, 16, 8, Class::Uint) else {
            return;
        };
        let (Some(fill_real), Some(fill_mine)) = (
            make_pass(
                &lab.rig,
                &lab.root,
                &fill("fill_u", "check test title fill"),
            ),
            make_pass(&lab.rig, &lab.root, &fill("fill_u", "check test ours fill")),
        ) else {
            return;
        };
        let dims = [16, 8, 1];
        let steps = [step(&img, Class::Uint, Compare::Bits, dims, true)];
        let groups = [2, 1, 1];
        // equal
        lab.frame(
            &steps,
            (&fill_mine, block(MINE, dims, [7, 0, 0, 0])),
            (&fill_real, block(REAL, dims, [7, 0, 0, 0])),
            groups,
        );
        let r = Record::of(&lab.record(0));
        assert_eq!((r.compared, r.differing, r.over, r.passes), (128, 0, 0, 1));
        assert_eq!((r.greatest, r.sum), (0.0, 0.0));
        // one texel off by one: exactly one differs, by one
        lab.frame(
            &steps,
            (&fill_mine, block(MINE, dims, [7, 3, 2, 1])),
            (&fill_real, block(REAL, dims, [7, 0, 0, 0])),
            groups,
        );
        let r = Record::of(&lab.record(0));
        assert_eq!((r.compared, r.differing, r.over, r.passes), (256, 1, 1, 2));
        assert_eq!(r.greatest, 1.0);
        assert_eq!(r.sum, 1.0);
        // sizes that are not a multiple of the group: nothing past the image is compared
        let odd = [13, 5, 1];
        let steps = [step(&img, Class::Uint, Compare::Bits, odd, true)];
        lab.frame(
            &steps,
            (&fill_mine, block(MINE, odd, [7, 0, 0, 0])),
            (&fill_real, block(REAL, odd, [7, 0, 0, 0])),
            [2, 1, 1],
        );
        let r = Record::of(&lab.record(0));
        assert_eq!((r.compared, r.differing), (256 + 65, 1));
    }

    /// Floats are within the threshold or over it, and the greatest error is the greatest difference.
    #[test]
    fn a_float_image_is_over_the_threshold_only_past_two_percent() {
        let Some(mut lab) = Lab::new() else { return };
        let Some(img) = image(&lab, DXGI_FORMAT_R32_FLOAT, 16, 8, Class::Float) else {
            return;
        };
        let (Some(fill_real), Some(fill_mine)) = (
            make_pass(
                &lab.rig,
                &lab.root,
                &fill("fill_f", "check test title fill float"),
            ),
            make_pass(
                &lab.rig,
                &lab.root,
                &fill("fill_f", "check test ours fill float"),
            ),
        ) else {
            return;
        };
        let dims = [16, 8, 1];
        let steps = [step(
            &img,
            Class::Float,
            Compare::Within(SETTLED),
            dims,
            true,
        )];
        let scale = |s: f32| [s.to_bits(), 0, 0, 0];
        // one percent off everywhere: every element differs, none is over
        lab.frame(
            &steps,
            (&fill_mine, block(MINE, dims, scale(1.01))),
            (&fill_real, block(REAL, dims, scale(1.0))),
            [2, 1, 1],
        );
        let r = Record::of(&lab.record(0));
        assert_eq!((r.compared, r.differing, r.over), (128, 128, 0));
        // the worst is the last texel, 15 + 7 * 16 + 1 = 128, one percent of it
        assert!((r.greatest - 1.28).abs() < 0.01, "{}", r.greatest);
        // five percent off: every element is over
        lab.frame(
            &steps,
            (&fill_mine, block(MINE, dims, scale(1.05))),
            (&fill_real, block(REAL, dims, scale(1.0))),
            [2, 1, 1],
        );
        let r = Record::of(&lab.record(0));
        assert_eq!((r.compared, r.differing, r.over), (256, 256, 128));
        // the same bytes: nothing differs
        lab.frame(
            &steps,
            (&fill_mine, block(MINE, dims, scale(1.0))),
            (&fill_real, block(REAL, dims, scale(1.0))),
            [2, 1, 1],
        );
        assert_eq!(Record::of(&lab.record(0)).differing, 256);
    }

    /// A slot that is read and written starts from the real bytes: ours adds one to what it finds, the title's adds one to what it finds, and the seed is what makes the two finds the same.
    #[test]
    fn a_read_write_slot_starts_from_the_real_bytes() {
        let Some(mut lab) = Lab::new() else { return };
        let Some(img) = image(&lab, DXGI_FORMAT_R32_UINT, 16, 8, Class::Uint) else {
            return;
        };
        let (Some(fill_real), Some(bump_real), Some(bump_mine)) = (
            make_pass(
                &lab.rig,
                &lab.root,
                &fill("fill_u", "check test title fill"),
            ),
            make_pass(
                &lab.rig,
                &lab.root,
                &fill("bump_u", "check test title bump"),
            ),
            make_pass(&lab.rig, &lab.root, &fill("bump_u", "check test ours bump")),
        ) else {
            return;
        };
        let dims = [16, 8, 1];
        // the title's image holds its pattern before the program runs; the shadow holds nothing yet
        lab.once(&fill_real, block(REAL, dims, [5, 0, 0, 0]), [2, 1, 1]);
        let one = [1, 0, 0, 0];
        // not seeded (a control): ours bumps zeros, the title's bumps the pattern, every texel differs
        let steps = [step(&img, Class::Uint, Compare::Bits, dims, false)];
        lab.frame(
            &steps,
            (&bump_mine, block(MINE, dims, one)),
            (&bump_real, block(REAL, dims, one)),
            [2, 1, 1],
        );
        assert_eq!(Record::of(&lab.record(0)).differing, 128);
        // seeded: ours starts from the title's pattern, so it ends where the title's does
        let steps = [step(&img, Class::Uint, Compare::Bits, dims, true)];
        lab.frame(
            &steps,
            (&bump_mine, block(MINE, dims, one)),
            (&bump_real, block(REAL, dims, one)),
            [2, 1, 1],
        );
        let r = Record::of(&lab.record(0));
        assert_eq!(
            (r.compared, r.differing),
            (256, 128),
            "the seeded frame added no difference"
        );
    }

    /// A history is seeded once and then free-runs; a frame's output is seeded every frame.
    #[test]
    fn a_feedback_shadow_is_seeded_once_and_runs_on_its_own() {
        for (keeps, differing_after_the_second) in [(Keeps::Feedback, 128), (Keeps::Frame, 0)] {
            let Some(mut lab) = Lab::new() else { return };
            let Some(img) = image(&lab, DXGI_FORMAT_R32_UINT, 16, 8, Class::Uint) else {
                return;
            };
            let (Some(fill_real), Some(bump_real), Some(bump_mine)) = (
                make_pass(
                    &lab.rig,
                    &lab.root,
                    &fill("fill_u", "check test title fill"),
                ),
                make_pass(
                    &lab.rig,
                    &lab.root,
                    &fill("bump_u", "check test title bump"),
                ),
                make_pass(&lab.rig, &lab.root, &fill("bump_u", "check test ours bump")),
            ) else {
                return;
            };
            let dims = [16, 8, 1];
            let one = [1, 0, 0, 0];
            lab.once(&fill_real, block(REAL, dims, [5, 0, 0, 0]), [2, 1, 1]);
            // the first frame: both start from the same bytes (the shadow is seeded)
            let seed = img.shadow.take_seed(keeps);
            assert!(seed);
            let steps = [step(&img, Class::Uint, Compare::Bits, dims, seed)];
            lab.frame(
                &steps,
                (&bump_mine, block(MINE, dims, one)),
                (&bump_real, block(REAL, dims, one)),
                [2, 1, 1],
            );
            assert_eq!(Record::of(&lab.record(0)).differing, 0);
            // the title's image changes by itself between frames (the title's other programs write it)
            lab.once(&bump_real, block(REAL, dims, [100, 0, 0, 0]), [2, 1, 1]);
            // the second frame: a history is not seeded again, so ours carries on from its own bytes; a frame's output is
            let seed = img.shadow.take_seed(keeps);
            assert_eq!(seed, keeps != Keeps::Feedback);
            let steps = [step(&img, Class::Uint, Compare::Bits, dims, seed)];
            lab.frame(
                &steps,
                (&bump_mine, block(MINE, dims, one)),
                (&bump_real, block(REAL, dims, one)),
                [2, 1, 1],
            );
            let r = Record::of(&lab.record(0));
            assert_eq!(r.differing, differing_after_the_second, "{keeps:?}");
        }
    }

    /// A volume: the depth is looked at too.
    #[test]
    fn a_volume_is_compared_in_every_slice() {
        let Some(mut lab) = Lab::new() else { return };
        let (real, shadow) = (
            lab.texture(DXGI_FORMAT_R32_UINT, 4, 4, 3, 200),
            lab.texture(DXGI_FORMAT_R32_UINT, 4, 4, 3, 201),
        );
        lab.image_view(REAL, &real, DXGI_FORMAT_R32_UINT, 3);
        lab.image_view(MINE, &shadow, DXGI_FORMAT_R32_UINT, 3);
        let layout = Layout::Tex3D(Class::Uint);
        let (Some(seed), Some(test), Some(fill_real), Some(fill_mine)) = (
            make_pass(&lab.rig, &lab.root, program(Pass::Seed(layout))),
            make_pass(&lab.rig, &lab.root, program(Pass::Compare(layout))),
            make_pass(
                &lab.rig,
                &lab.root,
                &fill("fill_v", "check test title fill volume"),
            ),
            make_pass(
                &lab.rig,
                &lab.root,
                &fill("fill_v", "check test ours fill volume"),
            ),
        ) else {
            return;
        };
        let dims = [4, 4, 3];
        let steps = [Step {
            place: 0,
            real: REAL,
            shadow: MINE,
            layout,
            compare: Compare::Bits,
            dims,
            record: record_offset(0, 0),
            seed: Some(&seed),
            test: Some(&test),
        }];
        let groups = groups(Pass::Compare(layout), layout, dims);
        assert_eq!(groups, [1, 1, 3]);
        lab.frame(
            &steps,
            (&fill_mine, block(MINE, dims, [0, 0, 0, 0])),
            (&fill_real, block(REAL, dims, [0, 0, 0, 0])),
            groups,
        );
        let r = Record::of(&lab.record(0));
        assert_eq!((r.compared, r.differing), (48, 0));
        // one voxel, in the last slice
        lab.frame(
            &steps,
            (&fill_mine, block(MINE, dims, [0, 0, 0, 1])),
            (&fill_real, block(REAL, dims, [0, 0, 0, 0])),
            groups,
        );
        let r = Record::of(&lab.record(0));
        assert_eq!((r.compared, r.differing, r.over), (96, 1, 1));
    }

    /// Buffers: by bits, a word at a time, the error the bits that differ.
    #[test]
    fn a_buffer_is_compared_in_words_by_the_bits_that_differ() {
        let Some(mut lab) = Lab::new() else { return };
        let words = 200usize;
        let bytes = words as u64 * 4;
        let (real, shadow) = (
            make_shadow(&lab.rig.device, Form::Buffer(bytes), 300).unwrap(),
            make_shadow(&lab.rig.device, Form::Buffer(bytes), 301).unwrap(),
        );
        lab.buffer_view(REAL, &real.resource, bytes);
        lab.buffer_view(MINE, &shadow.resource, bytes);
        let layout = Layout::Words;
        let (Some(test), Some(idle)) = (
            make_pass(&lab.rig, &lab.root, program(Pass::Compare(layout))),
            make_pass(&lab.rig, &lab.root, &idle()),
        ) else {
            return;
        };
        let data: Vec<u32> = (0..words as u32)
            .map(|i| i.wrapping_mul(2654435761))
            .collect();
        lab.upload(&real, &data);
        // the shadow holds the real words but for a word with three bits turned over and one with one bit
        let mut changed = data.clone();
        changed[150] ^= 0b1011;
        changed[199] ^= 1 << 31;
        lab.upload(&shadow, &changed);
        let dims = [words as u32, 1, 1];
        let steps = [Step {
            place: 0,
            real: REAL,
            shadow: MINE,
            layout,
            compare: Compare::Bits,
            dims,
            record: record_offset(0, 0),
            seed: None,
            test: Some(&test),
        }];
        lab.frame(
            &steps,
            (&idle, [0; DWORDS]),
            (&idle, [0; DWORDS]),
            [1, 1, 1],
        );
        let r = Record::of(&lab.record(0));
        assert_eq!((r.compared, r.differing, r.over, r.passes), (200, 2, 2, 1));
        assert_eq!(r.greatest, 3.0);
        assert_eq!(r.sum, 4.0);
    }

    /// A set: the same records in another order are the same; a changed record, or a lost one, is not; empty records are not records.
    #[test]
    fn a_set_compare_accepts_a_permutation_and_refuses_a_changed_record() {
        let Some(mut lab) = Lab::new() else { return };
        let (records, stride) = (64usize, 4usize);
        let bytes = (records * stride * 4) as u64;
        let (real, shadow) = (
            make_shadow(&lab.rig.device, Form::Buffer(bytes), 400).unwrap(),
            make_shadow(&lab.rig.device, Form::Buffer(bytes), 401).unwrap(),
        );
        lab.buffer_view(REAL, &real.resource, bytes);
        lab.buffer_view(MINE, &shadow.resource, bytes);
        let (Some(test), Some(idle)) = (
            make_pass(&lab.rig, &lab.root, program(Pass::CompareSet)),
            make_pass(&lab.rig, &lab.root, &idle()),
        ) else {
            return;
        };
        // 40 records of the title's, the rest empty (records appended through atomics, the capacity not used up)
        let record = |r: usize| -> [u32; 4] {
            [
                r as u32 + 1,
                (r as u32).wrapping_mul(7919),
                0xdead_0000 | r as u32,
                3,
            ]
        };
        let mut ours = vec![0u32; records * stride];
        for r in 0..40 {
            ours[r * stride..(r + 1) * stride].copy_from_slice(&record(r));
        }
        lab.upload(&real, &ours);
        let dims = [(records * stride) as u32, 1, 1];
        let steps = [Step {
            place: 0,
            real: REAL,
            shadow: MINE,
            layout: Layout::Words,
            compare: Compare::Set {
                record_words: stride as u32,
            },
            dims,
            record: record_offset(0, 0),
            seed: None,
            test: Some(&test),
        }];
        // the shadow: the same 40 records in reverse order, at other places among empty ones
        let mut permuted = vec![0u32; records * stride];
        for r in 0..40 {
            let at = 63 - r;
            permuted[at * stride..(at + 1) * stride].copy_from_slice(&record(r));
        }
        lab.upload(&shadow, &permuted);
        lab.frame(
            &steps,
            (&idle, [0; DWORDS]),
            (&idle, [0; DWORDS]),
            [1, 1, 1],
        );
        let r = Record::of(&lab.record(0));
        assert_eq!((r.compared, r.differing, r.passes), (1, 0, 1));
        assert_eq!(r.sets, (40, 40));
        // one word of one record changed
        permuted[(63 - 10) * stride + 1] ^= 4;
        lab.upload(&shadow, &permuted);
        lab.frame(
            &steps,
            (&idle, [0; DWORDS]),
            (&idle, [0; DWORDS]),
            [1, 1, 1],
        );
        let r = Record::of(&lab.record(0));
        assert_eq!((r.compared, r.differing, r.passes), (2, 1, 2));
        // a record lost: the count differs
        permuted[(63 - 10) * stride + 1] ^= 4;
        permuted[(63 - 11) * stride..(63 - 10) * stride].fill(0);
        lab.upload(&shadow, &permuted);
        lab.frame(
            &steps,
            (&idle, [0; DWORDS]),
            (&idle, [0; DWORDS]),
            [1, 1, 1],
        );
        let r = Record::of(&lab.record(0));
        assert_eq!((r.compared, r.differing, r.passes), (3, 2, 3));
        assert_eq!(r.sets, (40, 39));
        // the record back, and two records trading places: the same set again
        permuted[(63 - 11) * stride..(63 - 10) * stride].copy_from_slice(&record(11));
        let (a, b) = (62 * stride, 63 * stride);
        for w in 0..stride {
            permuted.swap(a + w, b + w);
        }
        lab.upload(&shadow, &permuted);
        lab.frame(
            &steps,
            (&idle, [0; DWORDS]),
            (&idle, [0; DWORDS]),
            [1, 1, 1],
        );
        let r = Record::of(&lab.record(0));
        assert_eq!((r.compared, r.differing), (4, 2));
    }

    /// A shadow is one resource of the description it is asked for, in the state every pass assumes, and one that cannot be made is none.
    #[test]
    fn a_shadow_has_the_description_it_was_asked_for_and_none_that_cannot_be() {
        let Some(rig) = Rig::new() else { return };
        let texture = TexDesc {
            dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D.0,
            width: 33,
            height: 17,
            depth: 2,
            mips: 3,
            format: DXGI_FORMAT_R16G16_FLOAT.0,
            samples: 1,
        };
        let shadow = make_shadow(&rig.device, Form::Texture(texture), 1).unwrap();
        // SAFETY: a live resource.
        let d = unsafe { shadow.resource.GetDesc() };
        assert_eq!(
            (d.Width, d.Height, d.DepthOrArraySize, d.MipLevels, d.Format),
            (33, 17, 2, 3, DXGI_FORMAT_R16G16_FLOAT)
        );
        assert!(d.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS));
        assert_eq!(d.SampleDesc.Count, 1);
        let buffer = make_shadow(&rig.device, Form::Buffer(4096), 2).unwrap();
        // SAFETY: a live resource.
        assert_eq!(unsafe { buffer.resource.GetDesc() }.Width, 4096);
        // multisampled, empty and too small
        assert!(
            make_shadow(
                &rig.device,
                Form::Texture(TexDesc {
                    samples: 4,
                    ..texture
                }),
                3
            )
            .is_none()
        );
        assert!(
            make_shadow(
                &rig.device,
                Form::Texture(TexDesc {
                    width: 0,
                    ..texture
                }),
                4
            )
            .is_none()
        );
        assert!(make_shadow(&rig.device, Form::Buffer(3), 5).is_none());
        assert!(!shadow.seeded.load(Relaxed));
    }
}
