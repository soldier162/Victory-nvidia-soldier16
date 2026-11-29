//! The guide buffers DLSS Ray Reconstruction takes, made from the title's
//! G-buffer on the card. Off unless `VICTORY_DLSS_RR` is set and the
//! feature loaded (`super::RR_READY`).
//!
//! Why this is needed. Ray Reconstruction wants, besides colour, depth and
//! motion vectors, shading normals as float RGB (view or world space; either
//! is taken when specular motion vectors are given, which `super::record`
//! does), linear roughness (packed into the normals' w here), diffuse albedo
//! and specular albedo, all linear. The title keeps 8-bit encoded targets and
//! no specular albedo at all. So a small compute pass turns the title's
//! targets into three textures of ours in the formats the guide names, and
//! derives the specular albedo the way the guide's `EnvBRDFApprox2` does,
//! from the reflectance at normal incidence, the roughness and N.V.
//!
//! Finding the targets. Nothing here names a pass or a shader. The title's
//! deferred material draws bind six colour targets with the motion vectors
//! DLSS is given (`MOTION_TARGET`, noted at each upscaling) at slot 4; slots 0
//! to 3, by the title's own slot numbers (read from our records of its views,
//! so a null view does not move a target up), are the G-buffer. Slot 0 is an
//! 8-bit typeless, unorm or sRGB texture, slots 1 to 3 are 8-bit unorm, all
//! the render size; a set that does not look like that is not taken. The
//! imposter draws (motion at slot 2) and the draws that write the motion
//! vectors alone are not counted; the title's own fixup pass rewrites the
//! imposters' pixels into the common layout before lighting.
//!
//! What each target holds is known from the title's own shaders, read
//! offline on both sides (the draws and later passes that write the targets,
//! the lighting that reads them; docs/dlss.md, "The title's G-buffer, from
//! its shaders"):
//! - target 0 rgb: the diffuse colour (the base colour already times one
//!   minus the metalness), sRGB-encoded bytes the title reads through an
//!   sRGB view;
//! - target 1 r: one minus the linear roughness; g, b, a: the unit normal in
//!   world space (z up) as an octahedral pair of 12 bits each in one 24-bit
//!   word;
//! - target 2 rgb: the reflectance at normal incidence a channel, stored as
//!   e with F0 = e * e * (2 - e * e); for the shading models the title's
//!   lighting takes red alone for (skin, models 21 and 22 of target 0's
//!   alpha & 31), red's F0 in all three, as that lighting does
//!   (`VICTORY_RR_GREY_F0`);
//! - target 3: amounts of the shading model and a table index, not read here.
//!
//! No channel marks the sky, so it is told from the depth's far value and
//! given NVIDIA's defaults. The reading is set by three switches, read once in
//! [`reading`]: `VICTORY_RR_NORMALS` (`oct24`, `octahedral` or `xyz`; `view-xyz`
//! and `world-xyz` are `xyz`), `VICTORY_RR_GBUFFER`
//! (`<albedo>,<normals>,<roughness>,<fourth>`, the default `0,1,gloss:1.r,f0:2`;
//! roughness is `<i>.<c>` or `gloss:<i>.<c>`, the fourth `f0:<i>`, a metalness
//! channel `<i>.<c>` or `none`) and `VICTORY_RR_ALBEDO` (`view`, `srgb` or
//! `linear`), with `VICTORY_RR_GREY_F0` beside them (the models whose
//! reflectance is red's alone: a comma list of 0 to 31, or `none`; the
//! default `21,22`). The reading used before the shaders were read stays
//! reachable as `VICTORY_RR_NORMALS=view-xyz VICTORY_RR_GBUFFER=0,1,2.r,2.g
//! VICTORY_RR_ALBEDO=srgb`. The line logged by [`prepare`] says what is in
//! use; the numbers of a run are what confirm it.
//!
//! N.V. The normal is the title's, in world space, and the layer has no view
//! rotation, so the specular albedo's N.V comes from the surface the depth
//! describes: the pixel and its nearer neighbour on each axis are put back
//! into view space with the projection's depth terms and the camera's rays,
//! and the cross product of the two differences is the surface's normal
//! ([`VIEW_SURFACE`]).
//!
//! Where the bytes are. The title's targets are read as the host copies
//! they already are, on the card, as is the depth DLSS is given. Only the
//! targets the reading names are loaded (three with the default, 12 bytes a
//! pixel) plus five loads of the depth (the pixel and its four neighbours,
//! nearly all from the cache, so about 4 bytes a pixel from memory). Our
//! three textures are in default heaps on the card (8 bytes a pixel for
//! normals and roughness, 4 each for the two albedos). Nothing crosses the
//! bus, the CPU never touches a pixel and nothing is read back (the survey's
//! 1 KB a sample aside, see `super::survey`). At 1706x960
//! a frame reads about 26 MB and writes about 26 MB; the cost has not been
//! measured. Descriptors are written by the CPU into a shader-visible ring (8
//! a set, 256 sets, a set only when the views change), the only CPU work
//! besides one dispatch.
//!
//! Threads. [`pass`] runs on any recording thread, once a draw, and returns
//! after one atomic load with the switch unset; a draw that gets past its
//! checks reads five of our own view records, no lock. [`upscaling`] runs on
//! the title's thread at the upscale. [`make`] runs inside the work that
//! records the upscaling into the title's list: at once on the title's
//! thread, or with `VICTORY_THIN=1` where that list is translated, on a
//! worker and in parallel with other lists, so the draws of the same frame
//! may still be being counted then (see [`QUIET_LIMIT`]). [`prepare`] starts
//! a worker that compiles the pass, and the textures are made by a worker
//! too, so neither the compile nor a large allocation is ever done on a
//! thread the title waits on; [`make`] says why it has nothing until they are
//! there and super resolution takes those upscalings.
//!
//! The limits: the draws are seen as they are recorded, ahead of the card
//! and on several threads, but the textures are the same objects every
//! frame, so recording order against card order does not matter. Only after
//! [`QUIET_LIMIT`] upscalings in a row in which no draw wrote the G-buffer (a
//! menu, a load) are there no guides.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::{Interface, s};

use super::{MOTION, SHADER_READ, UNORDERED, Upscale, plan};
use crate::host::{HostList, host};
use crate::object::This;

/// Resource state of a texture a later pass reads in a compute shader.
const NON_PIXEL_READ: u32 = 0x40;
/// Sets of descriptors the ring holds before one is written again. A set is
/// written only when the views change (the title's textures are the same
/// objects every frame), so this many changes pass before a slot that a list
/// in flight may read is rewritten; the host's own ring is as deep.
const FRAMES: u32 = 256;
/// Descriptors a frame: four G-buffer targets and the depth, then our three.
const SLOTS: u32 = 8;
/// The render target slot of the motion vectors on the title's deferred
/// material draws; slots 0 to 3 before it are the G-buffer.
const MOTION_SLOT: usize = 4;
/// Upscalings in a row without a draw that wrote the G-buffer before
/// [`pick`] gives no set. With `VICTORY_THIN=1` the upscaling's list may be
/// translated before the frame's draws are counted, so one such upscaling in
/// gameplay is ordinary, and answering it with super resolution would flip
/// Ray Reconstruction off and on (each switch resets the history). A menu or
/// a load has none for many upscalings. [`NO_DRAWS`] names this number.
const QUIET_LIMIT: u32 = 8;
/// Why there is no set after [`QUIET_LIMIT`] such upscalings.
const NO_DRAWS: &str = "no draw wrote the G-buffer in 8 upscalings in a row";
/// `DXGI_FORMAT_R8G8B8A8_TYPELESS`.
const TYPELESS: i32 = 27;
/// `DXGI_FORMAT_R8G8B8A8_UNORM_SRGB`.
const SRGB: i32 = 29;

/// The title's G-buffer: render target slots 0 to 3 of a draw whose slot 4
/// is the upscaling's motion target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GBuffer {
    /// The title's resources (their addresses), by slot.
    pub targets: [usize; 4],
    /// Their size, the motion target's.
    pub size: [u32; 2],
    /// The DXGI formats of their host copies.
    pub formats: [i32; 4],
    /// The DXGI formats of the title's own render target views of them, by
    /// slot (0: the view has no description that tells it).
    pub views: [i32; 4],
}

/// How the normals are stored in the title's normals target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Normals {
    /// g, b, a are one 24-bit word (g its low byte): x of an octahedral pair
    /// in the low 12 bits, y in the high 12, each trunc(2047.5 v + 2047.5).
    /// The title's own layout.
    Oct24,
    /// rg holds an 8-bit octahedral pair * 0.5 + 0.5.
    Octahedral,
    /// rgb holds xyz * 0.5 + 0.5.
    Xyz,
}

/// What the fourth part of `VICTORY_RR_GBUFFER` says gives the reflectance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fourth {
    /// That target's rgb holds e a channel, F0 = 1 - (1 - e * e)^2 (the
    /// title's); the albedo is the diffuse part already.
    F0(usize),
    /// A metalness channel: F0 is 0.04 for dielectrics and the albedo for
    /// metals, and the diffuse part is the albedo times one minus it.
    Metalness(Channel),
    /// Nothing (`none`): F0 is 0.04 everywhere.
    Dielectric,
}

/// How the albedo's bytes are made linear (`VICTORY_RR_ALBEDO`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Albedo {
    /// As the title's own view of the target reads them: sRGB where the
    /// title's view or the texture is sRGB (through an sRGB view of ours
    /// where the texture takes one, decoded by the shader where it does not),
    /// as stored otherwise.
    View,
    /// sRGB encoded: decoded by an sRGB view where the texture is sRGB, by
    /// the shader otherwise.
    Srgb,
    /// As stored (an sRGB texture is still read through its sRGB view).
    Linear,
}

/// One channel of one G-buffer target (`channel` 0 to 3 is r, g, b, a).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Channel {
    target: usize,
    channel: usize,
}

/// What each G-buffer target holds. `albedo`, `normal`, the channels'
/// `target`s and [`Fourth::F0`]'s index [`GBuffer::targets`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Reading {
    /// The normals target's layout (the survey checks it, and tries the
    /// others beside it).
    pub(super) normals: Normals,
    albedo: usize,
    normal: usize,
    roughness: Channel,
    /// The roughness channel holds gloss (roughness is one minus it). Either
    /// way the value is passed on as linear roughness, which is what NVIDIA
    /// asks for and what the title's lighting squares into its alpha.
    gloss: bool,
    fourth: Fourth,
    encoding: Albedo,
    /// The shading models (target 0's alpha & 31, a bit each) whose
    /// reflectance is target 2's red alone, in all three channels: the
    /// title's subsurface lighting reads green and blue as something else
    /// for them (docs/dlss.md). Used with [`Fourth::F0`] only.
    grey_f0: u32,
}

/// The `VICTORY_RR_GBUFFER` default, what the title's shaders show.
const DEFAULT_GBUFFER: &str = "0,1,gloss:1.r,f0:2";
/// The `VICTORY_RR_GREY_F0` default: models 21 and 22, the two the title's
/// subsurface lighting (the tiled lighting's subsurface class) gives one
/// feature bit that makes its reflectance red's F0 in all three channels;
/// every other model there, and the tiled lighting's other classes, decode
/// the three channels each (docs/dlss.md, "The title's G-buffer"). The
/// runs of 28 November 2026 add no model: of the models their survey
/// samples list, none has a reflectance not grey on nearly all its pixels
/// (model 18 the most, 33% on 1.1% of the surface; model 0 at most 14%; the
/// face measured in their dumps is model 29, grey on all its pixels in
/// every sample), and 21 and 22 never had 0.5% of the surface, so the
/// default stands on the shaders alone, the writer's and the reader's.
const DEFAULT_GREY_F0: u32 = 1 << 21 | 1 << 22;
/// Why no guides are made when a reading switch holds something else than
/// what is listed in the module doc.
const NOT_UNDERSTOOD: &str = "a VICTORY_RR_NORMALS, VICTORY_RR_GBUFFER, VICTORY_RR_ALBEDO or VICTORY_RR_GREY_F0 value is not understood";

/// A channel as `<i>.<c>`, in lower case.
fn parse_channel(text: &str) -> Option<Channel> {
    let (target, channel) = text.split_once('.')?;
    let target: usize = target.trim().parse().ok().filter(|t| *t < 4)?;
    let channel = match channel.trim() {
        "r" => 0,
        "g" => 1,
        "b" => 2,
        "a" => 3,
        _ => return None,
    };
    Some(Channel { target, channel })
}

/// The reading from the three switches' values (None or empty: the default).
/// Values are trimmed and matched without case.
fn parse_reading(normals: Option<&str>, gbuffer: Option<&str>, albedo: Option<&str>) -> Result<Reading, String> {
    let clean = |v: Option<&str>| v.map(|v| v.trim().to_ascii_lowercase()).filter(|v| !v.is_empty());
    let normals = match clean(normals).as_deref() {
        None | Some("oct24") => Normals::Oct24,
        Some("octahedral") => Normals::Octahedral,
        // the space is not the reading's business: the pass hands the normal
        // on as stored, and Ray Reconstruction takes either space
        Some("xyz" | "view-xyz" | "world-xyz") => Normals::Xyz,
        Some(other) => return Err(format!("VICTORY_RR_NORMALS={other}")),
    };
    let encoding = match clean(albedo).as_deref() {
        None | Some("view") => Albedo::View,
        Some("srgb") => Albedo::Srgb,
        Some("linear") => Albedo::Linear,
        Some(other) => return Err(format!("VICTORY_RR_ALBEDO={other}")),
    };
    let text = clean(gbuffer).unwrap_or_else(|| DEFAULT_GBUFFER.into());
    let bad = || format!("VICTORY_RR_GBUFFER={text}");
    let parts: Vec<&str> = text.split(',').map(str::trim).collect();
    let [albedo, normal, roughness, fourth] = parts[..] else { return Err(bad()) };
    let index = |p: &str| p.trim().parse::<usize>().ok().filter(|t| *t < 4);
    let (roughness, gloss) = match roughness.strip_prefix("gloss:") {
        Some(rest) => (rest, true),
        None => (roughness, false),
    };
    // the fourth: a reflectance target, a metalness channel or nothing
    let fourth = if fourth == "none" {
        Fourth::Dielectric
    } else if let Some(rest) = fourth.strip_prefix("f0:") {
        Fourth::F0(index(rest).ok_or_else(bad)?)
    } else {
        Fourth::Metalness(parse_channel(fourth).ok_or_else(bad)?)
    };
    Ok(Reading {
        normals,
        albedo: index(albedo).ok_or_else(bad)?,
        normal: index(normal).ok_or_else(bad)?,
        roughness: parse_channel(roughness).ok_or_else(bad)?,
        gloss,
        fourth,
        encoding,
        // VICTORY_RR_GREY_F0 is read beside the three ([`parse_grey_f0`])
        grey_f0: DEFAULT_GREY_F0,
    })
}

/// The models of `VICTORY_RR_GREY_F0` as a mask, a bit a model: a comma list
/// of 0 to 31 (trimmed), or `none` for no model. None or empty: the default
/// ([`DEFAULT_GREY_F0`]). Anything else is an error naming the value.
fn parse_grey_f0(value: Option<&str>) -> Result<u32, String> {
    let Some(text) = value.map(|v| v.trim().to_ascii_lowercase()).filter(|v| !v.is_empty()) else {
        return Ok(DEFAULT_GREY_F0);
    };
    if text == "none" {
        return Ok(0);
    }
    let bad = || format!("VICTORY_RR_GREY_F0={text}");
    // every part a model number under 32; an empty part is not one
    text.split(',').try_fold(0u32, |mask, part| {
        let model = part.trim().parse::<u32>().ok().filter(|m| *m < 32).ok_or_else(bad)?;
        Ok(mask | 1 << model)
    })
}

/// A mask of models as the reading line writes it: "models 21, 22", or
/// "none".
fn model_list(mask: u32) -> String {
    if mask == 0 {
        return "none".to_string();
    }
    let listed: Vec<String> = (0..32).filter(|m| mask >> m & 1 != 0).map(|m| m.to_string()).collect();
    format!("models {}", listed.join(", "))
}

static READING: OnceLock<Result<Reading, String>> = OnceLock::new();

/// The reading in use, from the switches, read once (the first call decides;
/// what is wrong with a value is logged then).
fn reading() -> Result<&'static Reading, &'static str> {
    READING
        .get_or_init(|| {
            let var = |name| std::env::var(name).ok();
            let read = parse_reading(
                var("VICTORY_RR_NORMALS").as_deref(),
                var("VICTORY_RR_GBUFFER").as_deref(),
                var("VICTORY_RR_ALBEDO").as_deref(),
            )
            .and_then(|mut r| {
                // the grey-reflectance models, read beside the three
                r.grey_f0 = parse_grey_f0(var("VICTORY_RR_GREY_F0").as_deref())?;
                Ok(r)
            });
            if let Err(e) = &read {
                tracing::warn!("DLSS Ray Reconstruction: {e} is not understood");
            }
            read
        })
        .as_ref()
        .map_err(|_| NOT_UNDERSTOOD)
}

/// The `#define` lines placed in front of [`SOURCE`] for a reading, the way
/// the ambient pass places its parts (and in front of the survey's, so both
/// read the targets alike).
pub(super) fn defines(r: &Reading) -> String {
    let sample = |c: Channel| format!("target{}.Load(p).{}", c.target, ['r', 'g', 'b', 'a'][c.channel]);
    let roughness = if r.gloss { format!("(1.0 - {})", sample(r.roughness)) } else { sample(r.roughness) };
    let mut out = format!(
        "#define ALBEDO_TARGET target{}\n#define NORMAL_TARGET target{}\n#define ROUGHNESS(p) {roughness}\n",
        r.albedo, r.normal
    );
    // the reflectance: a target of its own, or from a metalness (0 for none)
    match r.fourth {
        Fourth::F0(t) => {
            out.push_str(&format!("#define F0_TARGET target{t}\n"));
            // the models whose reflectance is red's alone
            out.push_str(&format!("#define GREY_F0_MODELS 0x{:08x}u\n", r.grey_f0));
        }
        Fourth::Metalness(c) => out.push_str(&format!("#define METALNESS(p) {}\n", sample(c))),
        Fourth::Dielectric => out.push_str("#define METALNESS(p) 0.0\n"),
    }
    match r.normals {
        Normals::Oct24 => out.push_str("#define NORMALS_OCT24 1\n"),
        Normals::Octahedral => out.push_str("#define NORMALS_OCTAHEDRAL 1\n"),
        Normals::Xyz => {}
    }
    out
}

/// The whole pass for a reading: its defines, the shared view-space surface
/// code, then the entry.
fn source(r: &Reading) -> String {
    format!("{}{VIEW_SURFACE}{SOURCE}", defines(r))
}

/// How the albedo target is read, from its host copy's `format` and the
/// title's own view format of it (`view`, 0 when not known): whether through
/// an sRGB view of ours, and whether the shader decodes the sRGB curve
/// itself. Only a typeless or sRGB texture takes an sRGB view.
fn albedo_read(encoding: Albedo, format: i32, view: i32) -> (bool, bool) {
    match encoding {
        Albedo::View => {
            let encoded = format == SRGB || view == SRGB;
            let srgb_view = encoded && (format == TYPELESS || format == SRGB);
            (srgb_view, encoded && !srgb_view)
        }
        Albedo::Srgb => (format == SRGB, format != SRGB),
        Albedo::Linear => (format == SRGB, false),
    }
}

/// The three guide textures of ours and the host state each is left in (a
/// later pass in the list reads them, so not the one they were written in).
pub(crate) struct Guides {
    pub normal_roughness: (ID3D12Resource, u32),
    pub albedo: (ID3D12Resource, u32),
    pub specular_albedo: (ID3D12Resource, u32),
}

/// A compute pass: its root signature (inside the shader) and pipeline.
/// The guide pass's, and the survey's.
pub(super) struct Pass {
    pub(super) root: ID3D12RootSignature,
    pub(super) pipeline: ID3D12PipelineState,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

/// The textures we write, their size, and the descriptor ring.
#[derive(Clone)]
struct Made {
    size: [u32; 2],
    /// Normals with roughness, albedo, specular albedo.
    textures: [ID3D12Resource; 3],
    heap: ID3D12DescriptorHeap,
    step: u32,
    /// The state these three textures are in at the end of the last recording
    /// that used them. Kept with them, not beside them: a recording that took
    /// this set before a set of another size was put in its place updates
    /// only this set's state, never the new one's (which starts unordered).
    state: Arc<AtomicU32>,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Made {}
// SAFETY: as above.
unsafe impl Sync for Made {}

/// The motion target DLSS is given at the latest upscaling (0: none yet).
static MOTION_TARGET: AtomicUsize = AtomicUsize::new(0);
/// Whether a draw wrote the G-buffer since the last upscaling. A flag, not a
/// count: it is written only when it changes, so the G-buffer's draws on
/// every recording thread read one shared line and never fight over it.
static GBUFFER_DRAWN: AtomicBool = AtomicBool::new(false);
/// The same, for the jitter gathering alone: set by the G-buffer's draws
/// beside [`GBUFFER_DRAWN`] and cleared by every [`upscaling`] that reads it,
/// so a menu or a load is never counted as the world even on a run where
/// [`make`] stops running (no mode for the render size, no depth, the
/// reading refuted) and [`GBUFFER_DRAWN`] is left as the last draw set it.
static JITTER_DRAWN: AtomicBool = AtomicBool::new(false);
/// Upscalings in a row that found no draw had written the G-buffer since the
/// one before (see [`QUIET_LIMIT`]).
static QUIET: AtomicU32 = AtomicU32::new(0);
/// The jitter of the upscalings in the world, gathered by [`upscaling`] until
/// [`JITTER_UPSCALINGS`] of them are seen and then said once. Only the
/// title's thread takes it, at the upscale, so the lock is never contended.
static JITTER: Mutex<Jitter> = Mutex::new(Jitter::new());
/// The jitter line has been said: later upscalings do not take the lock.
static JITTER_SAID: AtomicBool = AtomicBool::new(false);
/// Distinct jitter pairs kept and counted at most (a fixed array, no
/// allocation on the title's thread).
const JITTER_PAIRS: usize = 64;
/// Upscalings in the world whose jitter is gathered before it is said.
const JITTER_UPSCALINGS: u32 = 256;
/// The G-buffer the draws wrote last, with references of ours on its four
/// title resources for as long as it is named here.
static LATEST: Mutex<Option<(GBuffer, Held)>> = Mutex::new(None);
static PASS: OnceLock<Option<Pass>> = OnceLock::new();
static TEXTURES: Mutex<Option<Made>> = Mutex::new(None);
/// A worker is making the textures.
static MAKING: AtomicBool = AtomicBool::new(false);
/// The size the textures could not be made at (width in the high half), so a
/// failure is said once and not retried every frame; 0 is none.
static FAILED: AtomicU64 = AtomicU64::new(0);
/// The views the descriptor ring holds now: what they are of, which slot,
/// and the resources and the heap themselves (held, so an address in the key
/// cannot be reused by another resource or heap while its views are still in
/// use: a new heap at an old one's address would otherwise be taken for it
/// and never have its views written).
struct Views {
    key: [usize; 8],
    slot: u32,
    _held: Vec<ID3D12Resource>,
    _heap: ID3D12DescriptorHeap,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Views {}
static VIEWS: Mutex<Option<Views>> = Mutex::new(None);
/// Why [`pick`] refuses a G-buffer of another size than the render's.
const NOT_RENDER_SIZE: &str = "the G-buffer is not the render size";

thread_local! {
    /// The set this thread last looked at, by its four slots' resources, so
    /// the same set again (every draw of a frame, nearly) takes no lock and
    /// describes nothing. A set of the wrong size is kept in LATEST, not
    /// forgotten: its references keep its addresses from being reused, so a
    /// remade set always comes under new ones and is looked at then.
    static LAST: Cell<[usize; 4]> = const { Cell::new([0; 4]) };
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// References of ours on the title's four G-buffer resources. The set is
/// used upscalings after the draws that named it (up to [`QUIET_LIMIT`] - 1
/// later, and with `VICTORY_THIN` before its frame's draws are counted), and
/// [`record`] reads the title's objects behind those addresses: without a
/// reference the title could release its targets and make new ones of the
/// same size in between, and the recording would read freed memory. Cloning
/// takes four more references, dropping lets go of four (the title's own
/// Release, so the last one frees the object as the title's would).
struct Held([usize; 4]);

impl Held {
    /// Takes a reference on each of `targets` (none on a null address).
    fn new(targets: [usize; 4]) -> Self {
        for &t in &targets {
            if t != 0 {
                crate::object::add_ref(t as This);
            }
        }
        Held(targets)
    }
}

impl Clone for Held {
    fn clone(&self) -> Self {
        Held::new(self.0)
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        for &t in &self.0 {
            if t != 0 {
                crate::resource::release(t as This);
            }
        }
    }
}

/// Whether Ray Reconstruction is on. Unset, every entry point returns after
/// this one load.
pub(crate) fn on() -> bool {
    super::RR_READY.load(Relaxed)
}

/// An upscaling is being recorded (the title's thread, at the dispatch):
/// the motion target is what finds the G-buffer's draws.
pub(crate) fn upscaling(up: &Upscale) {
    if !on() {
        return;
    }
    MOTION_TARGET.store(up.resources[MOTION].0 as usize, Relaxed);
    // the jitter, once the draws show the world is being drawn (a menu or a
    // load writes no G-buffer): how many phases it takes decides how much
    // Ray Reconstruction and Super Resolution can put back, and only the
    // first upscaling's was ever logged. Gathered here and said once; the
    // title's phase count is not changed by this. The flag is taken per
    // upscaling, so only an upscaling whose own frame wrote the G-buffer counts
    if JITTER_SAID.load(Relaxed) || !JITTER_DRAWN.swap(false, Relaxed) {
        return;
    }
    let mut jitter = lock(&JITTER);
    if !jitter.see(up.camera.jitter) {
        return;
    }
    JITTER_SAID.store(true, Relaxed);
    tracing::info!("DLSS Ray Reconstruction: {}", jitter.line());
}

/// The jitter pairs of the upscalings seen in the world, by their bits, and
/// the range each axis took. Fixed in size: [`JITTER_PAIRS`] distinct pairs
/// are kept, any more are only counted as more.
struct Jitter {
    /// The distinct pairs seen, x's bits in the high half, y's in the low;
    /// the first `kept` are in use.
    pairs: [u64; JITTER_PAIRS],
    kept: usize,
    /// A pair was not among the kept ones once the array was full.
    more: bool,
    /// Upscalings seen, and those whose jitter was not a finite pair (left
    /// out of the pairs and the ranges).
    seen: u32,
    not_finite: u32,
    /// Per axis, the least and the greatest value.
    low: [f32; 2],
    high: [f32; 2],
}

impl Jitter {
    const fn new() -> Self {
        Jitter {
            pairs: [0; JITTER_PAIRS],
            kept: 0,
            more: false,
            seen: 0,
            not_finite: 0,
            low: [f32::INFINITY; 2],
            high: [f32::NEG_INFINITY; 2],
        }
    }

    /// Takes one upscaling's jitter; true once [`JITTER_UPSCALINGS`] have
    /// been seen (the line is due), and on every call after, which then
    /// takes nothing more.
    fn see(&mut self, jitter: [f32; 2]) -> bool {
        if self.seen >= JITTER_UPSCALINGS {
            return true;
        }
        self.seen += 1;
        if !jitter.iter().all(|v| v.is_finite()) {
            self.not_finite += 1;
            return self.seen >= JITTER_UPSCALINGS;
        }
        // minus zero and zero are the same offset: adding zero makes -0 into
        // +0, so a title that gives either is not taken for two phases
        let [x, y] = jitter.map(|v| v + 0.0);
        for (axis, v) in [x, y].into_iter().enumerate() {
            self.low[axis] = self.low[axis].min(v);
            self.high[axis] = self.high[axis].max(v);
        }
        // a pair already kept is not kept again; a new one goes in while
        // there is room, and after that is only noted as more
        let bits = u64::from(x.to_bits()) << 32 | u64::from(y.to_bits());
        if !self.pairs[..self.kept].contains(&bits) {
            if self.kept < JITTER_PAIRS {
                self.pairs[self.kept] = bits;
                self.kept += 1;
            } else {
                self.more = true;
            }
        }
        self.seen >= JITTER_UPSCALINGS
    }

    /// What was seen, for the log.
    fn line(&self) -> String {
        let distinct = if self.more { format!("more than {JITTER_PAIRS}") } else { self.kept.to_string() };
        // no finite pair at all leaves the ranges empty
        let range = |axis: usize| {
            if self.low[axis] <= self.high[axis] {
                format!("[{}, {}]", self.low[axis], self.high[axis])
            } else {
                "[none]".to_string()
            }
        };
        let not_finite =
            if self.not_finite > 0 { format!(", {} not a finite pair", self.not_finite) } else { String::new() };
        format!(
            "the title's jitter over {} upscalings in the world: {} distinct ({} at most counted), x in {}, y in {}{} (NVIDIA's guide asks for 32 phases or more; 1 distinct is no jitter, and DLSS then only smooths edges)",
            self.seen,
            distinct,
            JITTER_PAIRS,
            range(0),
            range(1),
            not_finite,
        )
    }
}

/// The G-buffer's four resources from the resources of a draw's render
/// target slots 0 to 4 by the title's slot numbers (0: no view recorded, or
/// a view of no resource): slot 4 must be the motion target and slots 0 to 3
/// four other resources.
fn gbuffer_slots(slots: [usize; 5], motion: usize) -> Option<[usize; 4]> {
    if motion == 0 || slots[MOTION_SLOT] != motion {
        return None;
    }
    let set = [slots[0], slots[1], slots[2], slots[3]];
    set.iter().all(|&t| t != 0 && t != motion).then_some(set)
}

/// Whether four described targets are a G-buffer as the target logs showed
/// it: the first an 8-bit colour format of any of typeless, unorm or sRGB
/// (27 to 29; how unorm and typeless ones are read is the albedo reading's),
/// the other three unorm (28), every one the motion target's size. `views`
/// are carried along, not judged.
fn accept(targets: [usize; 4], motion_size: [u32; 2], seen: [([u32; 2], i32); 4], views: [i32; 4]) -> Option<GBuffer> {
    let layout = (TYPELESS..=SRGB).contains(&seen[0].1) && seen[1..].iter().all(|s| s.1 == 28);
    let same = seen.iter().all(|s| s.0 == motion_size);
    (layout && same).then(|| GBuffer { targets, size: motion_size, formats: seen.map(|s| s.1), views })
}

/// A draw or dispatch is being recorded with `targets` bound (the host
/// resources that have a host copy, null views left out) and `handles` (the
/// title's render target view handles, in its slot order). Any recording
/// thread, from the draw path, which sees every draw; the compute path sees
/// a table only where it is walked. Draws whose slot 4 is the motion target
/// are counted, and the G-buffer they write is kept when it changes.
pub(crate) fn pass(compute: bool, targets: &[usize], handles: &[u64]) {
    if !on() || compute || targets.len() < 5 {
        return;
    }
    // a refuted reading does no G-buffer work, but the jitter gathering
    // still counts the world until its line is said; after that nothing here
    // is wanted, and the draw goes back at once
    let off = super::RR_OFF.load(Relaxed);
    if off && JITTER_SAID.load(Relaxed) {
        return;
    }
    let motion = MOTION_TARGET.load(Relaxed);
    if motion == 0 || !targets.contains(&motion) {
        return;
    }
    // the true slots: slots 0 to 4 as the title set them, each read from our
    // own record of its view (five reads of descriptor memory, no lock)
    let Some(first) = handles.get(..=MOTION_SLOT) else { return };
    let records: [Option<crate::descriptor::RtvRecord>; 5] = std::array::from_fn(|i| crate::descriptor::rtv_record(first[i]));
    let resources = records.map(|r| r.map_or(0, |r| r.resource as usize));
    let Some(set) = gbuffer_slots(resources, motion) else { return };
    // said once per upscaling: a load of a line every thread shares, and a
    // store only by the first draw after the upscaling cleared it
    if !GBUFFER_DRAWN.load(Relaxed) {
        GBUFFER_DRAWN.store(true, Relaxed);
    }
    // the jitter's own flag, written the same way and only until the jitter
    // line is said (after that nothing reads it)
    if !JITTER_SAID.load(Relaxed) && !JITTER_DRAWN.load(Relaxed) {
        JITTER_DRAWN.store(true, Relaxed);
    }
    // the reading refuted: Ray Reconstruction is off for the run, so the set
    // is neither described nor kept
    if off {
        return;
    }
    if LAST.with(|l| l.get() == set) {
        return;
    }
    // described outside any lock; a texture not made yet has no description
    // and is asked again at the next draw
    let Some((motion_size, _)) = super::targets::describe(motion) else { return };
    let mut seen = [([0u32; 2], 0i32); 4];
    for (to, &t) in seen.iter_mut().zip(&set) {
        let Some(d) = super::targets::describe(t) else { return };
        *to = d;
    }
    // the title's own view formats (what its shaders read the bytes as)
    let views: [i32; 4] = std::array::from_fn(|i| records[i].and_then(|r| r.desc()).map_or(0, |d| d.Format.0));
    // a set that was looked at and is not a G-buffer is not looked at again
    LAST.with(|l| l.set(set));
    let Some(g) = accept(set, motion_size, seen, views) else { return };
    // the references on the new set are taken before it is named; the old
    // set's are let go when `before` is dropped, after the lock (the guard is
    // a temporary of this statement)
    let held = Held::new(g.targets);
    let before = lock(&LATEST).replace((g.clone(), held));
    if before.as_ref().map(|(b, _)| b) != Some(&g) {
        tracing::info!(
            "DLSS Ray Reconstruction: the G-buffer is render target slots 0 to 3 of the draws whose slot 4 is the motion target {:#x}: [0] {:#x} f{} view f{}, [1] {:#x} f{} view f{}, [2] {:#x} f{} view f{}, [3] {:#x} f{} view f{} ({}x{}; f the texture's format, view the title's view's, 0 not described); what each holds is the reading line's",
            motion,
            g.targets[0],
            g.formats[0],
            g.views[0],
            g.targets[1],
            g.formats[1],
            g.views[1],
            g.targets[2],
            g.formats[2],
            g.views[2],
            g.targets[3],
            g.formats[3],
            g.views[3],
            g.size[0],
            g.size[1]
        );
    }
}

/// The device is up and Ray Reconstruction loaded: compiles the pass on a
/// worker, so neither the compile nor the pipeline is made on a thread the
/// title waits on.
pub(crate) fn prepare() {
    if !on() {
        return;
    }
    let r = match reading() {
        Ok(r) => *r,
        Err(e) => {
            tracing::warn!("DLSS Ray Reconstruction: {e}; Super Resolution does every upscaling");
            let _ = PASS.set(None);
            return;
        }
    };
    let name = |c: Channel| format!("{}.{}", c.target, ['r', 'g', 'b', 'a'][c.channel]);
    tracing::info!(
        "DLSS Ray Reconstruction: the G-buffer is read as: albedo target {} ({}), normals target {} ({}, passed on in the space they are stored in), roughness {}{} (linear), reflectance {} (VICTORY_RR_GBUFFER, VICTORY_RR_NORMALS, VICTORY_RR_ALBEDO, VICTORY_RR_GREY_F0; the defaults are what the title's shaders write and read, docs/dlss.md; the survey line confirms the normals layout in a run; roughness, albedo and reflectance are logged by it, not judged)",
        r.albedo,
        match r.encoding {
            Albedo::View => "as the title's view reads it",
            Albedo::Srgb => "srgb",
            Albedo::Linear => "linear",
        },
        r.normal,
        match r.normals {
            Normals::Oct24 => "oct24",
            Normals::Octahedral => "octahedral",
            Normals::Xyz => "xyz",
        },
        if r.gloss { "1 - " } else { "" },
        name(r.roughness),
        match r.fourth {
            Fourth::F0(t) => format!("F0 in target {t}, grey F0 for target 0 {}", model_list(r.grey_f0)),
            Fourth::Metalness(c) => format!("from metalness {}", name(c)),
            Fourth::Dielectric => "0.04 (no metalness)".to_string(),
        }
    );
    let spawned = std::thread::Builder::new().name("victory-guides".into()).spawn(move || {
        let built = build(&r);
        match &built {
            Ok(_) => {
                tracing::info!("DLSS Ray Reconstruction: the guide pass is built");
                // the survey that confirms the reading, compiled right
                // after, on this worker, before the guide pass is let run
                super::survey::prepare(&r);
            }
            Err(e) => tracing::warn!(error = %e, "DLSS Ray Reconstruction: the guide pass could not be built; Super Resolution does every upscaling"),
        }
        // (a second prepare finds it set and leaves it)
        let _ = PASS.set(built.ok());
    });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "DLSS Ray Reconstruction: no thread for the guide pass");
    }
}

fn build(r: &Reading) -> windows::core::Result<Pass> {
    pipeline(&source(r))
}

/// A compute pass from HLSL with its root signature inside (entry `main`).
/// A worker's call: it compiles and makes a pipeline.
pub(super) fn pipeline(source: &str) -> windows::core::Result<Pass> {
    let host = host().ok_or_else(windows::core::Error::empty)?;
    let code = crate::host::compile(source, s!("main"), s!("cs_5_1"))?;
    // SAFETY: the root signature is inside the shader; plain creations.
    unsafe {
        let root: ID3D12RootSignature = host.device.CreateRootSignature(0, &code)?;
        let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())),
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
            ..Default::default()
        };
        let pipeline = host.device.CreateComputePipelineState(&desc)?;
        Ok(Pass { root, pipeline })
    }
}

/// The quiet count after an upscaling that found (`drawn`) or did not find
/// a G-buffer draw since the one before: back to 0 after one, one more
/// without.
fn quiet_after(before: u32, drawn: bool) -> u32 {
    if drawn { 0 } else { before.saturating_add(1) }
}

/// The steps of [`make`] that need no list: a draw wrote the G-buffer in the
/// last [`QUIET_LIMIT`] upscalings (`quiet` is the count of those without,
/// this one included), one is known and is the render size, and the colour
/// is high dynamic range.
fn pick(quiet: u32, latest: Option<GBuffer>, render: [u32; 2], flags: u32) -> Result<GBuffer, &'static str> {
    if quiet >= QUIET_LIMIT {
        return Err(NO_DRAWS);
    }
    let set = latest.ok_or("no G-buffer found yet")?;
    if set.size != render {
        return Err(NOT_RENDER_SIZE);
    }
    if flags & plan::FFX_HIGH_DYNAMIC_RANGE == 0 {
        return Err("the colour is not high dynamic range; Ray Reconstruction takes only that");
    }
    Ok(set)
}

/// The textures at `size`, on a worker (a big allocation never happens on a
/// recording thread). Until they are there [`make`] answers that they are
/// being made.
fn make_textures(size: [u32; 2]) {
    if MAKING.compare_exchange(false, true, AcqRel, Relaxed).is_err() {
        return;
    }
    let spawned = std::thread::Builder::new().name("victory-guides-textures".into()).spawn(move || {
        match textures(size) {
            Ok(made) => {
                // (a new set starts in the state `textures` made it in)
                *lock(&TEXTURES) = Some(made);
                tracing::info!("DLSS Ray Reconstruction: the guide textures are made ({}x{})", size[0], size[1]);
            }
            Err(e) => {
                FAILED.store(u64::from(size[0]) << 32 | u64::from(size[1]), Relaxed);
                tracing::warn!(error = %e, "DLSS Ray Reconstruction: the guide textures could not be made; Super Resolution does every upscaling");
            }
        }
        MAKING.store(false, Release);
    });
    if spawned.is_err() {
        MAKING.store(false, Release);
    }
}

fn textures(size: [u32; 2]) -> windows::core::Result<Made> {
    let host = host().ok_or_else(windows::core::Error::empty)?;
    let make = |format| super::texture(&host.device, size, format, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, UNORDERED);
    let textures = [
        make(DXGI_FORMAT_R16G16B16A16_FLOAT)?,
        make(DXGI_FORMAT_R11G11B10_FLOAT)?,
        make(DXGI_FORMAT_R11G11B10_FLOAT)?,
    ];
    // SAFETY: plain creations; a heap of the kind compose.rs makes for its views.
    let (heap, step) = unsafe {
        let heap: ID3D12DescriptorHeap = host.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: SLOTS * FRAMES,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            NodeMask: 0,
        })?;
        (heap, host.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV))
    };
    Ok(Made { size, textures, heap, step, state: Arc::new(AtomicU32::new(UNORDERED)) })
}

/// A view the pass reads: `format` of `texture` at CPU handle `at`.
fn read_view(device: &ID3D12Device, texture: &ID3D12Resource, format: DXGI_FORMAT, at: usize) {
    let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: format,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() },
        },
    };
    // SAFETY: a slot of our heap that no list in flight reads (see FRAMES); a live texture.
    unsafe { device.CreateShaderResourceView(texture, Some(&desc), D3D12_CPU_DESCRIPTOR_HANDLE { ptr: at }) };
}

/// A view the pass writes: our texture, in its own format.
fn write_view(device: &ID3D12Device, texture: &ID3D12Resource, at: usize) {
    // SAFETY: a plain query.
    let format = unsafe { texture.GetDesc() }.Format;
    let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: format,
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV::default() },
    };
    // SAFETY: a slot of our heap that no list in flight reads (see FRAMES); a live texture.
    unsafe {
        device.CreateUnorderedAccessView(texture, None::<&ID3D12Resource>, Some(&desc), D3D12_CPU_DESCRIPTOR_HANDLE { ptr: at })
    };
}

/// The view format the pass reads the depth in: the depth plane of a
/// typeless combined format, or the 32-bit float of a typeless or colour one.
/// A fully typed depth format takes no shader view of another format, so
/// those are left to super resolution.
fn depth_view(format: i32) -> Option<DXGI_FORMAT> {
    match format {
        // R32G8X24_TYPELESS
        19 => Some(DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS),
        // R32_TYPELESS, R32_FLOAT
        39 | 41 => Some(DXGI_FORMAT_R32_FLOAT),
        _ => None,
    }
}

/// Records the conversion pass into `host`, the title's list, ahead of the
/// evaluation: the title's G-buffer and the depth DLSS is given in, our three
/// guide textures out; and a sample of the survey when one is due
/// (`super::survey`), which until it has confirmed the reading is all that is
/// recorded. Runs inside `list::external`, where the title's own list is
/// recorded (the title's thread, or where the list is translated with
/// `VICTORY_THIN=1`). Why there are no guides this time is the `Err` (the
/// caller logs each reason once and super resolution takes the upscaling).
/// The flag says whether anything of ours was bound in the list (our heap,
/// root signatures, pipelines), with guides or without: then the caller
/// must have the list's state replayed, whatever it does after.
pub(crate) fn make(host: &HostList, up: &Upscale, depth: &(ID3D12Resource, u32)) -> (Result<Guides, &'static str>, bool) {
    let mut bound = false;
    let made = record(host, up, depth, &mut bound);
    (made, bound)
}

/// [`make`]'s work; `bound` is set where the list first takes something of
/// ours.
fn record(host: &HostList, up: &Upscale, depth: &(ID3D12Resource, u32), bound: &mut bool) -> Result<Guides, &'static str> {
    if !on() {
        return Err("Ray Reconstruction is off");
    }
    let r = reading()?;
    let camera = up.camera.planes_in_order();
    // the pass reads the depth in a compute shader, so DLSS must have been
    // given it in a state that allows that (not the pixel-read one)
    if depth.1 & NON_PIXEL_READ == 0 {
        return Err("the depth is not readable by a compute shader");
    }
    // the draws since the last upscaling, and how many upscalings in a row
    // have found none (an upscaling translated before its frame's draws were
    // counted still takes the set last seen)
    let drawn = GBUFFER_DRAWN.swap(false, Relaxed);
    let before = QUIET.fetch_update(Relaxed, Relaxed, |q| Some(quiet_after(q, drawn))).unwrap_or_else(|q| q);
    // the set, with references of this recording's own on its resources,
    // taken in a statement of its own, so the guard goes at its end. The
    // references keep the title's objects alive while this recording reads
    // them, even if a draw names a new set and LATEST lets go of its own
    // meanwhile; they go when this returns. A set of another size than the
    // render's is refused here and left in LATEST: forgetting it would have
    // every draw thread describe it again, and log it again, each upscaling
    // (its addresses cannot be reused while LATEST holds it, so a remade set
    // is named by the draws under new ones)
    let (latest, _held) = lock(&LATEST).clone().unzip();
    let set = pick(quiet_after(before, drawn), latest, up.camera.render, up.camera.flags)?;
    let pass = PASS.get().and_then(Option::as_ref).ok_or("the guide pass is not built yet")?;
    let device = &crate::host::host().ok_or("no host device")?.device;
    // the textures, made off this thread when missing or of another size
    let made = lock(&TEXTURES).clone().filter(|m| m.size == set.size);
    let Some(made) = made else {
        if FAILED.load(Relaxed) == u64::from(set.size[0]) << 32 | u64::from(set.size[1]) {
            return Err("the guide textures could not be made");
        }
        make_textures(set.size);
        return Err("the guide textures are being made");
    };
    // the rays of the camera: the inverse of its projection gives, for a
    // pixel, the direction from the eye, and the projection's two depth terms
    // give the distance along the view axis; with both a pixel is put back
    // into view space, which the depth's surface (N.V) needs
    if !(camera.fov_y > 0.0 && camera.fov_y < std::f32::consts::PI) || !(camera.near > 0.0) {
        return Err("the camera has no usable field of view");
    }
    let aspect = camera.render[0] as f32 / camera.render[1].max(1) as f32;
    let projection = plan::projection(camera.near, camera.far, camera.fov_y, aspect, camera.depth_inverted());
    let inverse = plan::invert(&projection).ok_or("the camera's projection cannot be inverted")?;
    let rays = [inverse[0][0], inverse[1][1]];
    if !rays.iter().all(|r| r.is_finite() && *r > 0.0) {
        return Err("the camera's projection cannot be inverted");
    }
    // view depth = b / (z - a), z the depth's value (Streamline's layout, row vectors)
    let (depth_a, depth_b) = (projection[2][2], projection[3][2]);
    if !(depth_a.is_finite() && depth_b.is_finite() && depth_b != 0.0) {
        return Err("the camera's projection cannot be inverted");
    }
    // the survey's gate: until a sample has confirmed the reading no guides
    // are made, and nothing is recorded unless a sample is due
    let (draw, sample) = super::survey::gate();
    if !draw && !sample {
        return Err(super::survey::NOT_CONFIRMED);
    }
    // the title's targets as a compute shader reads them
    let mut reads: [Option<ID3D12Resource>; 4] = Default::default();
    for (to, &t) in reads.iter_mut().zip(&set.targets) {
        let t = t as This;
        if crate::external::prepare_input(host, t).is_none() {
            return Err("a G-buffer target cannot be read by a shader");
        }
        match crate::external::host_texture(host, t, SHADER_READ) {
            Some((texture, state)) if state == SHADER_READ => *to = Some(texture),
            _ => return Err("a G-buffer target cannot be read by a shader"),
        }
    }
    let [Some(a), Some(b), Some(c), Some(d)] = reads else {
        return Err("a G-buffer target cannot be read by a shader");
    };
    // SAFETY: a plain query.
    let depth_format = unsafe { depth.0.GetDesc() }.Format.0;
    let depth_format = depth_view(depth_format).ok_or("the depth has a format the guide pass cannot read")?;
    // the albedo target is read as the reading says; any other is read
    // through sRGB when it is that format (the shader then does not decode
    // it again), otherwise as unorm
    let (albedo_srgb, decode_srgb) = albedo_read(r.encoding, set.formats[r.albedo], set.views[r.albedo]);
    let srgb = |i: usize| if i == r.albedo { albedo_srgb } else { set.formats[i] == SRGB };
    let view = |i: usize| if srgb(i) { DXGI_FORMAT_R8G8B8A8_UNORM_SRGB } else { DXGI_FORMAT_R8G8B8A8_UNORM };
    let reads = [(&a, view(0)), (&b, view(1)), (&c, view(2)), (&d, view(3)), (&depth.0, depth_format)];
    // which of the four are read as sRGB, one bit each
    let srgb_views = (0..4).fold(0usize, |m, i| m | usize::from(srgb(i)) << i);
    // views in a slot of the ring: targets and depth (t0..t4), then ours
    // (u0..u2). They are the same every frame, so they are written only when
    // what they are of changes, into the next slot, and a list in flight is
    // never read from a slot being written
    let key = [
        a.as_raw() as usize,
        b.as_raw() as usize,
        c.as_raw() as usize,
        d.as_raw() as usize,
        depth.0.as_raw() as usize,
        made.heap.as_raw() as usize,
        srgb_views,
        depth_format.0 as usize,
    ];
    let (slot, written) = {
        let mut views = lock(&VIEWS);
        match views.as_ref() {
            Some(v) if v.key == key => (v.slot, false),
            old => {
                // another heap starts at its first slot
                let next = old.filter(|v| v.key[5] == key[5]).map_or(0, |v| (v.slot + 1) % FRAMES);
                let held = reads.iter().map(|(t, _)| (*t).clone()).collect();
                *views = Some(Views { key, slot: next, _held: held, _heap: made.heap.clone() });
                (next, true)
            }
        }
    };
    // SAFETY: a plain query of a live heap.
    let (cpu, gpu) = unsafe { (made.heap.GetCPUDescriptorHandleForHeapStart(), made.heap.GetGPUDescriptorHandleForHeapStart()) };
    let first = (slot * SLOTS) as usize * made.step as usize;
    let at = |i: usize| cpu.ptr + first + i * made.step as usize;
    if written {
        for (i, (texture, format)) in reads.into_iter().enumerate() {
            read_view(device, texture, format, at(i));
        }
        for (i, texture) in made.textures.iter().enumerate() {
            write_view(device, texture, at(5 + i));
        }
    }
    host.keep(&made.heap);
    for texture in &made.textures {
        host.keep(texture);
    }
    let words: [u32; 8] = [
        set.size[0],
        set.size[1],
        rays[0].to_bits(),
        rays[1].to_bits(),
        u32::from(camera.depth_inverted()),
        u32::from(decode_srgb),
        depth_a.to_bits(),
        depth_b.to_bits(),
    ];
    let states = |from: u32, to: u32| {
        made.textures.each_ref().map(|t| crate::host::transition(t, D3D12_RESOURCE_STATES(from as i32), D3D12_RESOURCE_STATES(to as i32)))
    };
    let uav_barrier = D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, ..Default::default() };
    let l = &host.list;
    let table = |i: usize| D3D12_GPU_DESCRIPTOR_HANDLE { ptr: gpu.ptr + (first + i * made.step as usize) as u64 };
    // from here the list holds our heap: the caller has its state replayed
    *bound = true;
    // SAFETY: an open list; the heap is held by it.
    unsafe { l.SetDescriptorHeaps(&[Some(made.heap.clone())]) };
    // a sample of the survey reads the same set (t0..t4), with the same
    // constants, before the guide pass writes anything
    if sample {
        super::survey::record(host, table(0), &words, set.size, [albedo_srgb, decode_srgb]);
    }
    if !draw {
        return Err(super::survey::NOT_CONFIRMED);
    }
    // ours go from what the last list left them in to writable, and after
    // the pass to readable by the evaluation (which is told 0x40)
    let was = made.state.swap(NON_PIXEL_READ, Relaxed);
    // the depth is in a compute-readable state (checked above), the targets
    // were moved to the shader-read state by the calls above
    // SAFETY: an open list; our heap and textures are held by it; the root signature declares the eight constants and two tables set here.
    unsafe {
        if was != UNORDERED {
            l.ResourceBarrier(&states(was, UNORDERED));
        }
        l.SetComputeRootSignature(&pass.root);
        l.SetPipelineState(&pass.pipeline);
        l.SetComputeRoot32BitConstants(0, words.len() as u32, words.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(1, table(0));
        l.SetComputeRootDescriptorTable(2, table(5));
        l.Dispatch(set.size[0].div_ceil(8), set.size[1].div_ceil(8), 1);
        l.ResourceBarrier(&[uav_barrier]);
        l.ResourceBarrier(&states(UNORDERED, NON_PIXEL_READ));
    }
    // With diagnostics, a frame whose targets are dumped saves these three
    // as well, as they are at its present: reached only when Ray
    // Reconstruction is given them, the state the dump has to show.
    #[cfg(all(windows, feature = "diagnostics"))]
    for (name, t) in [("normal-roughness", &made.textures[0]), ("albedo", &made.textures[1]), ("specular-albedo", &made.textures[2])] {
        crate::capture::note_own(name, t);
    }
    let [normal_roughness, albedo, specular_albedo] = made.textures.map(|t| (t, NON_PIXEL_READ));
    Ok(Guides { normal_roughness, albedo, specular_albedo })
}

/// The surface the depth describes, in view space, for passes that have the
/// depth but no normal they can turn into view space (this one's N.V; the
/// survey's check of the stored normals). Plain functions over a depth
/// texture given to them, so any pass can place this text in front of its
/// own.
///
/// A pixel q is put back into view space with the projection's two depth
/// terms a and b (view depth zv = b / (z - a), from `plan::projection`) and
/// the camera's rays (the inverse projection's x and y terms): the point is
/// (ndc.x * ray_x * zv, ndc.y * ray_y * zv, zv), left-handed, +z away from the
/// eye. The surface's normal is the cross product of the differences to the
/// nearer neighbour in depth on each axis, as `reflect_light` in ambient.rs
/// chooses them, so an edge does not bend it; a neighbour off the picture or
/// in the sky (the depth's far end) is not taken.
pub(crate) const VIEW_SURFACE: &str = r#"
// the view-space point of pixel q from the depth; false where the depth is
// at its far end (nothing is there) or gives no finite point
bool view_point(Texture2D<float> d, int2 q, float2 size, float2 rays, float a, float b, uint inverted, out float3 v) {
    float z = d.Load(int3(q, 0));
    float zv = b / (z - a);
    float2 ndc = float2((q.x + 0.5) / size.x * 2.0 - 1.0, 1.0 - (q.y + 0.5) / size.y * 2.0);
    v = float3(ndc * rays * zv, zv);
    bool far_end = inverted != 0 ? z <= 0.0 : z >= 1.0;
    return !far_end && zv > 0.0 && all(isfinite(v));
}
// the difference to the nearer neighbour in depth of the two on one axis
// (lo before c, hi after it), zero where neither is there
float3 nearer_step(float3 c, float3 lo, bool lo_in, float3 hi, bool hi_in) {
    if (lo_in && (!hi_in || abs(lo.z - c.z) < abs(hi.z - c.z))) return c - lo;
    return hi_in ? hi - c : float3(0, 0, 0);
}
// |N.V| of the surface at pixel p, its normal from the depth alone; 1 (the
// surface faces the eye) where an axis has no neighbour to tell it
float view_nov(Texture2D<float> d, int2 p, float2 size, float2 rays, float a, float b, uint inverted) {
    float3 c, l, r, u, w;
    if (!view_point(d, p, size, rays, a, b, inverted, c)) return 1.0;
    int2 last = int2(size) - 1;
    // the neighbours' coordinates are clamped, so no load leaves the picture;
    // one that was clamped onto the pixel itself is not taken
    bool li = view_point(d, int2(max(p.x - 1, 0), p.y), size, rays, a, b, inverted, l) && p.x > 0;
    bool ri = view_point(d, int2(min(p.x + 1, last.x), p.y), size, rays, a, b, inverted, r) && p.x < last.x;
    bool ui = view_point(d, int2(p.x, max(p.y - 1, 0)), size, rays, a, b, inverted, u) && p.y > 0;
    bool wi = view_point(d, int2(p.x, min(p.y + 1, last.y)), size, rays, a, b, inverted, w) && p.y < last.y;
    float3 dx = nearer_step(c, l, li, r, ri);
    float3 dy = nearer_step(c, u, ui, w, wi);
    float3 ng = cross(dy, dx);
    float len2 = dot(ng, ng);
    if (!(len2 > 1e-30) || !all(isfinite(ng))) return 1.0;
    return abs(dot(ng * rsqrt(len2), normalize(-c)));
}
"#;

/// One compute entry over 8x8 pixels, placed after the lines [`defines`]
/// writes for the reading and after [`VIEW_SURFACE`]. Root constants: width,
/// height, the camera's inverse projection's x and y terms, whether the depth
/// is inverted, whether the shader decodes the albedo's sRGB curve (it is not
/// read through an sRGB view and is encoded), and the projection's two depth
/// terms.
///
/// The helpers at the top are the only places that depend on the reading
/// (see [`reading`]). The normal is written as stored, in the title's space;
/// the sky gets NVIDIA's defaults (integration guide 3.4.1 to 3.4.4: albedo
/// 0.5, specular albedo, normal and roughness 0).
const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=8, b0), DescriptorTable(SRV(t0, numDescriptors=5)), DescriptorTable(UAV(u0, numDescriptors=3))"
cbuffer Set : register(b0) {
    uint width; uint height; float ray_x; float ray_y; uint inverted; uint decode_srgb; float depth_a; float depth_b;
};
Texture2D<float4> target0 : register(t0);
Texture2D<float4> target1 : register(t1);
Texture2D<float4> target2 : register(t2);
Texture2D<float4> target3 : register(t3);
Texture2D<float> depth : register(t4);
RWTexture2D<float4> normal_roughness : register(u0);
RWTexture2D<float4> albedo_out : register(u1);
RWTexture2D<float4> specular_out : register(u2);

// the reading of the title's normals target (see the note above the source)
float3 decode_normal(float4 t) {
#if defined(NORMALS_OCT24)
    // g, b, a make one 24-bit word, x the low 12 bits and y the high 12,
    // decoded as the title's lighting decodes them
    uint3 bytes = min(uint3(t.gba * 255.0 + 0.5), 255u);
    uint word = bytes.x | (bytes.y << 8) | (bytes.z << 16);
    float2 f = float2(word & 4095u, word >> 12) / 2047.5 - 1.0;
#elif defined(NORMALS_OCTAHEDRAL)
    float2 f = t.xy * 2.0 - 1.0;
#endif
#if defined(NORMALS_OCT24) || defined(NORMALS_OCTAHEDRAL)
    // the octahedron's lower half folded back
    float3 n = float3(f, 1.0 - abs(f.x) - abs(f.y));
    float w = saturate(-n.z);
    n.xy += (n.xy >= 0.0) ? -w : w;
#else
    float3 n = t.xyz * 2.0 - 1.0;
#endif
    return dot(n, n) > 1e-6 ? normalize(n) : float3(0, 0, 1);
}
float3 decode_albedo(float4 t) {
    if (decode_srgb == 0) return t.rgb;
    float3 lo = t.rgb / 12.92;
    float3 hi = pow(max((t.rgb + 0.055) / 1.055, 0.0), 2.4);
    return lerp(lo, hi, step(0.04045, t.rgb));
}

// the guide's approximation of the specular albedo (Ray Tracing Gems, ch. 32)
float3 EnvBRDFApprox2(float3 SpecularColor, float alpha, float NoV) {
    NoV = abs(NoV);
    float4 X; X.x = 1.0; X.y = NoV; X.z = NoV * NoV; X.w = NoV * X.z;
    float4 Y; Y.x = 1.0; Y.y = alpha; Y.z = alpha * alpha; Y.w = alpha * Y.z;
    float2x2 M1 = float2x2(0.99044, -1.28514, 1.29678, -0.755907);
    float3x3 M2 = float3x3(1.0, 2.92338, 59.4188, 20.3225, -27.0302, 222.592, 121.563, 626.13, 316.627);
    float2x2 M3 = float2x2(0.0365463, 3.32707, 9.0632, -9.04756);
    float3x3 M4 = float3x3(1.0, 3.59685, -1.36772, 9.04401, -16.3174, 9.22949, 5.56589, 19.7886, -20.2123);
    float bias = dot(mul(M1, X.xy), Y.xy) * rcp(dot(mul(M2, X.xyw), Y.xyw));
    float scale = dot(mul(M3, X.xy), Y.xy) * rcp(dot(mul(M4, X.xzw), Y.xyw));
    bias *= saturate(SpecularColor.g * 50.0);
    return mad(SpecularColor, max(0.0, scale), max(0.0, bias));
}

[RootSignature(RS)]
[numthreads(8, 8, 1)]
void main(uint3 at : SV_DispatchThreadID) {
    if (at.x >= width || at.y >= height) return;
    int3 p = int3(at.xy, 0);
    float z = depth.Load(p);
    // nothing is there at the far end of the depth: the sky, which NVIDIA's
    // guide gives a grey albedo and nothing else
    bool empty = inverted != 0 ? z <= 0.0 : z >= 1.0;
    float3 n = float3(0, 0, 0);
    float rough = 0.0;
    float3 base = float3(0.5, 0.5, 0.5);
    float3 spec = float3(0, 0, 0);
    if (!empty) {
        n = decode_normal(NORMAL_TARGET.Load(p));
        rough = saturate(ROUGHNESS(p));
        base = decode_albedo(ALBEDO_TARGET.Load(p));
#ifdef F0_TARGET
        // the title's reflectance, F0 = e * e * (2 - e * e) a channel; its
        // albedo is the diffuse part already
        float3 e2 = F0_TARGET.Load(p).rgb;
        // for the models the title's subsurface lighting takes red alone for
        // (green and blue hold other amounts there), red's in all three; the
        // model's number is in target 0 whichever target holds the albedo
        uint model = min(uint(target0.Load(p).a * 255.0 + 0.5), 255u) & 31u;
        if (((GREY_F0_MODELS >> model) & 1u) != 0u) e2 = e2.rrr;
        e2 *= e2;
        float3 f0 = e2 * (2.0 - e2);
#else
        // reflectance at normal incidence: 4% for dielectrics, the albedo for
        // metals; the guide asks for the diffuse part of the albedo, and a
        // metal has none
        float metal = saturate(METALNESS(p));
        float3 f0 = lerp(float3(0.04, 0.04, 0.04), base, metal);
        base *= 1.0 - metal;
#endif
        // N.V from the depth's surface, as the stored normal is not in view space
        float nov = view_nov(depth, p.xy, float2(width, height), float2(ray_x, ray_y), depth_a, depth_b, inverted);
        // the roughness is linear; the approximation takes its square
        spec = EnvBRDFApprox2(f0, rough * rough, nov);
    }
    normal_roughness[at.xy] = float4(n, rough);
    albedo_out[at.xy] = float4(base, 1);
    specular_out[at.xy] = float4(spec, 1);
}
"#;

/// Readings the shaders are compiled for in the tests (here and the
/// survey's): the default, the one before the shaders were read, each
/// normals layout and each kind of fourth part.
#[cfg(test)]
pub(super) fn test_readings() -> Vec<Reading> {
    let read = |n, g, a| parse_reading(n, g, a).expect("a reading the tests use");
    vec![
        read(None, None, None),
        read(Some("view-xyz"), Some("0,1,2.r,2.g"), Some("srgb")),
        read(Some("octahedral"), None, None),
        read(None, Some("0,1,gloss:1.r,2.g"), None),
        read(Some("xyz"), Some("0,1,gloss:1.r,none"), Some("linear")),
        read(Some("octahedral"), Some("3,0,gloss:1.a,none"), Some("linear")),
        // the title's reading with no grey-reflectance model, and with every one
        Reading { grey_f0: 0, ..read(None, None, None) },
        Reading { grey_f0: u32::MAX, ..read(None, None, None) },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    const MOTION_SIZE: [u32; 2] = [64, 36];

    fn seen(formats: [i32; 4], size: [u32; 2]) -> [([u32; 2], i32); 4] {
        formats.map(|f| (size, f))
    }

    #[test]
    fn a_set_needs_the_layout_and_the_size() {
        let set = [1, 2, 3, 4];
        let views = [SRGB, 28, 28, 28];
        let ok = accept(set, MOTION_SIZE, seen([27, 28, 28, 28], MOTION_SIZE), views);
        assert_eq!(ok, Some(GBuffer { targets: set, size: MOTION_SIZE, formats: [27, 28, 28, 28], views }));
        // the views are carried along as they are, undescribed ones too
        let none = accept(set, MOTION_SIZE, seen([29, 28, 28, 28], MOTION_SIZE), [0; 4]);
        assert_eq!(none.map(|g| g.views), Some([0; 4]));
        // the first may be 27 to 29 only, the others unorm only
        assert!(accept(set, MOTION_SIZE, seen([28, 28, 28, 28], MOTION_SIZE), views).is_some());
        assert!(accept(set, MOTION_SIZE, seen([30, 28, 28, 28], MOTION_SIZE), views).is_none());
        assert!(accept(set, MOTION_SIZE, seen([27, 28, 29, 28], MOTION_SIZE), views).is_none());
        // another size than the motion target's
        assert!(accept(set, MOTION_SIZE, seen([27, 28, 28, 28], [32, 18]), views).is_none());
        let mut one_off = seen([27, 28, 28, 28], MOTION_SIZE);
        one_off[3].0 = [64, 35];
        assert!(accept(set, MOTION_SIZE, one_off, views).is_none());
    }

    #[test]
    fn the_jitter_is_counted_by_its_distinct_pairs_and_said_at_256() {
        // the same pair every upscaling, as minus zero and zero: one phase
        let mut still = Jitter::new();
        for i in 0..JITTER_UPSCALINGS - 1 {
            let z = if i % 2 == 0 { -0.0 } else { 0.0 };
            assert!(!still.see([z, z]));
        }
        assert!(still.see([0.0, -0.0]));
        assert_eq!((still.kept, still.more, still.seen), (1, false, JITTER_UPSCALINGS));
        assert!(still.line().contains("over 256 upscalings in the world: 1 distinct (64 at most counted), x in [0, 0], y in [0, 0] ("));
        // once due it stays due and takes nothing more
        assert!(still.see([0.25, 0.25]));
        assert_eq!((still.kept, still.seen), (1, JITTER_UPSCALINGS));

        // eight phases repeated, with a pair that is not finite now and then
        let mut eight = Jitter::new();
        let mut due = false;
        for i in 0..JITTER_UPSCALINGS {
            let phase = (i % 8) as f32;
            let jitter = if i % 50 == 49 { [f32::NAN, 0.0] } else { [phase / 8.0 - 0.5, 0.5 - phase / 16.0] };
            due = eight.see(jitter);
        }
        assert!(due);
        assert_eq!((eight.kept, eight.more, eight.not_finite), (8, false, 5));
        assert_eq!((eight.low, eight.high), ([-0.5, 0.0625], [0.375, 0.5]));
        assert!(eight.line().contains("8 distinct (64 at most counted), x in [-0.5, 0.375], y in [0.0625, 0.5], 5 not a finite pair"));

        // every upscaling a new pair: 64 kept, the rest only said as more
        let mut many = Jitter::new();
        for i in 0..JITTER_UPSCALINGS {
            many.see([i as f32 / 256.0 - 0.5, 0.0]);
        }
        assert_eq!((many.kept, many.more), (JITTER_PAIRS, true));
        assert!(many.line().contains("more than 64 distinct (64 at most counted)"));

        // nothing finite at all: no range
        let mut broken = Jitter::new();
        for _ in 0..JITTER_UPSCALINGS {
            broken.see([f32::INFINITY, 0.0]);
        }
        assert!(broken.line().contains("0 distinct (64 at most counted), x in [none], y in [none], 256 not a finite pair"));
    }

    #[test]
    fn the_set_is_slots_0_to_3_when_slot_4_is_the_motion_target() {
        assert_eq!(gbuffer_slots([10, 11, 12, 13, 99], 99), Some([10, 11, 12, 13]));
        // the imposters' layout: motion at slot 2
        assert_eq!(gbuffer_slots([10, 11, 99, 0, 0], 99), None);
        // a slot without a view does not let the next target move up
        assert_eq!(gbuffer_slots([10, 0, 11, 12, 99], 99), None);
        // the motion target among slots 0 to 3, or none known yet
        assert_eq!(gbuffer_slots([99, 11, 12, 13, 99], 99), None);
        assert_eq!(gbuffer_slots([10, 11, 12, 13, 0], 0), None);
    }

    #[test]
    fn the_same_set_again_takes_no_description() {
        // the thread's memory of the last set is what the draw path checks
        // before it describes anything
        let set = [1usize, 2, 3, 4];
        assert!(!LAST.with(|l| l.get() == set));
        LAST.with(|l| l.set(set));
        assert!(LAST.with(|l| l.get() == set));
        assert!(!LAST.with(|l| l.get() == [1, 2, 3, 5]));
    }

    #[test]
    fn without_a_set_there_is_a_reason() {
        let hdr = plan::FFX_HIGH_DYNAMIC_RANGE;
        let set = GBuffer { targets: [1, 2, 3, 4], size: MOTION_SIZE, formats: [27, 28, 28, 28], views: [SRGB, 28, 28, 28] };
        assert_eq!(pick(QUIET_LIMIT, Some(set.clone()), MOTION_SIZE, hdr), Err(NO_DRAWS));
        assert_eq!(pick(0, None, MOTION_SIZE, hdr), Err("no G-buffer found yet"));
        assert_eq!(pick(0, Some(set.clone()), [128, 72], hdr), Err(NOT_RENDER_SIZE));
        assert_eq!(
            pick(0, Some(set.clone()), MOTION_SIZE, 0),
            Err("the colour is not high dynamic range; Ray Reconstruction takes only that")
        );
        assert_eq!(pick(0, Some(set.clone()), MOTION_SIZE, hdr), Ok(set.clone()));
        // a few upscalings without a draw still take the set last seen
        assert_eq!(pick(QUIET_LIMIT - 1, Some(set.clone()), MOTION_SIZE, hdr), Ok(set));
        assert!(NO_DRAWS.contains(&QUIET_LIMIT.to_string()));
    }

    #[test]
    fn the_quiet_count_counts_upscalings_without_a_draw() {
        let mut q = 0;
        for want in 1..=QUIET_LIMIT {
            q = quiet_after(q, false);
            assert_eq!(q, want);
        }
        // one draw starts it again
        assert_eq!(quiet_after(q, true), 0);
        assert_eq!(quiet_after(u32::MAX, false), u32::MAX);
    }

    fn view_gloss_none_linear() -> Reading {
        Reading {
            normals: Normals::Octahedral,
            albedo: 3,
            normal: 0,
            roughness: Channel { target: 1, channel: 3 },
            gloss: true,
            fourth: Fourth::Dielectric,
            encoding: Albedo::Linear,
            // the default; unused without a reflectance target
            grey_f0: DEFAULT_GREY_F0,
        }
    }

    /// The reading before the title's shaders were read.
    fn old_default() -> Reading {
        parse_reading(Some("view-xyz"), Some("0,1,2.r,2.g"), Some("srgb")).unwrap()
    }

    #[test]
    fn the_reading_defaults() {
        let r = parse_reading(None, None, None).unwrap();
        assert_eq!(
            r,
            Reading {
                normals: Normals::Oct24,
                albedo: 0,
                normal: 1,
                roughness: Channel { target: 1, channel: 0 },
                gloss: true,
                fourth: Fourth::F0(2),
                encoding: Albedo::View,
                grey_f0: 1 << 21 | 1 << 22,
            }
        );
        // empty values are the defaults too, and so are the names spelled out
        assert_eq!(parse_reading(Some(" "), Some(""), Some("")), Ok(r));
        assert_eq!(parse_reading(Some("OCT24"), Some(DEFAULT_GBUFFER), Some("view")), Ok(r));
    }

    #[test]
    fn the_old_reading_still_parses() {
        assert_eq!(
            old_default(),
            Reading {
                normals: Normals::Xyz,
                albedo: 0,
                normal: 1,
                roughness: Channel { target: 2, channel: 0 },
                gloss: false,
                fourth: Fourth::Metalness(Channel { target: 2, channel: 1 }),
                encoding: Albedo::Srgb,
                grey_f0: DEFAULT_GREY_F0,
            }
        );
        // world-xyz is no longer refused: it is the same reading of the bytes
        assert_eq!(parse_reading(Some("world-xyz"), None, None).unwrap().normals, Normals::Xyz);
        assert_eq!(parse_reading(Some("xyz"), None, None).unwrap().normals, Normals::Xyz);
    }

    #[test]
    fn the_reading_values() {
        assert_eq!(parse_reading(Some(" Octahedral "), None, None).unwrap().normals, Normals::Octahedral);
        assert_eq!(parse_reading(Some("octahedral"), Some("3,0,gloss:1.a,none"), Some("LINEAR")), Ok(view_gloss_none_linear()));
        assert_eq!(parse_reading(None, Some("0,1,1.r,f0:3"), None).unwrap().fourth, Fourth::F0(3));
        assert!(parse_reading(Some("view"), None, None).is_err());
        assert!(parse_reading(None, Some("4,1,2.r,2.g"), None).is_err());
        assert!(parse_reading(None, Some("0,1,2.x,2.g"), None).is_err());
        assert!(parse_reading(None, Some("0,1,2.r"), None).is_err());
        assert!(parse_reading(None, Some("0,1,gloss:1.r,f0:4"), None).is_err());
        assert!(parse_reading(None, Some("0,1,gloss:1.r,f0:x"), None).is_err());
        assert!(parse_reading(None, None, Some("gamma")).is_err());
    }

    #[test]
    fn the_grey_f0_models() {
        // unset or empty: 21 and 22, the two the title's subsurface lighting
        // takes red alone for
        assert_eq!(parse_grey_f0(None), Ok(1 << 21 | 1 << 22));
        assert_eq!(parse_grey_f0(Some("  ")), Ok(DEFAULT_GREY_F0));
        assert_eq!(parse_grey_f0(Some("None")), Ok(0));
        assert_eq!(parse_grey_f0(Some(" 0, 31 ,5")), Ok(1 | 1 << 31 | 1 << 5));
        assert_eq!(parse_grey_f0(Some("21,21")), Ok(1 << 21));
        // out of range, not a number, an empty part: named in the error
        assert_eq!(parse_grey_f0(Some("32")), Err("VICTORY_RR_GREY_F0=32".to_string()));
        assert!(parse_grey_f0(Some("21,x")).is_err());
        assert!(parse_grey_f0(Some("21,,22")).is_err());
        assert!(parse_grey_f0(Some("-1")).is_err());
        assert!(parse_grey_f0(Some("all")).is_err());
        // as the reading line writes the mask
        assert_eq!(model_list(DEFAULT_GREY_F0), "models 21, 22");
        assert_eq!(model_list(0), "none");
        assert_eq!(model_list(1 | 1 << 31), "models 0, 31");
        // the mask follows the reading into the defines
        let none = Reading { grey_f0: 0, ..parse_reading(None, None, None).unwrap() };
        assert!(defines(&none).contains("#define GREY_F0_MODELS 0x00000000u\n"));
    }

    #[test]
    fn the_defines_follow_the_reading() {
        let d = defines(&parse_reading(None, None, None).unwrap());
        assert!(d.contains("#define ALBEDO_TARGET target0\n"));
        assert!(d.contains("#define NORMAL_TARGET target1\n"));
        assert!(d.contains("#define ROUGHNESS(p) (1.0 - target1.Load(p).r)\n"));
        assert!(d.contains("#define F0_TARGET target2\n"));
        assert!(d.contains("#define GREY_F0_MODELS 0x00600000u\n"));
        assert!(d.contains("#define NORMALS_OCT24 1\n"));
        assert!(!d.contains("METALNESS"));
        let d = defines(&old_default());
        assert!(d.contains("#define ROUGHNESS(p) target2.Load(p).r\n"));
        assert!(d.contains("#define METALNESS(p) target2.Load(p).g\n"));
        assert!(!d.contains("NORMALS_") && !d.contains("F0_TARGET") && !d.contains("GREY_F0_MODELS"));
        let d = defines(&view_gloss_none_linear());
        assert!(d.contains("#define ROUGHNESS(p) (1.0 - target1.Load(p).a)\n"));
        assert!(d.contains("#define METALNESS(p) 0.0\n"));
        assert!(d.contains("#define NORMALS_OCTAHEDRAL 1\n"));
    }

    #[test]
    fn the_albedo_is_read_as_the_titles_view_reads_it() {
        // a typeless texture the title views as sRGB: our view is sRGB too
        assert_eq!(albedo_read(Albedo::View, TYPELESS, SRGB), (true, false));
        assert_eq!(albedo_read(Albedo::View, SRGB, 0), (true, false));
        // a unorm texture under an sRGB view cannot take ours: the shader decodes
        assert_eq!(albedo_read(Albedo::View, 28, SRGB), (false, true));
        // no sRGB anywhere: as stored
        assert_eq!(albedo_read(Albedo::View, TYPELESS, 28), (false, false));
        assert_eq!(albedo_read(Albedo::View, TYPELESS, 0), (false, false));
        // the forced readings, as before
        assert_eq!(albedo_read(Albedo::Srgb, TYPELESS, 0), (false, true));
        assert_eq!(albedo_read(Albedo::Srgb, SRGB, 0), (true, false));
        assert_eq!(albedo_read(Albedo::Linear, TYPELESS, SRGB), (false, false));
        assert_eq!(albedo_read(Albedo::Linear, SRGB, 0), (true, false));
    }

    /// The title's packing of a unit normal into target 1's g, b, a, as its
    /// shaders do it: the octahedral pair, folded where z is below zero, each
    /// component trunc(2047.5 v + 2047.5), x the low 12 bits of the word.
    fn encode_oct24(n: [f32; 3]) -> [u8; 3] {
        let sum = n[0].abs() + n[1].abs() + n[2].abs();
        let (mut x, mut y, z) = (n[0] / sum, n[1] / sum, n[2] / sum);
        if z < 0.0 {
            let t = (-z).clamp(0.0, 1.0);
            x += if x >= 0.0 { t } else { -t };
            y += if y >= 0.0 { t } else { -t };
        }
        let q = |v: f32| (2047.5 * v + 2047.5) as u32;
        let word = q(x) | q(y) << 12;
        [word as u8, (word >> 8) as u8, (word >> 16) as u8]
    }

    /// The pass's `decode_normal` for `NORMALS_OCT24`, step by step, from the
    /// bytes as a unorm view gives them.
    fn decode_oct24(bytes: [u8; 3]) -> [f32; 3] {
        let b = bytes.map(|v| ((f32::from(v) / 255.0) * 255.0 + 0.5) as u32).map(|v| v.min(255));
        let word = b[0] | b[1] << 8 | b[2] << 16;
        let (fx, fy) = ((word & 4095) as f32 / 2047.5 - 1.0, (word >> 12) as f32 / 2047.5 - 1.0);
        let mut n = [fx, fy, 1.0 - fx.abs() - fy.abs()];
        let w = (-n[2]).clamp(0.0, 1.0);
        n[0] += if n[0] >= 0.0 { -w } else { w };
        n[1] += if n[1] >= 0.0 { -w } else { w };
        let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
        n.map(|c| c / len)
    }

    #[test]
    fn the_titles_normals_come_back_as_they_went_in() {
        // directions all over the sphere, both halves and the poles
        let mut all = vec![[0.0, 0.0, 1.0], [0.0, 0.0, -1.0], [1.0, 0.0, 0.0], [0.0, -1.0, 0.0]];
        for i in 0..24 {
            for j in 1..12 {
                let (phi, theta) = (i as f32 * std::f32::consts::TAU / 24.0, j as f32 * std::f32::consts::PI / 12.0);
                all.push([theta.sin() * phi.cos(), theta.sin() * phi.sin(), theta.cos()]);
            }
        }
        for n in all {
            let back = decode_oct24(encode_oct24(n));
            let dot = n[0] * back[0] + n[1] * back[1] + n[2] * back[2];
            // 12 bits a component: well under a tenth of a degree
            assert!(dot > 0.99999, "{n:?} came back as {back:?}");
        }
        // the word's layout: x in the low 12 bits, y above it
        assert_eq!(encode_oct24([0.0, 0.0, 1.0]), [0xff, 0xf7, 0x7f]);
    }

    #[test]
    fn the_titles_reflectance_decodes_to_four_percent() {
        // the pass's F0 = e * e * (2 - e * e) for a byte of target 2
        let f0 = |byte: u8| {
            let e2 = (f32::from(byte) / 255.0).powi(2);
            e2 * (2.0 - e2)
        };
        assert!((f0(36) - 0.04).abs() < 0.001, "{}", f0(36));
        assert_eq!(f0(0), 0.0);
        assert_eq!(f0(255), 1.0);
    }

    #[test]
    fn the_pass_compiles() {
        // the shader compiler needs no device
        assert!(test_readings().contains(&old_default()) && test_readings().contains(&view_gloss_none_linear()));
        for r in test_readings() {
            let code = crate::host::compile(&source(&r), s!("main"), s!("cs_5_1"));
            assert!(code.is_ok_and(|c| !c.is_empty()), "{r:?}");
        }
    }

    #[test]
    fn the_depth_views() {
        assert_eq!(depth_view(19), Some(DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS));
        assert_eq!(depth_view(39), Some(DXGI_FORMAT_R32_FLOAT));
        assert_eq!(depth_view(20), None);
        assert_eq!(depth_view(40), None);
        assert_eq!(depth_view(13), None);
    }
}
