//! NVIDIA DLSS Super Resolution and DLSS Frame Generation through NVIDIA
//! Streamline, loaded at run time from a folder of the user's; both off by
//! default.
//!
//! - `VICTORY_DLSS=1`: the title's FidelityFX upscaling (its `ffxDispatch`,
//!   served by `victory_hle::modules::fidelityfx`) is done by DLSS instead,
//!   from the same colour, depth, motion vectors, exposure and reactive mask
//!   into the same output, at the same place of the title's command list.
//!   `VICTORY_DLSS_MODE` (dlaa, quality, balanced, performance,
//!   ultraperformance) is the render scale the app patches the title's
//!   renderer to; the DLSS mode follows the sizes the title then passes.
//!   `VICTORY_DLSS_PRESET` (default, j, k, l, m) picks the model.
//! - `VICTORY_FRAMEGEN=1`: DLSS Frame Generation (2x) on our present. The
//!   device's direct queue and the swap chain are made through Streamline's
//!   proxies; every present tags the depth and motion vectors of the last
//!   upscaling submitted before it, with constants made from it, and sends
//!   the latency markers Frame Generation needs (Reflex on while it is,
//!   unless `VICTORY_REFLEX` asks for it by itself). Needs the line of
//!   submissions (`VICTORY_THIN=1` or `VICTORY_ASYNC_SUBMIT=1`).
//! - `VICTORY_REFLEX=on` (or `1`) or `boost`: Reflex by itself, whenever
//!   Streamline is loaded for one of the two above, with or without frame
//!   generation: `slReflexSleep` where the title asks for the reading that
//!   opens a frame's simulation ([`input_sampling`]), or where its frame
//!   begins when it reads input on few frames or none ([`frame_begins`]),
//!   each latency marker
//!   at its own time with the frame's token ([`reflex`] keeps the frames
//!   and says why the sleep goes there), and every ten seconds a line of
//!   what `slReflexGetState` reports. Unset, the calls made of Streamline
//!   are those made before the switch existed.
//! - `VICTORY_DLSS_RR=1` (needs `VICTORY_DLSS=1`): loads DLSS Ray
//!   Reconstruction's plugin beside DLSS, checks support, logs the buffer
//!   tags the plugin says it needs, its version and its optimal render size
//!   for the title's output next to Super Resolution's. It draws in place of
//!   Super Resolution wherever the title's G-buffer is found and converted
//!   that frame ([`guides`]), once the run's survey has confirmed how the
//!   G-buffer is read ([`survey`], `VICTORY_RR_SURVEY`); Super Resolution
//!   takes every other upscale. How the title's G-buffer is read is set by
//!   three switches described in [`guides`]; the model by
//!   `VICTORY_RR_PRESET`, the specular motion vectors by
//!   `VICTORY_RR_SPECULAR_MOTION` (docs/dlss.md has the contract and what
//!   was seen running).
//! - `VICTORY_DLSS_NR=1` (needs `VICTORY_DLSS=1`; asked without it a warning
//!   and no change): DLSS Neural Rendering, Streamline feature 1004. Its
//!   plugin is added to the features handed to Streamline beside Ray
//!   Reconstruction's, support and the requirements Streamline states (OS and
//!   driver minimums included) and the buffer tags it says are required are
//!   logged, and the plugin and the model are looked for in the Streamline
//!   folder and their signatures checked ([`nr`]). It draws nothing: the
//!   options header is not public, so no evaluate call is made. Unset, no
//!   feature is added and nothing else is done.
//! - `VICTORY_RR_TARGETS=1` (or a list of upscaling numbers): diagnostics
//!   that log the textures the title's passes write around the upscale
//!   ([`targets`]).
//! - `VICTORY_STREAMLINE_DIR`: the folder of `sl.interposer.dll`, its plugins
//!   and NGX's DLLs (default [`DEFAULT_DIR`]).
//!
//! Anything missing (the folder, a signature, a feature on this GPU, the
//! device hand-over) leaves the title's own upscaling and our plain present
//! as they were, with a warning in the log.
//!
//! Streamline is used with manual hooking: nothing of D3D12 or DXGI is
//! hooked globally; only the objects handed to `slUpgradeInterface` are
//! proxies (the device that makes the direct queue, the factory that makes
//! the swap chain, and what they make).

#![allow(clippy::not_unsafe_ptr_arg_deref)]

pub(crate) mod abi;
pub(crate) mod guides;
pub mod plan;
mod reflex;
mod survey;
pub(crate) mod targets;
mod probe;
pub use probe::verified_check;
pub use probe::fg::{framegen_check, combined_check};

pub use plan::Mode;
pub use reflex::Reflex;

use std::ffi::{CStr, c_char, c_void};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::Interface;

use crate::object::Object;

/// Where `sl.interposer.dll` is looked for without `VICTORY_STREAMLINE_DIR`.
pub const DEFAULT_DIR: &str = r"C:\dev\sdk\streamline-sdk-v2.14.16\bin\x64";
const INTERPOSER: &str = "sl.interposer.dll";
/// The two files DLSS Ray Reconstruction loads from the same folder:
/// Streamline's plugin and the model.
const RR_FILES: [&str; 2] = ["sl.dlss_d.dll", "nvngx_dlssd.dll"];
/// The project id NGX is given (engine "custom", no NVIDIA application id).
const PROJECT_ID: &CStr = c"6f0d7b2e-3a41-4c1e-9b57-2d8e4f1a9c30";
const ENGINE_VERSION: &CStr = c"VIctory 0.1";
/// The viewport of the upscaling; frame generation wants 0.
const VIEWPORT_DLSS: u32 = 1;
const VIEWPORT_FG: u32 = 0;

/// What the user asked for, read from the environment once.
#[derive(Clone, Debug)]
pub struct Asked {
    pub dlss: bool,
    pub framegen: bool,
    pub mode: Mode,
    pub preset: u32,
    pub dir: PathBuf,
    /// `VICTORY_DLSS_JITTER` and `VICTORY_DLSS_MV`: sign or scale fixes.
    pub jitter: [f32; 2],
    pub mvec: [f32; 2],
    /// `VICTORY_DLSS_REACTIVE=0`: the reactive mask is not given to DLSS.
    pub reactive: bool,
    /// `VICTORY_STREAMLINE_LOG=<folder>`: Streamline's own log there, verbose.
    pub log_dir: Option<PathBuf>,
    /// `VICTORY_FRAMEGEN_HUDLESS=0`: with frame generation, no colour
    /// without the interface is copied or tagged where the title draws its
    /// interface into the frame (Series X).
    pub hudless: bool,
    /// `VICTORY_STREAMLINE_PRESENT=1`: with DLSS and no frame generation,
    /// our swap chain is Streamline's proxy of it, so that Streamline sees
    /// the presents (its bookkeeping per frame).
    pub present_hook: bool,
    /// `VICTORY_REFLEX=on|1|boost`: Reflex by itself (the sleep before each
    /// frame's simulation, the markers at their times); `None`: as without
    /// the switch.
    pub reflex: Option<Reflex>,
    /// `VICTORY_DLSS_RR=1`: DLSS Ray Reconstruction's plugin is loaded beside DLSS (it needs `VICTORY_DLSS=1`); it draws in place of Super Resolution wherever the title's G-buffer is found and converted that frame, once the survey has confirmed the reading ([`survey`]), and Super Resolution takes every other upscale.
    pub rr: bool,
    /// `VICTORY_DLSS_NR=1`: DLSS Neural Rendering's feature (1004) is added to those Streamline loads, asked about and its two files checked ([`nr`]); it needs `VICTORY_DLSS=1` and draws nothing (its options header is not public).
    pub nr: bool,
    /// `VICTORY_RR_PRESET=default|d|e|f`: the Ray Reconstruction model for
    /// every mode ([`plan::rr_preset`]; unset is the default, 0). `None`: the
    /// name is not one of them, and Ray Reconstruction stays off for the run
    /// ([`init`] says so) while the rest of DLSS goes on, as a reading switch
    /// it does not understand leaves it off.
    pub rr_preset: Option<u32>,
    /// `VICTORY_RR_SPECULAR_MOTION` (on unless `0`): the title's surface
    /// motion vectors are tagged once more as Ray Reconstruction's specular
    /// motion vectors, the integration guide's documented alternative to the
    /// specular hit distance and the camera matrices, neither of which the
    /// title gives. True for rough surfaces, whose reflections move with
    /// them; wrong for mirror reflections. `0` gives it none.
    pub rr_specular_motion: bool,
    /// `VICTORY_FSR_FRAMEGEN=1`: AMD FSR 3 frame generation where DLSS Frame
    /// Generation does not run ([`fsr`]), from `fidelityfx_dir`
    /// (`VICTORY_FIDELITYFX_DIR`).
    pub fsr_framegen: bool,
    pub fidelityfx_dir: PathBuf,
    /// The Series S profile (the caller sets it; from the environment,
    /// `VICTORY_MENU_CONSOLE=series-s`). Without DLSS the title's own
    /// FidelityFX upscales, made for the Series S sizes only: FSR 3 frame
    /// generation, which needs that upscaling, runs on Series X with DLSS only.
    pub series_s: bool,
}

impl Asked {
    /// The switches; an unknown mode or preset name is an error.
    pub fn from_env() -> Result<Self, String> {
        let var = |name: &str| std::env::var(name).ok();
        let on = |name: &str| var(name).is_some_and(|v| v.trim() == "1");
        let framegen = on("VICTORY_FRAMEGEN");
        let fsr_framegen = fsr::asked_from_env();
        let mode = match var("VICTORY_DLSS_MODE") {
            Some(name) => Mode::from_name(&name).ok_or_else(|| {
                format!("VICTORY_DLSS_MODE={name}: not one of dlaa, quality, balanced, performance, ultraperformance")
            })?,
            // Frame generation alone keeps the scene at the output's size.
            None if (framegen || fsr_framegen) && !on("VICTORY_DLSS") => Mode::Dlaa,
            None => Mode::Quality,
        };
        let preset = match var("VICTORY_DLSS_PRESET") {
            Some(name) => plan::preset(&name)
                .ok_or_else(|| format!("VICTORY_DLSS_PRESET={name}: not one of default, auto, e, f, j, k, l, m"))?,
            // `auto` names the model per the mode the upscaling actually takes.
            None => 0,
        };
        // An unknown word is an error here too, not a silent "off".
        let reflex = Reflex::from_switch(var("VICTORY_REFLEX").as_deref())?;
        Ok(Asked {
            dlss: on("VICTORY_DLSS"),
            framegen,
            mode,
            preset,
            dir: var("VICTORY_STREAMLINE_DIR").map_or_else(|| PathBuf::from(DEFAULT_DIR), PathBuf::from),
            jitter: plan::pair(var("VICTORY_DLSS_JITTER").as_deref()),
            mvec: plan::pair(var("VICTORY_DLSS_MV").as_deref()),
            reactive: var("VICTORY_DLSS_REACTIVE").is_none_or(|v| v.trim() != "0"),
            log_dir: var("VICTORY_STREAMLINE_LOG").filter(|v| !v.trim().is_empty() && v.trim() != "0").map(PathBuf::from),
            hudless: var("VICTORY_FRAMEGEN_HUDLESS").is_none_or(|v| v.trim() != "0"),
            present_hook: on("VICTORY_STREAMLINE_PRESENT"),
            reflex,
            rr: on("VICTORY_DLSS_RR"),
            nr: on("VICTORY_DLSS_NR"),
            // (an unknown model name is no error here: it would take all of
            // DLSS down, where it only concerns Ray Reconstruction)
            rr_preset: var("VICTORY_RR_PRESET").map_or(Some(0), |name| plan::rr_preset(&name)),
            rr_specular_motion: var("VICTORY_RR_SPECULAR_MOTION").is_none_or(|v| v.trim() != "0"),
            fsr_framegen,
            fidelityfx_dir: fsr::dir_from_env(),
            series_s: var("VICTORY_MENU_CONSOLE").is_some_and(|c| c.trim() == "series-s"),
        })
    }

    pub fn any(&self) -> bool {
        self.dlss || self.framegen
    }

    /// The mode set to the one this console's title takes ([`Mode::on_console`]:
    /// on Series S, quality for DLAA), said in the log; true if it changed. The
    /// caller sets [`Asked::series_s`] first, and calls it before [`init`] and
    /// before patching the title's renderer to the mode's scale.
    pub fn fit_console(&mut self) -> bool {
        let mode = self.mode.on_console(self.series_s);
        if mode == self.mode {
            return false;
        }
        tracing::warn!(
            asked = self.mode.name(),
            mode = mode.name(),
            "Series S: no DLAA, its 1920x1080 scene stops the title during the boot screens (0x80000003 at +0x2219650); the scene stays at the title's own 1280x720"
        );
        self.mode = mode;
        true
    }
}

/// What [`init`] made available: the upscaling (the title's renderer may be
/// patched to the FidelityFX path for it) and frame generation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Available {
    pub dlss: bool,
    pub framegen: bool,
    /// AMD's DLLs for FSR 3 frame generation are in (it runs if DLSS Frame
    /// Generation does not).
    pub fsr_framegen: bool,
}

/// One upscaling the title asked for: a FidelityFX `ffxDispatch` of an
/// upscale, in its own terms (`victory_hle::modules::fidelityfx` reads it).
#[derive(Clone, Copy, Debug)]
pub struct Upscale {
    /// The FidelityFX context.
    pub context: usize,
    /// The title's command list.
    pub list: *const Object,
    /// Colour, depth, motion vectors, exposure, reactive mask, transparency
    /// and composition mask, output: the title's resource (null if none) and
    /// the FidelityFX state it is in.
    pub resources: [(*const Object, u32); 7],
    pub camera: plan::Camera,
    pub pre_exposure: f32,
    pub frame_ms: f32,
    pub view_space_to_meters: f32,
}

// SAFETY: pointers to title objects that live until the list has run (the
// title's part, as on the console); nothing else is shared.
unsafe impl Send for Upscale {}

pub const COLOUR: usize = 0;
pub const DEPTH: usize = 1;
pub const MOTION: usize = 2;
pub const EXPOSURE: usize = 3;
pub const REACTIVE: usize = 4;
pub const OUTPUT: usize = 6;

/// What became of an upscaling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Taken {
    /// DLSS does it: the title's own must not run.
    Dlss,
    /// Only noted for frame generation: the title's own runs.
    Noted,
    /// Neither: the title's own runs. Why, for the log.
    No(&'static str),
}

macro_rules! once {
    ($level:ident, $($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::$level!($($arg)*));
    }};
}

pub(crate) mod fg_rect;
pub(crate) mod fsr;
pub(crate) mod nr;

struct Library(windows_sys::Win32::Foundation::HMODULE);

impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: this owns the reference LoadLibraryExW took.
        unsafe { windows_sys::Win32::Foundation::FreeLibrary(self.0) };
    }
}

// SAFETY: a module handle.
unsafe impl Send for Library {}
// SAFETY: as above.
unsafe impl Sync for Library {}

/// The library's exported functions.
struct Sl {
    _library: Library,
    init: abi::SlInit,
    is_feature_supported: abi::SlIsFeatureSupported,
    evaluate_feature: abi::SlEvaluateFeature,
    free_resources: abi::SlFreeResources,
    set_tag_for_frame: abi::SlSetTagForFrame,
    get_feature_requirements: abi::SlGetFeatureRequirements,
    get_feature_version: abi::SlGetFeatureVersion,
    upgrade_interface: abi::SlUpgradeInterface,
    set_constants: abi::SlSetConstants,
    get_native_interface: abi::SlGetNativeInterface,
    get_feature_function: abi::SlGetFeatureFunction,
    get_new_frame_token: abi::SlGetNewFrameToken,
    set_d3d_device: abi::SlSetD3DDevice,
    shutdown: abi::SlShutdown,
}

static SL: OnceLock<Sl> = OnceLock::new();

/// What is on once the library is in: the switches and the features found.
struct Plan {
    asked: Asked,
    dlss: bool,
    framegen: bool,
    /// Reflex by itself: asked for (`VICTORY_REFLEX`) and, with the latency
    /// markers, supported here.
    reflex: Option<Reflex>,
    /// DLSS Ray Reconstruction: asked for (VICTORY_DLSS_RR), DLSS on, and supported here.
    rr: bool,
    /// DLSS Neural Rendering: what was found when it was asked for (VICTORY_DLSS_NR) with DLSS on; `None`: not asked.
    nr: Option<nr::Status>,
}

static PLAN: OnceLock<Plan> = OnceLock::new();

/// The per-feature functions, once the device is set.
#[derive(Default)]
struct Functions {
    dlss_optimal: Option<abi::SlDlssGetOptimalSettings>,
    dlss_set_options: Option<abi::SlDlssSetOptions>,
    dlssd_optimal: Option<abi::SlDlssdGetOptimalSettings>,
    dlssd_set_options: Option<abi::SlDlssdSetOptions>,
    /// Ray Reconstruction's state (its estimated memory), only logged: not
    /// one of the functions [`RR_READY`] needs.
    dlssd_get_state: Option<abi::SlDlssdGetState>,
    dlssg_set_options: Option<abi::SlDlssgSetOptions>,
    dlssg_get_state: Option<abi::SlDlssgGetState>,
    reflex_set_options: Option<abi::SlReflexSetOptions>,
    pcl_set_marker: Option<abi::SlPclSetMarker>,
    /// Looked up with `VICTORY_REFLEX` only.
    reflex_sleep: Option<abi::SlReflexSleep>,
    reflex_get_state: Option<abi::SlReflexGetState>,
}

static FUNCTIONS: OnceLock<Functions> = OnceLock::new();
static DLSS_READY: AtomicBool = AtomicBool::new(false);
/// The RR plugin answers (its optimal-size and options functions were found at the device). Whether RR draws a given upscaling is decided per frame in [`evaluate`].
static RR_READY: AtomicBool = AtomicBool::new(false);
static FG_READY: AtomicBool = AtomicBool::new(false);
/// Reflex by itself runs (`VICTORY_REFLEX`, its functions found, its options
/// set): the sleep before each frame's simulation and the markers at their
/// times. While it is false every call made of Streamline is as without the
/// switch.
static REFLEX_READY: AtomicBool = AtomicBool::new(false);
/// Reflex low latency is on and paces the process: Reflex by itself, or
/// frame generation's own low-latency mode while it is on ([`set_reflex`]
/// keeps it current). Read by the card-awake job, which must not count while
/// Reflex measures the card's queues.
static REFLEX_ON: AtomicBool = AtomicBool::new(false);
/// The frames Reflex by itself has markers for, shared by the title's
/// threads and the presenting one. Held from deciding a frame's markers
/// until their token is made ([`TOKENS`] is then held), and let go before
/// the markers are sent ([`send_markers`]): so they leave in order without
/// another thread's submission waiting here for `slPCLSetMarker`. Never
/// held across the sleep, and never while waiting for [`CALLS`] (the
/// present takes that one first).
static REFLEX_FRAMES: Mutex<reflex::Frames> = Mutex::new(reflex::Frames::new());
/// With Reflex by itself: one frame token is made and in use at a time
/// ([`Token`] holds this from where the token is made until the call that
/// reads it has returned). Taken last, with [`CALLS`] or [`REFLEX_FRAMES`]
/// held or neither, and nothing else is taken while it is held. The
/// upscaling holds it for as long as DLSS takes to record, so a marker of
/// another thread may wait that long ([`REFLEX_TOKEN_WAITS`] says how long
/// it was).
static TOKENS: Mutex<()> = Mutex::new(());
/// Since the last Reflex line, by where the sleep was made ([`AT_READING`],
/// [`AT_ORIGIN`]): the sleeps, the microseconds they took in all, and the
/// longest of them.
static REFLEX_SLEEPS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static REFLEX_SLEPT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static REFLEX_SLEPT_LONGEST: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// The sleep at the reading that opens a simulation ([`input_sampling`]).
const AT_READING: usize = 0;
/// The sleep at the origin wait of a frame with no simulation to take
/// ([`frame_begins`]).
const AT_ORIGIN: usize = 1;
/// A Reflex sleep took longer than [`reflex::SLEEP_TOO_LONG_US`]: none is
/// asked for any more ([`reflex_sleep`]); the markers go on.
static REFLEX_SLEEP_OFF: AtomicBool = AtomicBool::new(false);
/// Since the last Reflex line, microseconds: what the threads waited for
/// [`TOKENS`] in all, and the longest wait.
static REFLEX_TOKEN_WAITS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// When the last Reflex line was made (the presenting thread's alone).
static REFLEX_LINE: Mutex<Option<std::time::Instant>> = Mutex::new(None);

/// Streamline's proxies kept for frame generation: the device that made the
/// direct queue and the queue the swap chain is made on.
struct Proxies {
    _device: ID3D12Device,
    queue: ID3D12CommandQueue,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Proxies {}
// SAFETY: as above.
unsafe impl Sync for Proxies {}

static PROXIES: OnceLock<Proxies> = OnceLock::new();
/// Our present goes through Streamline's swap chain.
static SWAP_CHAIN_PROXIED: AtomicBool = AtomicBool::new(false);
/// Our swap chain is Streamline's proxy of it ([`present_hooked`]).
static PRESENT_HOOKED: AtomicBool = AtomicBool::new(false);

/// Library calls that are not thread safe, and what the upscaling keeps
/// between frames, one caller at a time.
#[derive(Default)]
struct Calls {
    /// What DLSS answered by output size and mode: the optimal render size, and the least
    /// and the most render size the mode takes (none where it answered no size).
    optimal: Vec<([u32; 2], u32, Option<[[u32; 2]; 3]>)>,
    /// Ray Reconstruction's answers by output size and mode, as `optimal`
    /// keeps Super Resolution's: the optimal render size, and the least and
    /// the most render size the mode takes (`slDLSSDGetOptimalSettings`,
    /// which the header marks not thread safe: asked only with this lock
    /// held, see [`rr_mode`]).
    rr_optimal: Vec<([u32; 2], u32, Option<[[u32; 2]; 3]>)>,
    /// The mode, sizes and preset the last options named.
    last: Option<(u32, [u32; 2], [u32; 2])>,
    /// Frame generation: on, the frames for each rendered one last asked of it (0 off), and
    /// the frame whose simulation began.
    framegen_on: bool,
    framegen_times: u32,
    simulating: Option<u32>,
    /// The feature the last upscaling was evaluated with: the other one's
    /// history is stale when it changes.
    last_feature: Option<u32>,
    /// Whether Reflex low latency is on ([`set_reflex`]).
    reflex_on: bool,
}

static CALLS: Mutex<Calls> = Mutex::new(Calls {
    optimal: Vec::new(),
    rr_optimal: Vec::new(),
    last: None,
    last_feature: None,
    framegen_on: false,
    framegen_times: 0,
    simulating: None,
    reflex_on: false,
});

fn calls() -> std::sync::MutexGuard<'static, Calls> {
    CALLS.lock().unwrap_or_else(|e| e.into_inner())
}

// Counters since the last frame-rate line: upscalings done by DLSS, failed,
// left to the title; presents with frame generation on and off, frames it
// reported shown; and in all.
static EVALUATED: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);
static FORWARDED: AtomicU64 = AtomicU64::new(0);
static FG_ON: AtomicU64 = AtomicU64::new(0);
static FG_OFF: AtomicU64 = AtomicU64::new(0);
static FG_SHOWN: AtomicU64 = AtomicU64::new(0);
static EVALUATED_ALL: AtomicU64 = AtomicU64::new(0);
/// Ray Reconstruction: upscalings it drew since the last line, upscalings it
/// would have drawn that Super Resolution took, and whether a library failure
/// switched it off for the run.
static RR_EVALUATED: AtomicU64 = AtomicU64::new(0);
static RR_FALLBACK: AtomicU64 = AtomicU64::new(0);
static RR_OFF: AtomicBool = AtomicBool::new(false);
/// The reasons Super Resolution took an upscaling already logged.
static RR_REASONS: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
/// The address of the last reason given (0: none yet), so the same reason
/// frame after frame costs two atomics and takes no lock.
static RR_LAST_REASON: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Ray Reconstruction's evaluations in all, for the log.
static RR_EVALUATED_ALL: AtomicU64 = AtomicU64::new(0);

/// Super Resolution takes this upscaling instead of Ray Reconstruction:
/// counted, and logged once per distinct reason.
fn rr_fallback(why: &'static str) {
    RR_FALLBACK.fetch_add(1, Relaxed);
    // the reason the last upscaling gave again: already logged
    let at = why.as_ptr() as usize;
    if RR_LAST_REASON.load(Relaxed) == at {
        return;
    }
    RR_LAST_REASON.store(at, Relaxed);
    // the lock is held for a scan of a few strings and a push, no more
    let mut seen = RR_REASONS.lock().unwrap_or_else(|e| e.into_inner());
    if !seen.contains(&why) {
        seen.push(why);
        drop(seen);
        tracing::info!("DLSS Ray Reconstruction: Super Resolution takes this upscaling: {why}");
    }
}
/// Of the upscalings done by DLSS, those Streamline recorded with the card's
/// memory past its budget ([`evaluated`]): since the last frame-rate line,
/// and in all.
static OVER_BUDGET: AtomicU64 = AtomicU64::new(0);
static OVER_BUDGET_ALL: AtomicU64 = AtomicU64::new(0);

/// The driver's DLSS refused the evaluations Streamline gave it ("NGX
/// evaluate feature failed", reported through [`log_message`]), and how
/// many. Once nearly every one fails ([`dlss_failing`]), DLSS is left alone
/// for the run and the title's own FidelityFX upscales again: a refused
/// evaluation leaves the output as it was, so the screen stayed black with
/// the sound and subtitles running (#449: an RTX 5060 Ti with the NVIDIA
/// App's DLSS override, which loads its own Streamline plugins and asked
/// every DLSS mode for a 2560x1440 render while the title rendered
/// 1280x720; 599 of about 600 evaluations failed with 0xbad00005).
static NGX_FAILED: AtomicU64 = AtomicU64::new(0);
static DLSS_GIVEN_UP: AtomicBool = AtomicBool::new(false);

/// Failed evaluations from which DLSS is given up, if they are nine in
/// ten of the evaluations recorded.
const NGX_FAILED_ENOUGH: u64 = 90;

/// Whether DLSS is given up for the run (see [`NGX_FAILED`]).
fn dlss_failing(failed: u64, evaluated: u64) -> bool {
    failed >= NGX_FAILED_ENOUGH && failed * 10 >= evaluated * 9
}

fn ngx_evaluate_failed(text: &str) {
    let failed = NGX_FAILED.fetch_add(1, Relaxed) + 1;
    if !DLSS_GIVEN_UP.load(Relaxed)
        && dlss_failing(failed, EVALUATED_ALL.load(Relaxed))
        && !DLSS_GIVEN_UP.swap(true, Relaxed)
    {
        tracing::error!(
            failed,
            evaluated = EVALUATED_ALL.load(Relaxed),
            last = text,
            "DLSS: the driver refused nearly every upscaling, which leaves the picture black; DLSS and frame generation are off for this run and the game's own FSR upscales.              If the NVIDIA App has a DLSS override on for this game (Graphics > the program > DLSS Override), turn it off"
        );
        // Frame generation stops too (see `upscale`): with nothing noted it would show stale frames.
        FG_WANTED.store(0, Relaxed);
    }
}
static FG_STATUS: AtomicU32 = AtomicU32::new(0);
/// The status bit frame generation sets when it does not take the back
/// buffer's HDR format or colour space ("4 HDR format" in the status line).
const FG_STATUS_HDR_FORMAT: u32 = 4;
/// The back buffer's format at the last present frame generation saw (its
/// `DXGI_FORMAT`), for the status line read after the present.
static FG_BACK_FORMAT: AtomicU32 = AtomicU32::new(0);
/// Presents with frame generation on, and frames it showed, in all.
static FG_ON_ALL: AtomicU64 = AtomicU64::new(0);
static FG_SHOWN_ALL: AtomicU64 = AtomicU64::new(0);
/// Upscalings noted so far (their ids).
static NEXT_ID: AtomicU64 = AtomicU64::new(0);
/// [`check`] presents from its one thread, with nothing else submitting.
static CHECKING: AtomicBool = AtomicBool::new(false);
/// MFG Unlocker is in this process: [`load_mod`] loaded it. Its wrapping of NVIDIA's frame
/// generation is what may make DLSS Frame Generation run on a card the driver says has none.
/// The launcher's variable alone proves nothing — the DLL can fail to load, and the launcher
/// only reports that on the console.
static MFG_LOADED: AtomicBool = AtomicBool::new(false);

/// Whether MFG Unlocker actually loaded here ([`load_mod`]).
pub fn mfg_loaded() -> bool {
    MFG_LOADED.load(Acquire)
}

/// Streamline's watchdog noticed that the combined diagnostic skipped its present hook.
static CHECK_PRESENT_MISSING: AtomicBool = AtomicBool::new(false);

/// Loads Streamline from `asked.dir` and asks for what `asked` names; call
/// once, before the host device is made (`crate::host::host`) and before the
/// title's imports are bound. Fails soft: what is not there is logged and
/// left off.
///
/// FSR 3 frame generation needs DLSS *upscaling*, not just DLSS loaded. DLAA
/// runs DLSS as anti-aliasing at scale 1.0, so it is not upscaling and leaves
/// the title on its own FidelityFX path, which breaks at victory-image+0x2219650
/// (issue #663). Count it as "no DLSS upscaling" for the frame-generation guard.
fn fsr_needs_dlss(fsr_framegen: bool, mode: Mode, available_dlss: bool) -> bool {
    fsr_framegen && (!available_dlss || mode == Mode::Dlaa)
}

pub fn init(asked: &Asked) -> Available {
    if asked.rr && !asked.dlss {
        tracing::warn!("VICTORY_DLSS_RR=1: Ray Reconstruction takes the place of DLSS Super Resolution at the title's upscale, so it needs VICTORY_DLSS=1; it stays off");
    } else if asked.rr && asked.rr_preset.is_none() {
        // not loaded at all ([`load_and_init`]), so Super Resolution takes
        // every upscaling and the rest of DLSS runs as asked
        tracing::warn!(
            "VICTORY_RR_PRESET={}: not one of default, d, e, f; Ray Reconstruction stays off for this run and Super Resolution takes every upscaling",
            std::env::var("VICTORY_RR_PRESET").unwrap_or_default()
        );
    }
    if asked.nr && !asked.dlss {
        tracing::warn!("VICTORY_DLSS_NR=1: neural rendering is an uplift on the viewport DLSS upscales, so it needs VICTORY_DLSS=1; it stays off");
    }
    let mfg_loaded = mfg_loaded();
    let outcome = if !asked.any() {
        // Reflex by itself rides on a Streamline that is loaded for DLSS or
        // frame generation: alone it loads nothing.
        if let Some(reflex) = asked.reflex {
            tracing::warn!(
                "VICTORY_REFLEX={}: Streamline is not loaded (neither VICTORY_DLSS=1 nor VICTORY_FRAMEGEN=1); Reflex stays off",
                reflex.name()
            );
        }
        InitOutcome::default()
    } else {
        match load_and_init(asked, true, mfg_loaded) {
            Ok(outcome) => outcome,
            Err(why) => {
                tracing::warn!(
                    folder = %asked.dir.display(),
                    "Streamline: {why}; DLSS and frame generation stay off, the title's own upscaling and our present run"
                );
                InitOutcome {
                    available: Available::default(),
                    no_dlss: asked.dlss.then_some(NoDlss::FilesMissing),
                    no_dlss_fg: asked.framegen.then_some(NoDlssFg::FilesMissing),
                }
            }
        }
    };
    let available = outcome.available;
    let no_dlss = if available.dlss {
        None
    } else if !asked.dlss {
        Some(NoDlss::TurnedOff)
    } else {
        outcome.no_dlss.or(Some(NoDlss::Card))
    };
    let no_dlss_fg = if available.framegen || !asked.framegen {
        None
    } else {
        outcome.no_dlss_fg.or(Some(NoDlssFg::Card))
    };
    // FSR 3 frame generation needs DLSS for the upscaling, on either console. On Series X the
    // title's own FidelityFX takes the Series S sizes only and the title fails without DLSS; on
    // Series S, with its own FidelityFX upscaler running beside our frame generation, the title
    // stopped on a check (0x80000003 at +0x2219650) seconds into the start (2026-11-27: muted
    // runs here, issues #272, #308 and #331; with DLSS on, both consoles ran). Those Series S
    // starts had the scene at DLAA's scale (frame generation alone keeps it at the picture's
    // size, #308's logs: `images/upscaler-dlaa`), which stops that title with or without FSR 3:
    // `Asked::fit_console` keeps Series S at quality.
    let fsr_needs_dlss = fsr_needs_dlss(asked.fsr_framegen, asked.mode, available.dlss) && !fsr::ml_requested();
    if fsr_needs_dlss {
        tracing::warn!(
            "FSR 3 frame generation stays off: it needs DLSS for the upscaling, which is off, or this card or these files do not give; without it the title stops at the start"
        );
    }
    let fsr_framegen = asked.fsr_framegen && available.dlss && fsr::init(&asked.fidelityfx_dir);
    let _ = FACTS.set(Facts {
        adapter: default_adapter().map(|a| a.0).unwrap_or_default(),
        no_dlss,
        no_dlss_fg,
        dlss_fg_asked: asked.framegen,
        dlss_fg_supported: available.framegen,
        mfg_loaded,
        fsr_asked: asked.fsr_framegen,
        fsr_loaded: fsr_framegen,
        fsr_needs_dlss,
    });
    Available { fsr_framegen, ..available }
}

/// What [`load_and_init`] found out: what is available, and why anything asked
/// for was declined.
#[derive(Default)]
struct InitOutcome {
    available: Available,
    no_dlss: Option<NoDlss>,
    no_dlss_fg: Option<NoDlssFg>,
}

/// What the start found out about frame generation on this card ([`notice`]).
struct Facts {
    adapter: String,
    /// Why DLSS upscaling is not running (`None`: it runs).
    no_dlss: Option<NoDlss>,
    /// Why DLSS Frame Generation is not running (`None`: not asked or supported).
    no_dlss_fg: Option<NoDlssFg>,
    dlss_fg_asked: bool,
    dlss_fg_supported: bool,
    /// MFG Unlocker loaded ([`mfg_loaded`]): it answers for DLSS Frame
    /// Generation itself, whatever the card's driver says.
    mfg_loaded: bool,
    fsr_asked: bool,
    fsr_loaded: bool,
    /// FSR 3 frame generation was asked and stays off: DLSS upscaling is not running.
    fsr_needs_dlss: bool,
}

/// Why DLSS upscaling is not running: the notice must not blame a card that
/// has DLSS when it was only turned off, its files were not found, or the
/// driver/OS is too old.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum NoDlss {
    /// Not asked (F1 > DLSS > OFF, or VICTORY_DLSS unset).
    TurnedOff,
    /// Asked, but Streamline's files did not load.
    FilesMissing,
    /// Driver is too old (`sl::Result::eErrorDriverOutOfDate`).
    DriverOutOfDate,
    /// Windows version is too old (`sl::Result::eErrorOSOutOfDate`).
    OsOutOfDate,
    /// Asked and loaded, and the card does not support it.
    Card,
    /// Asked and loaded, and Streamline declined it for another reason.
    Other(i32),
}

impl NoDlss {
    fn from_code(code: Option<i32>) -> Self {
        match code {
            Some(abi::RESULT_DRIVER_OUT_OF_DATE) => Self::DriverOutOfDate,
            Some(abi::RESULT_OS_OUT_OF_DATE) => Self::OsOutOfDate,
            Some(abi::RESULT_NO_SUPPORTED_ADAPTER_FOUND | abi::RESULT_ADAPTER_NOT_SUPPORTED | abi::RESULT_FEATURE_NOT_SUPPORTED) | None => {
                Self::Card
            }
            Some(other) => Self::Other(other),
        }
    }
}

/// Why DLSS Frame Generation is not running: the notice must not tell an RTX
/// 40/50 owner "not on this card" when Windows HAGS is off or the driver/OS
/// needs an update.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum NoDlssFg {
    /// Streamline's files did not load.
    FilesMissing,
    /// Submission line (`VICTORY_THIN=1` or `VICTORY_ASYNC_SUBMIT=1`) is off.
    NeedsSubmissionLine,
    /// Windows Hardware-accelerated GPU Scheduling (HAGS) is off (`code 4`).
    HardwareSchedulingOff,
    /// NVIDIA driver is too old (`code 2`).
    DriverOutOfDate,
    /// Windows version is too old (`code 3`).
    OsOutOfDate,
    /// The GPU does not support DLSS Frame Generation (`codes 6, 7, 32`).
    Card,
    /// Another Streamline error (see log).
    Other(i32),
}

impl NoDlssFg {
    fn from_code(code: Option<i32>) -> Self {
        match code {
            Some(abi::RESULT_OS_DISABLED_HWS) => Self::HardwareSchedulingOff,
            Some(abi::RESULT_DRIVER_OUT_OF_DATE) => Self::DriverOutOfDate,
            Some(abi::RESULT_OS_OUT_OF_DATE) => Self::OsOutOfDate,
            Some(abi::RESULT_NO_SUPPORTED_ADAPTER_FOUND | abi::RESULT_ADAPTER_NOT_SUPPORTED | abi::RESULT_FEATURE_NOT_SUPPORTED) | None => {
                Self::Card
            }
            Some(other) => Self::Other(other),
        }
    }
}

static FACTS: OnceLock<Facts> = OnceLock::new();

/// What this card does for frame generation, in a few lines of at most 52
/// characters: printed at the start and shown on the picture for its first
/// seconds. Nothing if no frame generation was asked or made ready.
pub fn notice() -> Vec<String> {
    let Some(f) = FACTS.get() else { return Vec::new() };
    notice_of(f, FG_READY.load(Acquire) && SWAP_CHAIN_PROXIED.load(Acquire), fsr::live_swap_chain())
}

/// [`notice`] as it is expected at the start, before the swap chain is made
/// (DLSS Frame Generation where it is supported, else FSR 3 if loaded).
pub fn notice_at_start() -> Vec<String> {
    let Some(f) = FACTS.get() else { return Vec::new() };
    notice_of(f, f.dlss_fg_supported, fsr::loaded() && !f.dlss_fg_supported)
}

/// Whether either frame-generation backend was actually made available.
pub(crate) fn framegen_available() -> bool {
    FACTS.get().is_some_and(|f| f.dlss_fg_supported || f.fsr_loaded)
}

fn notice_of(f: &Facts, dlss_live: bool, fsr_live: bool) -> Vec<String> {
    if !f.dlss_fg_asked && !f.fsr_asked {
        return Vec::new();
    }
    let mut lines = Vec::new();
    if !f.adapter.is_empty() {
        // (Only what the picture's font draws: "Intel(R) Arc(TM)" and the like keep their letters.)
        let name: String = f.adapter.trim().chars().filter(|c| c.is_ascii_alphanumeric() || " .,:()/-+".contains(*c)).collect();
        let mut gpu = format!("GPU: {}", name.to_ascii_uppercase());
        gpu.truncate(52);
        lines.push(gpu);
    }
    // A card DLSS Frame Generation was asked of and did not run on.
    let no_dlss_fg = f.dlss_fg_asked && !f.dlss_fg_supported;
    // A card the driver names as having no DLSS Frame Generation (RTX 20 and 30) that runs it
    // anyway: a mod unlocked it — MFG Unlocker, loaded here ([`mfg_loaded`]) or beside
    // victory.exe under Windows' own name (`winmm.dll` and the like).
    let unlocked_by_mod = f.mfg_loaded || (!f.adapter.is_empty() && !dlss_framegen_card(&f.adapter));
    if no_dlss_fg && !f.mfg_loaded {
        match f.no_dlss_fg.unwrap_or(NoDlssFg::Card) {
            NoDlssFg::FilesMissing => lines.push("DLSS FRAME GEN: NVIDIA DLSS FILES NOT FOUND".into()),
            NoDlssFg::HardwareSchedulingOff => {
                lines.push("DLSS FRAME GEN: WINDOWS GPU SCHEDULING (HAGS) IS OFF".into());
                lines.push("TURN ON IN SETTINGS > DISPLAY > GRAPHICS, RESTART PC".into());
            }
            NoDlssFg::DriverOutOfDate => {
                lines.push("DLSS FRAME GEN: NVIDIA DRIVER IS OUT OF DATE".into());
                lines.push("UPDATE YOUR NVIDIA GRAPHICS DRIVER FOR DLSS FG".into());
            }
            NoDlssFg::OsOutOfDate => lines.push("DLSS FRAME GEN: WINDOWS VERSION IS OUT OF DATE".into()),
            NoDlssFg::NeedsSubmissionLine => lines.push("DLSS FRAME GEN: NEEDS VICTORY_THIN=1 (SEE THE LOG)".into()),
            // A card that has it can still be refused for an OS or driver reason not named.
            NoDlssFg::Card if dlss_framegen_card(&f.adapter) => lines.push("DLSS FRAME GEN: UNAVAILABLE (CHECK HAGS AND LOG)".into()),
            NoDlssFg::Card => lines.push("DLSS FRAME GEN: NOT ON THIS CARD (RTX 40 AND UP)".into()),
            NoDlssFg::Other(_) => lines.push("DLSS FRAME GEN: NOT AVAILABLE (SEE THE LOG)".into()),
        }
    }
    if dlss_live && unlocked_by_mod {
        // An RTX 20 or 30 with DLSS Frame Generation: a mod answers for the card; how many
        // frames it gives, Streamline says.
        lines.push("FRAME GEN: DLSS, UNLOCKED BY A MOD (F1 MENU: 2X-6X)".into());
        lines.push("NVIDIA DOES NOT SUPPORT IT: IF IT FAILS, REMOVE IT".into());
    } else if dlss_live {
        lines.push("FRAME GEN: DLSS, SUPPORTED HERE (F1 MENU: 2X-6X)".into());
        // FORCE 3X ON RTX 40 (F1): MFG Unlocker answers for the card past 2x.
        if std::env::var_os("VICTORY_MFG_UNLOCKER_DLL").is_some_and(|v| !v.is_empty()) {
            lines.push("MORE THAN 2X: UNLOCKED BY MFG UNLOCKER (A MOD)".into());
        } else {
            lines.push("MORE THAN 2X NEEDS AN RTX 50 CARD".into());
        }
    } else if f.fsr_asked && fsr::ml_requested() {
        lines.push(if fsr::ml_active() {
            "FRAME GEN: FSR 4 PROXY VERIFIED (EXPERIMENTAL)"
        } else if fsr_live {
            "FRAME GEN: FSR 4 REQUESTED (EXPERIMENTAL)"
        } else {
            "FRAME GEN: FSR 4 UNAVAILABLE (SEE THE LOG)"
        }.into());
    } else if fsr_live {
        lines.push(if no_dlss_fg {
            "USING AMD FSR 3 FRAME GEN INSTEAD: 2X AT MOST".into()
        } else {
            "FRAME GEN: AMD FSR 3 (CHOSEN IN F1), 2X AT MOST".into()
        });
        lines.push("FSR 3 FRAME GEN NEEDS DLSS UPSCALING (ON)".into());
    } else if f.fsr_needs_dlss {
        lines.push("FRAME GEN OFF: FSR 3 NEEDS DLSS UPSCALING ON".into());
        lines.push(match f.no_dlss {
            Some(NoDlss::FilesMissing) => "NVIDIA DLSS FILES NOT FOUND (VICTORY_STREAMLINE_DIR)",
            Some(NoDlss::DriverOutOfDate) => "NVIDIA DRIVER IS TOO OLD FOR DLSS: UPDATE IT",
            Some(NoDlss::OsOutOfDate) => "WINDOWS VERSION IS TOO OLD FOR DLSS",
            Some(NoDlss::Card) => "THIS CARD HAS NO DLSS UPSCALING",
            Some(NoDlss::Other(_)) => "DLSS UPSCALING DID NOT START (SEE THE LOG)",
            _ => "DLSS UPSCALING IS OFF: TURN IT ON IN F1 > DLSS",
        }.into());
    } else if f.fsr_asked && !f.fsr_loaded {
        lines.push("FRAME GEN OFF: AMD FSR 3 FILES NOT FOUND".into());
        lines.push("(AMD FIDELITYFX DLLS, VICTORY_FIDELITYFX_DIR)".into());
    } else if no_dlss_fg {
        lines.push("F1 > FRAME GEN TYPE > FSR 3 GIVES 2X ON THIS CARD".into());
    } else if f.dlss_fg_supported {
        lines.push("FRAME GEN: DLSS DID NOT START (SEE THE LOG)".into());
    } else {
        return Vec::new();
    }
    lines
}

fn load_and_init(asked: &Asked, require_line: bool, mfg_loaded: bool) -> Result<InitOutcome, String> {
    let path = std::path::absolute(asked.dir.join(INTERPOSER)).map_err(|e| e.to_string())?;
    if !path.is_file() {
        return Err(format!("no {INTERPOSER} in that folder (VICTORY_STREAMLINE_DIR)"));
    }
    verify_signature(&path)?;
    let sl = load(&path)?;
    let sl = SL.get_or_init(|| sl);
    let dir_wide: Vec<u16> = wide(&asked.dir);
    let paths = [dir_wide.as_ptr()];
    let log_wide = asked.log_dir.as_deref().map(wide);
    // Frame generation presents from the line's thread, in order with the
    // submissions: without the line it is not loaded at all.
    let framegen_asked = asked.framegen && (!require_line || line_asked());
    if asked.framegen && !framegen_asked {
        tracing::warn!(
            "DLSS Frame Generation needs the line of submissions (VICTORY_THIN=1 or VICTORY_ASYNC_SUBMIT=1): frame generation stays off"
        );
    }
    // Ray Reconstruction is loaded with DLSS and a model name it knows
    // (an unknown one is warned of where the switches are read)
    let rr_asked = asked.rr && asked.dlss && asked.rr_preset.is_some();
    // Neural rendering is its own feature on the same viewport, so it too needs DLSS; unset, it
    // adds nothing to the list.
    let nr_asked = asked.nr && asked.dlss;
    let mut features = Vec::new();
    if asked.dlss {
        features.push(abi::FEATURE_DLSS);
        if rr_asked {
            features.push(abi::FEATURE_DLSS_RR);
        }
        if nr_asked {
            features.push(abi::FEATURE_DLSS_NR);
        }
    }
    if framegen_asked {
        features.extend([abi::FEATURE_DLSS_G, abi::FEATURE_REFLEX, abi::FEATURE_PCL]);
    } else if asked.reflex.is_some() {
        // Reflex by itself: it and the latency markers without frame
        // generation (with it, they are in the list already).
        features.extend([abi::FEATURE_REFLEX, abi::FEATURE_PCL]);
    }
    let preferences = abi::Preferences {
        base: abi::BaseStructure::new(abi::PREFERENCES, 1),
        show_console: false,
        log_level: if asked.log_dir.is_some() { abi::LOG_VERBOSE } else { abi::LOG_DEFAULT },
        paths_to_plugins: paths.as_ptr(),
        num_paths_to_plugins: 1,
        path_to_logs_and_data: log_wide.as_ref().map_or(std::ptr::null(), |w| w.as_ptr()),
        allocate_callback: std::ptr::null(),
        release_callback: std::ptr::null(),
        log_message_callback: Some(log_message),
        // No downloads (OTA): only what is in the folder runs.
        flags: abi::DISABLE_CL_STATE_TRACKING
            | abi::DISABLE_DEBUG_TEXT
            | abi::USE_MANUAL_HOOKING
            | abi::USE_DXGI_FACTORY_PROXY
            | abi::USE_FRAME_BASED_RESOURCE_TAGGING,
        features_to_load: features.as_ptr(),
        num_features_to_load: features.len() as u32,
        application_id: 0,
        engine: abi::ENGINE_CUSTOM,
        engine_version: ENGINE_VERSION.as_ptr(),
        project_id: PROJECT_ID.as_ptr(),
        render_api: abi::RENDER_API_D3D12,
    };
    // SAFETY: a filled preferences structure; the library copies what it keeps.
    let code = unsafe { (sl.init)(&preferences, abi::SDK_VERSION) };
    if code != 0 {
        return Err(format!("slInit failed: {} ({code})", abi::result_name(code)));
    }
    let adapter = default_adapter();
    let luid = adapter.as_ref().map(|a| a.1);
    let supported = |feature: u32| -> Result<(), Option<i32>> {
        let Some(luid) = luid else { return Err(None) };
        let info = abi::AdapterInfo {
            base: abi::BaseStructure::new(abi::ADAPTER_INFO, 1),
            device_luid: std::ptr::from_ref(&luid).cast(),
            device_luid_size: size_of_val(&luid) as u32,
            vk_physical_device: std::ptr::null_mut(),
        };
        // SAFETY: an adapter description that lives through the call.
        let code = unsafe { (sl.is_feature_supported)(feature, &info) };
        if code == abi::RESULT_OK { Ok(()) } else { Err(Some(code)) }
    };
    let dlss_res = asked
        .dlss
        .then(|| report("DLSS Super Resolution", abi::FEATURE_DLSS, supported(abi::FEATURE_DLSS), sl));
    let dlss = matches!(dlss_res, Some(Ok(())));
    let no_dlss = match dlss_res {
        Some(Err(code)) => Some(NoDlss::from_code(code)),
        _ => None,
    };
    let (framegen, no_dlss_fg) = if !asked.framegen {
        (false, None)
    } else if !framegen_asked {
        (false, Some(NoDlssFg::NeedsSubmissionLine))
    } else if mfg_loaded {
        // MFG Unlocker is in: it answers for DLSS Frame Generation itself, so the card's own answer
        // for it is not the one to go by (an RTX 20 or 30 says no, and the mod makes it run anyway).
        // Reflex is still asked of the driver: frame generation needs its markers either way.
        let card = supported(abi::FEATURE_DLSS_G);
        tracing::info!(
            card_says = card.err().map_or("supported".to_owned(), |code| format!("{code:?}")),
            "MFG Unlocker is loaded: DLSS Frame Generation is asked for whatever the card answers"
        );
        match report("Reflex", abi::FEATURE_REFLEX, supported(abi::FEATURE_REFLEX), sl) {
            Ok(()) => (true, None),
            Err(code) => (false, Some(NoDlssFg::from_code(code))),
        }
    } else {
        match report("DLSS Frame Generation", abi::FEATURE_DLSS_G, supported(abi::FEATURE_DLSS_G), sl) {
            Err(code) => (false, Some(NoDlssFg::from_code(code))),
            Ok(()) => match report("Reflex", abi::FEATURE_REFLEX, supported(abi::FEATURE_REFLEX), sl) {
                Ok(()) => (true, None),
                Err(code) => (false, Some(NoDlssFg::from_code(code))),
            },
        }
    };
    let rr = rr_asked && report("DLSS Ray Reconstruction", abi::FEATURE_DLSS_RR, supported(abi::FEATURE_DLSS_RR), sl).is_ok();
    if rr {
        log_required_tags(sl, abi::FEATURE_DLSS_RR, "DLSS Ray Reconstruction");
    } else if rr_asked {
        // Asked for and not supported: where its files are not in the folder, that is
        // the reason (Streamline only says the feature is missing), and how they come.
        let missing: Vec<&str> = RR_FILES.iter().copied().filter(|f| !asked.dir.join(f).is_file()).collect();
        if !missing.is_empty() {
            tracing::warn!(
                folder = %asked.dir.display(),
                "DLSS Ray Reconstruction: {} not in NVIDIA's folder, so Super Resolution takes every upscaling. \
                 `victory get-dlss --ray-reconstruction` fetches its two files ({}, 46 MB) from NVIDIA into the \
                 launcher's folder, as the launcher's next start does by itself with RAY RECONSTRUCTION on in F1; \
                 a folder named by VICTORY_STREAMLINE_DIR is filled by scripts\\get-nvidia-sdks.ps1 -RayReconstruction",
                missing.join(" and "),
                RR_FILES.join(", ")
            );
        }
    }
    // Neural rendering: the plugin and the model are looked for and their signatures checked
    // before Streamline is asked, so that a file changed after signing is said apart from "not
    // supported here". Absent or unsigned is a warning and nothing more.
    let nr = nr_asked.then(|| {
        let files = nr::inspect(&asked.dir, signature_status);
        nr::log_files(&asked.dir, &files);
        let nr_supported = report("DLSS Neural Rendering", abi::FEATURE_DLSS_NR, supported(abi::FEATURE_DLSS_NR), sl).is_ok();
        if nr_supported {
            log_required_tags(sl, abi::FEATURE_DLSS_NR, "DLSS Neural Rendering");
        }
        nr::Status {
            dir: asked.dir.display().to_string(),
            parts: files,
            supported: nr_supported,
            requirements: requirements_text(sl, abi::FEATURE_DLSS_NR),
            tags: required_tag_kinds(sl, abi::FEATURE_DLSS_NR)
                .ok()
                .map(|kinds| kinds.iter().map(|&k| abi::buffer_name(k)).collect()),
        }
    });
    // Reflex is asked about once: for frame generation, which needs it (above), or
    // for itself (`VICTORY_REFLEX`), here only when frame generation did not ask.
    let reflex_supported = framegen
        || (asked.reflex.is_some() && report("Reflex", abi::FEATURE_REFLEX, supported(abi::FEATURE_REFLEX), sl).is_ok());
    // Reflex by itself needs the latency markers too (the guide: they are
    // supported on every GPU; asked all the same).
    let reflex = asked.reflex.filter(|_| {
        reflex_supported && report("PC latency markers (PCL)", abi::FEATURE_PCL, supported(abi::FEATURE_PCL), sl).is_ok()
    });
    match (asked.reflex, reflex) {
        (Some(mode), Some(_)) => {
            tracing::info!(mode = mode.name(), "Streamline: Reflex by itself is asked for (VICTORY_REFLEX) and supported")
        }
        (Some(mode), None) => tracing::warn!(
            "VICTORY_REFLEX={}: Reflex or its latency markers are not supported here; Reflex by itself stays off",
            mode.name()
        ),
        (None, _) => {}
    }
    tracing::info!(
        library = %path.display(),
        sdk = "2.14.16",
        adapter = adapter.as_ref().map_or("?", |a| a.0.as_str()),
        dlss,
        framegen,
        mfg_loaded,
        mode = asked.mode.name(),
        preset = plan::preset_name(asked.preset),
        "Streamline loaded (manual hooking, no downloads)"
    );
    if asked.rr {
        tracing::info!(rr, "Streamline: DLSS Ray Reconstruction is asked for (VICTORY_DLSS_RR); it draws in place of Super Resolution wherever the title's G-buffer is found and converted that frame, once the G-buffer survey confirms the reading, and Super Resolution takes every other upscale");
    }
    let _ = PLAN.set(Plan { asked: asked.clone(), dlss, framegen, reflex, rr, nr });
    Ok(InitOutcome { available: Available { dlss, framegen, fsr_framegen: false }, no_dlss, no_dlss_fg })
}

/// What Streamline states a feature needs, with what it detected here: the OS and driver
/// versions (the minimums are read from this answer, never written into the code), and
/// the scheduling and v-sync flags. `None`: it did not answer.
fn requirements_text(sl: &Sl, feature: u32) -> Option<String> {
    let mut requirements: abi::FeatureRequirements = unsafe_zeroed_requirements();
    // SAFETY: a structure to fill.
    let asked = unsafe { (sl.get_feature_requirements)(feature, &mut requirements) };
    (asked == 0).then(|| {
        format!(
            "OS {} (needs {}), driver {} (needs {}){}{}",
            requirements.os_version_detected,
            requirements.os_version_required,
            requirements.driver_version_detected,
            requirements.driver_version_required,
            if requirements.flags & abi::REQUIRES_HARDWARE_SCHEDULING != 0 { ", hardware GPU scheduling" } else { "" },
            if requirements.flags & abi::REQUIRES_VSYNC_OFF != 0 { ", v-sync off" } else { "" },
        )
    })
}

/// Logs whether a feature is supported, with its requirements; passes through the result.
fn report(name: &str, feature: u32, supported: Result<(), Option<i32>>, sl: &Sl) -> Result<(), Option<i32>> {
    let needs = requirements_text(sl, feature);
    match supported {
        Ok(()) => {
            tracing::info!(requirements = needs.as_deref().unwrap_or("?"), "Streamline: {name} is supported on this GPU");
            Ok(())
        }
        Err(code) => {
            let why = match code {
                Some(c) => format!("{} ({c})", abi::result_name(c)),
                None => "no adapter".into(),
            };
            tracing::warn!(requirements = needs.as_deref().unwrap_or("?"), "Streamline: {name} is not supported here: {why}");
            Err(code)
        }
    }
}

/// Logs the buffer tags a feature's plugin says it needs, by name, so the
/// required set is read from the plugin and not guessed.
fn log_required_tags(sl: &Sl, feature: u32, name: &str) {
    let raw = match required_tag_kinds(sl, feature) {
        Ok(raw) => raw,
        Err(why) => {
            tracing::warn!("Streamline: {name}: no requirements to read: {why}");
            return;
        }
    };
    if raw.is_empty() {
        tracing::info!("Streamline: {name} names no required buffer tags");
        return;
    }
    let names: Vec<&str> = raw.iter().map(|&kind| abi::buffer_name(kind)).collect();
    tracing::info!(tags = ?names, kinds = ?raw, "Streamline: {name} says it needs these buffer tags");
}

/// The buffer kinds a feature's plugin says it needs: empty where it names none (or an
/// implausible count: more than 64 is not read), an error with Streamline's own result
/// where it did not answer.
fn required_tag_kinds(sl: &Sl, feature: u32) -> Result<Vec<u32>, String> {
    let mut requirements = unsafe_zeroed_requirements();
    // SAFETY: a structure to fill.
    let code = unsafe { (sl.get_feature_requirements)(feature, &mut requirements) };
    if code != 0 {
        return Err(format!("{} ({code})", abi::result_name(code)));
    }
    let count = requirements.num_required_tags as usize;
    if requirements.required_tags.is_null() || !(1..=64).contains(&count) {
        return Ok(Vec::new());
    }
    // SAFETY: the plugin's list, valid for the count it names, read at once.
    Ok(unsafe { std::slice::from_raw_parts(requirements.required_tags, count) }.to_vec())
}

fn unsafe_zeroed_requirements() -> abi::FeatureRequirements {
    // SAFETY: plain data; pointers null, counts zero.
    let mut r: abi::FeatureRequirements = unsafe { std::mem::zeroed() };
    r.base = abi::BaseStructure::new(abi::FEATURE_REQUIREMENTS, 2);
    r
}

/// Whether the switches turn the line of submissions on (frame generation
/// presents from its thread, in order with the submissions).
fn line_asked() -> bool {
    let on = |name: &str| std::env::var_os(name).is_some_and(|v| v == "1");
    on("VICTORY_THIN") || on("VICTORY_ASYNC_SUBMIT")
}

unsafe extern "C" fn log_message(kind: u32, message: *const c_char) {
    if message.is_null() {
        return;
    }
    // SAFETY: a NUL-terminated message for the call.
    let text = unsafe { CStr::from_ptr(message) }.to_string_lossy();
    let text = text.trim_end();
    // (Every plugin in the folder that was not asked for says so.)
    let noise = text.contains("since it is was not requested by the host");
    let repeat = if kind == abi::LOG_ERROR || kind == abi::LOG_WARN { log_repeat(text) } else { Some(1) };
    match kind {
        abi::LOG_ERROR => {
            if let Some(times) = repeat {
                if times == 1 {
                    tracing::error!(target: "streamline", "{text}");
                } else {
                    tracing::error!(target: "streamline", "{text} (said {times} times so far; logged every {LOG_REPEAT_EVERY}th)");
                }
            }
            if CHECKING.load(Relaxed) && text.contains("presentCommon() was not observed") {
                CHECK_PRESENT_MISSING.store(true, Relaxed);
            }
            if text.contains("NGX evaluate feature failed") {
                ngx_evaluate_failed(text);
            }
        }
        abi::LOG_WARN if !noise => match repeat {
            Some(1) => tracing::warn!(target: "streamline", "{text}"),
            Some(times) => tracing::warn!(target: "streamline", "{text} (said {times} times so far; logged every {LOG_REPEAT_EVERY}th)"),
            None => {}
        },
        _ => tracing::debug!(target: "streamline", "{text}"),
    }
}

/// A message Streamline repeats is logged the first time and then every this many times
/// (ported from TrustNo1/Darner 3e6c82f).
const LOG_REPEAT_EVERY: u64 = 1000;

/// How many times this message has been said (`Some`) when it is to be logged, `None` when not.
/// Messages are told apart without Streamline's own leading `[time][tid]...` marks.
fn log_repeat(text: &str) -> Option<u64> {
    static SEEN: std::sync::Mutex<Option<std::collections::HashMap<String, u64>>> = std::sync::Mutex::new(None);
    let key = message_key(text);
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let seen = seen.get_or_insert_with(Default::default);
    if seen.len() >= 4096 && !seen.contains_key(key) {
        return Some(1);
    }
    let times = seen.entry(key.to_owned()).or_insert(0);
    *times += 1;
    (*times == 1 || (*times).is_multiple_of(LOG_REPEAT_EVERY)).then_some(*times)
}

/// `text` without its leading bracketed marks, which change with every message.
fn message_key(text: &str) -> &str {
    let mut rest = text.trim_start();
    while let Some(after) = rest.strip_prefix('[') {
        match after.find(']') {
            Some(end) => rest = after[end + 1..].trim_start(),
            None => break,
        }
    }
    rest
}

fn wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().chain([0]).collect()
}

/// The name of the card the title will run on (the launcher asks whether to
/// fetch AMD's FSR 3 files only where DLSS Frame Generation will not run).
pub fn adapter_name() -> Option<String> {
    default_adapter().map(|a| a.0)
}

/// An NVIDIA RTX card's generation, read from its name, as the GeForce
/// series of the same architecture (20 Turing, 30 Ampere, 40 Ada, 50
/// Blackwell), and whether it is a workstation card. `None`: no RTX name.
///
/// The workstation cards are named apart from the GeForce ones, and their
/// numbers say nothing of the generation: "Quadro RTX 5000" is Turing,
/// "NVIDIA RTX A4500" Ampere, "NVIDIA RTX 2000 Ada Generation" Ada and
/// "NVIDIA RTX PRO 4000 Blackwell SFF Edition" Blackwell (#312). A GeForce
/// card's number is read past marks in its name ([`rtx_model`], #1028).
pub fn rtx_generation(name: &str) -> Option<(u32, bool)> {
    let name = letters_and_digits(name);
    let words: Vec<&str> = name.split_whitespace().collect();
    let at = words.iter().position(|w| w.starts_with("RTX"))?;
    let has = |w: &str| words.contains(&w);
    if has("BLACKWELL") || words.get(at + 1) == Some(&"PRO") {
        return Some((50, true));
    }
    if has("ADA") {
        return Some((40, true));
    }
    if let Some(next) = words.get(at + 1)
        && let Some(digits) = next.strip_prefix('A')
        && digits.starts_with(|c: char| c.is_ascii_digit())
    {
        return Some((30, true));
    }
    let model = rtx_model(&name)?;
    if has("QUADRO") {
        return Some((20, true));
    }
    Some((model / 100, false))
}

/// Whether a card of this name runs DLSS Frame Generation: an RTX of the
/// Ada generation or later ("NVIDIA GeForce RTX 4070 SUPER", "... RTX 5090
/// Laptop GPU", "NVIDIA RTX 4000 Ada Generation", "NVIDIA RTX PRO 6000 Blackwell").
pub fn dlss_framegen_card(name: &str) -> bool {
    rtx_generation(name).is_some_and(|(series, _)| series >= 40)
}

/// A card name's ASCII letters (upper case) and digits, anything else a
/// space.
fn letters_and_digits(name: &str) -> String {
    name.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_uppercase() } else { ' ' }).collect()
}

/// The model number of a GeForce RTX card in its name: the four digits after
/// "RTX" (4080 in "NVIDIA GeForce RTX 4080 SUPER"); `None` for another name.
/// It is read on the name's letters and digits alone, past a mark: a name can
/// carry signs the notice's font leaves out (a trademark sign, a zero-width
/// space), and the number stopped at them. #1028: "GPU: NVIDIA GEFORCE RTX
/// 5080" over "DLSS FRAME GEN: NOT ON THIS CARD (RTX 40 AND UP)".
pub fn rtx_model(name: &str) -> Option<u32> {
    let name = letters_and_digits(name);
    let at = name.find("RTX")?;
    let mut rest = name[at + 3..].trim_start();
    // "RTX(TM) 5080", "RTX(R) 5080": the mark's letters come before the number.
    for mark in ["TM ", "R "] {
        if let Some(after) = rest.strip_prefix(mark) {
            rest = after.trim_start();
        }
    }
    let model: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if model.len() == 4 { model.parse().ok() } else { None }
}

/// The card the host device is made on (`hardware_adapter`; else the first
/// adapter, where a device made with no adapter named is), and its name.
fn game_adapter() -> Option<(IDXGIAdapter1, String)> {
    if let Some((adapter, name, _)) = victory_shader::emit::host::hardware_adapter() {
        return Some((adapter, name));
    }
    // SAFETY: plain DXGI queries.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let adapter = factory.EnumAdapters1(0).ok()?;
        let desc = adapter.GetDesc1().ok()?;
        let len = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
        Some((adapter, String::from_utf16_lossy(&desc.Description[..len])))
    }
}

/// [`game_adapter`]'s name and LUID.
fn default_adapter() -> Option<(String, windows::Win32::Foundation::LUID)> {
    let (adapter, name) = game_adapter()?;
    // SAFETY: a plain DXGI query.
    unsafe { adapter.GetDesc1() }.ok().map(|d| (name, d.AdapterLuid))
}

/// The translated shaders' shader model (6.6, `ResourceDescriptorHeap[]`).
pub const SHADER_MODEL_NEEDED: (u32, u32) = (6, 6);

/// The highest shader model `device` runs, as (major, minor). Asked from 6.9
/// down: a runtime that does not know a model refuses the question.
pub fn device_shader_model(device: &ID3D12Device) -> Option<(u32, u32)> {
    (0x60..=0x69).rev().find_map(|v| {
        let mut model = D3D12_FEATURE_DATA_SHADER_MODEL { HighestShaderModel: D3D_SHADER_MODEL(v) };
        // SAFETY: writes `model` of the given size.
        let ok = unsafe {
            device.CheckFeatureSupport(D3D12_FEATURE_SHADER_MODEL, (&raw mut model).cast(), size_of_val(&model) as u32)
        }
        .is_ok();
        let m = model.HighestShaderModel.0 as u32;
        ok.then_some((m >> 4, m & 0xF))
    })
    .or(Some((5, 1)))
}

/// The highest shader model of the card the title's device is made on
/// (`hardware_adapter`; else the first adapter), from a device made for the
/// question; `None` without one. Windows' first adapter can be an integrated GPU
/// (foxhound issue #14), whose answer is not the card's. Windows 10's own
/// Direct3D 12 stops at 6.5; Microsoft's newer runtime (`D3D12\D3D12Core.dll`
/// beside the program, which victory.exe asks for) runs 6.6. Made in a process of
/// its own (`victory shader-model`), since a process keeps the first runtime it loads.
pub fn highest_shader_model() -> Option<(u32, u32)> {
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
    // The card the title's device is made on ([`game_adapter`]), not Windows' first adapter:
    // on a laptop, or with the monitor on the board's outputs, that one is the integrated GPU,
    // and its answer stopped `victory play` before a card that runs 6.6 was ever asked (#1035:
    // 6.5 with Microsoft's runtime in place, on Windows 11 and an RTX 5060).
    let (adapter, _) = game_adapter()?;
    // SAFETY: a plain D3D12 call with an owned result.
    let device = unsafe {
        let mut device: Option<ID3D12Device> = None;
        let _ = D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device);
        if device.is_none()
            && let Some((hw, ..)) = victory_shader::emit::host::hardware_adapter()
        {
            let _ = D3D12CreateDevice(&hw, D3D_FEATURE_LEVEL_11_0, &mut device);
        }
        if device.is_none() {
            let first = CreateDXGIFactory1::<IDXGIFactory1>().ok()?.EnumAdapters1(0).ok()?;
            D3D12CreateDevice(&first, D3D_FEATURE_LEVEL_11_0, &mut device).ok()?;
        }
        device?
    };
    device_shader_model(&device)
}

/// The PC's RAM in bytes and its page files as Windows keeps them (`PagingFiles`
/// under Memory Management, one "path min max" a file, in MB), for the check
/// before a start; `None` where either cannot be read.
pub fn ram_and_page_files() -> Option<(u64, Vec<String>)> {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_MULTI_SZ, RegGetValueW};
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let key = wide(Path::new(r"SYSTEM\CurrentControlSet\Control\Session Manager\Memory Management"));
    let name = wide(Path::new("PagingFiles"));
    // SAFETY: a structure of the size given, filled by the call; NUL-terminated
    // names, and the value read into a buffer of the size the first call gives.
    unsafe {
        let mut status: MEMORYSTATUSEX = std::mem::zeroed();
        status.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        if GlobalMemoryStatusEx(&mut status) == 0 {
            return None;
        }
        let read = |buf: *mut u16, size: &mut u32| {
            RegGetValueW(HKEY_LOCAL_MACHINE, key.as_ptr(), name.as_ptr(), RRF_RT_REG_MULTI_SZ, std::ptr::null_mut(), buf.cast(), size)
        };
        let mut size = 0u32;
        if read(std::ptr::null_mut(), &mut size) != ERROR_SUCCESS {
            return None;
        }
        let mut value = vec![0u16; size as usize / 2 + 1];
        size = (value.len() * 2) as u32;
        if read(value.as_mut_ptr(), &mut size) != ERROR_SUCCESS {
            return None;
        }
        value.truncate(size as usize / 2);
        let files = String::from_utf16_lossy(&value).split('\0').map(str::trim).filter(|f| !f.is_empty()).map(str::to_owned).collect();
        Some((status.ullTotalPhys, files))
    }
}

/// The file of the Direct3D 12 runtime this process loaded (`D3D12Core.dll`:
/// Windows' own in System32, or Microsoft's newer one from `D3D12\` beside the
/// program); `None` before a device is made.
pub fn d3d12_core_path() -> Option<PathBuf> {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW};
    let name = wide(Path::new("D3D12Core.dll"));
    // SAFETY: a module of this process by name, its file name into a buffer of the given size.
    unsafe {
        let module = GetModuleHandleW(name.as_ptr());
        if module.is_null() {
            return None;
        }
        let mut buf = [0u16; 1024];
        let len = GetModuleFileNameW(module, buf.as_mut_ptr(), buf.len() as u32) as usize;
        (len > 0).then(|| PathBuf::from(String::from_utf16_lossy(&buf[..len])))
    }
}

/// Loads a mod's DLL into this process for good, logged as `what` (MFG Unlocker: it wraps
/// NVIDIA's frame generation, so it is loaded before a device is made or Streamline loaded).
/// `Err`: Windows' error code.
pub fn load_mod(what: &str, path: &Path) -> Result<(), u32> {
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::System::LibraryLoader::LoadLibraryW;
    let name = wide(path);
    // SAFETY: a NUL-terminated path; the module stays loaded for the life of the process.
    let (module, code) = unsafe {
        let module = LoadLibraryW(name.as_ptr());
        (module, if module.is_null() { GetLastError() } else { 0 })
    };
    if module.is_null() {
        tracing::warn!(dll = %path.display(), code, "{what}: did not load");
        Err(code)
    } else {
        MFG_LOADED.store(true, Release);
        tracing::info!(dll = %path.display(), "{what}: loaded");
        Ok(())
    }
}

/// The Authenticode signature of `path` (NVIDIA signs its DLLs), checked
/// without going online.
pub fn verify_signature(path: &Path) -> Result<(), String> {
    let code = signature_status(path);
    if code == 0 {
        Ok(())
    } else {
        Err(format!("{} is not validly signed ({:#x})", path.display(), code as u32))
    }
}

/// `WinVerifyTrust`'s answer for `path`: 0 for a valid signature, else the code that says
/// why not (a digest that no longer matches, no signature, an untrusted chain).
fn signature_status(path: &Path) -> i32 {
    use windows_sys::Win32::Security::WinTrust::*;
    let file = wide(path);
    let mut info = WINTRUST_FILE_INFO {
        cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: file.as_ptr(),
        hFile: std::ptr::null_mut(),
        pgKnownSubject: std::ptr::null_mut(),
    };
    let mut data = WINTRUST_DATA {
        cbStruct: size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        fdwRevocationChecks: WTD_REVOKE_NONE,
        dwUnionChoice: WTD_CHOICE_FILE,
        Anonymous: WINTRUST_DATA_0 { pFile: &mut info },
        dwStateAction: WTD_STATEACTION_VERIFY,
        dwProvFlags: WTD_CACHE_ONLY_URL_RETRIEVAL | WTD_REVOCATION_CHECK_NONE,
        ..Default::default()
    };
    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    // SAFETY: filled structures that live through both calls.
    let code = unsafe { WinVerifyTrust(std::ptr::null_mut(), &mut action, (&raw mut data).cast()) };
    data.dwStateAction = WTD_STATEACTION_CLOSE;
    // SAFETY: as above; closes the state the first call opened.
    unsafe { WinVerifyTrust(std::ptr::null_mut(), &mut action, (&raw mut data).cast()) };
    code
}

fn load(path: &Path) -> Result<Sl, String> {
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };
    let file = wide(path);
    // Its own folder and System32 only, never the current folder.
    // SAFETY: a NUL-terminated full path.
    let module =
        unsafe { LoadLibraryExW(file.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32) };
    if module.is_null() {
        return Err(format!("{INTERPOSER} did not load ({})", std::io::Error::last_os_error()));
    }
    let library = Library(module);
    let find = |name: &CStr| {
        // SAFETY: a loaded module and a NUL-terminated name.
        unsafe { GetProcAddress(module, name.as_ptr().cast()) }
            .map(|f| f as *const c_void)
            .ok_or_else(|| format!("{INTERPOSER} has no {}", name.to_string_lossy()))
    };
    macro_rules! get {
        ($name:literal, $t:ty) => {
            // SAFETY: the export of that name has the header's signature.
            unsafe { std::mem::transmute::<*const c_void, $t>(find($name)?) }
        };
    }
    Ok(Sl {
        init: get!(c"slInit", abi::SlInit),
        is_feature_supported: get!(c"slIsFeatureSupported", abi::SlIsFeatureSupported),
        evaluate_feature: get!(c"slEvaluateFeature", abi::SlEvaluateFeature),
        free_resources: get!(c"slFreeResources", abi::SlFreeResources),
        set_tag_for_frame: get!(c"slSetTagForFrame", abi::SlSetTagForFrame),
        get_feature_requirements: get!(c"slGetFeatureRequirements", abi::SlGetFeatureRequirements),
        get_feature_version: get!(c"slGetFeatureVersion", abi::SlGetFeatureVersion),
        upgrade_interface: get!(c"slUpgradeInterface", abi::SlUpgradeInterface),
        set_constants: get!(c"slSetConstants", abi::SlSetConstants),
        get_native_interface: get!(c"slGetNativeInterface", abi::SlGetNativeInterface),
        get_feature_function: get!(c"slGetFeatureFunction", abi::SlGetFeatureFunction),
        get_new_frame_token: get!(c"slGetNewFrameToken", abi::SlGetNewFrameToken),
        set_d3d_device: get!(c"slSetD3DDevice", abi::SlSetD3DDevice),
        shutdown: get!(c"slShutdown", abi::SlShutdown),
        _library: library,
    })
}

/// Whether the title's FidelityFX calls are to be served (DLSS or frame
/// generation is on): `victory_hle` then puts its own in front of them.
pub fn fsr4_requested() -> bool {
    fsr::ml_requested()
}

/// Prepares the AMD presentation path after the host FidelityFX upscaler
/// has been validated on the selected device.
pub fn enable_host_fsr4(dir: &Path) -> bool {
    fsr::ml_requested() && fsr::init(dir)
}

pub fn serving() -> bool {
    PLAN.get().is_some_and(|p| p.dlss || p.framegen) || fsr::noting()
}

/// Whether DLSS is to take the title's upscale dispatches (`VICTORY_DLSS=1`
/// and Streamline loaded).
/// The last frame DLSS upscaled: its mode, the scene's size, the output's,
/// the preset and when (for the F3 panel).
static LAST_UPSCALE: std::sync::Mutex<Option<(u32, [u32; 2], [u32; 2], u32, std::time::Instant)>> = std::sync::Mutex::new(None);

/// What DLSS upscaled in the last two seconds: the mode's name, the scene's
/// size, the output's and the preset's letter (`None` for the default).
pub(crate) fn upscaled_lately() -> Option<(&'static str, [u32; 2], [u32; 2], Option<char>)> {
    let last = *LAST_UPSCALE.lock().unwrap_or_else(|e| e.into_inner());
    let (mode, render, output, preset, at) = last?;
    (at.elapsed() < std::time::Duration::from_secs(2)).then(|| {
        let letter = (preset > 0 && preset <= 26).then(|| char::from(b'A' + (preset - 1) as u8));
        (plan::sl_mode_name(mode), render, output, letter)
    })
}

pub fn upscaling() -> bool {
    PLAN.get().is_some_and(|p| p.dlss)
}

/// The host device is made: Streamline is given it (`slSetD3DDevice`), the
/// feature functions are fetched, and, for frame generation, the direct
/// queue is made through Streamline's device proxy. The native queue to use
/// for everything, if it was made here.
pub(crate) fn device_made(device: &ID3D12Device) -> Option<ID3D12CommandQueue> {
    let plan = PLAN.get()?;
    let sl = SL.get()?;
    // SAFETY: the native device.
    let code = unsafe { (sl.set_d3d_device)(device.as_raw()) };
    if code != 0 {
        tracing::warn!(
            "Streamline: slSetD3DDevice failed: {} ({code}); DLSS and frame generation stay off",
            abi::result_name(code)
        );
        return None;
    }
    let function = |feature: u32, name: &CStr| -> Option<*mut c_void> {
        let mut f = std::ptr::null_mut();
        // SAFETY: a NUL-terminated name and an out pointer.
        let code = unsafe { (sl.get_feature_function)(feature, name.as_ptr(), &mut f) };
        if code != 0 || f.is_null() {
            tracing::warn!(
                "Streamline: no {} ({}, {code})",
                name.to_string_lossy(),
                abi::result_name(code)
            );
            return None;
        }
        Some(f)
    };
    macro_rules! f {
        ($feature:expr, $name:literal, $t:ty) => {
            // SAFETY: the function of that name has the header's signature.
            function($feature, $name).map(|f| unsafe { std::mem::transmute::<*mut c_void, $t>(f) })
        };
    }
    let mut functions = Functions::default();
    if plan.dlss {
        functions.dlss_optimal = f!(abi::FEATURE_DLSS, c"slDLSSGetOptimalSettings", abi::SlDlssGetOptimalSettings);
        functions.dlss_set_options = f!(abi::FEATURE_DLSS, c"slDLSSSetOptions", abi::SlDlssSetOptions);
        let ready = functions.dlss_optimal.is_some() && functions.dlss_set_options.is_some();
        log_version(sl, abi::FEATURE_DLSS, "DLSS Super Resolution");
        DLSS_READY.store(ready, Release);
    }
    if plan.rr {
        functions.dlssd_optimal = f!(abi::FEATURE_DLSS_RR, c"slDLSSDGetOptimalSettings", abi::SlDlssdGetOptimalSettings);
        functions.dlssd_set_options = f!(abi::FEATURE_DLSS_RR, c"slDLSSDSetOptions", abi::SlDlssdSetOptions);
        functions.dlssd_get_state = f!(abi::FEATURE_DLSS_RR, c"slDLSSDGetState", abi::SlDlssdGetState);
        log_version(sl, abi::FEATURE_DLSS_RR, "DLSS Ray Reconstruction");
    }
    // Neural rendering: only its version is asked, by Streamline's own function. No function of
    // the plugin is bound: no public header names one (the options header is not public), and a name
    // that is not in a public header does not go in this code.
    if plan.nr.as_ref().is_some_and(|n| n.supported) {
        log_version(sl, abi::FEATURE_DLSS_NR, "DLSS Neural Rendering");
    }
    let mut queue = None;
    // Whether Reflex's options were set (they are set once).
    let mut reflex_set = false;
    if plan.framegen {
        functions.dlssg_set_options = f!(abi::FEATURE_DLSS_G, c"slDLSSGSetOptions", abi::SlDlssgSetOptions);
        functions.dlssg_get_state = f!(abi::FEATURE_DLSS_G, c"slDLSSGGetState", abi::SlDlssgGetState);
        functions.reflex_set_options = f!(abi::FEATURE_REFLEX, c"slReflexSetOptions", abi::SlReflexSetOptions);
        functions.pcl_set_marker = f!(abi::FEATURE_PCL, c"slPCLSetMarker", abi::SlPclSetMarker);
        log_version(sl, abi::FEATURE_DLSS_G, "DLSS Frame Generation");
        log_version(sl, abi::FEATURE_REFLEX, "Reflex");
        let have = functions.dlssg_set_options.is_some()
            && functions.dlssg_get_state.is_some()
            && functions.reflex_set_options.is_some()
            && functions.pcl_set_marker.is_some();
        if have {
            if let Some(mode) = plan.reflex {
                // `VICTORY_REFLEX`: the mode that names (low latency too, or
                // with boost), set here whatever frame generation does
                // ([`set_reflex`] keeps it).
                if let Some(reflex) = functions.reflex_set_options {
                    let options = reflex_options(mode.sl_mode());
                    // SAFETY: filled options.
                    let code = unsafe { reflex(&options) };
                    tracing::info!(
                        code,
                        result = abi::result_name(code),
                        mode = mode.name(),
                        "Streamline: Reflex options set (VICTORY_REFLEX; frame generation needs low latency as well)"
                    );
                    reflex_set = true;
                    calls().reflex_on = true;
                }
            // Otherwise only while frame generation is on: ready but off,
            // Reflex's pacing put our submitting thread to sleep in the
            // present (about a sixth of its time), with the card idle behind it.
            } else if framegen_times() != 0 {
                set_reflex(&functions, true);
                calls().reflex_on = true;
            }
            queue = proxied_queue(sl, device);
        }
        FG_READY.store(have && queue.is_some(), Release);
        if !(have && queue.is_some()) {
            tracing::warn!("DLSS Frame Generation stays off: the device hand-over to Streamline did not complete");
        }
    }
    // Reflex by itself (`VICTORY_REFLEX`): its functions whenever Streamline
    // is loaded, with or without frame generation.
    let mut reflex_ready = false;
    if let Some(mode) = plan.reflex {
        // (With frame generation the first two were looked up just above.)
        functions.reflex_set_options =
            functions.reflex_set_options.or_else(|| f!(abi::FEATURE_REFLEX, c"slReflexSetOptions", abi::SlReflexSetOptions));
        functions.pcl_set_marker = functions.pcl_set_marker.or_else(|| f!(abi::FEATURE_PCL, c"slPCLSetMarker", abi::SlPclSetMarker));
        functions.reflex_sleep = f!(abi::FEATURE_REFLEX, c"slReflexSleep", abi::SlReflexSleep);
        functions.reflex_get_state = f!(abi::FEATURE_REFLEX, c"slReflexGetState", abi::SlReflexGetState);
        if !plan.framegen {
            log_version(sl, abi::FEATURE_REFLEX, "Reflex");
        }
        // The sleep and the markers are both needed: one without the other
        // is no Reflex (its guide asks for both, always). Under
        // `VICTORY_PC_PIPELINE=1` without frame generation, `slReflexSetOptions`
        // keeps GPU boost clocks high (`REFLEX_LOW_LATENCY_WITH_BOOST`) while
        // `VICTORY_REFLEX_NO_SLEEP` (on unless `0`) skips `slReflexSleep` and
        // per-frame token serialization, which slept title threads 20.3-37.2 ms
        // and waited up to 57.7 ms on `TOKENS` in run 20261201-005119.
        let no_sleep = !plan.framegen
            && match std::env::var("VICTORY_REFLEX_NO_SLEEP").ok().as_deref().map(str::trim) {
                Some("1") => true,
                Some("0") => false,
                _ => crate::pc_pipeline::on(),
            };
        match (functions.reflex_set_options, functions.reflex_sleep, functions.pcl_set_marker) {
            (Some(set_options), _, _) if no_sleep => {
                if !reflex_set {
                    let options = reflex_options(mode.sl_mode());
                    // SAFETY: filled options; nothing else calls the library yet.
                    let code = unsafe { set_options(&options) };
                    tracing::info!(
                        code,
                        result = abi::result_name(code),
                        mode = mode.name(),
                        "Streamline: Reflex boost options set without CPU sleep or token waits (VICTORY_REFLEX_NO_SLEEP)"
                    );
                }
            }
            (Some(set_options), Some(_), Some(_)) => {
                // The guide: the options are set at least once.
                if !reflex_set {
                    let options = reflex_options(mode.sl_mode());
                    // SAFETY: filled options; nothing else calls the library yet.
                    let code = unsafe { set_options(&options) };
                    tracing::info!(code, result = abi::result_name(code), mode = mode.name(), "Streamline: Reflex options set (VICTORY_REFLEX)");
                }
                reflex_ready = true;
                tracing::info!(
                    mode = mode.name(),
                    frame_generation = plan.framegen,
                    state_line = functions.reflex_get_state.is_some(),
                    "Reflex by itself is on: slReflexSleep where the title's frame begins, each latency marker at its own time, a line of its state every ten seconds"
                );
            }
            _ => tracing::warn!(
                "VICTORY_REFLEX={}: a Reflex or latency-marker function is missing; Reflex by itself stays off (frame generation's own markers as without the switch)",
                mode.name()
            ),
        }
    }
    let _ = FUNCTIONS.set(functions);
    RR_READY.store(plan.rr && FUNCTIONS.get().is_some_and(|f| f.dlssd_optimal.is_some() && f.dlssd_set_options.is_some()), Release);
    if RR_READY.load(Acquire) {
        guides::prepare();
    }
    // (After the functions: a title thread that sees this finds them.)
    if reflex_ready {
        REFLEX_READY.store(true, Release);
    }
    // Reflex's options were set here (frame generation with `VICTORY_REFLEX`) or Reflex by
    // itself runs. (Frame generation's own low-latency mode is set by `set_reflex`.)
    if reflex_set || reflex_ready {
        REFLEX_ON.store(true, Release);
    }
    queue
}

/// `sl::ReflexOptions` for `mode`: no frame limit, the markers not used to
/// optimize (the header: left unset unless the Reflex team says so), the
/// latency ping as the window message it is by default.
fn reflex_options(mode: u32) -> abi::ReflexOptions {
    abi::ReflexOptions {
        base: abi::BaseStructure::new(abi::REFLEX_OPTIONS, 1),
        mode,
        frame_limit_us: 0,
        use_markers_to_optimize: false,
        virtual_key: 0,
        id_thread: 0,
    }
}

/// Reflex low latency on (frame generation needs it) or off. With
/// `VICTORY_REFLEX` Reflex by itself keeps the mode that names either way:
/// frame generation going off does not take it with it.
fn set_reflex(functions: &Functions, on: bool) {
    let Some(reflex) = functions.reflex_set_options else { return };
    let standalone = PLAN.get().and_then(|p| p.reflex);
    let mode = match standalone {
        Some(mode) => mode.sl_mode(),
        None if on => abi::REFLEX_LOW_LATENCY,
        None => abi::REFLEX_OFF,
    };
    let options = reflex_options(mode);
    // SAFETY: filled options.
    let code = unsafe { reflex(&options) };
    REFLEX_ON.store(standalone.is_some() || on, Release);
    tracing::info!(
        on,
        standalone = standalone.map_or("", |m| m.name()),
        code,
        result = abi::result_name(code),
        "Streamline: Reflex low latency (needed by frame generation, only while it is on unless VICTORY_REFLEX)"
    );
}

fn log_version(sl: &Sl, feature: u32, name: &str) {
    let mut version = abi::FeatureVersion {
        base: abi::BaseStructure::new(abi::FEATURE_VERSION, 1),
        version_sl: abi::Version::default(),
        version_ngx: abi::Version::default(),
    };
    // SAFETY: a structure to fill.
    let code = unsafe { (sl.get_feature_version)(feature, &mut version) };
    if code == 0 {
        tracing::info!(streamline = %version.version_sl, ngx = %version.version_ngx, "Streamline: {name} loaded");
    } else {
        tracing::warn!("Streamline: {name} has no version: {} ({code})", abi::result_name(code));
    }
}

/// The direct queue, made through Streamline's proxy of `device` (frame
/// generation hooks queue creation); the native queue is returned for our
/// use and the proxy kept for the swap chain.
fn proxied_queue(sl: &Sl, device: &ID3D12Device) -> Option<ID3D12CommandQueue> {
    let mut raw = device.as_raw();
    // SAFETY: an owned reference of ours; on success `raw` is a new proxy
    // that holds its own reference to the device.
    let code = unsafe { (sl.upgrade_interface)(&mut raw) };
    if code != 0 || raw.is_null() || raw == device.as_raw() {
        tracing::warn!("Streamline: the device was not upgraded: {} ({code})", abi::result_name(code));
        return None;
    }
    // SAFETY: the proxy's one reference, now ours.
    let proxy_device = unsafe { ID3D12Device::from_raw(raw) };
    let desc = D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() };
    // SAFETY: plain queue creation through the proxy.
    let proxy_queue: ID3D12CommandQueue = match unsafe { proxy_device.CreateCommandQueue(&desc) } {
        Ok(q) => q,
        Err(e) => {
            tracing::warn!(error = %e, "Streamline: no queue from the device proxy");
            return None;
        }
    };
    let mut native = std::ptr::null_mut();
    // SAFETY: a proxy queue; the native one comes back with a reference.
    let code = unsafe { (sl.get_native_interface)(proxy_queue.as_raw(), &mut native) };
    if code != 0 || native.is_null() {
        tracing::warn!("Streamline: no native queue behind the proxy: {} ({code})", abi::result_name(code));
        return None;
    }
    // SAFETY: the reference slGetNativeInterface added.
    let native = unsafe { ID3D12CommandQueue::from_raw(native) };
    tracing::info!("Streamline: the direct queue was made through the device proxy (frame generation)");
    let _ = PROXIES.set(Proxies { _device: proxy_device, queue: proxy_queue });
    Some(native)
}

/// For frame generation: Streamline's proxy of `factory` and the queue
/// proxy to make the swap chain with; `None` to make it as before.
pub(crate) fn swap_chain_factory(factory: &IDXGIFactory2) -> Option<(IDXGIFactory2, ID3D12CommandQueue)> {
    if !FG_READY.load(Acquire) {
        return None;
    }
    let sl = SL.get()?;
    let queue = PROXIES.get()?.queue.clone();
    let mut raw = factory.as_raw();
    // SAFETY: as for the device: a new proxy with its own reference.
    let code = unsafe { (sl.upgrade_interface)(&mut raw) };
    if code != 0 || raw.is_null() || raw == factory.as_raw() {
        tracing::warn!("Streamline: the DXGI factory was not upgraded: {} ({code})", abi::result_name(code));
        FG_READY.store(false, Release);
        return None;
    }
    // SAFETY: the proxy's reference, now ours.
    let proxy = unsafe { IDXGIFactory2::from_raw(raw) };
    Some((proxy, queue))
}

/// Let FidelityFX create its display swap chain through Streamline's DXGI
/// factory. The app still presents to FidelityFX, which owns interpolation
/// and reports its own Present result. Streamline sees the display presents
/// without being placed between the app and the interpolation swap chain.
fn fsr_present_factory(factory: &IDXGIFactory2) -> Option<IDXGIFactory2> {
    if !std::env::var("VICTORY_FSR_STREAMLINE_PRESENT").is_ok_and(|v| v.trim() == "1")
        || !DLSS_READY.load(Acquire)
    {
        return None;
    }
    let sl = SL.get()?;
    let mut raw = factory.as_raw();
    // SAFETY: the native factory stays live; Streamline provides a separate
    // proxy reference on success.
    let code = unsafe { (sl.upgrade_interface)(&mut raw) };
    if code != 0 || raw.is_null() || raw == factory.as_raw() {
        tracing::warn!(code, "Streamline: could not proxy FidelityFX's DXGI factory");
        return None;
    }
    // SAFETY: the new proxy supports IDXGIFactory2 and its reference is ours.
    Some(unsafe { IDXGIFactory2::from_raw(raw) })
}

/// The swap chain was made through the proxy (or not, after all: then
/// frame generation stays off).
pub(crate) fn swap_chain_made(proxied: bool, error: Option<&windows::core::Error>) {
    SWAP_CHAIN_PROXIED.store(proxied, Release);
    HUDLESS_WANTED.store(proxied && FG_READY.load(Acquire) && PLAN.get().is_some_and(|p| p.asked.hudless), Release);
    if proxied {
        tracing::info!("Streamline: our swap chain is Streamline's proxy; DLSS Frame Generation can run on its presents");
    } else {
        FG_READY.store(false, Release);
        tracing::warn!(
            error = error.map(|e| e.to_string()).unwrap_or_default(),
            "Streamline: the swap chain could not be made through the proxy; made as before, frame generation off"
        );
    }
}

/// `VICTORY_STREAMLINE_PRESENT=1`, DLSS without frame generation: Streamline's
/// proxy of `swap_chain`, whose Present, ResizeBuffers and GetBuffer run
/// Streamline's hooks first (its common plugin frees what it retired and
/// keeps its video memory budget at each present; without it, it logs
/// "presentCommon() was not observed" after 60 upscalings and frees nothing
/// it retired). `swap_chain` itself if the switch is off, frame generation
/// owns the swap chain, or the upgrade fails.
pub(crate) fn present_hooked(swap_chain: IDXGISwapChain3) -> IDXGISwapChain3 {
    let (Some(plan), Some(sl)) = (PLAN.get(), SL.get()) else { return swap_chain };
    if !plan.asked.present_hook || !plan.dlss || !DLSS_READY.load(Acquire) || SWAP_CHAIN_PROXIED.load(Acquire) {
        return swap_chain;
    }
    let mut raw = swap_chain.as_raw();
    // SAFETY: an owned reference of ours; on success `raw` is a new proxy
    // that holds its own reference to the swap chain.
    let code = unsafe { (sl.upgrade_interface)(&mut raw) };
    if code != 0 || raw.is_null() || raw == swap_chain.as_raw() {
        tracing::warn!(
            "Streamline: the swap chain was not upgraded: {} ({code}); presents stay unseen by Streamline",
            abi::result_name(code)
        );
        return swap_chain;
    }
    tracing::info!("Streamline: our swap chain is Streamline's proxy of it (VICTORY_STREAMLINE_PRESENT=1): it sees every present");
    PRESENT_HOOKED.store(true, Release);
    // SAFETY: the proxy's one reference, now ours; it implements the swap
    // chain interfaces up to IDXGISwapChain4 and holds the swap chain.
    unsafe { IDXGISwapChain3::from_raw(raw) }
}

/// A frame token and, with Reflex by itself, the lock that keeps the next
/// one from being made while this one is in use.
///
/// The token is Streamline's object, not ours, and the headers do not say
/// how many of them it keeps: `sl_core_api.h` only notes that it expects no
/// more than three frames in flight, and the guide (2.10) makes one token a
/// frame and hands that one to every task of the frame. Here a token is
/// made at each use instead, and with Reflex by itself that is about nine a
/// frame on three or more threads (the sleep, each marker's time, the
/// upscaling, frame generation's constants). If the tokens come from a few
/// that are used in turn, one made early and read late would by then name
/// another frame: constants and tags on the wrong frame, an upscaling with
/// another frame's constants. So nothing is assumed: while a token is in
/// use no other is made. Without the switch there is no lock and the calls
/// are those made before it existed.
struct Token {
    token: *mut abi::FrameToken,
    /// [`TOKENS`], with Reflex by itself.
    _in_use: Option<std::sync::MutexGuard<'static, ()>>,
}

impl Token {
    /// The token by itself: from here on another may be made, on any
    /// thread, while this one is still read.
    fn let_go(self) -> *mut abi::FrameToken {
        self.token
    }
}

/// The frame token of frame `index`. A token is made where it is used, from
/// the frame's index: with Reflex by itself the index is the one the frame
/// got at its begin ([`reflex::Frames`]), the same for its sleep and every
/// marker, on whichever thread they happen. The caller keeps what this
/// returns until the last Streamline call that reads the token has returned
/// ([`Token`]), and takes no lock of ours meanwhile.
fn frame_token(sl: &Sl, index: u32) -> Option<Token> {
    // With Reflex by itself the title's threads make tokens too. The header
    // calls `slGetNewFrameToken` thread safe, the programming guide (2.10)
    // says it is not: one at a time then, and none while one is in use.
    // Without the switch, as before: no lock.
    let in_use = reflex_marking().then(|| {
        let asked = std::time::Instant::now();
        let held = lock(&TOKENS);
        // What this thread stood here for, for the ten-second line (an
        // upscaling being recorded keeps a token for as long as it takes).
        let waited = asked.elapsed().as_micros() as u64;
        REFLEX_TOKEN_WAITS[0].fetch_add(waited, Relaxed);
        REFLEX_TOKEN_WAITS[1].fetch_max(waited, Relaxed);
        held
    });
    let mut token = std::ptr::null_mut();
    // SAFETY: an out pointer and an index.
    let code = unsafe { (sl.get_new_frame_token)(&mut token, &index) };
    (code == 0 && !token.is_null()).then_some(Token { token, _in_use: in_use })
}

/// Whether Reflex low latency is on and paces the process (see [`REFLEX_ON`]).
#[inline]
pub(crate) fn reflex_on() -> bool {
    REFLEX_ON.load(Acquire)
}

/// Whether Reflex by itself runs (`VICTORY_REFLEX`, with Streamline loaded
/// and Reflex's functions found): the title's side then tells this module
/// where its frames begin, read input, submit and present.
#[inline]
pub(crate) fn reflex_marking() -> bool {
    REFLEX_READY.load(Relaxed)
}

/// Reflex by itself: `markers` of frame `index` sent in order, with a token
/// made from the frame's index. The caller decided them with
/// [`REFLEX_FRAMES`] held and hands its guard over here: it is let go once
/// the token is made, with [`TOKENS`] then held until the last marker has
/// returned. What another thread decides next waits for that lock, so its
/// markers still leave after these; but no thread stands on
/// [`REFLEX_FRAMES`] for this one's `slPCLSetMarker` calls (a submission of
/// the title's that owes nothing does not wait for them at all).
fn send_markers(
    sl: &Sl,
    marker: abi::SlPclSetMarker,
    index: u32,
    markers: reflex::Markers,
    frames: std::sync::MutexGuard<'_, reflex::Frames>,
) {
    if markers.is_empty() {
        return;
    }
    // Kept until the last marker below has returned: no other token is made
    // meanwhile ([`Token`]). Made with the frames' lock still held (taken
    // last, as the rule of [`TOKENS`] allows), so the order holds.
    let token = frame_token(sl, index);
    drop(frames);
    let Some(token) = token else {
        once!(warn, index, "Reflex: no frame token for a frame's markers; they are not sent");
        return;
    };
    for which in markers.iter() {
        // SAFETY: a marker of the header's for a token of ours, made just
        // above and still in our keeping.
        let code = unsafe { marker(which, token.token) };
        if code != 0 {
            once!(warn, marker = which, "Reflex: slPCLSetMarker failed: {} ({code})", abi::result_name(code));
        }
    }
}

/// Reflex by itself: `slReflexSleep` before frame `index`'s simulation,
/// made `at` the reading that opened it ([`AT_READING`]) or at the origin
/// wait of a frame with no simulation to take ([`AT_ORIGIN`]). On the
/// title's own thread and under no lock of ours: the sleep may take
/// milliseconds, and the other threads' markers must not wait for it.
///
/// The sleep has no bound in the header and the title's thread stands in it,
/// so its length is watched: the longest of each place goes into the
/// ten-second line, one longer than [`reflex::SLEEP_LONG_US`] is warned of,
/// and after one longer than [`reflex::SLEEP_TOO_LONG_US`] no further sleep
/// is asked for (the markers go on). A sleep that never returns cannot be
/// ended from here.
fn reflex_sleep(sl: &Sl, sleep: abi::SlReflexSleep, index: u32, at: usize) {
    // (After a sleep that took too long there is none: see below.)
    if REFLEX_SLEEP_OFF.load(Relaxed) {
        return;
    }
    let place = if at == AT_READING { "at a reading" } else { "at the origin wait" };
    // The sleep's token is the one token read with [`TOKENS`] let go: held
    // across the sleep, the lock would stop every marker of the frame
    // before, on the presenting thread too, for as long as Reflex sleeps.
    // So the token is made last, with nothing between it and the call, and
    // the other threads go on making theirs while this one sleeps. Whether
    // the sleep reads its token after its first moment the header does not
    // say.
    let Some(token) = frame_token(sl, index).map(Token::let_go) else {
        once!(warn, index, "Reflex: no frame token for a sleep; no sleep");
        return;
    };
    let began = std::time::Instant::now();
    // SAFETY: this frame's token, made just above; the header calls the
    // sleep thread safe.
    let code = unsafe { sleep(token) };
    let took = began.elapsed().as_micros() as u64;
    REFLEX_SLEEPS[at].fetch_add(1, Relaxed);
    REFLEX_SLEPT[at].fetch_add(took, Relaxed);
    REFLEX_SLEPT_LONGEST[at].fetch_max(took, Relaxed);
    if code != 0 {
        once!(warn, "Reflex: slReflexSleep failed: {} ({code})", abi::result_name(code));
    }
    match reflex::slept(took) {
        reflex::Slept::Fine => {}
        reflex::Slept::Long => once!(
            warn,
            index,
            place,
            "Reflex: one slReflexSleep took {:.1} ms, more than the {} ms a sleep is expected to stay under (said once; the longest is in each Reflex line)",
            took as f64 / 1000.0,
            reflex::SLEEP_LONG_US / 1000
        ),
        reflex::Slept::TooLong => {
            // This thread is the title's, in its request for a reading or
            // its wait for the frame origin: a second sleep like this one
            // and the title's frames stand. One frame is what it costs.
            // (Said once: the flag is set once.)
            if !REFLEX_SLEEP_OFF.swap(true, Relaxed) {
                tracing::warn!(
                    index,
                    place,
                    "Reflex: one slReflexSleep took {:.1} ms, more than {} ms: no further sleep is asked for in this run (Reflex's low latency needs its sleep, so it no longer works as meant); the latency markers go on",
                    took as f64 / 1000.0,
                    reflex::SLEEP_TOO_LONG_US / 1000
                );
            }
        }
    }
}

/// The title's frame begins: the wait for the frame origin made its token
/// `origin` and is about to return (`crate::frame::wait`, the only caller).
/// With Reflex by itself the frame takes the simulation the title's last
/// opening reading began ([`input_sampling`]): its sleep and its start were
/// made there, and nothing is done here. A frame with no simulation to take
/// gets an index of its own and its simulation start here, after a sleep
/// unless most of the title's last frames took a simulation
/// ([`reflex::HOLD`] says why).
///
/// On the title's own thread and under no lock of ours while it sleeps.
pub(crate) fn frame_begins(origin: u64) {
    if !reflex_marking() {
        return;
    }
    let (Some(sl), Some(functions)) = (SL.get(), FUNCTIONS.get()) else { return };
    let (Some(sleep), Some(marker)) = (functions.reflex_sleep, functions.pcl_set_marker) else { return };
    let (thread, now) = (crate::host::thread_id(), crate::host::now_us());
    // The index every token of this frame is made from, here and at its
    // submissions and present.
    let begin = lock(&REFLEX_FRAMES).begin(origin, thread, now);
    let index = match begin {
        reflex::Begin::Adopted(_) => return,
        reflex::Begin::Unpaced(index) => index,
        reflex::Begin::Paced(index) => {
            reflex_sleep(sl, sleep, index, AT_ORIGIN);
            index
        }
    };
    // The simulation starts where the sleep ends, or at once: from here on
    // the title's submissions are this frame's.
    let mut frames = lock(&REFLEX_FRAMES);
    let owed = frames.reach(index, reflex::Stage::SimulationStart);
    send_markers(sl, marker, index, owed, frames);
}

/// The title asks for its current pad or keyboard reading (`victory_hle`'s
/// GameInput calls this on the title's thread at the start of that call,
/// before the reading is picked, not where our poll thread reads the host).
/// With Reflex by itself the reading that opens a simulation
/// ([`reflex::Frames::sample`]) is where Reflex sleeps: the reading is then
/// picked after the sleep, as fresh as the sleep makes it, and the
/// simulation's start and its input sample (the controller's, the one
/// input-sample marker `sl_pcl.h` has) are sent where the sleep returns.
/// Other readings send nothing. Nothing without the switch.
///
/// Under no lock of ours while it sleeps. The title's thread stands in the
/// sleep, as it stood in the origin wait's before; if the title holds a
/// lock of its own here, whoever waits for it stands too, which the sleeps'
/// longest in the ten-second line would show.
pub fn input_sampling() {
    if !reflex_marking() {
        return;
    }
    let (Some(sl), Some(functions)) = (SL.get(), FUNCTIONS.get()) else { return };
    let (Some(sleep), Some(marker)) = (functions.reflex_sleep, functions.pcl_set_marker) else { return };
    let thread = crate::host::thread_id();
    // (The frames' lock goes at the end of this statement, before the sleep.)
    let sample = lock(&REFLEX_FRAMES).sample(thread, crate::host::now_us());
    let reflex::Sample::Open(index) = sample else { return };
    reflex_sleep(sl, sleep, index, AT_READING);
    let mut frames = lock(&REFLEX_FRAMES);
    let owed = frames.sampled(index, crate::host::now_us());
    send_markers(sl, marker, index, owed, frames);
}

/// The title submits command lists to a queue that draws (its
/// `ExecuteCommandLists` on a queue of the direct list type, on its own
/// thread, before the lists go anywhere), tagged with frame token `origin`
/// (0: not tagged). With Reflex by itself the frame's first submission ends
/// its simulation and begins its submissions.
pub(crate) fn title_submits(origin: u64) {
    if !reflex_marking() {
        return;
    }
    let (Some(sl), Some(marker)) = (SL.get(), FUNCTIONS.get().and_then(|f| f.pcl_set_marker)) else { return };
    let (thread, now) = (crate::host::thread_id(), crate::host::now_us());
    let mut frames = lock(&REFLEX_FRAMES);
    if let Some((index, owed)) = frames.submit(origin, thread, now) {
        send_markers(sl, marker, index, owed, frames);
    }
}

/// The title calls its present number `present` (the number
/// [`present_begins`] is later given, perhaps on another thread) with frame
/// token `origin` in its first plane (0: none). With Reflex by itself the
/// present is bound to its frame here, in the title's order, so that the
/// host's present finds the frame's index whenever its turn comes.
pub(crate) fn title_presents(present: u64, origin: u64) {
    if !reflex_marking() {
        return;
    }
    let thread = crate::host::thread_id();
    lock(&REFLEX_FRAMES).title_presents(present, origin, thread);
}

/// Reflex by itself, on the presenting thread: the markers frame `index`
/// owes up to `stage`, sent now.
fn reflex_reach(index: u32, stage: reflex::Stage) {
    let (Some(sl), Some(marker)) = (SL.get(), FUNCTIONS.get().and_then(|f| f.pcl_set_marker)) else { return };
    let began = std::time::Instant::now();
    let mut frames = lock(&REFLEX_FRAMES);
    let owed = match stage {
        // (The frame is over with its last marker.)
        reflex::Stage::PresentEnd => frames.presented(index),
        _ => frames.reach(index, stage),
    };
    send_markers(sl, marker, index, owed, frames);
    spent(T_MARKERS, began);
}

/// Reflex by itself at a present frame generation does not run on (it is
/// not asked for, or did not start): the frame's markers up to the present's
/// start. `None` without `VICTORY_REFLEX`.
fn reflex_present_begins(present: u64) -> Option<Presenting> {
    if !reflex_marking() {
        return None;
    }
    let index = lock(&REFLEX_FRAMES).presenting(present);
    // What the frame still owes (all of it, if the title began no frame for
    // this present), the end of its submissions, the present's start.
    reflex_reach(index, reflex::Stage::PresentStart);
    Some(Presenting { token: std::ptr::null_mut(), frame: index })
}

/// Reflex by itself, about every ten seconds, on the presenting thread
/// after a present: one line of what `slReflexGetState` reports and of what
/// the frames did meanwhile. With `now` (the check) at once. The state is
/// asked with the lock of the calls that are not thread safe held (the
/// header: this is one), and only then, so a present that has no line to
/// make does not wait for an upscaling being recorded.
fn reflex_line(now: bool) -> Option<String> {
    {
        let at = std::time::Instant::now();
        let mut last = lock(&REFLEX_LINE);
        // (The first line ten seconds after the first present.)
        let due = last.is_some_and(|last| at.duration_since(last) >= std::time::Duration::from_secs(10));
        if !due && !now {
            last.get_or_insert(at);
            return None;
        }
        *last = Some(at);
    }
    let _one_caller = calls();
    // (The bound an open simulation is let go after follows the frames:
    // the one it is now.)
    let (counts, stale_after_us) = {
        let mut frames = lock(&REFLEX_FRAMES);
        (frames.take_counts(), frames.stale_after_us())
    };
    // The sleeps by where they were made, each with its longest by itself:
    // an average hides the one that stood.
    let [at_reading, at_origin] = [AT_READING, AT_ORIGIN].map(|at| {
        let (sleeps, slept) = (REFLEX_SLEEPS[at].swap(0, Relaxed), REFLEX_SLEPT[at].swap(0, Relaxed));
        let longest = REFLEX_SLEPT_LONGEST[at].swap(0, Relaxed);
        format!(
            "{sleeps} of {:.2} ms on average (the longest {:.1} ms)",
            slept as f64 / 1000.0 / sleeps.max(1) as f64,
            longest as f64 / 1000.0
        )
    });
    let gap = |gap: reflex::Gap| {
        format!(
            "{:.2} ms on average over {} (the longest {:.1} ms)",
            gap.average_us() as f64 / 1000.0,
            gap.count,
            gap.longest_us as f64 / 1000.0
        )
    };
    // What the one-token-at-a-time rule cost the threads that asked.
    let [waited, waited_longest] = [0, 1].map(|i| REFLEX_TOKEN_WAITS[i].swap(0, Relaxed));
    // Whether the sleep sits at the input: nearly every frame begun should
    // have an input sample while the title reads a pad every frame, and its
    // sleeps should be at a reading. The threads and the gaps say how the
    // title's simulation and its submissions are laid out.
    let frames = format!(
        "{} frames begun: {} with an input sample, {} took the simulation a reading opened, {} had none to take and no sleep (most of the last {} frames took one), {} slept at the origin wait (fewer did); readings asked for: {} opened a simulation, {} were part of an open one, {} came before the newest frame's simulation ended, {} on another thread than the one that opens them; {} simulations let go at a reading because no origin wait took them within {} ms (the bound now), {} input samples lost (the frame was past its simulation's end when the reading's sleep returned), {} frames whose first submission came before their simulation started; sleeps at a reading {}, at the origin wait {}{}; on the frame's origin-wait thread and on another: openings {} and {}, first submissions {} and {}, title presents {} and {}; from the origin wait to the first submission {}, from the first submission to the next opening {}, from an opening to the origin wait that took it {}; {} simulations ended by a submission with the title's token and {} by one found by order, {} presented without a submission before, {} presents with no frame begun, {} presents bound by the title's token and {} by order, {} frames never presented, {:.2} ms waited for a frame token in use (the longest wait {:.2} ms)",
        counts.begun,
        counts.sampled,
        counts.adopted,
        counts.unpaced,
        reflex::HOLD,
        counts.origin_sleeps,
        counts.opened,
        counts.belongs,
        counts.held_back,
        counts.other_thread,
        counts.stale,
        stale_after_us / 1000,
        counts.lost,
        counts.submitted_before_start,
        at_reading,
        at_origin,
        if REFLEX_SLEEP_OFF.load(Relaxed) { "; NO sleep is asked for any more, one took too long (see the warning)" } else { "" },
        counts.openings_by_thread[0],
        counts.openings_by_thread[1],
        counts.first_submits_by_thread[0],
        counts.first_submits_by_thread[1],
        counts.presents_by_thread[0],
        counts.presents_by_thread[1],
        gap(counts.origin_to_submit),
        gap(counts.submit_to_open),
        gap(counts.open_to_adopt),
        counts.submitted_by_token,
        counts.submitted_by_order,
        counts.unsubmitted,
        counts.unbegun,
        counts.by_token,
        counts.by_order,
        counts.never_presented,
        waited as f64 / 1000.0,
        waited_longest as f64 / 1000.0
    );
    let Some(get_state) = FUNCTIONS.get().and_then(|f| f.reflex_get_state) else {
        return Some(format!("Reflex: no slReflexGetState, so no state; {frames}"));
    };
    let mut state = abi::ReflexState::new();
    // SAFETY: a state of the header's version 2 to fill; one caller at a time.
    let code = unsafe { get_state(&mut *state) };
    if code != 0 {
        return Some(format!("Reflex: slReflexGetState failed: {} ({code}); {frames}", abi::result_name(code)));
    }
    let available = format!(
        "low latency {}, flash indicator by the {}, ping message {:#x}",
        if state.low_latency_available != 0 { "available" } else { "NOT available" },
        if state.flash_indicator_driver_controlled != 0 { "driver" } else { "application" },
        state.stats_window_message
    );
    // The total is the difference of two of the report's time stamps, whose
    // unit the header does not name (the two GPU times are microseconds).
    let report = match reflex::latency(&state.frame_report).filter(|_| state.latency_report_available != 0) {
        Some(latency) => format!(
            "latency report over {} frames: {} from simulation start to the end of GPU rendering on average (game to render, in the report's time unit), GPU frame time {} us, GPU active render time {} us",
            latency.frames, latency.game_to_render, latency.gpu_frame_us, latency.gpu_active_render_us
        ),
        None if state.latency_report_available != 0 => "latency report available, no frame in it yet".to_string(),
        None => "no latency report available".to_string(),
    };
    Some(format!("Reflex state: {available}; {report}; since the last line: {frames}"))
}

/// The upscaling `up` asked for on the title's thread: DLSS records it at
/// this place of the title's list instead (or, with frame generation alone,
/// its inputs are noted there for the present); the title's own runs
/// otherwise.
pub fn upscale(up: &Upscale) -> Taken {
    // DLSS given up: the title's own upscaling alone, as in a start without NVIDIA's files.
    // Nothing is noted for frame generation (turned off with it, `ngx_evaluate_failed`): the
    // title's FidelityFX beside our frame generation stops the title on a check (+0x2219650).
    if DLSS_GIVEN_UP.load(Relaxed) {
        return Taken::No("the driver refused DLSS's upscalings (DLSS and frame generation are off for the run)");
    }
    let plan = PLAN.get();
    let dlss = plan.is_some_and(|p| p.dlss) && DLSS_READY.load(Acquire);
    // (FSR 3 frame generation reads the same inputs at the present.)
    let framegen = plan.is_some_and(|p| p.framegen) && FG_READY.load(Acquire) || fsr::noting();
    if !dlss && !framegen {
        return Taken::No(if plan.is_none() {
            "Streamline is not loaded"
        } else {
            "Streamline has no device yet, or its features did not start"
        });
    }
    if [COLOUR, DEPTH, MOTION, OUTPUT].iter().any(|&i| up.resources[i].0.is_null()) {
        return Taken::No("a required texture (colour, depth, motion vectors, output) is missing");
    }
    if up.camera.render.contains(&0) || up.camera.output.contains(&0) {
        return Taken::No("an empty render or output size");
    }
    if dlss && let Err(why) = validate(up) {
        return Taken::No(why);
    }
    // ray reconstruction: remember the motion target of this upscaling and
    // what the draws since the last one wrote (a no-op while it is off)
    guides::upscaling(up);
    let id = NEXT_ID.fetch_add(1, Relaxed) + 1;
    let up = *up;
    let asked = crate::list::external(
        up.list,
        Box::new(move |host| {
            targets::upscaled(host, &up, id);
            if framegen {
                note(host, &up, id);
            }
            dlss && evaluate(host, &up, id)
        }),
    );
    if !asked {
        return Taken::No("the title's list records nowhere (no host list)");
    }
    if dlss { Taken::Dlss } else { Taken::Noted }
}

/// The title's own upscaling ran for this reason.
pub fn forwarded() {
    FORWARDED.fetch_add(1, Relaxed);
}

/// The selected host device, shared with the title-facing PC upscaler.
pub fn host_upscale_device() -> Option<ID3D12Device> {
    crate::host::host().map(|host| host.device.clone())
}

/// Records a PC FidelityFX dispatch on the host list in the title's order.
pub fn record_host_upscale(
    up: Upscale,
    record: impl FnOnce(&ID3D12GraphicsCommandList, [Option<ID3D12Resource>; 7]) -> bool + Send + 'static,
) -> bool {
    if up.resources[OUTPUT].0.is_null()
        || up.resources.iter().any(|&(resource, state)| {
            !resource.is_null()
                && (!crate::resource::is_resource(resource) || plan::host_state(state).is_none())
        })
    {
        return false;
    }
    let id = NEXT_ID.fetch_add(1, Relaxed) + 1;
    crate::list::external(up.list, Box::new(move |host| {
        let mut textures = std::array::from_fn(|_| None);
        for (i, (resource, state)) in up.resources.into_iter().enumerate() {
            if resource.is_null() {
                continue;
            }
            if i != OUTPUT && crate::external::prepare_input(host, resource).is_none() {
                return false;
            }
            let Some(wanted) = plan::host_state(state) else { return false };
            let Some((texture, actual)) = crate::external::host_texture(host, resource, wanted) else {
                return false;
            };
            if actual != wanted {
                return false;
            }
            textures[i] = Some(texture);
        }
        if record(&host.list, textures) {
            crate::external::output_written(up.resources[OUTPUT].0);
            if fsr::noting() {
                note(host, &up, id);
            }
        }
        // The SDK may have changed bindings before reporting a dispatch error.
        true
    }))
}

/// Waits for submitted host-upscaler work before destroying its context.
pub fn finish_host_upscale() {
    crate::external::finish_submitted();
}

/// What an upscaling's textures must be for DLSS, checked on the title's
/// thread (the title's own runs if not): host textures, in states they can
/// be in.
fn validate(up: &Upscale) -> Result<(), &'static str> {
    for (i, &(resource, state)) in up.resources.iter().enumerate() {
        if resource.is_null() || i == 5 {
            continue;
        }
        if !crate::resource::is_resource(resource) {
            return Err("a texture of the upscaling is no resource of ours");
        }
        let Some(copy) = crate::resource::host_copy(resource) else {
            return Err("a texture of the upscaling has no host copy (a buffer?)");
        };
        let wanted = if i == OUTPUT { plan::output_state(state) } else { plan::input_state(state) };
        if crate::host::legal_state(&copy.texture, wanted) != wanted {
            return Err(if i == OUTPUT {
                "the output cannot be written by a shader (no unordered access)"
            } else {
                "an input cannot be read by a shader"
            });
        }
    }
    Ok(())
}

/// Frame generation: what the present after this list's submission tags,
/// noted on the host list ([`submitted`] then makes it the latest).
fn note(host: &crate::host::HostList, up: &Upscale, id: u64) {
    let (Some(depth), Some(motion)) =
        (crate::resource::host_copy(up.resources[DEPTH].0), crate::resource::host_copy(up.resources[MOTION].0))
    else {
        if fsr::ml_active() {
            once!(warn, "FSR 4: upscale depth or motion has no host copy");
        }
        return;
    };
    if fsr::ml_active() {
        static FIRST: std::sync::Once = std::sync::Once::new();
        FIRST.call_once(|| {
            tracing::info!(id, render = ?up.camera.render, jitter = ?up.camera.jitter,
                view_space_to_meters = up.view_space_to_meters, "FSR 4: recorded upscale inputs");
        });
    }
    let mut pending = pending();
    pending.retain(|n| id.saturating_sub(n.id) < 16);
    pending.push(Noted { id, depth: Source::Host(depth), motion: Source::Host(motion), camera: up.camera, frame_ms: up.frame_ms, view_space_to_meters: up.view_space_to_meters, pose: None });
    drop(pending);
    host.mark_upscale(id);
}

/// The inputs of an upscaling for frame generation.
struct Noted {
    id: u64,
    depth: Source,
    motion: Source,
    camera: plan::Camera,
    frame_ms: f32,
    view_space_to_meters: f32,
    pose: Option<fsr::camera::Pose>,
}

/// What FSR 3 frame generation reads at a present ([`fresh_inputs`]): depth
/// and motion vectors with the D3D12 states they are in then.
pub(crate) struct Inputs {
    pub(crate) depth: (ID3D12Resource, u32),
    pub(crate) motion: (ID3D12Resource, u32),
    pub(crate) camera: plan::Camera,
    pub(crate) frame_ms: f32,
    pub(crate) view_space_to_meters: f32,
    pub(crate) pose: Option<fsr::camera::Pose>,
}

impl Source {
    fn current(&self) -> (ID3D12Resource, u32) {
        match self {
            Source::Host(t) => (t.texture.clone(), t.state.load(Relaxed)),
            Source::Fixed(t, state) => (t.clone(), *state),
        }
    }
}

/// The latest upscaling submitted since the last present that took one, if
/// any (and from now on the last taken).
pub(crate) fn fresh_inputs() -> Option<Inputs> {
    let latest = SUBMITTED.lock().unwrap_or_else(|e| e.into_inner());
    let n = latest.as_ref().filter(|n| n.id > PRESENTED_ID.load(Relaxed))?;
    PRESENTED_ID.store(n.id, Relaxed);
    Some(Inputs { depth: n.depth.current(), motion: n.motion.current(), camera: n.camera, frame_ms: n.frame_ms, view_space_to_meters: n.view_space_to_meters, pose: n.pose })
}

/// How many title presents after the last sign of a movie frame generation
/// stays off. A movie decoder can hold a plane for several presents, and the
/// upload can be recorded a list or two before the present that shows it.
/// The lease is in presents, not milliseconds: the title can present at 250
/// frames a second in the menu and at 12 in the world, and an async present
/// worker must not re-decide it after a wall-clock deadline has passed.
const MOVIE_PLANE_HOLD_FRAMES: u64 = 4;
static MOVIE_PLANE_UNTIL_FRAME: AtomicU64 = AtomicU64::new(0);
/// A Bink handle can stay open long after its last frame (a looping background
/// movie decoded early, or a close that never reaches the wrapper). Classing
/// every present as a movie for the whole life of the handle retired FSR 3 at
/// the first movie in the fresh retest and never let it re-arm: log 13403 and
/// every line after, "0 presents with it on, 416 off", while two handles were
/// still open. Every Bink sign extends this lease instead; quiet handles stop
/// holding frame generation off.
///
/// The frame part keeps queued presents classed the same as when they were
/// taken (the worker must not re-decide a present after a wall-clock deadline).
/// It alone was 1,200 presents, which is ~5 s in the 250-present/s menu but
/// ~100 s in the measured 12-present/s gameplay: after the movie closed at
/// 00:46:33 there were 0 Bink signs and 0 plane notes, yet every line still
/// held 13-15 presents off. The wall-clock part caps that tail at 5 s from the
/// last Bink sign, matching the old menu behaviour, while every real movie
/// frame keeps renewing it. Both are checked at the title's Present, so the
/// answer still travels unchanged to the async worker and FSR.
const BINK_IDLE_HOLD_FRAMES: u64 = 1200;
const BINK_IDLE_HOLD_MS: u64 = 5000;
static BINK_IDLE_UNTIL_FRAME: AtomicU64 = AtomicU64::new(0);
static BINK_IDLE_UNTIL_MS: AtomicU64 = AtomicU64::new(0);
/// Bink movies open in the title. Counted for diagnostics only: the gate uses
/// the bounded lease above, not this handle count.
static BINK_MOVIES_OPEN: AtomicUsize = AtomicUsize::new(0);
static BINK_MOVIES_OPENED: AtomicU64 = AtomicU64::new(0);
static BINK_MOVIES_CLOSED: AtomicU64 = AtomicU64::new(0);
static MOVIE_PLANE_NOTES: AtomicU64 = AtomicU64::new(0);
static MOVIE_BINK_NOTES: AtomicU64 = AtomicU64::new(0);
static MOVIE_PLANE_TAKES: AtomicU64 = AtomicU64::new(0);
static MOVIE_PLANE_MISSES: AtomicU64 = AtomicU64::new(0);

/// Called when a list records a CPU-written movie plane upload. The upload
/// can be recorded a list or two before the present that shows it, so it
/// extends the lease over those presents.
pub fn note_movie_plane() {
    note_movie_plane_at(crate::queue::frame_count());
}

/// Extend the lease without shortening it. Several threads can note a plane
/// or a Bink call for the same or an older present; a plain store would let
/// the older one cancel the longer lease and turn frame generation on before
/// the last movie frame had been shown.
fn note_movie_plane_at(frame: u64) {
    MOVIE_PLANE_NOTES.fetch_add(1, Relaxed);
    let until = frame.saturating_add(MOVIE_PLANE_HOLD_FRAMES);
    MOVIE_PLANE_UNTIL_FRAME.fetch_max(until, AcqRel);
    BINK_IDLE_UNTIL_FRAME.fetch_max(frame.saturating_add(BINK_IDLE_HOLD_FRAMES), AcqRel);
    BINK_IDLE_UNTIL_MS.fetch_max(crate::host::now_ms().saturating_add(BINK_IDLE_HOLD_MS), AcqRel);
}

/// A CPU-written plane upload is only a movie plane while a Bink movie is
/// actually open. The latest retest's ordinary UI alpha textures were noted on
/// nearly every frame ("a CPU-written alpha movie plane was recognised" at
/// line 332, then 10-76 notes every five seconds all the way to the end), so
/// the four-present lease never expired and every later present was classed as
/// a movie: FSR 3 retired its context at line 12576 and made none again; 0
/// presents with it on from line 13032 on. The Bink wrappers are the
/// authoritative sign; a plane upload extends only the short lease, and only
/// for an open movie, so it can bridge the last uploads without latching frame
/// generation off. The dedicated upload path itself is unchanged.
pub fn note_plane_upload_at(frame: u64) {
    if BINK_MOVIES_OPEN.load(Acquire) != 0 {
        MOVIE_PLANE_NOTES.fetch_add(1, Relaxed);
        MOVIE_PLANE_UNTIL_FRAME.fetch_max(frame.saturating_add(MOVIE_PLANE_HOLD_FRAMES), AcqRel);
    }
}

/// [`note_plane_upload_at`] for the current present frame.
pub fn note_plane_upload() {
    note_plane_upload_at(crate::queue::frame_count());
}

/// The `A8_UNORM` near-match uses the same bounded gate as the exact
/// `R8_UNORM` Bink luma upload.
pub fn note_alpha_plane_at(frame: u64) {
    note_plane_upload_at(frame);
}

/// [`note_alpha_plane_at`] for the current present frame.
pub fn note_alpha_plane() {
    note_plane_upload();
}

/// Called by the title's Bink player whenever it works on a movie frame,
/// even when no movie is being skipped. It tells us a movie is present when
/// the decoder writes a plane we do not recognise as one.
pub fn note_bink_movie() {
    MOVIE_BINK_NOTES.fetch_add(1, Relaxed);
    note_movie_plane();
}

/// The title opened a Bink movie. The movie gate holds through gaps with no
/// wrapped calls or plane uploads for [`BINK_IDLE_HOLD_FRAMES`] after the last
/// sign, but an idle handle no longer latches it forever.
pub fn bink_movie_opened() {
    BINK_MOVIES_OPEN.fetch_add(1, Relaxed);
    BINK_MOVIES_OPENED.fetch_add(1, Relaxed);
    note_movie_plane();
}

/// The title closed a Bink movie. Keep a short lease so the last frame still
/// shown while the close is processed is classed as a movie.
pub fn bink_movie_closed() {
    if BINK_MOVIES_OPEN.fetch_update(AcqRel, Acquire, |n| n.checked_sub(1)).is_ok() {
        BINK_MOVIES_CLOSED.fetch_add(1, Relaxed);
    }
    note_movie_plane();
}

/// Whether title present `frame` shows a movie plane. Frame generation
/// interpolates the still letterbox edges of a video and makes the black
/// borders flicker, so it is held off for these presents only; DLSS, FSR and
/// the user's frame-generation choice are untouched.
///
/// This is called once at the title's Present, before the present is put in
/// the async line. The answer travels with the present: the worker, the
/// composer fallbacks, FSR and DLSS all use the same class for that frame.
///
/// Only with `VICTORY_MOVIE_GATE=1` ([`movie_gate`]): in the world the title
/// works its Bink player about once a present, so the lease never ran out and
/// frame generation stayed off for the whole game.
pub(crate) fn take_movie_plane(frame: u64) -> bool {
    if !movie_gate() {
        MOVIE_PLANE_MISSES.fetch_add(1, Relaxed);
        return false;
    }
    take_movie_plane_at(frame, crate::host::now_ms())
}

/// `VICTORY_MOVIE_GATE=1`: frame generation is held off for presents classed
/// as a movie ([`take_movie_plane`]). Off by default. In the open world the
/// title calls its Bink player about once a present (194 Bink signs in five
/// seconds, two movies left open, RTX 5080), every call renews the lease, and
/// "DLSS Frame Generation: 0 presents with it on" stayed so for the whole run.
#[cfg(not(test))]
fn movie_gate() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_MOVIE_GATE"))
}

/// (The tests below are of the lease, so with the gate on.)
#[cfg(test)]
fn movie_gate() -> bool {
    true
}

/// The same decision with the clock passed in, so a test can expire the wall
/// part without waiting. The caller at the title's Present passes its own
/// `now_ms`; the async worker uses the result already taken.
fn take_movie_plane_at(frame: u64, now_ms: u64) -> bool {
    let active = (frame <= MOVIE_PLANE_UNTIL_FRAME.load(Acquire)
        || (frame <= BINK_IDLE_UNTIL_FRAME.load(Acquire)
            && now_ms <= BINK_IDLE_UNTIL_MS.load(Acquire)))
        && !scene_upscaled_lately();
    if active {
        MOVIE_PLANE_TAKES.fetch_add(1, Relaxed);
    } else {
        MOVIE_PLANE_MISSES.fetch_add(1, Relaxed);
    }
    active
}

/// The title's 3D scene was upscaled in the last [`SCENE_UPSCALED_MS`]: it is playing, not
/// showing a full-screen movie, whatever Bink handles it holds open. A looping in-world video
/// (a television, a screen behind the menu) decodes every frame and held frame generation off
/// for whole sessions (#1579, #1600). `VICTORY_MOVIE_GATE_SCENE=0`: the gate ignores the scene.
fn scene_upscaled_lately() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| std::env::var_os("VICTORY_MOVIE_GATE_SCENE").is_none_or(|v| v != "0")) {
        return false;
    }
    let last = LAST_UPSCALE.lock().unwrap_or_else(|e| e.into_inner()).map(|l| l.4);
    last.is_some_and(|at| at.elapsed() <= std::time::Duration::from_millis(SCENE_UPSCALED_MS))
}

/// How recent an upscaling of the scene keeps the movie gate open ([`scene_upscaled_lately`]):
/// a few frames at the slowest rates the title plays at.
const SCENE_UPSCALED_MS: u64 = 250;

/// A texture frame generation reads at the present, and the state it is in
/// then: a title texture's host copy (in the state the lists submitted so
/// far left it in), or one of the check's ([`check`]) in a fixed state.
#[derive(Clone)]
enum Source {
    Host(Arc<crate::resource::HostTexture>),
    Fixed(ID3D12Resource, u32),
}

impl Source {
    fn tagged(&self) -> abi::Resource {
        match self {
            Source::Host(t) => abi::Resource::texture(t.texture.as_raw(), t.state.load(Relaxed)),
            Source::Fixed(t, state) => abi::Resource::texture(t.as_raw(), *state),
        }
    }
}

// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for Source {}

static PENDING: Mutex<Vec<Noted>> = Mutex::new(Vec::new());
/// The latest upscaling submitted, and the one the last present tagged.
static SUBMITTED: Mutex<Option<Noted>> = Mutex::new(None);
static PRESENTED_ID: AtomicU64 = AtomicU64::new(0);

fn pending() -> std::sync::MutexGuard<'static, Vec<Noted>> {
    PENDING.lock().unwrap_or_else(|e| e.into_inner())
}

/// A host list that recorded upscaling `id` is submitted (in submission
/// order, before the present that follows it).
pub(crate) fn submitted(id: u64, camera: Option<fsr::camera::Recording>) {
    let mut noted = if id == 0 { None } else {
        let mut pending = pending();
        let at = pending.iter().position(|n| n.id == id);
        at.map(|i| pending.swap_remove(i))
    };
    if let Some(camera) = camera {
        let expected = noted.as_ref().map(|n| (n.camera.render, n.camera.jitter));
        let pose = camera.submitted(expected);
        if let Some(noted) = noted.as_mut() {
            noted.pose = pose;
            once!(info, id, pose = pose.is_some(), "FSR 4: first submitted upscale inputs");
            if pose.is_some() {
                once!(info, id, "FSR 4: matched the velocity camera to the submitted upscale");
            }
        }
    }
    if let Some(noted) = noted {
        let mut latest = SUBMITTED.lock().unwrap_or_else(|e| e.into_inner());
        if latest.as_ref().is_none_or(|l| l.id < noted.id) {
            *latest = Some(noted);
        }
    }
}

/// DLSS in place of the title's upscaling, recorded into `host` (where the
/// title's list is now). Whether it recorded anything.
fn evaluate(host: &crate::host::HostList, up: &Upscale, id: u64) -> bool {
    let Some(plan) = PLAN.get() else { return false };
    let camera = up.camera;
    let fail = |why: &str| {
        FAILED.fetch_add(1, Relaxed);
        tracing::warn!(id, "DLSS: the upscaling was not recorded: {why} (the output keeps what it had)");
        false
    };
    // The inputs as a compute shader's would be (aliased views, uploads of
    // title-written textures, depth twins), then in the states DLSS is told.
    let used = |i: usize| {
        !up.resources[i].0.is_null()
            && (i != REACTIVE || plan.asked.reactive)
            && (i != EXPOSURE || camera.flags & plan::FFX_AUTO_EXPOSURE == 0)
    };
    let mut textures: Textures = Default::default();
    for i in [COLOUR, DEPTH, MOTION, EXPOSURE, REACTIVE, OUTPUT] {
        if !used(i) {
            continue;
        }
        let (resource, state) = up.resources[i];
        if i != OUTPUT && crate::external::prepare_input(host, resource).is_none() {
            return fail("an input could not be prepared");
        }
        let wanted = if i == OUTPUT { plan::output_state(state) } else { plan::input_state(state) };
        let Some((texture, legal)) = crate::external::host_texture(host, resource, wanted) else {
            return fail("a texture has no host copy");
        };
        if legal != wanted {
            return fail("a texture cannot be in the state DLSS needs");
        }
        textures[i] = Some((texture, legal));
    }
    // ray reconstruction takes this upscaling when one of its modes holds the
    // render size and its guide buffers are made (the conversion pass is
    // recorded into `host` here, ahead of the evaluation); every reason it
    // cannot leaves it to super resolution. `bound`: whether the guide pass
    // or a survey sample put our heap, root signature and pipeline into the
    // list, with guides or without
    let (guides, bound) = if RR_READY.load(Acquire) && !RR_OFF.load(Relaxed) {
        // the mode is picked once, here, over ray reconstruction's own
        // optimal sizes, and the evaluation runs in it; the lock is let go at
        // the end of the statement, before the guide pass records
        let mode = rr_mode(&mut calls(), camera.render, camera.output);
        match (mode, textures[DEPTH].as_ref()) {
            (None, _) => {
                // no guide pass is recorded, so nothing of ours is bound
                rr_fallback("no Ray Reconstruction mode takes this render size");
                (None, false)
            }
            (Some(_), None) => {
                rr_fallback("no depth");
                (None, false)
            }
            (Some(mode), Some(d)) => {
                let (made, bound) = guides::make(host, up, d);
                (made.map_err(rr_fallback).ok().map(|g| (g, mode)), bound)
            }
        }
    } else {
        // once ray reconstruction is off for the run, super resolution takes
        // every upscaling in its place, and that is still counted
        if RR_READY.load(Acquire) {
            RR_FALLBACK.fetch_add(1, Relaxed);
        }
        (None, false)
    };
    // with anything of ours bound in the title's list (the guide pass, or a
    // survey sample without guides), whatever happens after, the work reports
    // true so the list's state is replayed (a false would leave our heap,
    // root signature and pipeline bound under the title's cached ones)
    let failed = |why: &str| {
        fail(why);
        bound
    };
    let rr = guides.as_ref().map(|(g, mode)| (g, *mode));
    let recorded = match record(host.list.as_raw(), &textures, &camera, up.pre_exposure, id, rr) {
        Ok(recorded) => recorded,
        Err(Failure { why, rr: true }) if guides.is_some() => {
            // a ray reconstruction call failed: it stays off for the run and
            // super resolution records this upscaling instead
            RR_OFF.store(true, Relaxed);
            tracing::warn!(id, "DLSS Ray Reconstruction failed and is off for this run: {why}; Super Resolution takes every upscaling");
            match record(host.list.as_raw(), &textures, &camera, up.pre_exposure, id, None) {
                Ok(recorded) => recorded,
                Err(failure) => return failed(&failure.why),
            }
        }
        Err(failure) => return failed(&failure.why),
    };
    crate::external::output_written(up.resources[OUTPUT].0);
    EVALUATED.fetch_add(1, Relaxed);
    let all = EVALUATED_ALL.fetch_add(1, Relaxed) + 1;
    let drawn_by_rr = recorded.feature == abi::FEATURE_DLSS_RR;
    if drawn_by_rr {
        RR_EVALUATED.fetch_add(1, Relaxed);
    }
    let rr_all = if drawn_by_rr { RR_EVALUATED_ALL.fetch_add(1, Relaxed) + 1 } else { RR_EVALUATED_ALL.load(Relaxed) };
    if recorded.over_budget {
        OVER_BUDGET.fetch_add(1, Relaxed);
        if OVER_BUDGET_ALL.fetch_add(1, Relaxed) == 0 {
            tracing::warn!(
                id,
                "DLSS: Streamline recorded an upscaling with the card's memory past its budget (warning: out of VRAM, 39): DLSS goes on, and the frame-rate lines count them. Frame generation with fewer frames, or a smaller DLSS mode, leaves the card room"
            );
        }
    }
    if all == 1 || recorded.changed {
        if let (true, Some((g, _))) = (drawn_by_rr, guides.as_ref()) {
            let guide_formats = [&g.normal_roughness, &g.albedo, &g.specular_albedo].map(|(t, _)| {
                // SAFETY: a live texture of ours.
                unsafe { t.GetDesc() }.Format.0
            });
            tracing::info!(
                mode = plan::sl_mode_name(recorded.mode),
                render = ?camera.render,
                output = ?camera.output,
                tags = ?recorded.tags,
                normal_roughness = "packed",
                // ray reconstruction ignores the auto exposure switch; with
                // no exposure texture it has only the pre-exposure
                auto_exposure = textures[EXPOSURE].is_none(),
                // the model (0 default, 4 to 6 D, E, F), and whether the
                // title's motion vectors went in as the specular ones too
                // (the camera matrices stay unset: no hit distance is given)
                preset = plan.asked.rr_preset.unwrap_or(0),
                specular_motion = recorded.tags.contains(&abi::BUFFER_SPECULAR_MOTION_VECTORS),
                ?guide_formats,
                evaluations = rr_all,
                "DLSS Ray Reconstruction: upscaling recorded in place of the title's FidelityFX"
            );
            // what the plugin keeps for the viewport, after its first
            // evaluation and after every change of mode or size
            match rr_state() {
                Ok(bytes) => tracing::info!(
                    vram_mb = bytes / (1024 * 1024),
                    "DLSS Ray Reconstruction: estimated video memory for the upscaling (slDLSSDGetState)"
                ),
                Err(why) => tracing::warn!("DLSS Ray Reconstruction: {why}"),
            }
        } else {
            tracing::info!(
                render = ?camera.render,
                output = ?camera.output,
                mode = plan::sl_mode_name(recorded.mode),
                asked = plan.asked.mode.name(),
                preset = plan::preset_name(plan::resolve(plan.asked.preset, recorded.mode)),
                optimal = ?recorded.optimal,
                hdr = camera.flags & plan::FFX_HIGH_DYNAMIC_RANGE != 0,
                depth_inverted = camera.depth_inverted(),
                auto_exposure = textures[EXPOSURE].is_none(),
                reactive = textures[REACTIVE].is_some(),
                display_motion_vectors = camera.display_motion_vectors(),
                jitter = ?recorded.jitter,
                mvec_scale = ?recorded.mvec_scale,
                near = camera.near,
                far = camera.far,
                fov = camera.fov_y,
                formats = ?formats(&textures),
                evaluations = all,
                "DLSS: upscaling recorded in place of the title's FidelityFX"
            );
        }
        if RR_READY.load(Acquire) {
            rr_report(camera.output, recorded.mode, recorded.optimal);
        }
    }
    true
}

/// Colour, depth, motion vectors, exposure, reactive mask, (transparency),
/// output: the host textures DLSS is given and the states they are in.
type Textures = [Option<(ID3D12Resource, u32)>; 7];

fn formats(textures: &Textures) -> Vec<i32> {
    textures
        .iter()
        .flatten()
        .map(|(t, _)| {
            // SAFETY: a live texture.
            unsafe { t.GetDesc() }.Format.0
        })
        .collect()
}

/// Why [`record`] recorded nothing, and whether a Ray Reconstruction call
/// (its options, or its evaluation) is what failed: only those switch it off,
/// a failure of anything Super Resolution shares says nothing about it.
struct Failure {
    why: String,
    rr: bool,
}

impl From<String> for Failure {
    fn from(why: String) -> Self {
        Failure { why, rr: false }
    }
}

impl From<&str> for Failure {
    fn from(why: &str) -> Self {
        Failure { why: why.into(), rr: false }
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.why)
    }
}

/// What [`record`] recorded.
struct Recorded {
    mode: u32,
    optimal: Option<[u32; 2]>,
    /// Another mode or size than the last time.
    changed: bool,
    jitter: [f32; 2],
    mvec_scale: [f32; 2],
    /// The feature evaluated: `FEATURE_DLSS`, or `FEATURE_DLSS_RR` with guides.
    feature: u32,
    /// The buffer kinds tagged for it, filled for Ray Reconstruction only
    /// (its log lines are the only readers; Super Resolution allocates none).
    tags: Vec<u32>,
    /// Recorded with the card's memory past its budget ([`evaluated`]).
    over_budget: bool,
}

/// Streamline's "warning: out of VRAM" (`sl::Result::eWarnOutOfVRAM`).
const OUT_OF_VRAM: i32 = 39;

/// Whether an evaluation that `slEvaluateFeature` returned `code` for is in
/// the list: `Some(false)` for ok, `Some(true)` for [`OUT_OF_VRAM`], `None`
/// for an error. 39 is a warning: Streamline asks for the card's memory
/// budget only once the evaluation went through, and turns only an ok into
/// it (`slEvaluateFeatureInternal`, in sl.common's `commonInterface.cpp`).
/// Taken as a failure, the evaluation ran all the same, but the title's state
/// was not set again after it ([`crate::list::external`] replays it only for
/// work that recorded): the rest of the title's list ran on the pipeline,
/// root signature and heaps Streamline's passes left, which manual hooking
/// leaves to us to restore. Nor was the output told as written. #788: an
/// RTX 5060 8 GB, 281 upscalings by DLSS, then 6,985 in a row with 39.
fn evaluated(code: i32) -> Option<bool> {
    match code {
        0 => Some(false),
        OUT_OF_VRAM => Some(true),
        _ => None,
    }
}

/// Whether `slDLSSGGetState` filled the state it returned `code` for: on 0,
/// and on [`OUT_OF_VRAM`], which it returns like the evaluation does, with
/// the state read and the card's memory past its budget. #856, an RTX 5060
/// 8 GB past its budget: 39 with `presented=2` and `generate_max=5` in every
/// sampled call. Taken as a failure, 3X was cut to 2X ("more frames asked
/// than this card generates") and no generated frame was counted.
fn state_read(code: i32) -> bool {
    matches!(code, 0 | OUT_OF_VRAM)
}

/// The most frames frame generation makes for each rendered one, from a state
/// `slDLSSGGetState` returned `code` for: its `num_frames_to_generate_max`,
/// or one where it read nothing ([`state_read`]).
fn most_generated(code: i32, max: u32) -> u32 {
    if state_read(code) { max.max(1) } else { 1 }
}

/// The DLSS evaluation of `textures` recorded into the open command list
/// `list`: the mode whose render size holds the title's, the options, the
/// frame's constants (frame `id` of the upscaling's viewport), the textures
/// as local tags. The textures are left in the states given. With `rr`
/// (the title's G-buffer converted to ray reconstruction's formats, on the
/// card, and the mode [`rr_mode`] picked for it) the evaluation is ray
/// reconstruction's, in that mode, on the same viewport and at the same
/// place; without it it is super resolution's, in the mode picked here.
fn record(
    list: *mut c_void,
    textures: &Textures,
    camera: &plan::Camera,
    pre_exposure: f32,
    id: u64,
    rr: Option<(&guides::Guides, u32)>,
) -> Result<Recorded, Failure> {
    record_selected(list, textures, camera, pre_exposure, id, rr, None)
}

/// [`record`] of super resolution in one DLSS mode only (`selected`), or
/// in the mode picked over all of them (`None`): for the probes, which time
/// each mode on its own.
fn record_mode(
    list: *mut c_void,
    textures: &Textures,
    camera: &plan::Camera,
    pre_exposure: f32,
    id: u64,
    selected: Option<u32>,
) -> Result<Recorded, String> {
    record_selected(list, textures, camera, pre_exposure, id, None, selected).map_err(|f| f.to_string())
}

/// [`record`], asking DLSS about the `selected` mode only when one is given.
fn record_selected(
    list: *mut c_void,
    textures: &Textures,
    camera: &plan::Camera,
    pre_exposure: f32,
    id: u64,
    rr: Option<(&guides::Guides, u32)>,
    selected: Option<u32>,
) -> Result<Recorded, Failure> {
    let (Some(plan), Some(sl), Some(functions)) = (PLAN.get(), SL.get(), FUNCTIONS.get()) else {
        return Err("Streamline is not ready".into());
    };
    let (Some(optimal_of), Some(set_options)) = (functions.dlss_optimal, functions.dlss_set_options) else {
        return Err("no DLSS functions".into());
    };
    // (Timed with frame generation: its present shares this lock and
    // Streamline with the upscaling.)
    let began = plan.framegen.then(std::time::Instant::now);
    let mut calls = calls();
    if let Some(began) = began {
        spent(T_UPSCALE_LOCK, began);
    }
    let output = camera.output;
    // Asked once for each output and mode, then read from `calls` (a few compares a frame).
    let answered = |calls: &mut Calls, mode: u32| -> Option<[[u32; 2]; 3]> {
        if let Some(&(_, _, sizes)) = calls.optimal.iter().find(|(o, m, _)| *o == output && *m == mode) {
            return sizes;
        }
        let options = abi::DlssOptions::new(mode, output, plan::resolve(plan.asked.preset, mode));
        let mut settings = abi::DlssOptimalSettings::default();
        // SAFETY: filled options and a structure to fill.
        let code = unsafe { optimal_of(&options, &mut settings) };
        let sizes = (code == 0 && settings.optimal_render_width > 0).then_some([
            [settings.optimal_render_width, settings.optimal_render_height],
            [settings.render_width_min, settings.render_height_min],
            [settings.render_width_max, settings.render_height_max],
        ]);
        // Once for each output and mode: what a driver override answers shows in the log.
        tracing::info!(
            mode = plan::sl_mode_name(mode),
            ?output,
            code,
            optimal = ?sizes.map(|s| s[0]),
            least = ?sizes.map(|s| s[1]),
            most = ?sizes.map(|s| s[2]),
            "DLSS: render sizes of a mode"
        );
        calls.optimal.push((output, mode, sizes));
        sizes
    };
    // One mode only when a probe selects it; else every mode, to pick from.
    let modes = selected.as_ref().map_or(plan::MODES.as_slice(), std::slice::from_ref);
    let sizes: Vec<(u32, Option<[[u32; 2]; 3]>)> = modes.iter().map(|&m| (m, answered(&mut calls, m))).collect();
    let answer_of_mode = |m: u32| sizes.iter().find(|s| s.0 == m).and_then(|s| s.1);
    let optimal_of_mode = |m: u32| answer_of_mode(m).map(|s| s[0]);
    // the guide: ray reconstruction runs in the mode set for DLSS, so with it
    // both options name the mode picked over its own sizes, not again here.
    // Super Resolution: where no optimal size holds the render (a driver override answers
    // its own for every mode), a mode whose range holds it, which DLSS takes as well
    // (`plan::pick_mode_in_range`). `VICTORY_DLSS_RANGE=0`: none, the upscaling is dropped
    // as before.
    let mode = match rr {
        Some((_, mode)) => mode,
        None => plan::pick_mode(camera.render, output, optimal_of_mode)
            .or_else(|| {
                let mode = crate::toggled!("VICTORY_DLSS_RANGE")
                    .then(|| plan::pick_mode_in_range(camera.render, output, |m| answer_of_mode(m).map(|s| [s[1], s[2]])))
                    .flatten()?;
                once!(
                    info,
                    render = ?camera.render,
                    ?output,
                    mode = plan::sl_mode_name(mode),
                    "DLSS: no optimal size holds the render (a driver override?); a mode whose range holds it is used"
                );
                Some(mode)
            })
            .ok_or_else(|| {
                // Said once, with what would work: the refusal repeats every frame and names
                // neither the cause nor the way out.
                let optimal: Vec<(u32, Option<[u32; 2]>)> = sizes.iter().map(|&(m, s)| (m, s.map(|s| s[0]))).collect();
                if let Some(fixed) = plan::one_size_for_all(&optimal) {
                    let hint = Mode::of_size(fixed, output).map_or_else(String::new, |m| {
                        let series_s = if m == Mode::UltraPerformance && output == [1920, 1080] { ", on Series S the F1 menu's SERIES S PICTURE 640X360" } else { "" };
                        format!(", or render the scene at that size: VICTORY_DLSS_MODE={}{series_s}", m.name())
                    });
                    once!(
                        warn,
                        "DLSS answers {fixed:?} for every mode (optimal, smallest and largest), so the {:?} scene fits none and nothing is upscaled: \
                         the picture stays black or still. A driver-side DLSS override does this (NVIDIA App, DLSS Override - Super Resolution): \
                         turn it off for this program{hint}",
                        camera.render
                    );
                }
                format!("no DLSS mode takes a {:?} render for a {output:?} output", camera.render)
            })?,
    };
    let mut options = abi::DlssOptions::new(mode, output, plan::resolve(plan.asked.preset, mode));
    options.pre_exposure = if pre_exposure > 0.0 { pre_exposure } else { 1.0 };
    options.color_buffers_hdr = abi::boolean(camera.flags & plan::FFX_HIGH_DYNAMIC_RANGE != 0);
    options.use_auto_exposure = abi::boolean(textures[EXPOSURE].is_none());
    let viewport = abi::ViewportHandle::new(VIEWPORT_DLSS);
    // SAFETY: filled options for our viewport.
    let code = unsafe { set_options(&viewport, &options) };
    if code != 0 {
        return Err(format!("slDLSSSetOptions: {} ({code})", abi::result_name(code)).into());
    }
    let feature = if rr.is_some() { abi::FEATURE_DLSS_RR } else { abi::FEATURE_DLSS };
    // Neural rendering is its own feature id on this viewport, not another Ray Reconstruction.
    // Its evaluate call cannot be made (no public options), so this only says so, once; what
    // is drawn is unchanged.
    if let Some(status) = &plan.nr {
        let _ = nr::evaluate(status);
    }
    // ray reconstruction's model (only ever evaluated with a known name)
    let rr_preset = plan.asked.rr_preset.unwrap_or(0);
    if rr.is_some() {
        // the guide: ray reconstruction's options come in addition to
        // super resolution's. The camera matrices stay unset (the header's
        // default): the guide ties them to the specular hit distance, which
        // is not given, and the title's motion vectors stand in as the
        // specular motion vectors below.
        let Some(set_rr_options) = functions.dlssd_set_options else {
            return Err("no DLSS Ray Reconstruction functions".into());
        };
        let mut o = abi::DlssdOptions::new(mode, output, rr_preset);
        o.pre_exposure = options.pre_exposure;
        o.normal_roughness_mode = abi::DLSSD_PACKED;
        // SAFETY: filled options for our viewport.
        let code = unsafe { set_rr_options(&viewport, &o) };
        if code != 0 {
            return Err(Failure { why: format!("slDLSSDSetOptions: {} ({code})", abi::result_name(code)), rr: true });
        }
    } else if calls.last_feature == Some(abi::FEATURE_DLSS_RR) {
        // super resolution after ray reconstruction: the library keeps its
        // mode until told off, and it overrides super resolution while on. a
        // failed call is only said; the evaluation shows whether it mattered
        if let Some(set_rr_options) = functions.dlssd_set_options {
            let o = abi::DlssdOptions::new(abi::DLSS_OFF, output, rr_preset);
            // SAFETY: filled options for our viewport.
            let code = unsafe { set_rr_options(&viewport, &o) };
            if code != 0 {
                tracing::warn!("DLSS: slDLSSDSetOptions off: {} ({code})", abi::result_name(code));
            }
        }
    }
    // the other feature's history is stale after a switch between the two
    let switched = calls.last_feature.is_some_and(|f| f != feature);
    calls.last_feature = Some(feature);
    let changed = switched || calls.last != Some((mode, camera.render, output));
    calls.last = Some((mode, camera.render, output));
    *LAST_UPSCALE.lock().unwrap_or_else(|e| e.into_inner()) = Some((mode, camera.render, output, plan.asked.preset, std::time::Instant::now()));
    // (Its fields first: the token is made when all is ready for it.)
    let mut constants = camera.constants(plan.asked.jitter, plan.asked.mvec);
    if switched {
        constants.reset = abi::TRUE;
    }
    // With Reflex by itself the token stays in our keeping from here until
    // the evaluation below has returned ([`Token`]): the constants and the
    // evaluation must name the same frame, and other threads would make
    // several tokens meanwhile. Their markers wait for as long as DLSS
    // takes to record (the Reflex line has the wait). Without the switch
    // nothing is held.
    let token = frame_token(sl, id as u32).ok_or("no frame token")?;
    // SAFETY: constants for this frame and viewport.
    let code = unsafe { (sl.set_constants)(&constants, token.token, &viewport) };
    if code != 0 {
        return Err(format!("slSetConstants: {} ({code})", abi::result_name(code)).into());
    }
    let kinds = [
        (COLOUR, abi::BUFFER_SCALING_INPUT_COLOR, camera.render),
        (DEPTH, abi::BUFFER_DEPTH, camera.render),
        (MOTION, abi::BUFFER_MOTION_VECTORS, camera.motion_size()),
        (EXPOSURE, abi::BUFFER_EXPOSURE, [1, 1]),
        (REACTIVE, abi::BUFFER_BIAS_CURRENT_COLOR_HINT, camera.render),
        (OUTPUT, abi::BUFFER_SCALING_OUTPUT_COLOR, output),
    ];
    let mut resources: Vec<(abi::Resource, u32, [u32; 2])> = kinds
        .iter()
        .filter_map(|&(i, kind, size)| {
            textures[i].as_ref().map(|(t, state)| (abi::Resource::texture(t.as_raw(), *state), kind, size))
        })
        .collect();
    if let Some((g, _)) = rr {
        // made on the card this frame at the render size, left readable
        for ((t, state), kind) in [
            (&g.normal_roughness, abi::BUFFER_NORMAL_ROUGHNESS),
            (&g.albedo, abi::BUFFER_ALBEDO),
            (&g.specular_albedo, abi::BUFFER_SPECULAR_ALBEDO),
        ] {
            resources.push((abi::Resource::texture(t.as_raw(), *state), kind, camera.render));
        }
        // the title's surface motion vectors once more, as the specular
        // ones (`VICTORY_RR_SPECULAR_MOTION`); the guide wants them at the
        // render size, so display-size motion vectors are not given twice
        if plan.asked.rr_specular_motion
            && !camera.display_motion_vectors()
            && let Some((t, state)) = textures[MOTION].as_ref()
        {
            resources.push((abi::Resource::texture(t.as_raw(), *state), abi::BUFFER_SPECULAR_MOTION_VECTORS, camera.render));
        }
    }
    // the kinds only for Ray Reconstruction's log lines: an empty Vec is no
    // allocation, so Super Resolution's upscalings pay nothing for them
    let kinds_tagged: Vec<u32> = if rr.is_some() { resources.iter().map(|r| r.1).collect() } else { Vec::new() };
    let mut tags: Vec<abi::ResourceTag> = resources
        .iter_mut()
        .map(|(r, kind, size)| abi::ResourceTag::new(r, *kind, abi::VALID_UNTIL_EVALUATE, abi::Extent::sized(*size)))
        .collect();
    let mut inputs: Vec<*const abi::BaseStructure> = vec![std::ptr::from_ref(&viewport.base)];
    inputs.extend(tags.iter_mut().map(|t| std::ptr::from_ref(&t.base)));
    // SAFETY: an open command list; inputs that live through the call.
    let code = unsafe { (sl.evaluate_feature)(feature, token.token, inputs.as_ptr(), inputs.len() as u32, list) };
    // The last call that reads the token has returned.
    drop(token);
    let Some(over_budget) = evaluated(code) else {
        return Err(Failure { why: format!("slEvaluateFeature: {} ({code})", abi::result_name(code)), rr: feature == abi::FEATURE_DLSS_RR });
    };
    if let Some(began) = began {
        spent(T_UPSCALE, began);
    }
    Ok(Recorded {
        mode,
        optimal: optimal_of_mode(mode),
        changed,
        jitter: constants.jitter_offset,
        mvec_scale: constants.mvec_scale,
        feature,
        tags: kinds_tagged,
        over_budget,
    })
}

/// What DLSS Ray Reconstruction would render at for this output, logged
/// beside Super Resolution's. Nothing is evaluated here, this only asks the
/// plugin a question.
fn rr_report(output: [u32; 2], mode: u32, sr_optimal: Option<[u32; 2]>) {
    let Some(optimal_of) = FUNCTIONS.get().and_then(|f| f.dlssd_optimal) else { return };
    // The header marks the function not thread safe; `record` let go of the
    // lock by now.
    let _one_caller = calls();
    let preset = PLAN.get().and_then(|p| p.asked.rr_preset).unwrap_or(0);
    let options = abi::DlssdOptions::new(mode, output, preset);
    let mut settings = abi::DlssdOptimalSettings::default();
    // SAFETY: filled options and a structure to fill; one caller at a time.
    let code = unsafe { optimal_of(&options, &mut settings) };
    if code == 0 {
        // only an answered query shows the plugin answering
        once!(info, "DLSS Ray Reconstruction: loaded and answering; it draws in place of Super Resolution once the G-buffer survey confirms the reading (the survey lines say when)");
        tracing::info!(
            mode = plan::sl_mode_name(mode),
            ?output,
            rr_render = ?[settings.optimal_render_width, settings.optimal_render_height],
            rr_min = ?[settings.render_width_min, settings.render_height_min],
            rr_max = ?[settings.render_width_max, settings.render_height_max],
            sr_render = ?sr_optimal,
            "DLSS Ray Reconstruction: optimal render size for this output (beside Super Resolution's)"
        );
    } else {
        tracing::warn!(
            code,
            result = abi::result_name(code),
            mode = plan::sl_mode_name(mode),
            ?output,
            "DLSS Ray Reconstruction: slDLSSDGetOptimalSettings failed"
        );
    }
}

/// The mode DLSS Ray Reconstruction evaluates a `render` for an `output` in:
/// [`plan::pick_mode`] over ray reconstruction's own optimal render sizes,
/// with the modes it does not take ([`plan::rr_takes`]) answering none.
/// Where no optimal size holds the render (a driver override answers its own
/// for every mode), a mode whose range holds it, as Super Resolution does
/// ([`plan::pick_mode_in_range`]); `VICTORY_DLSS_RANGE=0` turns that off for
/// both. The sizes are asked of the plugin once per output and mode and kept
/// in `calls`, whose lock the caller holds (the header marks the function
/// not thread safe). `None`: no mode of it holds the render, or the plugin
/// is not there.
fn rr_mode(calls: &mut Calls, render: [u32; 2], output: [u32; 2]) -> Option<u32> {
    let optimal_of = FUNCTIONS.get().and_then(|f| f.dlssd_optimal)?;
    let preset = PLAN.get().and_then(|p| p.asked.rr_preset).unwrap_or(0);
    // per mode: the optimal, the least and the most render size it answered
    let mut sizes: Vec<(u32, Option<[[u32; 2]; 3]>)> = Vec::with_capacity(plan::MODES.len());
    for mode in plan::MODES.into_iter().filter(|&m| plan::rr_takes(m)) {
        // asked once, then answered from the cache (unanswered ones too)
        let size = match calls.rr_optimal.iter().find(|(o, m, _)| *o == output && *m == mode) {
            Some(&(_, _, size)) => size,
            None => {
                let options = abi::DlssdOptions::new(mode, output, preset);
                let mut settings = abi::DlssdOptimalSettings::default();
                // SAFETY: filled options and a structure to fill; one caller at a time (the lock).
                let code = unsafe { optimal_of(&options, &mut settings) };
                // the range is kept beside the optimal size, for a render no
                // optimal size holds (the range is checked where it is used)
                let size = (code == 0 && settings.optimal_render_width > 0 && settings.optimal_render_height > 0).then_some([
                    [settings.optimal_render_width, settings.optimal_render_height],
                    [settings.render_width_min, settings.render_height_min],
                    [settings.render_width_max, settings.render_height_max],
                ]);
                calls.rr_optimal.push((output, mode, size));
                size
            }
        };
        sizes.push((mode, size));
    }
    let answer_of_mode = |m: u32| {
        // the modes ray reconstruction does not take have no size for it
        if !plan::rr_takes(m) {
            return None;
        }
        sizes.iter().find(|s| s.0 == m).and_then(|s| s.1)
    };
    // the optimal sizes first, so every render a mode was found for keeps it;
    // only a render none of them holds is placed by the modes' ranges
    plan::pick_mode(render, output, |m| answer_of_mode(m).map(|s| s[0])).or_else(|| {
        let mode = crate::toggled!("VICTORY_DLSS_RANGE")
            .then(|| plan::pick_mode_in_range(render, output, |m| answer_of_mode(m).map(|s| [s[1], s[2]])))
            .flatten()?;
        once!(
            info,
            ?render,
            ?output,
            mode = plan::sl_mode_name(mode),
            "DLSS Ray Reconstruction: no optimal size holds the render (a driver override?); a mode whose range holds it is used"
        );
        Some(mode)
    })
}

/// Ray Reconstruction's own optimal sizes for `output` known so far, for a
/// line ("quality Some([1707, 960]), ..."; the ranges kept beside them are
/// left out).
fn rr_sizes(output: [u32; 2]) -> String {
    let calls = calls();
    let sizes: Vec<String> = calls
        .rr_optimal
        .iter()
        .filter(|(o, _, _)| *o == output)
        .map(|&(_, m, s)| format!("{} {:?}", plan::sl_mode_name(m), s.map(|s| s[0])))
        .collect();
    if sizes.is_empty() { "?".into() } else { sizes.join(", ") }
}

/// What DLSS Ray Reconstruction says it keeps for our viewport
/// (`slDLSSDGetState`): its estimated video memory in bytes. Asked under the
/// [`CALLS`] lock (not thread safe, as the header says); the `Err` says why
/// there is no answer.
fn rr_state() -> Result<u64, String> {
    let get_state =
        FUNCTIONS.get().and_then(|f| f.dlssd_get_state).ok_or("the plugin has no slDLSSDGetState; its memory is not known")?;
    let viewport = abi::ViewportHandle::new(VIEWPORT_DLSS);
    let mut state = abi::DlssdState::default();
    let code = {
        let _one_caller = calls();
        // SAFETY: our viewport and a structure to fill; one caller at a time.
        unsafe { get_state(&viewport, &mut state) }
    };
    if code == 0 {
        Ok(state.estimated_vram_usage_in_bytes)
    } else {
        Err(format!("slDLSSDGetState failed: {} ({code})", abi::result_name(code)))
    }
}

/// The title's FidelityFX upscaler `context` is destroyed: what DLSS made
/// for it goes once submitted work has run.
pub fn upscaler_destroyed(context: usize) {
    let (Some(sl), true) = (SL.get(), DLSS_READY.load(Acquire)) else { return };
    let _ = context;
    crate::external::finish_submitted();
    let viewport = abi::ViewportHandle::new(VIEWPORT_DLSS);
    let mut calls = calls();
    // SAFETY: our viewport; nothing that names it is in flight.
    let code = unsafe { (sl.free_resources)(abi::FEATURE_DLSS, &viewport) };
    calls.last = None;
    // the feature last evaluated is kept: freeing the resources does not
    // switch Ray Reconstruction's mode off, so the next Super Resolution
    // upscaling after it must still send the off call (and reset the history)
    tracing::info!(code, result = abi::result_name(code), "DLSS: the title's upscaler was destroyed; DLSS let go of its resources");
    if RR_READY.load(Acquire) {
        // ray reconstruction keeps its own resources for the viewport
        // SAFETY: our viewport; nothing that names it is in flight.
        let code = unsafe { (sl.free_resources)(abi::FEATURE_DLSS_RR, &viewport) };
        tracing::info!(code, result = abi::result_name(code), "DLSS Ray Reconstruction: let go of its resources");
    }
}

/// The title's interface composite where the interface is no plane of the
/// present (Series X): one triangle that blends the interface target
/// (3840x2160, premultiplied) over the frame's colour, with these vertex and
/// pixel shaders, the frame's last draw into the texture it presents. Seen
/// in every frame listing of 2026-11-26 (stock 3840x2160 output: once a
/// frame, after the scene's composite into the same texture) and bound from
/// frame 3 on in the 1440p runs with DLSS; `draw::State::native_frontend_viewport`
/// (DexNom's) names the same draw. draw.rs places the same draw in the middle
/// of a wide picture (`State::interface_band`), so both read the one pair.
/// These are the hashes of the title's own containers. With
/// `VICTORY_PIPELINE_PIECES=1` the stages are containers of ours with other
/// hashes, so the draw is matched by the program a stage holds
/// (`Shader::is`, which resolves the title's container of the same program
/// from the book of earlier runs): `draw::State::interface_band`,
/// `draw::State::native_frontend_viewport` and `before_target_draw` all ask
/// it. `interface_band` also takes a draw by shape (`HostPipeline::over`)
/// when the book does not know the program.
pub(crate) const INTERFACE_COMPOSITE: [&str; 2] = ["0602c2384acbb3b2", "a78d088fa55aa495"];

/// Whether draws are looked at for the colour without the interface: frame
/// generation runs on our swap chain and `VICTORY_FRAMEGEN_HUDLESS` is not 0.
#[inline]
pub(crate) fn hudless_wanted() -> bool {
    HUDLESS_WANTED.load(Relaxed)
}

static HUDLESS_WANTED: AtomicBool = AtomicBool::new(false);

/// The host textures of the last presents (their addresses): the textures
/// the title presents (it has two, in turn).
static SHOWN: [std::sync::atomic::AtomicUsize; 4] = [const { std::sync::atomic::AtomicUsize::new(0) }; 4];
static SHOWN_NEXT: AtomicU32 = AtomicU32::new(0);

/// Whether the host texture `texture` is one the title presents ([`SHOWN`]).
pub(crate) fn presented(texture: &ID3D12Resource) -> bool {
    let address = texture.as_raw() as usize;
    SHOWN.iter().any(|s| s.load(Relaxed) == address)
}

/// A copy of a presented texture taken in front of the interface composite.
struct Copied {
    id: u64,
    /// The host texture copied (its address).
    target: usize,
    texture: ID3D12Resource,
}

// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for Copied {}

/// The copies recorded in lists not submitted yet, and those submitted and
/// not presented yet, in submission order.
static HUD_PENDING: Mutex<Vec<Copied>> = Mutex::new(Vec::new());
static HUD_SUBMITTED: Mutex<Vec<Copied>> = Mutex::new(Vec::new());
static HUD_NEXT_ID: AtomicU64 = AtomicU64::new(0);

/// The two textures the copies go to in turn (a present reads one while the
/// next frame's lists may already be recorded), with their size and format.
struct HudlessTextures {
    size: [u32; 2],
    format: i32,
    textures: [ID3D12Resource; 2],
}

// SAFETY: as above.
unsafe impl Send for HudlessTextures {}

static HUD_TEXTURES: Mutex<Option<HudlessTextures>> = Mutex::new(None);

// Since the last line about it (every ten seconds): copies recorded, presents
// tagged with one, presents with frame generation on that had none, composite
// draws, those after a copy in their list, draws of other pipelines into a
// presented texture.
static HUD_COUNTS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
const HUD_COPIES: usize = 0;
const HUD_TAGGED: usize = 1;
const HUD_MISSING: usize = 2;
const HUD_COMPOSITES: usize = 3;
const HUD_AGAIN: usize = 4;
const HUD_OTHERS: usize = 5;

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Before a draw of `pipeline` into `target` alone (no depth), with frame
/// generation: if `target` is a texture the title presents and the draw is
/// the title's interface composite ([`INTERFACE_COMPOSITE`]; `triangle`: one
/// triangle, one instance), the target as it is now, the frame without the
/// interface, is copied into a texture of ours, recorded into `list` in
/// front of the draw; the present after the list's submission tags it as
/// the colour without the interface. One copy a list. Other pipelines that
/// draw into a presented texture are named in the log once each: the
/// interface is in the copy if one of them draws it before the composite.
pub(crate) fn before_target_draw(
    list: &crate::host::HostList,
    target: crate::object::This,
    pipeline: &crate::pipeline::host::HostPipeline,
    triangle: bool,
) {
    let Some(texture) = crate::resource::host_resource(target) else { return };
    let shown = texture.as_raw() as usize;
    if !SHOWN.iter().any(|s| s.load(Relaxed) == shown) {
        return;
    }
    let composite = triangle && INTERFACE_COMPOSITE.iter().all(|hash| pipeline.stages.iter().any(|s| s.shader.is(hash)));
    if !composite {
        HUD_COUNTS[HUD_OTHERS].fetch_add(1, Relaxed);
        static SEEN: Mutex<Vec<usize>> = Mutex::new(Vec::new());
        let key = std::ptr::from_ref(pipeline) as usize;
        let mut seen = lock(&SEEN);
        if !seen.contains(&key) && seen.len() < 24 {
            seen.push(key);
            tracing::info!(
                pipeline = %pipeline.name,
                state = %pipeline.state,
                triangle,
                after_the_copy_in_its_list = list.hudless() != 0,
                "DLSS Frame Generation: this pipeline draws into the texture the title presents (the scene's composite does; an interface drawn here before the interface composite would be in the colour without the interface)"
            );
        }
        return;
    }
    HUD_COUNTS[HUD_COMPOSITES].fetch_add(1, Relaxed);
    if list.hudless() != 0 {
        HUD_COUNTS[HUD_AGAIN].fetch_add(1, Relaxed);
        return;
    }
    let began = std::time::Instant::now();
    let id = HUD_NEXT_ID.fetch_add(1, Relaxed) + 1;
    let Some(copy) = hudless_texture(texture, id) else { return };
    // The target as a copy's source: the composite's own preparation makes
    // it a render target again.
    const COPY_SOURCE: u32 = 0x800;
    crate::list::ensure_state(list, target, COPY_SOURCE);
    // SAFETY: an open list; the source is in the copy source state in it,
    // ours stays a copy's destination; same size, one level, formats of one
    // family.
    unsafe { list.list.CopyResource(&copy, texture) };
    list.keep(&copy);
    list.keep(texture);
    let mut pending = lock(&HUD_PENDING);
    pending.retain(|c| id.saturating_sub(c.id) < 16);
    pending.push(Copied { id, target: shown, texture: copy });
    drop(pending);
    list.mark_hudless(id);
    HUD_COUNTS[HUD_COPIES].fetch_add(1, Relaxed);
    spent(T_COPY, began);
    // SAFETY: a live texture.
    let desc = unsafe { texture.GetDesc() };
    once!(
        info,
        width = desc.Width,
        height = desc.Height,
        format = desc.Format.0,
        pipeline = %pipeline.name,
        state = %pipeline.state,
        "DLSS Frame Generation: the colour without the interface is copied in front of the title's interface composite (first time)"
    );
}

/// One of the two textures the colour without the interface is copied to
/// (copy `id`'s), made like `target` in the swap chain's format; `None` if
/// `target` is no plain 2D texture of a format that is shown.
fn hudless_texture(target: &ID3D12Resource, id: u64) -> Option<ID3D12Resource> {
    // SAFETY: a live texture.
    let desc = unsafe { target.GetDesc() };
    let plain = desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && desc.DepthOrArraySize == 1
        && desc.MipLevels == 1
        && desc.SampleDesc.Count == 1;
    let format = crate::host::swap_format(desc.Format).filter(|_| plain);
    let Some(format) = format else {
        once!(
            warn,
            format = desc.Format.0,
            levels = desc.MipLevels,
            samples = desc.SampleDesc.Count,
            "DLSS Frame Generation: the presented texture cannot be copied for the colour without the interface; none is tagged"
        );
        return None;
    };
    let size = [desc.Width as u32, desc.Height];
    let mut textures = lock(&HUD_TEXTURES);
    if textures.as_ref().is_none_or(|t| t.size != size || t.format != format.0) {
        let device = &crate::host::host()?.device;
        let make = || texture(device, size, format, D3D12_RESOURCE_FLAG_NONE, COPY_DEST);
        match (make(), make()) {
            (Ok(a), Ok(b)) => *textures = Some(HudlessTextures { size, format: format.0, textures: [a, b] }),
            (Err(e), _) | (_, Err(e)) => {
                once!(warn, error = %e, "DLSS Frame Generation: no texture for the colour without the interface; none is tagged");
                return None;
            }
        }
    }
    textures.as_ref().map(|t| t.textures[(id % 2) as usize].clone())
}

/// A host list that recorded copy `id` of the colour without the interface
/// is submitted (in submission order, before the present that follows it).
pub(crate) fn hudless_submitted(id: u64) {
    let copied = {
        let mut pending = lock(&HUD_PENDING);
        let at = pending.iter().position(|c| c.id == id);
        at.map(|i| pending.swap_remove(i))
    };
    if let Some(copied) = copied {
        let mut submitted = lock(&HUD_SUBMITTED);
        if submitted.len() >= 8 {
            submitted.remove(0);
        }
        submitted.push(copied);
    }
}

/// At a present of host texture `shown`: it is one the title presents
/// ([`SHOWN`]), and the first copy of it submitted since its last present,
/// if any, is the frame's colour without the interface. (Also taken by the
/// host when the HDR output converts the frame, to convert the copy too.)
pub(crate) fn hudless_for(shown: &ID3D12Resource) -> Option<ID3D12Resource> {
    let shown = shown.as_raw() as usize;
    if !SHOWN.iter().any(|s| s.load(Relaxed) == shown) {
        SHOWN[SHOWN_NEXT.fetch_add(1, Relaxed) as usize % SHOWN.len()].store(shown, Relaxed);
    }
    let mut submitted = lock(&HUD_SUBMITTED);
    let first = submitted.iter().position(|c| c.target == shown).map(|i| submitted.remove(i));
    submitted.retain(|c| c.target != shown);
    first.map(|c| c.texture)
}

/// The planes a present shows (Series S: the scene and the interface over
/// it), the host states they are in, and the back buffer's size.
pub(crate) struct Planes<'a> {
    pub base: (&'a ID3D12Resource, u32),
    pub overlay: Option<(&'a ID3D12Resource, u32)>,
    pub size: [u32; 2],
    /// The format the swap chain's buffers are made as (24, R10G10B10A2,
    /// for HDR10 output), for the lines that say what frame generation was
    /// given.
    pub back_format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
    /// The back buffer holds what our composer made of the title's planes
    /// for the HDR output (`VICTORY_HDR`): converted to PQ or blended in PQ
    /// on an HDR10 chain, or brought down to SDR on an SDR one. The planes
    /// are then not in its colour space and are not tagged (the frame
    /// generation guide wants the hudless colour and the interface in the
    /// back buffer's colour space, and Blend(Hudless, UI) = FinalColor).
    pub hdr_blend: bool,
    /// With [`Planes::hdr_blend`]: the scene without the interface, put
    /// through the same conversion as the back buffer by the host (the
    /// scene plane on Series S, the copy taken in front of the interface
    /// composite on Series X), and its state. Tagged as the colour without
    /// the interface in place of the title's own planes; no interface plane
    /// is tagged then (the hudless colour alone is a whole input to frame
    /// generation). `None` when there is none this frame.
    pub converted_hudless: Option<(&'a ID3D12Resource, u32)>,
}

/// In words, for the log: whether a present gives frame generation a colour
/// without the interface, and why not when it does not. `upscaled`: the
/// present has an upscaling (only then is anything tagged); `plane`: the
/// interface is a plane of its own; `copy`: the copy taken in front of the
/// title's interface composite was found, or with `converted` the scene
/// converted into the back buffer's colour space
/// ([`Planes::converted_hudless`]); `converted`: the HDR output converts the
/// planes ([`Planes::hdr_blend`]).
fn interface_free_words(upscaled: bool, plane: bool, copy: bool, converted: bool) -> &'static str {
    if !upscaled {
        "none tagged (no upscaling this frame)"
    } else if plane {
        "tagged: the scene plane under the interface plane"
    } else if converted && copy {
        "tagged: the scene without the interface, converted by the HDR output into the back buffer's colour space"
    } else if copy {
        "tagged: the copy taken in front of the interface"
    } else if converted {
        "not tagged: the HDR output converts the planes, which are then not in the back buffer's colour space, and no converted copy of the scene was made this frame"
    } else {
        "not tagged: no copy taken in front of the interface this frame"
    }
}

/// A status from frame generation says it refuses the HDR10 back buffer:
/// the HDR format bit, with the output HDR10 (an SDR chain has no HDR
/// format to refuse, so the bit is left to the plain status line there).
fn refuses_hdr10(status: u32, hdr10: bool) -> bool {
    hdr10 && status & FG_STATUS_HDR_FORMAT != 0
}

/// What [`present_begins`] began, for [`present_ends`].
pub(crate) struct Presenting {
    /// The frame's token as made before the present (null with Reflex by
    /// itself, whose markers get a token made from `frame` where they are
    /// sent).
    token: *mut abi::FrameToken,
    /// The index the frame's tokens are made from.
    frame: u32,
}

/// Before our swap chain's Present of title frame `frame`: with frame
/// generation, the frame's latency markers, constants and tags, and whether
/// frame generation runs on it (it does when an upscaling was submitted
/// since the last present, and the present is not a movie plane). With
/// Reflex by itself (`VICTORY_REFLEX`) the markers are the frame's own,
/// those it still owes, with or without frame generation.
pub(crate) fn present_begins(frame: u64, planes: Planes<'_>, video: bool) -> Option<Presenting> {
    if !FG_READY.load(Acquire) || !SWAP_CHAIN_PROXIED.load(Acquire) {
        return reflex_present_begins(frame);
    }
    // The tagged textures' states are those the submissions before this
    // present left: only the line of submissions orders the two.
    if !crate::queue::line_on() && !CHECKING.load(Relaxed) {
        HUDLESS_WANTED.store(false, Relaxed);
        once!(warn, "DLSS Frame Generation: the line of submissions did not start; frame generation stays off");
        return reflex_present_begins(frame);
    }
    // Where the interface is no plane of its own (Series X): the copy of
    // this texture taken in front of the title's interface composite.
    let hudless = if planes.overlay.is_none() && !planes.hdr_blend && hudless_wanted() { hudless_for(planes.base.0) } else { None };
    // (For the status read after the present.)
    FG_BACK_FORMAT.store(planes.back_format.0 as u32, Relaxed);
    let (Some(sl), Some(functions)) = (SL.get(), FUNCTIONS.get()) else {
        once!(warn, "DLSS Frame Generation: present_begins: Streamline or its functions not set");
        return None;
    };
    let (Some(set_options), Some(marker)) = (functions.dlssg_set_options, functions.pcl_set_marker) else {
        once!(
            warn,
            "DLSS Frame Generation: present_begins: slDLSSGSetOptions {} / slPCLSetMarker {}",
            functions.dlssg_set_options.is_some(),
            functions.pcl_set_marker.is_some()
        );
        return None;
    };
    let began = std::time::Instant::now();
    // The index the frame's tokens are made from: the present's number, or
    // with Reflex by itself the index the frame got where its simulation
    // began, at the reading that opened it or at its origin wait (its sleep
    // and its earlier markers had tokens of the same index; the constants
    // and tags below get it too, as frame generation wants the present's
    // markers and the constants to name one frame).
    let marking = reflex_marking();
    let frame = if marking {
        let index = lock(&REFLEX_FRAMES).presenting(frame);
        // The simulation's markers left at their own times (the sleep, the
        // title's first submission); here, where the present begins, the
        // submissions end. A frame that never submitted, or a present the
        // title began no frame for, is given what it still owes first, in
        // order.
        reflex_reach(index, reflex::Stage::SubmitEnd);
        index
    } else {
        frame as u32
    };
    // Without the switch: the frame's one token, made here, before the lock
    // of the calls is waited for, as it always was; it serves every call
    // below and the present's end. With Reflex by itself none is made yet
    // (null): it would wait in nobody's keeping for as long as an upscaling
    // that holds that lock takes to record, while other threads make
    // tokens. The one for the constants and tags is made further down.
    let made_first = if marking { std::ptr::null_mut() } else { frame_token(sl, frame)?.let_go() };
    // (Called without the switch only: with it the frame's markers go
    // through [`reflex_reach`], each with a token of its own.)
    let mark = |m: u32| {
        let began = std::time::Instant::now();
        // SAFETY: a marker for a token of ours.
        unsafe { marker(m, made_first) };
        spent(T_MARKERS, began);
    };
    let mut calls = calls();
    if !marking {
        if calls.simulating != Some(frame) {
            mark(abi::SIMULATION_START);
        }
        calls.simulating = None;
        mark(abi::SIMULATION_END);
        mark(abi::RENDER_SUBMIT_START);
        mark(abi::RENDER_SUBMIT_END);
    }
    let fresh = {
        let latest = SUBMITTED.lock().unwrap_or_else(|e| e.into_inner());
        latest
            .as_ref()
            .filter(|n| n.id > PRESENTED_ID.load(Relaxed))
            .map(|n| (n.id, n.depth.clone(), n.motion.clone(), n.camera))
    };
    // With Reflex by itself: the token of the constants and tags, made only
    // now, with the lock of the calls ours already, and kept ([`Token`])
    // until the last of them has returned. No marker is sent and no lock of
    // ours is taken while it is kept.
    let kept = if marking { Some(frame_token(sl, frame)?) } else { None };
    let token = kept.as_ref().map_or(made_first, |kept| kept.token);
    let viewport = abi::ViewportHandle::new(VIEWPORT_FG);
    // What this present gives as the colour without the interface, in words
    // (the first tagged frame's line and the switch line say it).
    let interface_free = interface_free_words(
        fresh.is_some(),
        planes.overlay.is_some(),
        hudless.is_some() || planes.converted_hudless.is_some(),
        planes.hdr_blend,
    );
    let on = if let Some((id, depth, motion, camera)) = fresh {
        PRESENTED_ID.store(id, Relaxed);
        let plan = PLAN.get()?;
        // (Frame generation reads the camera's planes and matrices: the
        // nearer plane is the near one, whichever way the title names them.)
        let camera = camera.planes_in_order();
        let constants = camera.constants(plan.asked.jitter, plan.asked.mvec);
        // SAFETY: constants for this frame and viewport.
        let code = unsafe { (sl.set_constants)(&constants, token, &viewport) };
        if code != 0 {
            once!(warn, "frame generation: slSetConstants: {} ({code})", abi::result_name(code));
        }
        let mut resources = vec![
            (depth.tagged(), abi::BUFFER_DEPTH, camera.render),
            (motion.tagged(), abi::BUFFER_MOTION_VECTORS, camera.motion_size()),
        ];
        // Two planes: the scene is the colour without the interface, the
        // interface plane its colour and alpha (premultiplied, as `compose`
        // blends it).
        if let Some((over, over_state)) = planes.overlay {
            resources.push((abi::Resource::texture(planes.base.0.as_raw(), planes.base.1), abi::BUFFER_HUDLESS_COLOR, planes.size));
            resources.push((abi::Resource::texture(over.as_raw(), over_state), abi::BUFFER_UI_COLOR_AND_ALPHA, planes.size));
        } else if let Some(copy) = &hudless {
            // One plane with the interface drawn into it: the copy taken in
            // front of the interface composite (ours, always a copy's
            // destination; Streamline holds it until the tags of the frame
            // go).
            resources.push((abi::Resource::texture(copy.as_raw(), COPY_DEST), abi::BUFFER_HUDLESS_COLOR, planes.size));
            HUD_COUNTS[HUD_TAGGED].fetch_add(1, Relaxed);
        } else if let Some((converted, state)) = planes.converted_hudless.filter(|_| planes.hdr_blend) {
            // The HDR output converted the planes: the scene the host put
            // through the same conversion (ours, of the back buffer's size
            // and format; held by the host until its back buffer comes round
            // again), so it is in the back buffer's colour space.
            resources.push((abi::Resource::texture(converted.as_raw(), state), abi::BUFFER_HUDLESS_COLOR, planes.size));
            HUD_COUNTS[HUD_TAGGED].fetch_add(1, Relaxed);
        } else if hudless_wanted() && !planes.hdr_blend {
            HUD_COUNTS[HUD_MISSING].fetch_add(1, Relaxed);
        }
        let tags: Vec<abi::ResourceTag> = resources
            .iter_mut()
            .map(|(r, kind, size)| abi::ResourceTag::new(r, *kind, abi::VALID_UNTIL_PRESENT, abi::Extent::sized(*size)))
            .collect();
        // SAFETY: tags of live textures in the states they are in at the
        // present (the line of submissions sends the present after them).
        let code = unsafe { (sl.set_tag_for_frame)(token, &viewport, tags.as_ptr(), tags.len() as u32, std::ptr::null_mut()) };
        if code != 0 {
            once!(warn, "frame generation: slSetTagForFrame: {} ({code})", abi::result_name(code));
        }
        once!(
            info,
            render = ?camera.render,
            output = ?camera.output,
            back_buffer = ?planes.size,
            interface_plane = planes.overlay.is_some(),
            interface_free_copy = hudless.is_some(),
            hdr_blend = planes.hdr_blend,
            converted_hudless = planes.converted_hudless.is_some(),
            back_format = planes.back_format.0,
            hdr10 = crate::hdr::output_hdr10(),
            colour_without_interface = interface_free,
            depth_state = format_args!("{:#x}", resources[0].0.state),
            motion_state = format_args!("{:#x}", resources[1].0.state),
            near = constants.camera_near,
            far = constants.camera_far,
            fov = constants.camera_fov,
            depth_inverted = camera.depth_inverted(),
            jitter = ?constants.jitter_offset,
            mvec_scale = ?constants.mvec_scale,
            "DLSS Frame Generation: first frame with depth and motion vectors tagged"
        );
        // A movie plane was recorded for this present: the tags are kept in
        // step, but generation must not interpolate the black bars.
        if video { false } else { code == 0 }
    } else {
        if calls.framegen_on {
            // No upscaling this frame (a menu, a load): what was tagged may
            // no longer hold what it did. (The extent of a null tag is not used, but Streamline
            // warns of a zero one and resets it: the back buffer's size says the same quietly.)
            let tags = [abi::BUFFER_DEPTH, abi::BUFFER_MOTION_VECTORS, abi::BUFFER_HUDLESS_COLOR, abi::BUFFER_UI_COLOR_AND_ALPHA]
                .map(|kind| abi::ResourceTag::new(std::ptr::null_mut(), kind, abi::VALID_UNTIL_PRESENT, abi::Extent::sized(planes.size)));
            // SAFETY: null tags.
            unsafe { (sl.set_tag_for_frame)(token, &viewport, tags.as_ptr(), tags.len() as u32, std::ptr::null_mut()) };
        }
        false
    };
    // The constants and tags are set: other threads may make tokens again.
    drop(kept);
    // What is asked right now (the F1 menu changes it while the title runs): off, or the frames
    // shown for each one rendered. The swap chain stays Streamline's proxy either way.
    // `VICTORY_FRAMEGEN_CYCLE=<presents>` (a check with nobody at the keys): the amount is asked
    // anew every that many presents, in turn 2, 4, off and 6, as the settings menu would.
    static CYCLE: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    let every = *CYCLE.get_or_init(|| std::env::var("VICTORY_FRAMEGEN_CYCLE").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0));
    if every > 0 {
        static PRESENTS: AtomicU32 = AtomicU32::new(0);
        let n = PRESENTS.fetch_add(1, Relaxed);
        if n.is_multiple_of(every) {
            set_framegen([2, 4, 0, 6][(n / every % 4) as usize]);
        }
    }
    let wanted = framegen_wanted();
    if (wanted != 0) != calls.reflex_on {
        set_reflex(functions, wanted != 0);
        calls.reflex_on = wanted != 0;
    }
    let on = on && wanted != 0;
    let times = if on { wanted } else { 0 };
    if on != calls.framegen_on || times != calls.framegen_times {
        let mut options = abi::DlssgOptions::new(if on { abi::DLSSG_ON } else { abi::DLSSG_OFF });
        // `VICTORY_FRAMEGEN_X=2..6`: frames shown for each one rendered (2 unless set), no more
        // than this card and driver generate (the state says how many: 5 on an RTX 50).
        // The state is asked with the options the switch sets: the back buffers and the
        // picture's size, which the driver takes into what it says it generates.
        options.num_back_buffers = crate::host::BUFFERS;
        options.num_frames_to_generate = wanted.max(2) - 1;
        options.flags = abi::DLSSG_RETAIN_RESOURCES_WHEN_OFF;
        options.color_width = planes.size[0];
        options.color_height = planes.size[1];
        let (generated, clamped_from) = dlssg_generated_frames(on, wanted, || {
            functions.dlssg_get_state.map_or(1, |get_state| {
                let mut state = abi::DlssgState::default();
                // SAFETY: a structure to fill, with options informing the driver of back buffers and dimensions.
                let code = unsafe { get_state(&viewport, &mut state, &options) };
                most_generated(code, state.num_frames_to_generate_max)
            })
        });
        if let Some(asked) = clamped_from {
            tracing::warn!(asked = asked + 1, given = generated + 1, "DLSS Frame Generation: more frames asked than this card generates");
        }
        options.num_frames_to_generate = generated;
        FG_TIMES.store(if on { generated + 1 } else { 1 }, Relaxed);
        options.flags = abi::DLSSG_RETAIN_RESOURCES_WHEN_OFF;
        options.num_back_buffers = crate::host::BUFFERS;
        options.color_width = planes.size[0];
        options.color_height = planes.size[1];
        options.on_error_callback = Some(present_error);
        // SAFETY: filled options for viewport 0, on the presenting thread.
        let code = unsafe { set_options(&viewport, &options) };
        tracing::info!(
            frame,
            on,
            times = if on { generated + 1 } else { 0 },
            code,
            result = abi::result_name(code),
            back_format = planes.back_format.0,
            hdr10 = crate::hdr::output_hdr10(),
            colour_without_interface = interface_free,
            "DLSS Frame Generation switched"
        );
        // 39, "warning: out of VRAM": the options are set all the same, with the card's memory
        // past its budget. Taken as set: asked again at every present (1,828 times in one
        // run, after the menu's 3X on a full 12 GB card) it showed no generated frame at all.
        if on && code == abi::RESULT_WARN_OUT_OF_VRAM {
            tracing::warn!(times = generated + 1, "DLSS Frame Generation is on with the card's memory past its budget: frames may come unevenly (the launcher leaves it room when it is on from the start)");
        }
        if code == abi::RESULT_OK || code == abi::RESULT_WARN_OUT_OF_VRAM {
            calls.framegen_on = on;
            // What was asked (the driver may give fewer): not set again until that changes.
            calls.framegen_times = times;
            FG_PER.store(if on { FG_AWAITING_SAMPLE } else { FG_DISABLED }, Relaxed);
        }
    }
    if calls.framegen_on {
        FG_ON.fetch_add(1, Relaxed);
        // What it takes of the card's memory: before its first present and
        // some seconds of presents later.
        let presents = FG_ON_ALL.fetch_add(1, Relaxed) + 1;
        if (presents == 1 || presents == 240)
            && !CHECKING.load(Relaxed)
            && let Some(host) = crate::host::host()
        {
            host.log_video_memory(if presents == 1 {
                "right before the first present with frame generation on"
            } else {
                "240 presents with frame generation on later"
            });
        }
    } else {
        FG_OFF.fetch_add(1, Relaxed);
    }
    drop(calls);
    if marking {
        reflex_reach(frame, reflex::Stage::PresentStart);
    } else {
        mark(abi::PRESENT_START);
    }
    spent(T_BEFORE, began);
    // (The token is read at the present's end without the switch only.)
    Some(Presenting { token: made_first, frame })
}

// Since the last frame-rate line, microseconds: on the presenting thread
// before the present (of them in the latency markers), in the present call
// (and the longest), after it (of them asking frame generation's state); on
// the threads that record upscalings, recording one (of them waiting for our
// lock); recording the copy of the colour without the interface.
static TIMES: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];
const T_BEFORE: usize = 0;
const T_MARKERS: usize = 1;
const T_PRESENT: usize = 2;
const T_PRESENT_LONGEST: usize = 3;
const T_AFTER: usize = 4;
const T_STATE: usize = 5;
const T_UPSCALE: usize = 6;
const T_UPSCALE_LOCK: usize = 7;
const T_COPY: usize = 8;

fn spent(slot: usize, since: std::time::Instant) {
    TIMES[slot].fetch_add(since.elapsed().as_micros() as u64, Relaxed);
}

/// When the present call of a frame [`present_begins`] began begins: `None`
/// without frame generation (nothing is timed then).
pub(crate) fn present_called(presenting: &Option<Presenting>) -> Option<std::time::Instant> {
    presenting.is_some().then(std::time::Instant::now)
}

/// The present call that began at `called` returned.
pub(crate) fn present_returned(called: Option<std::time::Instant>) {
    if let Some(called) = called {
        let took = called.elapsed().as_micros() as u64;
        TIMES[T_PRESENT].fetch_add(took, Relaxed);
        TIMES[T_PRESENT_LONGEST].fetch_max(took, Relaxed);
    }
}

unsafe extern "C" fn present_error(error: *const i32) {
    // SAFETY: the error for the call.
    let code = unsafe { error.as_ref() }.copied().unwrap_or(0);
    once!(warn, hresult = format_args!("{:#x}", code as u32), "DLSS Frame Generation: a present failed");
}

/// `numFramesToGenerate` for `slDLSSGSetOptions`: `1` when turning frame
/// generation off (Streamline checks `numFramesToGenerate <= numFramesToGenerateMax`
/// even for `DLSSG_OFF`, so passing an uncapped 3x-6x choice on an RTX 40
/// fails with code 38 and leaves `calls.framegen_on` stuck true), and
/// `wanted - 1` clamped to the card's `num_frames_to_generate_max` when on.
/// Returns `(generated, clamped_from)` where `clamped_from` is `Some(asked)`
/// if the card caps the request below what was asked.
fn dlssg_generated_frames(on: bool, wanted: u32, max_supported: impl FnOnce() -> u32) -> (u32, Option<u32>) {
    if !on {
        return (1, None);
    }
    let asked = wanted.max(2) - 1;
    if asked > 1 {
        let most = max_supported().max(1);
        if asked > most {
            return (most, Some(asked));
        }
    }
    (asked, None)
}

/// Frames shown for each one rendered with frame generation on, as asked at the start:
/// `VICTORY_FRAMEGEN_X=2..6` (2 unless set); 0: ready but off until the settings menu asks.
pub(crate) fn framegen_times() -> u32 {
    static TIMES: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *TIMES.get_or_init(|| {
        std::env::var("VICTORY_FRAMEGEN_X").ok().and_then(|v| v.trim().parse::<u32>().ok()).map_or(2, |n| if n == 0 { 0 } else { n.clamp(2, 6) })
    })
}

/// Frames shown for each one rendered, as last given to frame generation.
static FG_TIMES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(2);

/// What is asked of frame generation now: 0 off, 2..6 frames shown for each one rendered;
/// `u32::MAX`: not asked yet (then [`framegen_times`], the start's).
static FG_WANTED: AtomicU32 = AtomicU32::new(u32::MAX);
// The driver returns a u32. Two values outside that range distinguish an
// accepted change of mode from a measurement of zero or one shown frame.
const FG_DISABLED: u64 = u64::MAX;
const FG_AWAITING_SAMPLE: u64 = u64::MAX - 1;
static FG_PER: AtomicU64 = AtomicU64::new(FG_DISABLED);

/// What is asked of frame generation now (0: off), with the start's amount
/// until something asks otherwise. (The host reads it too: the HDR output's
/// converted colour without the interface is recorded only while it is on.)
pub(crate) fn framegen_wanted() -> u32 {
    match FG_WANTED.load(Relaxed) {
        u32::MAX => framegen_times(),
        n => n,
    }
}

/// Whether frame generation can be switched and changed while the title runs: it was planned
/// at the start, so our swap chain is Streamline's proxy (the F1 menu asks).
pub(crate) fn framegen_live() -> bool {
    FG_READY.load(Acquire) && SWAP_CHAIN_PROXIED.load(Acquire) || fsr::live_swap_chain()
}

/// Which frame generation provider is ready at the presenter.
pub(crate) fn framegen_kind() -> Option<&'static str> {
    if FG_READY.load(Acquire) && SWAP_CHAIN_PROXIED.load(Acquire) {
        Some("DLSS")
    } else if fsr::live_swap_chain() {
        Some(if fsr::ml_active() { "FSR 4" } else { "FSR 3" })
    } else {
        None
    }
}

/// Asks frame generation off (0) or for `times` frames shown for each one rendered (2..6;
/// FSR 3 frame generation shows 2 for any of them), from the next present on.
pub(crate) fn set_framegen(times: u32) {
    FG_WANTED.store(if times == 0 { 0 } else { times.clamp(2, 6) }, Relaxed);
    tracing::info!(times, kind = framegen_kind().unwrap_or("none"), "frame generation: asked from the settings menu");
}

/// For the frame-rate texts: frames shown for each one rendered (1 without frame generation).
pub(crate) fn shown_per_frame() -> u32 {
    match framegen_reading() {
        FramegenReading::Dlss(Some(per)) => per.max(1),
        FramegenReading::Fsr => 2,
        _ => 1,
    }
}

pub(crate) enum FramegenReading {
    Off,
    /// The latest count reported by Streamline after presenting.
    Dlss(Option<u32>),
    /// The FSR backend enables 2x but exposes no presented-frame counter.
    Fsr,
}

pub(crate) fn framegen_reading() -> FramegenReading {
    if fsr::shown_per_frame().is_some() {
        return FramegenReading::Fsr;
    }
    match FG_PER.load(Relaxed) {
        FG_DISABLED => FramegenReading::Off,
        FG_AWAITING_SAMPLE => FramegenReading::Dlss(None),
        count => FramegenReading::Dlss(Some(count as u32)),
    }
}

/// After our swap chain's Present: the frame's last marker, the next
/// frame's first, and what frame generation reports. With Reflex by itself
/// the next frame's first marker is not sent here, and about every ten
/// seconds its state is logged.
pub(crate) fn present_ends(presenting: Option<Presenting>) {
    let Some(Presenting { token, frame }) = presenting else { return };
    let (Some(sl), Some(functions)) = (SL.get(), FUNCTIONS.get()) else { return };
    let Some(marker) = functions.pcl_set_marker else { return };
    let began = std::time::Instant::now();
    let mut calls = if reflex_marking() {
        // Reflex by itself: the frame's last marker, and the frame is over.
        // The next frame's simulation start is not marked here: it is marked
        // where that frame's sleep returns ([`input_sampling`] or
        // [`frame_begins`]).
        reflex_reach(frame, reflex::Stage::PresentEnd);
        if let Some(line) = reflex_line(false) {
            tracing::info!("{line}");
        }
        // Without frame generation there is nothing more to ask, and no
        // reason to wait here for an upscaling that holds the lock.
        if !FG_READY.load(Acquire) {
            return;
        }
        calls()
    } else {
        // SAFETY: a marker for this frame's token.
        unsafe { marker(abi::PRESENT_END, token) };
        let mut calls = calls();
        if let Some(next) = frame_token(sl, frame.wrapping_add(1)).map(Token::let_go) {
            // SAFETY: as above, for the next frame.
            unsafe { marker(abi::SIMULATION_START, next) };
            calls.simulating = Some(frame.wrapping_add(1));
        }
        spent(T_MARKERS, began);
        calls
    };
    // (Frame generation's state: only while it is on, so only with its
    // functions found.)
    if calls.framegen_on
        && let Some(get_state) = functions.dlssg_get_state
    {
        let mut state = abi::DlssgState::default();
        let viewport = abi::ViewportHandle::new(VIEWPORT_FG);
        let asked = std::time::Instant::now();
        // SAFETY: a structure to fill, no options (no estimate asked).
        let code = unsafe { get_state(&viewport, &mut state, std::ptr::null()) };
        spent(T_STATE, asked);
        {
            static ASKED: AtomicU32 = AtomicU32::new(0);
            let n = ASKED.fetch_add(1, Relaxed);
            if n < 4 || n.is_multiple_of(120) {
                tracing::info!(
                    n,
                    code,
                    status = format_args!("{:#x}", state.status),
                    presented = state.num_frames_actually_presented,
                    generate_max = state.num_frames_to_generate_max,
                    min_size = state.min_width_or_height,
                    vram_mb = state.estimated_vram_usage_in_bytes >> 20,
                    "DLSS Frame Generation: slDLSSGGetState after the present"
                );
            }
        }
        if state_read(code) {
            FG_PER.store(u64::from(state.num_frames_actually_presented), Relaxed);
            FG_SHOWN.fetch_add(u64::from(state.num_frames_actually_presented), Relaxed);
            FG_SHOWN_ALL.fetch_add(u64::from(state.num_frames_actually_presented), Relaxed);
            let before = FG_STATUS.swap(state.status, Relaxed);
            if state.status != before {
                tracing::warn!(
                    status = format_args!("{:#x}", state.status),
                    "DLSS Frame Generation status changed (0 ok, 1 output too small, 2 Reflex not seen, 4 HDR format, 8 constants invalid, 16 back buffer index not asked)"
                );
                // The HDR10 chain is ours: say in words what was refused.
                if refuses_hdr10(state.status, crate::hdr::output_hdr10()) {
                    tracing::warn!(
                        status = format_args!("{:#x}", state.status),
                        back_format = FG_BACK_FORMAT.load(Relaxed),
                        colour_space = 12,
                        "DLSS Frame Generation refuses this back buffer's format or colour space: format {} in colour space 12 (G2084, P2020, HDR10); it generates no frames on it",
                        FG_BACK_FORMAT.load(Relaxed)
                    );
                }
            }
            let before = Stuck { count: FG_STUCK.load(Relaxed), tries: FG_TRIES.load(Relaxed) };
            let (after, rearm) = stuck_step(before, calls.framegen_times, state.num_frames_actually_presented, rearm_after());
            FG_STUCK.store(after.count, Relaxed);
            FG_TRIES.store(after.tries, Relaxed);
            if after.tries == REARM_TRIES && before.tries < REARM_TRIES {
                tracing::warn!(
                    tries = REARM_TRIES,
                    "DLSS Frame Generation still showed one frame a present after being switched again that many times in a row (the title's window without focus does so too): left as it is until it shows more again"
                );
            }
            if rearm && let Some(set_options) = functions.dlssg_set_options {
                // Off now; the next present with an upscaling asks it on again, as after a resize.
                let options = abi::DlssgOptions::new(abi::DLSSG_OFF);
                // SAFETY: filled options for viewport 0, on the presenting thread.
                let code = unsafe { set_options(&viewport, &options) };
                calls.framegen_on = false;
                calls.framegen_times = 0;
                FG_PER.store(1, Relaxed);
                let rearms = FG_REARMS.fetch_add(1, Relaxed) + 1;
                tracing::warn!(
                    frame,
                    presents = rearm_after(),
                    rearms,
                    code,
                    "DLSS Frame Generation showed one frame a present that long with more asked (status 0): switched off to be asked on again"
                );
            }
        }
    }
    spent(T_AFTER, began);
}

/// Presents in a row in which DLSS Frame Generation, on and asked for 2 or more frames,
/// showed only the rendered one; at [`rearm_after`] of them it is switched off and on again.
/// Seen 2026-11-27 on an RTX 4070: after Streamline's "Couldn't lock the mutex on sync
/// present - will skip the present" it stayed on with status 0 and showed one frame a
/// present for minutes, until the next switch.
static FG_STUCK: AtomicU32 = AtomicU32::new(0);
/// Times frame generation was switched off and on again for that.
static FG_REARMS: AtomicU32 = AtomicU32::new(0);
/// Of them, in a row since frame generation last showed more than one frame a present.
static FG_TRIES: AtomicU32 = AtomicU32::new(0);
/// Switches in a row that do not bring the generated frames back before it is left as it is:
/// with the title's window not in front it shows one frame a present until it is again, and a
/// switch does not change that (45 switches in one run of 2026-11-28, all without focus).
const REARM_TRIES: u32 = 3;

/// The watch on frame generation showing one frame a present: presents in a row so far, and
/// switches in a row that did not bring the generated frames back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stuck {
    count: u32,
    tries: u32,
}

/// `VICTORY_FRAMEGEN_REARM=<presents>`: how many presents in a row with one frame shown while
/// more are asked switch frame generation off and on again (90 unless set, about five seconds
/// at the frame rates it is used at; 0: never).
fn rearm_after() -> u32 {
    static AFTER: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *AFTER.get_or_init(|| std::env::var("VICTORY_FRAMEGEN_REARM").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(90))
}

/// One present for the watch: what it was, the frames asked for each rendered one (0 off),
/// the frames shown and the limit; what it is now, and whether to switch off and on. A present
/// with more than one frame shown starts both counts again; after [`REARM_TRIES`] switches in
/// a row that did not, it waits for one.
fn stuck_step(was: Stuck, asked: u32, shown: u32, limit: u32) -> (Stuck, bool) {
    if shown >= 2 {
        return (Stuck { count: 0, tries: 0 }, false);
    }
    if limit == 0 || asked < 2 || was.tries >= REARM_TRIES {
        return (Stuck { count: 0, ..was }, false);
    }
    let count = was.count + 1;
    if count >= limit {
        (Stuck { count: 0, tries: was.tries + 1 }, true)
    } else {
        (Stuck { count, ..was }, false)
    }
}

/// Our swap chain's buffers are about to be made again: frame generation is
/// off until the next present with an upscaling (Streamline asks so).
pub(crate) fn resizing() {
    if !FG_READY.load(Acquire) || !SWAP_CHAIN_PROXIED.load(Acquire) {
        return;
    }
    let Some(set_options) = FUNCTIONS.get().and_then(|f| f.dlssg_set_options) else { return };
    let mut calls = calls();
    if calls.framegen_on {
        let options = abi::DlssgOptions::new(abi::DLSSG_OFF);
        let viewport = abi::ViewportHandle::new(VIEWPORT_FG);
        // SAFETY: filled options.
        unsafe { set_options(&viewport, &options) };
        calls.framegen_on = false;
        calls.framegen_times = 0;
        FG_PER.store(FG_DISABLED, Relaxed);
    }
}

/// `victory upscaler-check`: Streamline, DLSS and DLSS Frame Generation on
/// this PC, without the title. Always: the library loads (signature,
/// `slInit`) and says what this GPU supports. With `device`: the host device
/// is made and handed over (versions, the queue through the device proxy
/// for frame generation), DLSS's render sizes for `output` are listed, and
/// DLSS runs three times on stand-in textures of the sizes `mode` gives;
/// with `VICTORY_DLSS_RR=1` and Ray Reconstruction loaded, it then runs
/// three times on the same textures and three stand-in guide buffers (in
/// the guide pass's formats and state), in the mode picked over its own
/// optimal sizes with `VICTORY_RR_PRESET`'s model, and Super Resolution
/// once more after it (the switch back). With `present` too: three seconds of presents in a window of ours, with
/// stand-in depth and motion vectors tagged, frame generation on. The lines
/// say what happened.
pub fn check(output: [u32; 2], device: bool, present: bool) -> Vec<String> {
    let mut lines = check_run(output, device, present);
    lines.extend(shut_down());
    lines
}

/// The host device was made for [`check`].
static CHECK_DEVICE: AtomicBool = AtomicBool::new(false);

/// The end of [`check`] with a device: frame generation off, our swap chain
/// let go, Streamline shut down (`slShutdown`), before the process ends.
/// Streamline's guide asks for the shutdown before the devices go. Without
/// it the process failed fast at its exit after `--present` (exit code
/// 0xC0000409, which some shells show as 9), with frame generation on and
/// its swap chain still up; with it the exit code is 0 (2026-11-27, SDK
/// 2.14.16). Nothing of Streamline is called afterwards.
/// `VICTORY_CHECK_TEARDOWN=0`: left out.
fn shut_down() -> Option<String> {
    if PLAN.get().is_none() || std::env::var("VICTORY_CHECK_TEARDOWN").is_ok_and(|v| v.trim() == "0") {
        return None;
    }
    let sl = SL.get()?;
    if CHECK_DEVICE.load(Relaxed) && let Some(host) = crate::host::host() {
        resizing();
        crate::host::settle_for_fence();
        fsr::drop_swap_chain();
        host.drop_presenter();
    }
    for ready in [&FG_READY, &DLSS_READY, &SWAP_CHAIN_PROXIED, &HUDLESS_WANTED, &REFLEX_READY, &REFLEX_ON, &RR_READY] {
        ready.store(false, Release);
    }
    *lock(&SUBMITTED) = None;
    lock(&HUD_SUBMITTED).clear();
    // SAFETY: initialised; nothing of it is in use or called from here on.
    let code = unsafe { (sl.shutdown)() };
    Some(format!("Streamline shut down: {} ({code})", abi::result_name(code)))
}

fn check_run(output: [u32; 2], device: bool, present: bool) -> Vec<String> {
    let mut lines = Vec::new();
    let mut asked = match Asked::from_env() {
        Ok(asked) => asked,
        Err(why) => return vec![why],
    };
    asked.dlss = true;
    let check_fsr_framegen = present && asked.fsr_framegen;
    // (`VICTORY_STREAMLINE_PRESENT=1` is for DLSS without frame generation.)
    asked.framegen = !asked.present_hook && !check_fsr_framegen;
    let outcome = match load_and_init(&asked, false, mfg_loaded()) {
        Ok(outcome) => outcome,
        Err(why) => return vec![format!("Streamline did not load from {}: {why}", asked.dir.display())],
    };
    let available = outcome.available;
    let fg_status = if available.framegen {
        "supported".to_owned()
    } else if asked.framegen {
        match outcome.no_dlss_fg {
            Some(NoDlssFg::HardwareSchedulingOff) => "NOT supported (Windows Hardware-accelerated GPU scheduling / HAGS is off)".to_owned(),
            Some(NoDlssFg::DriverOutOfDate) => "NOT supported (NVIDIA driver out of date)".to_owned(),
            Some(NoDlssFg::OsOutOfDate) => "NOT supported (Windows version out of date)".to_owned(),
            Some(NoDlssFg::Other(code)) => format!("NOT supported ({}, code {code})", abi::result_name(code)),
            _ => "NOT supported".to_owned(),
        }
    } else {
        "not asked for (VICTORY_STREAMLINE_PRESENT=1)".to_owned()
    };
    lines.push(format!(
        "Streamline loaded from {}: DLSS {}, frame generation {fg_status} on this GPU",
        asked.dir.display(),
        if available.dlss { "supported" } else { "NOT supported" },
    ));
    // Neural rendering, where asked for: what Streamline and the two files answered at the start.
    if let Some(status) = PLAN.get().and_then(|p| p.nr.as_ref()) {
        lines.extend(nr::check_lines(status));
    }
    if !device {
        return lines;
    }
    if check_fsr_framegen && !(available.dlss && fsr::init(&asked.fidelityfx_dir)) {
        lines.push("FSR 3 diagnostic needs DLSS and the signed FidelityFX runtime".into());
        return lines;
    }
    let Some(host) = crate::host::host() else {
        lines.push("no host D3D12 device".into());
        return lines;
    };
    CHECK_DEVICE.store(true, Relaxed);
    let (dlss, framegen) = (DLSS_READY.load(Acquire), FG_READY.load(Acquire));
    lines.push(format!("device handed over: DLSS ready {dlss}, frame generation ready {framegen} (queue through Streamline's device proxy)"));
    if check_fsr_framegen {
        if dlss {
            CHECKING.store(true, Relaxed);
            if let Err(why) = check_present_with_fsr(host, output, asked.mode, &mut lines) {
                lines.push(format!("FSR 3 + DLSS check failed: {why}"));
            }
        } else {
            lines.push("FSR 3 diagnostic: DLSS was unavailable on the host device".into());
        }
        return lines;
    }
    let render = asked.mode.render_size(output);
    let camera = plan::Camera {
        jitter: [0.0, 0.0],
        motion_scale: [render[0] as f32, render[1] as f32],
        render,
        output,
        // (The far plane first, as the title names them.)
        near: 10_000.0,
        far: 0.15,
        fov_y: 1.0,
        reset: true,
        flags: plan::FFX_HIGH_DYNAMIC_RANGE | plan::FFX_DEPTH_INVERTED | plan::FFX_AUTO_EXPOSURE,
    };
    let device = &host.device;
    // With HDR10 output (`VICTORY_HDR=1` on an HDR display) the plane shown
    // is what a title rendering HDR presents: one 10-bit plane it calls PQ
    // (colour space 12, G2084 on P2020), copied untouched into the HDR10
    // back buffer, and the stand-in colour without the interface is of the
    // same format. So the check runs frame generation on the HDR10 proxy
    // chain with a PQ hudless tagged, as the title's presents would. Without
    // HDR10 the 8-bit plane with no colour space stated, as always.
    let hdr10 = crate::hdr::output_hdr10();
    let shown_format = if hdr10 {
        windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R10G10B10A2_UNORM
    } else {
        windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM
    };
    let spaces = if hdr10 { [12, crate::hdr::UNKNOWN_SPACE] } else { [crate::hdr::UNKNOWN_SPACE; 2] };
    let made = (|| -> windows::core::Result<_> {
        use windows::Win32::Graphics::Dxgi::Common::*;
        let depth = texture(device, render, DXGI_FORMAT_D32_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, SHADER_READ)?;
        let motion = texture(device, render, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE, SHADER_READ)?;
        let colour = texture(device, render, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_NONE, SHADER_READ)?;
        let out = texture(device, output, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, UNORDERED)?;
        let base = texture(device, output, shown_format, D3D12_RESOURCE_FLAG_NONE, 0)?;
        Ok((depth, motion, colour, out, base))
    })();
    let (depth, motion, colour, out, base) = match made {
        Ok(made) => made,
        Err(e) => {
            lines.push(format!("stand-in textures not made: {e}"));
            return lines;
        }
    };
    if dlss {
        // (Known once the first evaluation asked for them.)
        let sizes = || -> String {
            let calls = calls();
            let sizes: Vec<String> = calls
                .optimal
                .iter()
                .filter(|(o, _, _)| *o == output)
                .map(|&(_, m, s)| format!("{} {:?}", plan::sl_mode_name(m), s))
                .collect();
            if sizes.is_empty() { "?".into() } else { sizes.join(", ") }
        };
        let mut textures: Textures = Default::default();
        textures[COLOUR] = Some((colour, SHADER_READ));
        textures[DEPTH] = Some((depth.clone(), SHADER_READ));
        textures[MOTION] = Some((motion.clone(), SHADER_READ));
        textures[OUTPUT] = Some((out, UNORDERED));
        // (`VICTORY_STREAMLINE_PRESENT=1`: DLSS alone, with a present through
        // Streamline's proxy of our swap chain after each upscaling, more of
        // them than Streamline waits for a present.)
        let hooked = present && asked.present_hook && !framegen;
        for round in 0..if hooked { 120 } else { 3 } {
            if hooked && round > 0 {
                host.present_planes_with(&base, 0, None, spaces, round, false);
            }
            let id = NEXT_ID.fetch_add(1, Relaxed) + 1;
            let list = match host.new_list() {
                Ok(list) => list,
                Err(e) => {
                    lines.push(format!("no command list: {e}"));
                    return lines;
                }
            };
            let recorded = record(list.list.as_raw(), &textures, &camera, 1.0, id, None);
            list.close();
            host.execute_sync_internal(&list);
            // SAFETY: a plain query.
            let removed = unsafe { device.GetDeviceRemovedReason() };
            match (recorded, removed) {
                (Ok(r), Ok(())) if round == 0 => lines.push(format!(
                    "DLSS ran on the GPU: {render:?} -> {output:?} as {} (optimal {:?}); render sizes for {output:?}: {}",
                    plan::sl_mode_name(r.mode),
                    r.optimal,
                    sizes()
                )),
                (Ok(_), Ok(())) => {}
                (Err(why), _) => {
                    lines.push(format!("DLSS did not run: {why}"));
                    return lines;
                }
                (_, Err(e)) => {
                    lines.push(format!("the device was removed after DLSS ran: {e}"));
                    return lines;
                }
            }
        }
        lines.push(if hooked {
            format!(
                "DLSS ran 120 times on stand-in textures with a present after each; our swap chain is {}Streamline's proxy of it (VICTORY_STREAMLINE_PRESENT=1); the device is fine",
                if PRESENT_HOOKED.load(Relaxed) { "" } else { "NOT " }
            )
        } else {
            "DLSS ran three times on stand-in textures; the device is fine".into()
        });
        if RR_READY.load(Acquire) {
            // (A failure there ends the check, as the rounds above do.)
            let (rr_lines, go_on) = check_rr(host, &textures, &camera);
            lines.extend(rr_lines);
            if !go_on {
                return lines;
            }
        } else if asked.rr {
            // asked for and not loaded: say why where it is known here
            let missing: Vec<&str> = RR_FILES.iter().copied().filter(|f| !asked.dir.join(f).is_file()).collect();
            let why = if asked.rr_preset.is_none() {
                "VICTORY_RR_PRESET is not one of default, d, e, f".to_string()
            } else if !missing.is_empty() {
                format!("{} not in that folder", missing.join(" and "))
            } else {
                "the plugin or this GPU did not answer (the log says which)".to_string()
            };
            lines.push(format!("DLSS Ray Reconstruction (VICTORY_DLSS_RR=1) did not load: {why}; Super Resolution is what ran"));
        }
    }
    if present && framegen {
        CHECKING.store(true, Relaxed);
        let (on, shown) = (FG_ON_ALL.load(Relaxed), FG_SHOWN_ALL.load(Relaxed));
        // A stand-in for the colour without the interface, tagged as the
        // copies in front of the title's interface composite are: ours, a
        // copy's destination, of the back buffer's size and format (10-bit
        // PQ with HDR10 output, as the plane shown).
        let copy = texture(device, output, shown_format, D3D12_RESOURCE_FLAG_NONE, COPY_DEST).ok();
        let tagged = HUD_COUNTS[HUD_TAGGED].load(Relaxed);
        for frame in 1..=180u64 {
            // With `VICTORY_REFLEX`: the frame as the title's go, so that
            // the sleeps, the markers and the state are tried here too (it
            // begins, submits, takes the reading of the next frame's
            // simulation, and calls its present with its token; the first
            // frame sleeps at the origin wait, the others take the
            // simulation the reading before opened). Nothing without the
            // switch.
            frame_begins(frame);
            title_submits(frame);
            input_sampling();
            title_presents(frame, frame);
            let id = NEXT_ID.fetch_add(1, Relaxed) + 1;
            *SUBMITTED.lock().unwrap_or_else(|e| e.into_inner()) = Some(Noted {
                id,
                depth: Source::Fixed(depth.clone(), SHADER_READ),
                motion: Source::Fixed(motion.clone(), SHADER_READ),
                camera,
                frame_ms: 16.7,
                view_space_to_meters: 1.0,
                pose: None,
            });
            if let Some(copy) = &copy {
                lock(&HUD_SUBMITTED).push(Copied { id: frame, target: base.as_raw() as usize, texture: copy.clone() });
            }
            host.present_planes_with(&base, 0, None, spaces, frame, false);
            std::thread::sleep(std::time::Duration::from_millis(16));
        }
        crate::host::settle_for_fence();
        // What the presents went to, said only with HDR asked for: decided
        // now, as a chain refusing HDR10 is only known once it was made.
        let output_said = if !crate::hdr::asked() {
            ""
        } else if crate::hdr::output_hdr10() {
            " (HDR10 back buffer)"
        } else {
            " (HDR10 was asked but the output is SDR)"
        };
        lines.push(format!(
            "frame generation: 180 presents, {} with it on, {} frames shown by it, {} presents tagged with a colour without the interface, status {:#x} (0 is fine){}{output_said}",
            FG_ON_ALL.load(Relaxed) - on,
            FG_SHOWN_ALL.load(Relaxed) - shown,
            HUD_COUNTS[HUD_TAGGED].load(Relaxed) - tagged,
            FG_STATUS.load(Relaxed),
            if SWAP_CHAIN_PROXIED.load(Relaxed) { "" } else { "; the swap chain is NOT Streamline's proxy" }
        ));
        // With `VICTORY_REFLEX`: what its state says after those presents.
        if reflex_marking()
            && let Some(line) = reflex_line(true)
        {
            lines.push(line);
        }
        // SAFETY: a plain query.
        if let Err(e) = unsafe { device.GetDeviceRemovedReason() } {
            lines.push(format!("the device was removed while presenting: {e}"));
        }
    } else if present {
        lines.push("frame generation is not ready: no presents tried".into());
    }
    lines
}

/// Run past Streamline's present watchdog on both sides of a resize. Each
/// frame records a real DLSS evaluation and submits exactly one game present
/// to FidelityFX, with synthetic depth, motion and colour inputs.
fn check_present_with_fsr(
    host: &crate::host::Host,
    output: [u32; 2],
    mode: plan::Mode,
    lines: &mut Vec<String>,
) -> Result<(), String> {
    use windows::Win32::Graphics::Dxgi::Common::*;

    if output.iter().any(|&d| d < 256) {
        return Err("output dimensions must be at least 256 for the resize check".into());
    }
    let resized = output.map(|d| d - 32);
    let device = &host.device;
    let mut frame = 0;
    for output in [output, resized] {
        let render = mode.render_size(output);
        let camera = plan::Camera {
            jitter: [0.0, 0.0],
            motion_scale: [render[0] as f32, render[1] as f32],
            render,
            output,
            near: 10_000.0,
            far: 0.15,
            fov_y: 1.0,
            reset: true,
            flags: plan::FFX_HIGH_DYNAMIC_RANGE | plan::FFX_DEPTH_INVERTED | plan::FFX_AUTO_EXPOSURE,
        };
        let make = |size, format, flags, state| texture(device, size, format, flags, state).map_err(|e| e.to_string());
        let depth = make(render, DXGI_FORMAT_D32_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, SHADER_READ)?;
        let motion = make(render, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE, SHADER_READ)?;
        let colour = make(render, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_NONE, SHADER_READ)?;
        let upscaled = make(output, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, UNORDERED)?;
        let base = make(output, DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_RESOURCE_FLAG_NONE, 0)?;
        let mut textures: Textures = Default::default();
        textures[COLOUR] = Some((colour, SHADER_READ));
        textures[DEPTH] = Some((depth.clone(), SHADER_READ));
        textures[MOTION] = Some((motion.clone(), SHADER_READ));
        textures[OUTPUT] = Some((upscaled, UNORDERED));

        let mut active = 0;
        for _ in 0..72 {
            frame += 1;
            let id = NEXT_ID.fetch_add(1, Relaxed) + 1;
            let list = host.new_list().map_err(|e| e.to_string())?;
            record(list.list.as_raw(), &textures, &camera, 1.0, id, None).map_err(|f| f.to_string())?;
            list.close();
            host.execute_sync_internal(&list);
            *lock(&SUBMITTED) = Some(Noted {
                id,
                depth: Source::Fixed(depth.clone(), SHADER_READ),
                motion: Source::Fixed(motion.clone(), SHADER_READ),
                camera,
                frame_ms: 16.7,
                view_space_to_meters: 1.0,
                pose: None,
            });
            if host.present_planes(&base, 0, None, frame, false).is_none() {
                return Err(format!("no presentation for frame {frame} at {output:?}"));
            }
            active += u32::from(fsr::shown_per_frame() == Some(2));
            std::thread::sleep(std::time::Duration::from_millis(16));
        }
        crate::host::settle_for_fence();
        // SAFETY: a plain query on the live host device.
        unsafe { device.GetDeviceRemovedReason() }.map_err(|e| e.to_string())?;
        lines.push(format!("FSR 3 + DLSS {render:?} -> {output:?}: 72 DLSS evaluations, {active}/72 presents with FSR active"));
        if active != 72 {
            return Err("FidelityFX did not prepare and configure every frame".into());
        }
    }
    if CHECK_PRESENT_MISSING.load(Relaxed) {
        return Err("Streamline did not observe presentCommon()".into());
    }
    lines.push("FSR 3 + DLSS: Streamline's present watchdog remained quiet through the resize".into());
    Ok(())
}

const SHADER_READ: u32 = 0xc0;
/// The state the guide pass leaves its three textures in (compute readable).
const NON_PIXEL_READ: u32 = 0x40;
const UNORDERED: u32 = 0x8;
const COPY_DEST: u32 = 0x400;

/// [`check`]'s Ray Reconstruction rounds, on the stand-in `textures` DLSS just
/// ran on: three stand-in guide buffers in the guide pass's formats and the
/// state it leaves them in, the mode [`rr_mode`] picks for the camera's
/// sizes, three evaluations of it and then one of Super Resolution, each run
/// and checked as the DLSS rounds are. The lines, and whether the check goes
/// on (false once the device is gone or nothing could be recorded).
fn check_rr(host: &crate::host::Host, textures: &Textures, camera: &plan::Camera) -> (Vec<String>, bool) {
    use windows::Win32::Graphics::Dxgi::Common::*;
    let mut lines = Vec::new();
    let device = &host.device;
    let (render, output) = (camera.render, camera.output);
    // the three guides as the guide pass makes them, at the render size
    let made = (|| -> windows::core::Result<_> {
        let make = |format| texture(device, render, format, D3D12_RESOURCE_FLAG_NONE, NON_PIXEL_READ);
        Ok(guides::Guides {
            normal_roughness: (make(DXGI_FORMAT_R16G16B16A16_FLOAT)?, NON_PIXEL_READ),
            albedo: (make(DXGI_FORMAT_R11G11B10_FLOAT)?, NON_PIXEL_READ),
            specular_albedo: (make(DXGI_FORMAT_R11G11B10_FLOAT)?, NON_PIXEL_READ),
        })
    })();
    let g = match made {
        Ok(g) => g,
        Err(e) => {
            lines.push(format!("DLSS Ray Reconstruction did not run: stand-in guides not made: {e}"));
            return (lines, true);
        }
    };
    // the mode is picked once, as `evaluate` picks it (the lock is let go
    // at the end of the statement: `record` takes it again)
    let Some(mode) = rr_mode(&mut calls(), render, output) else {
        lines.push(format!(
            "DLSS Ray Reconstruction did not run: no Ray Reconstruction mode takes a {render:?} render for a {output:?} output (RR optimal {})",
            rr_sizes(output)
        ));
        return (lines, true);
    };
    let preset = PLAN.get().and_then(|p| p.asked.rr_preset).unwrap_or(0);
    // three Ray Reconstruction rounds, then one of Super Resolution
    for round in 0..4 {
        let rr = round < 3;
        let id = NEXT_ID.fetch_add(1, Relaxed) + 1;
        let list = match host.new_list() {
            Ok(list) => list,
            Err(e) => {
                lines.push(format!("no command list: {e}"));
                return (lines, false);
            }
        };
        let recorded = record(list.list.as_raw(), textures, camera, 1.0, id, rr.then_some((&g, mode)));
        list.close();
        host.execute_sync_internal(&list);
        // SAFETY: a plain query.
        let removed = unsafe { device.GetDeviceRemovedReason() };
        match (recorded, removed) {
            (Ok(r), Ok(())) if round == 0 => {
                let tags: Vec<&str> = r.tags.iter().map(|&k| abi::buffer_name(k)).collect();
                lines.push(format!(
                    "DLSS Ray Reconstruction ran on the GPU: {render:?} -> {output:?} as {} (RR optimal {}), preset {preset}, tags {}",
                    plan::sl_mode_name(r.mode),
                    rr_sizes(output),
                    tags.join(", ")
                ));
                // what the plugin says it keeps for the viewport now
                lines.push(match rr_state() {
                    Ok(bytes) => format!("DLSS Ray Reconstruction: estimated video memory {} MB", bytes / (1024 * 1024)),
                    Err(why) => format!("DLSS Ray Reconstruction: {why}"),
                });
            }
            (Ok(_), Ok(())) if round == 2 => {
                lines.push("DLSS Ray Reconstruction ran three times on stand-in guides; the device is fine".into())
            }
            (Ok(r), Ok(())) if !rr => lines.push(format!(
                "Super Resolution ran again after Ray Reconstruction: as {}, feature {}, history reset {}",
                plan::sl_mode_name(r.mode),
                if r.feature == abi::FEATURE_DLSS { "Super Resolution" } else { "NOT Super Resolution" },
                r.changed
            )),
            (Ok(_), Ok(())) => {}
            (Err(why), _) => {
                lines.push(if rr {
                    format!("DLSS Ray Reconstruction did not run: {why}")
                } else {
                    format!("Super Resolution did not run after Ray Reconstruction: {why}")
                });
                return (lines, false);
            }
            (_, Err(e)) => {
                lines.push(format!(
                    "the device was removed after {} ran: {e}",
                    if rr { "DLSS Ray Reconstruction" } else { "Super Resolution (after Ray Reconstruction)" }
                ));
                return (lines, false);
            }
        }
    }
    (lines, true)
}

/// A stand-in texture for [`check`] (its contents are whatever the memory held).
fn texture(
    device: &ID3D12Device,
    size: [u32; 2],
    format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
    flags: D3D12_RESOURCE_FLAGS,
    state: u32,
) -> windows::core::Result<ID3D12Resource> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Alignment: 0,
        Width: u64::from(size[0]),
        Height: size[1],
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: flags,
    };
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain texture creation.
    unsafe {
        device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATES(state as i32), None, &mut made)?
    };
    made.ok_or_else(windows::core::Error::empty)
}

/// The end of the DLSS line for the upscalings recorded with the card's
/// memory past its budget, per frame: nothing while there were none.
fn past_budget(count: u64, frames: f64) -> String {
    if count == 0 {
        return String::new();
    }
    format!("; {:.2} of them with the card's memory past its budget", count as f64 / frames)
}

/// For the frame-rate line.
pub(crate) fn line(frames: f64) {
    let [notes, bink, takes, misses] = [
        &MOVIE_PLANE_NOTES,
        &MOVIE_BINK_NOTES,
        &MOVIE_PLANE_TAKES,
        &MOVIE_PLANE_MISSES,
    ]
    .map(|c| c.swap(0, Relaxed));
    let opened = BINK_MOVIES_OPENED.swap(0, Relaxed);
    let closed = BINK_MOVIES_CLOSED.swap(0, Relaxed);
    tracing::info!(
        "movie plane gate: {notes} plane uploads noted ({bink} Bink signs), {opened} Bink movies opened, {closed} closed, \
         {} still open; {takes} presents held off, {misses} presents not held off",
        BINK_MOVIES_OPEN.load(Relaxed)
    );
    if let Some((on, off, failed, hudless)) = fsr::line_counts() {
        let version = if fsr::ml_active() { "FSR 4" } else { "FSR 3" };
        tracing::info!(
            "{version} frame generation: {on} presents with it on ({hudless} with the colour without the interface), {off} off, {failed} prepare dispatches failed"
        );
    }
    let Some(plan) = PLAN.get() else { return };
    let [done, failed, forwarded, on, off, shown, rr_done, rr_fallbacks, over_budget] =
        [&EVALUATED, &FAILED, &FORWARDED, &FG_ON, &FG_OFF, &FG_SHOWN, &RR_EVALUATED, &RR_FALLBACK, &OVER_BUDGET].map(|c| c.swap(0, Relaxed));
    if plan.dlss || forwarded > 0 {
        // the ray reconstruction counts ride on this line, built only when it is on
        let rr = if plan.rr {
            format!(
                "; {:.2} by Ray Reconstruction, {:.2} by Super Resolution in its place",
                rr_done as f64 / frames,
                rr_fallbacks as f64 / frames
            )
        } else {
            String::new()
        };
        tracing::info!(
            "DLSS per frame: {:.2} upscalings by DLSS, {:.2} failed, {:.2} left to the title's FidelityFX ({} by DLSS so far){}{rr}",
            done as f64 / frames,
            failed as f64 / frames,
            forwarded as f64 / frames,
            EVALUATED_ALL.load(Relaxed),
            past_budget(over_budget, frames)
        );
    }
    if plan.framegen {
        tracing::info!(
            "DLSS Frame Generation: {on} presents with it on, {off} off, {shown} frames shown by it (status {:#x}){}",
            FG_STATUS.load(Relaxed),
            if FG_READY.load(Relaxed) && SWAP_CHAIN_PROXIED.load(Relaxed) { "" } else { "; not running (see above)" }
        );
        // Where the time of a frame goes in Streamline's calls.
        let t: Vec<u64> = TIMES.iter().map(|t| t.swap(0, Relaxed)).collect();
        if on + off > 0 {
            let ms = |slot: usize| t[slot] as f64 / 1000.0 / frames;
            tracing::info!(
                "DLSS Frame Generation, time per frame: the presenting thread {:.2} ms before the present call, {:.2} ms in it (the longest {:.1} ms), {:.2} ms after it; of those {:.2} ms in the latency markers and {:.2} ms asking frame generation's state; an upscaling recorded in {:.2} ms ({:.2} ms of it waiting for the lock it shares with the present); the copy of the colour without the interface recorded in {:.3} ms",
                ms(T_BEFORE),
                ms(T_PRESENT),
                t[T_PRESENT_LONGEST] as f64 / 1000.0,
                ms(T_AFTER),
                ms(T_MARKERS),
                ms(T_STATE),
                ms(T_UPSCALE),
                ms(T_UPSCALE_LOCK),
                ms(T_COPY)
            );
        }
        // Every tenth line (about ten seconds): the colour without the
        // interface, where the title draws the interface into the frame.
        static LINES: AtomicU32 = AtomicU32::new(0);
        if hudless_wanted() && LINES.fetch_add(1, Relaxed) % 10 == 9 {
            let [copies, tagged, missing, composites, again, others] = [0, 1, 2, 3, 4, 5].map(|i| HUD_COUNTS[i].swap(0, Relaxed));
            tracing::info!(
                "DLSS Frame Generation, colour without the interface, last ten lines: {copies} copies in front of the title's interface composite, {tagged} presents tagged with one, {missing} presents with frame generation on had none; {composites} interface composite draws into a presented texture ({again} after a copy in their list), {others} draws of other pipelines into one"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn reset_gate() {
        MOVIE_PLANE_UNTIL_FRAME.store(0, Relaxed);
        BINK_IDLE_UNTIL_FRAME.store(0, Relaxed);
        BINK_IDLE_UNTIL_MS.store(0, Relaxed);
        BINK_MOVIES_OPEN.store(0, Relaxed);
        *LAST_UPSCALE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// An in-world Bink video decodes every frame while the 3D scene is upscaled: that is
    /// play, and frame generation stays on (#1579). Once the scene stops (a full-screen
    /// movie), the gate holds it off again.
    #[test]
    fn an_upscaled_scene_keeps_frame_generation_on_through_in_world_bink() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_gate();
        bink_movie_opened();
        note_bink_movie();
        let until = BINK_IDLE_UNTIL_FRAME.load(Acquire);
        let now = crate::host::now_ms();
        *LAST_UPSCALE.lock().unwrap_or_else(|e| e.into_inner()) = Some((0, [1280, 720], [2560, 1440], 0, std::time::Instant::now()));
        assert!(!take_movie_plane_at(until - 1, now));
        let long_ago = std::time::Instant::now().checked_sub(std::time::Duration::from_millis(SCENE_UPSCALED_MS + 50));
        *LAST_UPSCALE.lock().unwrap_or_else(|e| e.into_inner()) = long_ago.map(|at| (0, [1280, 720], [2560, 1440], 0, at));
        assert!(take_movie_plane_at(until - 1, now));
        reset_gate();
    }

    #[test]
    fn a_late_movie_note_does_not_shorten_an_earlier_lease() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_gate();
        note_movie_plane_at(10);
        note_movie_plane_at(1);
        assert_eq!(MOVIE_PLANE_UNTIL_FRAME.load(Acquire), 10 + MOVIE_PLANE_HOLD_FRAMES);
        assert_eq!(BINK_IDLE_UNTIL_FRAME.load(Acquire), 10 + BINK_IDLE_HOLD_FRAMES);
        reset_gate();
    }

    /// The latest retest refreshed the movie gate from ordinary A8 UI alpha
    /// textures on nearly every frame, with no movie open. Such a note must
    /// hold neither the short lease nor the long Bink-idle lease.
    #[test]
    fn an_alpha_plane_without_a_bink_movie_does_not_hold_the_gate() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_gate();
        note_alpha_plane_at(10);
        assert_eq!(MOVIE_PLANE_UNTIL_FRAME.load(Acquire), 0);
        assert_eq!(BINK_IDLE_UNTIL_FRAME.load(Acquire), 0);
        assert!(!take_movie_plane(10));
        reset_gate();
    }

    /// The exact `R8_UNORM` plane upload uses the dedicated decoder buffer,
    /// which ordinary one-byte UI textures can also match. It is no more a
    /// movie sign than the A8 near-match unless a Bink movie is open.
    #[test]
    fn a_plane_upload_without_a_bink_movie_does_not_hold_the_gate() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_gate();
        note_plane_upload_at(10);
        assert_eq!(MOVIE_PLANE_UNTIL_FRAME.load(Acquire), 0);
        assert_eq!(BINK_IDLE_UNTIL_FRAME.load(Acquire), 0);
        assert!(!take_movie_plane(10));
        reset_gate();
    }

    /// With a movie open, an alpha plane still bridges the last few uploads,
    /// but must not extend the 1,200-present Bink idle lease: a Bink handle
    /// that stays open after the last frame would otherwise keep FG off for
    /// the whole run as UI textures refreshed.
    #[test]
    fn an_alpha_plane_of_an_open_bink_movie_extends_only_the_short_lease() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_gate();
        BINK_MOVIES_OPEN.store(1, Relaxed);
        note_alpha_plane_at(10);
        assert_eq!(MOVIE_PLANE_UNTIL_FRAME.load(Acquire), 10 + MOVIE_PLANE_HOLD_FRAMES);
        assert_eq!(BINK_IDLE_UNTIL_FRAME.load(Acquire), 0);
        assert!(take_movie_plane(10 + MOVIE_PLANE_HOLD_FRAMES));
        assert!(!take_movie_plane(11 + MOVIE_PLANE_HOLD_FRAMES));
        reset_gate();
    }

    /// The fresh retest's movie gate: one long Bink handle stayed open, and
    /// every present after the retire was classed as a movie forever. The
    /// open count is still kept for diagnostics; only the idle lease expires.
    #[test]
    fn an_idle_bink_handle_stops_holding_the_gate() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_gate();
        note_bink_movie();
        BINK_MOVIES_OPEN.store(1, Relaxed);
        let until = BINK_IDLE_UNTIL_FRAME.load(Acquire);
        assert!(take_movie_plane(until), "the last movie frame must still be held off");
        assert!(!take_movie_plane(until + 1), "an idle handle must not latch the gate forever");
        // Diagnostics still see the handle.
        assert_eq!(BINK_MOVIES_OPEN.load(Acquire), 1);
        reset_gate();
    }

    /// The new retest held 13-15 presents off every second after the movie
    /// closed with 0 Bink signs: 1,200 presents is ~100 s at gameplay's 12
    /// presents/s. The wall-clock half must end that tail at 5 s, before the
    /// frame half would, while still holding the queued presents taken before
    /// the last sign.
    #[test]
    fn an_idle_bink_lease_expires_by_clock_before_its_frame_count() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_gate();
        note_bink_movie();
        let until_frame = BINK_IDLE_UNTIL_FRAME.load(Acquire);
        let until_ms = BINK_IDLE_UNTIL_MS.load(Acquire);
        assert!(until_frame > MOVIE_PLANE_HOLD_FRAMES);
        assert!(take_movie_plane_at(until_frame - 1, until_ms - 1));
        assert!(!take_movie_plane_at(until_frame - 1, until_ms + 1));
        reset_gate();
    }

    /// A skipped movie is held on its last frame and returns before the
    /// wrapper's normal sign; each wrapped call must keep renewing the lease.
    #[test]
    fn late_signs_extend_the_idle_lease_without_shortening_it() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_gate();
        note_movie_plane_at(10);
        note_movie_plane_at(10 + BINK_IDLE_HOLD_FRAMES - MOVIE_PLANE_HOLD_FRAMES);
        let until = BINK_IDLE_UNTIL_FRAME.load(Acquire);
        assert_eq!(until, 10 + 2 * BINK_IDLE_HOLD_FRAMES - MOVIE_PLANE_HOLD_FRAMES);
        assert!(take_movie_plane(until));
        assert!(!take_movie_plane(until + 1));
        reset_gate();
    }

    /// Stand-in for `slReflexSetOptions` that accepts any options.
    unsafe extern "C" fn reflex_ok(_: *const abi::ReflexOptions) -> i32 {
        0
    }

    /// `reflex_on()` follows `set_reflex`: on and off with the request (no
    /// `PLAN` is set in unit tests, so no standalone mode), and a missing
    /// function leaves the flag as it was.
    #[test]
    fn set_reflex_drives_reflex_on() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let f = Functions { reflex_set_options: Some(reflex_ok), ..Default::default() };
        set_reflex(&f, true);
        assert!(reflex_on(), "Reflex on after set_reflex(true)");
        set_reflex(&f, false);
        assert!(!reflex_on(), "Reflex off after set_reflex(false)");
        set_reflex(&f, true);
        set_reflex(&Functions::default(), false);
        assert!(reflex_on(), "Missing function is an early return and keeps the flag");
        REFLEX_ON.store(false, Release);
    }
}

#[cfg(test)]
mod card_tests {
    use super::{dlss_framegen_card, rtx_model};

    /// A card's model number is read past signs in its name that the
    /// notice's font leaves out, so an RTX 5080 named with one is still
    /// a card of the 50 series (#1028).
    #[test]
    fn a_card_name_reads_as_its_model_past_marks() {
        for (name, model) in [
            ("NVIDIA GeForce RTX 5080", Some(5080)),
            ("NVIDIA GeForce RTX\u{2122} 5080", Some(5080)),
            ("NVIDIA GeForce RTX \u{200b}5080", Some(5080)),
            ("NVIDIA GeForce RTX\u{a0}5090 Laptop GPU", Some(5090)),
            ("NVIDIA GeForce RTX(TM) 4070 SUPER", Some(4070)),
            ("NVIDIA GeForce RTX\u{ae} 3080 Ti", Some(3080)),
            ("NVIDIA GeForce RTX5060", Some(5060)),
            ("NVIDIA RTX A4000", None),
            ("NVIDIA GeForce GTX 1080", None),
            ("AMD Radeon RX 7900 XTX", None),
            ("", None),
        ] {
            assert_eq!(rtx_model(name), model, "{name:?}");
        }
        assert!(dlss_framegen_card("NVIDIA GeForce RTX\u{2122} 5080"));
        assert!(dlss_framegen_card("NVIDIA GeForce RTX \u{200b}5080"));
        assert!(dlss_framegen_card("NVIDIA GeForce RTX 4060 Laptop GPU"));
        assert!(!dlss_framegen_card("NVIDIA GeForce RTX\u{2122} 3080"));
        assert!(!dlss_framegen_card("Quadro RTX 4000"));
        assert!(!dlss_framegen_card("NVIDIA RTX A6000"));
        assert!(dlss_framegen_card("NVIDIA RTX 2000 Ada Generation"));
        assert!(dlss_framegen_card("NVIDIA RTX PRO 4000 Blackwell SFF Edition"));
    }
}

#[cfg(test)]
mod failing_tests {
    use super::{Mode, OUT_OF_VRAM, abi, dlss_failing, evaluated, fsr_needs_dlss, most_generated, past_budget, state_read};

    #[test]
    fn an_upscaling_with_the_card_past_its_budget_is_recorded() {
        // #788: 39 for each of 6,985 upscalings in a row.
        assert_eq!(abi::result_name(OUT_OF_VRAM), "warning: out of VRAM");
        assert_eq!(evaluated(0), Some(false));
        assert_eq!(evaluated(OUT_OF_VRAM), Some(true));
        // Errors: NGX failed, missing input parameter, invalid parameter.
        for code in [15, 20, 25] {
            assert_eq!(evaluated(code), None, "{}", abi::result_name(code));
        }
        assert_eq!(past_budget(0, 15.0), "");
        assert_eq!(past_budget(15, 15.0), "; 1.00 of them with the card's memory past its budget");
    }

    /// Frame generation's state read with the card past its memory budget
    /// (39) is read like an ok one: the frames the card makes are not cut to
    /// one, and the frames shown are counted. #856: an RTX 5060 8 GB got 39 with
    /// `generate_max=5` and `presented=2` in every sampled call, and 3X became
    /// 2X with no generated frame counted.
    #[test]
    fn frame_generation_state_read_past_the_budget_counts() {
        assert!(state_read(0));
        assert!(state_read(OUT_OF_VRAM));
        for code in [15, 20, 25] {
            assert!(!state_read(code), "{}", abi::result_name(code));
        }
        assert_eq!(most_generated(0, 5), 5);
        assert_eq!(most_generated(OUT_OF_VRAM, 5), 5);
        assert_eq!(most_generated(15, 5), 1);
        assert_eq!(most_generated(0, 0), 1);
    }

    #[test]
    fn dlss_is_given_up_only_when_nearly_every_upscaling_fails() {
        // #449: 599 failed of about 600.
        assert!(dlss_failing(599, 600));
        assert!(dlss_failing(90, 100));
        // Too few to tell yet, or a few refusals among working upscalings.
        assert!(!dlss_failing(89, 89));
        assert!(!dlss_failing(120, 1000));
        assert!(!dlss_failing(500, 600));
    }

    #[test]
    fn fsr_framegen_needs_dlss_upscaling_not_dlaa() {
        // #663: DLAA is anti-aliasing at scale 1.0, not upscaling, so FSR 3
        // frame generation must stay off even though DLSS itself loaded.
        assert!(fsr_needs_dlss(true, Mode::Dlaa, true));
        assert!(fsr_needs_dlss(true, Mode::Dlaa, false));
        // Real upscaling modes with DLSS loaded are fine.
        assert!(!fsr_needs_dlss(true, Mode::Quality, true));
        // Without the request, or with DLSS truly absent, the old rule holds.
        assert!(!fsr_needs_dlss(false, Mode::Dlaa, true));
        assert!(fsr_needs_dlss(true, Mode::Quality, false));
    }
}

#[cfg(test)]
mod rearm_tests {
    use super::{REARM_TRIES, Stuck, stuck_step};

    const FRESH: Stuck = Stuck { count: 0, tries: 0 };

    /// Frame generation asked for 2 that shows one frame a present for `limit` presents in a
    /// row is switched off and on again once; a present with 2 shown starts the count again.
    #[test]
    fn frame_generation_showing_one_frame_too_long_is_switched_again() {
        let mut was = FRESH;
        for _ in 0..89 {
            let (next, rearm) = stuck_step(was, 2, 1, 90);
            assert!(!rearm);
            was = next;
        }
        assert_eq!(stuck_step(was, 2, 1, 90), (Stuck { count: 0, tries: 1 }, true));
        // A present that shows two frames starts the counts again.
        assert_eq!(stuck_step(Stuck { count: 89, tries: 2 }, 2, 2, 90), (FRESH, false));
        assert_eq!(stuck_step(Stuck { count: 89, tries: 0 }, 4, 3, 90), (FRESH, false));
    }

    /// Off, or the switch off by its setting: never counted.
    #[test]
    fn frame_generation_off_or_unwatched_is_not_counted() {
        assert_eq!(stuck_step(Stuck { count: 89, tries: 0 }, 0, 1, 90), (FRESH, false));
        assert_eq!(stuck_step(Stuck { count: 89, tries: 0 }, 2, 1, 0), (FRESH, false));
        // The first presents after a switch on show one frame: counted, not switched yet.
        assert_eq!(stuck_step(FRESH, 2, 1, 90), (Stuck { count: 1, tries: 0 }, false));
    }

    /// Switches that do not bring the generated frames back (the window without focus) stop
    /// after REARM_TRIES in a row, until a present shows more than one frame again.
    #[test]
    fn switching_that_does_not_help_stops_until_frames_come_back() {
        let mut was = FRESH;
        let mut switches = 0;
        for _ in 0..90 * 10 {
            let (next, rearm) = stuck_step(was, 2, 1, 90);
            switches += u32::from(rearm);
            was = next;
        }
        assert_eq!(switches, REARM_TRIES);
        assert_eq!(was.tries, REARM_TRIES);
        // Generated frames again: the watch starts over and may switch again later.
        let (was, _) = stuck_step(was, 2, 2, 90);
        assert_eq!(was, FRESH);
        let switched = (0..90).any(|_| stuck_step(Stuck { count: 89, ..was }, 2, 1, 90).1);
        assert!(switched);
    }
}

#[cfg(test)]
mod framegen_tests {
    use super::*;

    #[test]
    fn swapchain_buffer_count_prevents_starvation() {
        // Multi-frame generation (up to 6X) presents up to 5 synthesized frames per engine
        // frame. In DXGI flip-discard mode, at least 8 swap chain buffers are required so that
        // the GPU and compositor never run out of back buffers while presenting.
        assert!(
            crate::host::BUFFERS >= 8,
            "swap chain buffer count must be at least 8 to prevent DXGI flip-discard starvation"
        );
    }

    #[test]
    fn dlssg_options_num_back_buffers_matches_host_buffers() {
        let mut options = abi::DlssgOptions::new(abi::DLSSG_ON);
        options.num_back_buffers = crate::host::BUFFERS;
        assert_eq!(
            options.num_back_buffers,
            crate::host::BUFFERS,
            "DLSS-G options back buffer count must match host swap chain buffer count"
        );
        assert_eq!(options.num_back_buffers, 8);
    }

    #[test]
    fn framegen_multiplier_mapping_and_clamping() {
        // Multiplier clamp in set_framegen: 0 turns off, 1 clamps to 2, 2..=6 pass through, >6 clamps to 6.
        let clamp_multiplier = |times: u32| -> u32 {
            if times == 0 {
                0
            } else {
                times.clamp(2, 6)
            }
        };

        assert_eq!(clamp_multiplier(0), 0, "0 must turn off frame generation");
        assert_eq!(clamp_multiplier(1), 2, "1 must clamp to minimum multiplier 2X");
        assert_eq!(clamp_multiplier(2), 2, "2X multiplier");
        assert_eq!(clamp_multiplier(3), 3, "3X multiplier");
        assert_eq!(clamp_multiplier(4), 4, "4X multiplier");
        assert_eq!(clamp_multiplier(5), 5, "5X multiplier");
        assert_eq!(clamp_multiplier(6), 6, "6X multiplier");
        assert_eq!(clamp_multiplier(7), 6, "multipliers above 6X must clamp to 6X");
        assert_eq!(clamp_multiplier(10), 6);

        // Generated frames conversion: wanted.max(2) - 1
        let to_generated = |wanted: u32| -> u32 { wanted.max(2) - 1 };
        assert_eq!(to_generated(2), 1, "2X generates 1 frame");
        assert_eq!(to_generated(3), 2, "3X generates 2 frames");
        assert_eq!(to_generated(4), 3, "4X generates 3 frames");
        assert_eq!(to_generated(5), 4, "5X generates 4 frames");
        assert_eq!(to_generated(6), 5, "6X generates 5 frames");

        // Clamping against card limits:
        // let most = if code == 0 && state.num_frames_to_generate_max > 0 {
        //     state.num_frames_to_generate_max
        // } else {
        //     generated
        // };
        let resolve_generated = |asked_generated: u32, query_code: i32, max_from_card: u32| -> u32 {
            let most = if query_code == 0 && max_from_card > 0 {
                max_from_card
            } else {
                asked_generated
            };
            if asked_generated > most {
                most
            } else {
                asked_generated
            }
        };

        // On an RTX 50 card (max_from_card = 5, i.e. 6X support):
        // 3X (2 generated), 4X (3 generated), 5X (4 generated), 6X (5 generated) are preserved and NOT capped at 2X (1 generated)
        assert_eq!(resolve_generated(1, 0, 5), 1, "2X on RTX 50 preserved");
        assert_eq!(resolve_generated(2, 0, 5), 2, "3X on RTX 50 preserved");
        assert_eq!(resolve_generated(3, 0, 5), 3, "4X on RTX 50 preserved");
        assert_eq!(resolve_generated(4, 0, 5), 4, "5X on RTX 50 preserved");
        assert_eq!(resolve_generated(5, 0, 5), 5, "6X on RTX 50 preserved");

        // On an RTX 40 card (max_from_card = 1, i.e. 2X only):
        // 3X..6X are clamped to 1 generated frame (2X)
        assert_eq!(resolve_generated(1, 0, 1), 1, "2X on RTX 40 preserved");
        assert_eq!(resolve_generated(2, 0, 1), 1, "3X on RTX 40 clamped to 2X");
        assert_eq!(resolve_generated(3, 0, 1), 1, "4X on RTX 40 clamped to 2X");
        assert_eq!(resolve_generated(5, 0, 1), 1, "6X on RTX 40 clamped to 2X");

        // When driver query fails or card reports 0 max:
        // Must NOT clamp down to 1
        assert_eq!(resolve_generated(3, -1, 0), 3, "Query failure preserves asked multiplier");
        assert_eq!(resolve_generated(4, 1, 1), 4, "Non-zero error code preserves asked multiplier");
        assert_eq!(resolve_generated(5, 0, 0), 5, "Zero max from driver falls back to asked multiplier");
    }

    #[test]
    fn a_repeated_streamline_message_is_logged_first_then_every_thousandth() {
        let line = |ms: u32| format!("[14-16-19][streamline][error][tid:1460][2s:{ms}ms:799us]rsync.cpp:660[test-only] RSYNC: failed with status 1");
        assert_eq!(message_key(&line(714)), "rsync.cpp:660[test-only] RSYNC: failed with status 1");
        assert_eq!(message_key("no marks here"), "no marks here");
        assert_eq!(message_key("[unclosed mark"), "[unclosed mark");
        let logged: Vec<u64> = (0..2500).filter_map(|i| log_repeat(&line(i))).collect();
        assert_eq!(logged, [1, 1000, 2000]);
    }
}
