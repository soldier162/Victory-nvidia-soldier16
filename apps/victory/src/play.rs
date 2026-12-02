//! `victory play`, and `victory` started with no command at all (a double
//! click): the title with the settings this fork plays with, so that the
//! program alone, put beside the title's `game_scarlett_master.exe`, is all
//! there is to start. What `scripts\play-foxhound.ps1` does, built in.
//!
//! Nothing is written beside the program or into the title's folder: the
//! settings the F1 menu saves (`victory-settings.txt`), the logs and NVIDIA's
//! files are kept under `%LOCALAPPDATA%\victory`, where the caches and the
//! saves already are.
//!
//! A start's settings come from three places, a later one over an earlier:
//! the options, what the F1 menu saved, `--set`. A restart from the menu
//! (its "SAVE AND RESTART", the warm-up start) is given the first start's
//! options and `--set` switches again ([`carried`]) and reads the menu's file
//! last instead: what was changed in F1 during the run is what applies. A
//! line the file already held at the first start, and `--set` went over
//! there, is handed on too (`--menu-had`) and still loses to `--set`.
//!
//! NVIDIA's DLSS and frame generation files are NVIDIA's and are not part of
//! this program. Where they are missing, the first start asks once whether to
//! fetch them from NVIDIA's own GitHub (`victory get-dlss` does it later);
//! without them the title runs with its own upscaling.
//!
//! DLSS Ray Reconstruction's two files (`sl.dlss_d.dll`, `nvngx_dlssd.dll`,
//! 46 MB) are NVIDIA's as well and come the same way, only where it is turned
//! on (the default with DLSS; `--no-ray-reconstruction`, RAY RECONSTRUCTION off
//! in F1 or `--set VICTORY_DLSS_RR=0` turn it off): the start
//! fetches them with no question, into the folder `get-dlss` fills and no
//! other. Without them DLSS Super Resolution runs in its place.
//!
//! AMD's FSR 3 frame generation files are AMD's, likewise: on a card without
//! DLSS Frame Generation (or with FSR 3 chosen in F1) the first start asks
//! once whether to fetch them from AMD's own GitHub (`victory get-fsr`).
//!
//! The one thing that goes beside the program: on a PC whose Direct3D 12 runs
//! no shader model 6.6 (Windows 10's own stops at 6.5), Microsoft's newer
//! runtime, `D3D12\D3D12Core.dll` from Microsoft's NuGet package, after asking
//! (`victory get-d3d12`). Windows loads it only from there (main.rs).
//!
//! MFG Unlocker, someone else's mod that unlocks DLSS Frame Generation on RTX
//! 20 and 30 cards, is an option (F1, MFG UNLOCKER; off by default, asked once
//! on such a card): on, it is fetched from its author's GitHub release into
//! `%LOCALAPPDATA%\victory\mfg-unlocker` and loaded by this program at a start
//! with DLSS frame generation on or ready (`victory get-mfg` fetches it by
//! hand). It writes its own logs and settings beside the program.

use std::collections::BTreeMap;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// The title's executable, looked for beside this program.
const GAME: &str = "game_scarlett_master.exe";

/// `scripts\get-nvidia-sdks.ps1`, run by Windows PowerShell.
const FETCH: &str = include_str!("../../../scripts/get-nvidia-sdks.ps1");

/// `scripts\get-amd-fsr.ps1`, run by Windows PowerShell.
const FETCH_FSR: &str = include_str!("../../../scripts/get-amd-fsr.ps1");

/// `scripts\get-d3d12.ps1`, run by Windows PowerShell.
const FETCH_D3D12: &str = include_str!("../../../scripts/get-d3d12.ps1");

/// The two AMD files FSR 3 frame generation loads.
const FSR_FILES: [&str; 2] = ["amd_fidelityfx_loader_dx12.dll", "amd_fidelityfx_framegeneration_dx12.dll"];

/// The two NVIDIA files DLSS Ray Reconstruction loads beside DLSS's own:
/// Streamline's plugin and the model.
const RR_FILES: [&str; 2] = ["sl.dlss_d.dll", "nvngx_dlssd.dll"];

/// The settings the title is started with (`scripts\play-foxhound.ps1` has
/// the same, with what each is for).
const SETTINGS: &[(&str, &str)] = &[
    // Submission and copy machinery
    ("VICTORY_THIN", "1"),
    ("VICTORY_JOIN_PARTS", "16"),
    ("VICTORY_JOIN_LISTS", "96"),
    ("VICTORY_RELAY", "2"),
    ("VICTORY_RELAY_COPY", "1"),
    ("VICTORY_WIDE_BACK", "1"),
    ("VICTORY_CARD_REHASH_RUNS", "1"),
    ("VICTORY_JOIN_COPIES", "1"),
    ("VICTORY_CARD_STEPS", "2"),
    ("VICTORY_CARD_STEPS_JOIN", "4096"),
    ("VICTORY_CARD_AWAKE", "1"),
    ("VICTORY_INDIRECT_WINDOW", "1"),
    ("VICTORY_INDIRECT_BATCH", "2"),
    ("VICTORY_INDIRECT_MERGE", "1"),
    ("VICTORY_UPLOAD_AHEAD", "1"),
    ("VICTORY_SHOW_AFTER", "1"),
    ("VICTORY_MAP_THREADS", "1"),
    // A frame's texture passes within 8 ms together; helpers woken at each submission's start
    // (foxhound 0.2.0-pre.4, from its PR #13; its launcher sets 8 and 1)
    ("VICTORY_TEXSPK_PASS_MS", "8"),
    ("VICTORY_PASSES_HOT", "1"),
    // The layer's threads a frame waits for, above normal priority (foxhound: cutscene worst second 74.8 -> 63.8 ms)
    ("VICTORY_HELPER_PRIORITY", "1"),
    // Shader writes into big write-combined copies stay on the card
    ("VICTORY_WC_NO_BACK", "1"),
    ("VICTORY_WC_NO_BACK_MIN_KB", "1024"),
    // The title's page-mapping copies kept without Windows views
    ("VICTORY_SOFT_VIEWS", "copies"),
    // Textures
    ("VICTORY_TEXTURE_POOL", "1"),
    ("VICTORY_RIPE_BLOCKS", "0"),
    ("VICTORY_TEXTURE_NO_WAIT", "1"),
    ("VICTORY_TEXTURE_CATCHUP", "0"),
    ("VICTORY_TEXTURE_STAGE_MS", "16"),
    ("VICTORY_LEVELS_ON_DEMAND", "0"),
    ("VICTORY_PRELUDE_UPLOADS", "1"),
    ("VICTORY_SHOW_NEW_LATER", "1"),
    // `VICTORY_POOL_SMALL_APART=1` (pool.rs default) keeps 4 KiB-aligned small
    // textures in their own `SMALL` 64 MiB heap pool apart from 64 KiB textures;
    // with `=0` on Series X, 28,000+ low-mip textures padded to 64 KiB each
    // pushed a 12 GB card to 10,984 / 10,516 MB (run 20261201-212538).
    ("VICTORY_POOL_SMALL", "1"),
    ("VICTORY_TABLED_REREAD", "1"),
    ("VICTORY_QUEUE_HOST_TEXTURES", "0"),
    // Descriptor heaps' records
    ("VICTORY_HEAP_SYNC_FIRST", "1"),
    ("VICTORY_SYNC_IN_PLACE", "1"),
    ("VICTORY_SPANS_QUICK", "1"),
    ("VICTORY_SYNC_FINE", "1"),
    ("VICTORY_HEAP_SYNC_AT_SUBMIT", "1"),
    // Light without the title's ray tracing
    ("VICTORY_AMBIENT", "0.8"),
    ("VICTORY_AMBIENT_AIR", "1.5"),
    ("VICTORY_AMBIENT_SPECULAR", "1"),
    // Pixel programs keep the console's early depth test
    ("VICTORY_EARLY_DEPTH", "1"),
    // Left out: the decal heap's defragmentation and the heat-haze pass
    ("VICTORY_LEAVE_OUT", "02384a60fda6f2d0,731a39171b568298"),
    // Pipelines the title makes are written down, for `victory warm`
    ("VICTORY_PIPELINE_BOOK", "1"),
    // Memory stack (skornuta/victory-memory-stack; Zeitad/VIctory-NVIDIA-MemoryStack; upstream's
    // port, on by default there since 2026-11-28): old command allocators taken anew and idle lists
    // and spare scratch let go (F1 TRIM LIST MEMORY), small indirect budgets packed into shared
    // buffers, idle texture copies let go under card pressure. Our trial (2026-11-27): no failure,
    // the same draws, list scratch 300 MB against 1074 without the trim. VICTORY_SAMPLED_MARKS
    // stays off: it is in the translation's key (every cached shader made again), and the
    // eviction it serves (VICTORY_SAMPLED_EVICT) flickered on foliage upstream.
    ("VICTORY_SLOT_EVICT", "1"),
    ("VICTORY_ALLOCATOR_TRIM", "1"),
    ("VICTORY_BUDGET_PACK", "1"),
    // Broadside-RT fast pipeline, sampler-table, lean memory & parallel send-thread defaults
    ("VICTORY_PIPELINE_SAMPLER_TABLE", "1"),
    ("VICTORY_PIPELINE_WAIT_ONCE", "1"),
    ("VICTORY_PIPELINE_WAIT_BACKLOG", "64"),
    ("VICTORY_PIPELINE_SLOW_WORKERS", "8"),
    ("VICTORY_TEXTURE_LOOK_ONCE", "1"),
    ("VICTORY_TEXTURE_READ_AHEAD", "1"),
    ("VICTORY_STAGING_NO_ZERO", "1"),
    ("VICTORY_SEND_COPIED_FIND", "1"),
    ("VICTORY_FILES_BUFFERED", "1"),
    ("VICTORY_MEMORY_FRESH", "1"),
    ("VICTORY_MEMORY_ARENAS_AHEAD", "1"),
    ("VICTORY_MEMORY_QUIET", "1"),
    ("VICTORY_MEMORY_LAND_SENT", "1"),
    ("VICTORY_MEMORY_ASK_RUNS", "1"),
    ("VICTORY_MEMORY_LEAN", "1"),
    ("VICTORY_MEMORY_DIRTY", "1"),
    ("VICTORY_MEMORY_BUFFER_FAULTS", "1"),
    ("VICTORY_MEMORY_FAULT_PAGES", "40000"),
    ("VICTORY_REFRESH_PROBE_US", "300"),
    ("VICTORY_DECLARE_ACROSS_LISTS", "1"),
    ("VICTORY_REFRESH_PROBE_TEXTURES", "1"),
    ("VICTORY_WAIT_SPLIT", "1"),
    ("VICTORY_PIPELINE_PIECES", "1"),
    ("VICTORY_PIPELINE_PIECES_REFUSE_UNTRANSLATED", "1"),
    ("VICTORY_PIPELINE_PIECES_ONLY", "graphics"),
    ("VICTORY_REFRESH_SET", "1"),
    ("VICTORY_TITLE_WRITE_RANGE", "1"),
    ("VICTORY_UNDER_PARTS", "1"),
    ("VICTORY_SEND_THREAD", "1"),
    ("VICTORY_SHARED_TABLES", "1"),
    ("VICTORY_SAME_TABLES", "1"),
    ("VICTORY_TABLE_SAME", "1"),
    ("VICTORY_WAIT_SPIN", "150"),
    ("VICTORY_DUE_INDEX", "1"),
    ("VICTORY_CARD_COALESCE_RUNS", "1"),
    ("VICTORY_REFRESH_COMPARE", "1"),
    ("VICTORY_REFLEX_NO_SLEEP", "1"),
    ("VICTORY_PROCESS_MEMORY", "0"),
    ("VICTORY_PC_PIPELINE", "1"),
    ("VICTORY_SETTLE_UNLOCKED", "1"),
    ("VICTORY_THIN_COALESCE", "1"),
    ("VICTORY_SWEEP_ASYNC", "1"),
    ("VICTORY_SWEEP_AHEAD", "1"),
    ("VICTORY_SUBMIT_SPLIT", "1"),
    ("VICTORY_OFF_LINE", "1"),
    ("VICTORY_LATE_WAIT_LISTS", "128"),
    ("VICTORY_SUBMIT_DEPTH", "12"),
    ("VICTORY_LIBRARY_KEEP_MB", "0"),
    ("VICTORY_WARM_LIBRARY_ALL", "1"),
    ("VICTORY_TEXTURE_CACHE", "1"),
    ("VICTORY_ALIAS_TARGETS", "1"),
    ("VICTORY_STREAMLINE_PRESENT", "1"),
    ("VICTORY_CARD_CPU_HEAP", "1"),
    ("VICTORY_REFRESH_SPANS", "1"),
    ("VICTORY_HEAP_HOOKS", "1"),
    // DLSS 2nd-Gen Transformer Preset K (full-res DLAA / Quality / Balanced) + Reflex Boost
    ("VICTORY_DLSS_PRESET", "k"),
    ("VICTORY_REFLEX", "boost"),
];

/// Settings a start keeps from its surroundings; every other
/// `VICTORY_...` variable is cleared before the settings are put in (a
/// restart from the menu inherits the last run's).
///
/// `VICTORY_HOME` and `VICTORY_ADAPTER` are read again after the clearing:
/// the cache and save folders (`Config::load` in `run`), the restart the F1
/// menu or the warm-up starts (which inherits this environment), and the
/// card the host device is made on. Cleared, the caches and saves went to
/// `%LOCALAPPDATA%` with `VICTORY_HOME` set (#472), and a named card was
/// passed over for the one with the most memory.
const KEPT: &[&str] = &[
    "VICTORY_HOME",
    "VICTORY_ADAPTER",
    "VICTORY_CONFIG",
    "VICTORY_GAME_DIR",
    // The cache and data folders are worked out from it after `prepare`
    // (victory-core's `default_dir`, when run.rs loads its `Config`). Cleared
    // here, only the settings, logs and downloads followed it: saves and
    // caches stayed under `%LOCALAPPDATA%`, and a restart from the menu, which
    // inherits this process's environment, read another settings file and
    // another warm-up mark.
    "VICTORY_CACHE_DIR",
    "VICTORY_DATA_DIR",
    "VICTORY_STREAMLINE_DIR",
    "VICTORY_FIDELITYFX_DIR",
    "VICTORY_LOG",
    "VICTORY_ALLOW_MODDED",
    "VICTORY_MENU_PAD",
    "VICTORY_NATIVE_MOUSE",
    "VICTORY_MOUSE_SENS",
    "VICTORY_MOUSE_INVERT_Y",
    "VICTORY_WHEEL_SENS",
    "VICTORY_WHEEL_SCROLL_INVERT",
    "VICTORY_VEHICLE_AUTO_CENTER",
    "VICTORY_PROMPTS",
];

/// A `VICTORY_...` variable (in any case, as Windows reads the names) that is not a kept path.
fn stale_switch(name: &str) -> bool {
    name.get(..8).is_some_and(|p| p.eq_ignore_ascii_case("VICTORY_")) && !KEPT.iter().any(|kept| name.eq_ignore_ascii_case(kept))
}

const FG_TYPES: [&str; 4] = ["auto", "dlss", "fsr", "fsr4"];
/// Not a switch: what `settings` turned off for want of DLSS, for `prepare` to say and take out.
const NO_DLSS_NOTE: &str = "VICTORY_MENU_NO_DLSS_NOTE";
/// The default mouse and keyboard bindings, written beside the settings on first use.
const MNK_BINDINGS: &str = include_str!("../../../bindings.ini");

/// The options' defaults, named once: the options' declarations and the
/// tests read the same values.
const DEFAULT_RES: &str = "1440";
const DEFAULT_DLSS: &str = "quality";
const DEFAULT_FG_TYPE: &str = "auto";
const DEFAULT_FPS: u32 = 1000;

const RESOLUTIONS: [&str; 5] = ["1440", "1080to1440", "4k", "wide", "ultrawide"];
const DLSS_MODES: [&str; 6] = ["off", "dlaa", "quality", "balanced", "performance", "ultraperformance"];
/// The Series S scene heights the F1 menu offers and the DLSS mode of each: the picture
/// is 1920x1080, the scene that mode's share of it (720: the game's own size, and what
/// it stays at without DLSS: the title's own FidelityFX path from 540 stopped it at the
/// start, 0xc0000094, a division by zero in the title, 2026-11-28).
/// 360 (ultra performance) is also the one size DLSS takes where a driver-side DLSS override
/// at ultra performance answers 640x360 for every mode (an RTX 3060, 2026-11-28).
/// No 1080: with its scene at DLAA's 1920x1080 the Series S title stops during the boot
/// screens (`Mode::on_console`, #707, #710), so DLAA asked on Series S (the DLSS line,
/// `--dlss dlaa`, a 1080 saved before) is 720's quality.
const S_SIZES: [(&str, &str); 4] = [("720", "quality"), ("626", "balanced"), ("540", "performance"), ("360", "ultraperformance")];

#[derive(clap::Args, Clone, Debug)]
pub(crate) struct Play {
    /// The title's executable. Without it: `game_scarlett_master.exe` beside
    /// this program, else in the current folder.
    exe: Option<PathBuf>,
    /// The Series S profile (1280x720 inside: faster, softer).
    #[arg(long)]
    series_s: bool,
    /// 1440: output and scene 2560x1440; 1080to1440: scene 1920x1080
    /// upscaled by the title; 4k: the stock 3840x2160 output; wide: the Series X
    /// output and scene made for 5120x1440 (32:9), the interface kept 16:9 in the
    /// middle (VICTORY_DISPLAY_WIDE; another size, 1440 high: --set VICTORY_DISPLAY_WIDE=3840x1440
    /// with --res 1440); ultrawide: the same at 3440x1440 (21:9).
    #[arg(long, default_value = DEFAULT_RES, value_parser = RESOLUTIONS)]
    res: String,
    /// DLSS in place of the title's upscaling (needs NVIDIA's files); dlaa is
    /// quality on Series S, whose game stops at DLAA's scene size.
    #[arg(long, default_value = DEFAULT_DLSS, value_parser = DLSS_MODES)]
    dlss: String,
    /// DLSS Ray Reconstruction in place of DLSS Super Resolution: on whenever
    /// DLSS is on, so this option changes nothing; it is still accepted so that
    /// command lines written before it was the default keep working. NVIDIA's
    /// two files for it are downloaded at the first start (46 MB); where it
    /// cannot run, Super Resolution does.
    #[arg(long)]
    #[allow(dead_code)]
    ray_reconstruction: bool,
    /// DLSS Ray Reconstruction off: Super Resolution draws every upscale, and
    /// NVIDIA's two files for it are not downloaded. Wins over
    /// `--ray-reconstruction`; F1's row saved off and
    /// `--set VICTORY_DLSS_RR=0` do the same.
    #[arg(long)]
    no_ray_reconstruction: bool,
    /// DLSS frame generation on from the start: frames shown for each one
    /// rendered, 2 to 6. Without it (and without `--framegen-ready`), frame
    /// generation is not loaded and the native DXGI swap chain presents.
    #[arg(long, value_parser = clap::value_parser!(u32).range(2..=6))]
    framegen: Option<u32>,
    /// Frame generation made ready but off at the start, so that the F1 menu
    /// switches it while playing.
    #[arg(long)]
    framegen_ready: bool,
    /// Frame generation not made ready at the start (the default unless
    /// `--framegen` or `--framegen-ready` is passed; still accepted for
    /// existing command lines and restarts).
    #[arg(long)]
    no_framegen_ready: bool,
    /// Which frame generation: auto (DLSS frame generation where the card has
    /// it, RTX 40 and later, else AMD FSR 3), dlss, fsr, or experimental fsr4 (2X at most).
    /// FSR 4 can use the SDK's PC FidelityFX upscaler. FSR 3
    /// needs AMD's FidelityFX DLLs (`VICTORY_FIDELITYFX_DIR`, else a
    /// `fidelityfx` folder beside this program) and DLSS on, on either console.
    #[arg(long, default_value = DEFAULT_FG_TYPE, value_parser = FG_TYPES)]
    fg_type: String,
    /// Frames a second at most (30: the title's own rate; 1000: no cap).
    #[arg(long, default_value_t = DEFAULT_FPS, value_parser = clap::value_parser!(u32).range(1..=1000))]
    fps: u32,
    /// HDR10 output (VICTORY_HDR=1). Turn Windows HDR on for the display
    /// first; without it the start stays SDR and says so.
    #[arg(long)]
    hdr: bool,
    /// HDR paper white in nits, 80 to 1000 (VICTORY_HDR_WHITE; without it
    /// 203): where the interface, the F1/F3 text and any SDR picture sit.
    #[arg(long, value_parser = clap::value_parser!(u32).range(80..=1000))]
    hdr_white: Option<u32>,
    /// Add or override a switch, as often as needed: `--set VICTORY_X=1`.
    #[arg(long = "set", value_name = "NAME=VALUE")]
    more: Vec<String>,
    /// Make every shader before the title starts (`victory preload`, as the
    /// F1 menu's "PRELOAD SHADERS" does): a while, maybe long.
    #[arg(long)]
    pub(crate) preload: bool,
    /// Set only by the line the F1 menu starts the game again with
    /// ([`carried`]): what the menu saved then goes over the `--set` switches,
    /// which are the first start's, handed on.
    #[arg(long, hide = true)]
    restarted: bool,
    /// Set only by the restart's line too ([`carried`]): the menu's lines,
    /// `NAME=value`, that `--set` went over at the first start ([`lost_to_set`]).
    /// Still in the file as they were, they lose to `--set` at the restart.
    #[arg(long, hide = true, value_name = "NAME=VALUE")]
    menu_had: Vec<String>,
}

/// What a preload is, said before it begins.
pub(crate) fn explain_preload() {
    println!();
    println!("Preloading shaders: every shader of the title is translated, then the pipelines the game");
    println!("made in earlier runs are built, and those it needs while loading are stored where it loads");
    println!("them from at the start, so it does not stop to make them while you play.");
    println!("This takes a while, and possibly a long time, depending on your hardware (CPU above all).");
    println!("What is done is kept: stopped (close this window), the next preload goes on from there.");
    println!("A later update of this build, or a new graphics driver, may need a new preload.");
    println!();
}

/// The cache's folders `clear_shaders` deletes: the translated shaders, and the
/// pipelines made of them with what was written down of them (the pipeline
/// book, the library, the warm-up's progress). The translated title (`images`)
/// is left: it is not made of shaders, and making it again takes a while.
const SHADER_FOLDERS: [&str; 2] = ["shaders", "pipelines"];

/// The F1 menu's "CLEAR SHADER CACHE" (`VICTORY_CLEAR_SHADERS=1` at the start
/// it asks for, #496) and `victory clear-shaders`: deletes what the title's
/// shaders were made into so far, so the next start makes them again (as the
/// game goes, or all at once with a preload). Settings, saves and logs are not
/// in the cache and stay; the graphics driver's own copies are in its shader
/// cache, which Windows' Disk Cleanup (DirectX Shader Cache) clears.
pub(crate) fn clear_shaders() -> Result<()> {
    let cfg = victory_core::Config::load()?;
    println!("Clearing the shader cache in {} ...", cfg.cache_dir.display());
    let freed = clear_shaders_in(&cfg.cache_dir)
        .with_context(|| format!("clearing the shader cache in {} (is the game still running?)", cfg.cache_dir.display()))?;
    println!("Shader cache cleared: {:.0} MB freed. Shaders are made again as you play, or all at once with a preload.", freed as f64 / 1e6);
    Ok(())
}

/// Deletes `SHADER_FOLDERS` in `cache` and returns how many bytes their files
/// held. A folder that is not there is not an error.
fn clear_shaders_in(cache: &Path) -> std::io::Result<u64> {
    fn size(dir: &Path) -> u64 {
        let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
        entries
            .flatten()
            .map(|e| match e.file_type() {
                Ok(t) if t.is_dir() => size(&e.path()),
                Ok(t) if t.is_file() => e.metadata().map_or(0, |m| m.len()),
                _ => 0,
            })
            .sum()
    }
    let mut freed = 0;
    for folder in SHADER_FOLDERS {
        let dir = cache.join(folder);
        if !dir.is_dir() {
            continue;
        }
        let held = size(&dir);
        std::fs::remove_dir_all(&dir)?;
        freed += held;
    }
    Ok(freed)
}

/// Runs `victory preload` over the title's folder with this start's settings
/// (the translations depend on them), then lets the start go on, whatever came of it.
pub(crate) fn preload(exe: &Path) {
    let folder = exe.parent().map(Path::to_path_buf).unwrap_or_default();
    let began = std::time::Instant::now();
    let done = std::env::current_exe().and_then(|program| {
        std::process::Command::new(program)
            .arg("preload")
            .arg(&folder)
            // Its own lines in this window; the start's log is the title's.
            .env_remove("VICTORY_LOG_FILE")
            .status()
    });
    let minutes = began.elapsed().as_secs_f64() / 60.0;
    match done {
        Ok(s) if s.success() => println!("Shaders preloaded in {minutes:.1} min. Starting the game."),
        Ok(s) => println!("The preload stopped ({s}) after {minutes:.1} min; what it did is kept. Starting the game."),
        Err(e) => println!("The preload did not start ({e}). Starting the game."),
    }
}

/// `path` without the verbatim prefix `fs::canonicalize` gives it on Windows:
/// `\\?\C:\x` becomes `C:\x`, and a network share's `\\?\UNC\server\share\x`
/// (or a mapped drive's) becomes `\\server\share\x`.
fn without_verbatim_prefix(path: &Path) -> PathBuf {
    let Some(text) = path.to_str() else {
        return path.to_path_buf();
    };
    match text.strip_prefix(r"\\?\UNC\") {
        Some(rest) => PathBuf::from(format!(r"\\{rest}")),
        None => PathBuf::from(text.strip_prefix(r"\\?\").unwrap_or(text)),
    }
}

/// `%LOCALAPPDATA%\victory`, or the folder `VICTORY_HOME` names.
fn home() -> Result<PathBuf> {
    if let Some(home) = victory_core::config::home_override() {
        return Ok(home);
    }
    let base = std::env::var_os("LOCALAPPDATA").context("no %LOCALAPPDATA% to keep settings and logs in")?;
    Ok(PathBuf::from(base).join("victory"))
}

/// `victory pads`: the pad settings `victory-settings.txt` holds (`VICTORY_PAD_BUTTONS`,
/// `VICTORY_GENERIC_PADS`, `VICTORY_DUALSENSE`) put into the environment, as a start puts them,
/// so it shows what the game will read. One already in the environment is kept.
pub fn pad_settings() {
    let Ok(home) = home() else { return };
    let text = std::fs::read_to_string(home.join("victory-settings.txt")).unwrap_or_default();
    // The last line of a setting wins, as at a start.
    for (k, v) in parse_menu(&text).into_iter().rev() {
        let pads = k.starts_with("VICTORY_PAD_") || k == "VICTORY_GENERIC_PADS" || k == "VICTORY_DUALSENSE";
        if pads && std::env::var_os(&k).is_none() {
            // SAFETY: called before any other thread is started.
            unsafe { std::env::set_var(k, v) };
        }
    }
}

/// Where `victory get-dlss` puts NVIDIA's files.
fn nvidia_home() -> Result<PathBuf> {
    Ok(home()?.join("nvidia-sdk"))
}

fn has_streamline(dir: &Path) -> bool {
    dir.join("sl.interposer.dll").is_file()
}

/// Whether both of Ray Reconstruction's files are in `dir` (one alone loads nothing).
fn has_rr(dir: &Path) -> bool {
    RR_FILES.iter().all(|f| dir.join(f).is_file())
}

/// Whether two paths name one folder, however each is spelled (a folder
/// that is not there is compared by its spelling).
fn same_folder(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// The folder with NVIDIA's files: the one `VICTORY_STREAMLINE_DIR` names,
/// where `get-dlss` puts them, or beside this program (a repository's
/// `nvidia-sdk`, or the files themselves).
fn streamline_dir(here: &Path) -> Option<PathBuf> {
    let named = std::env::var_os("VICTORY_STREAMLINE_DIR").filter(|v| !v.is_empty()).map(PathBuf::from);
    let ours = nvidia_home().ok().map(|d| d.join("Streamline").join("bin").join("x64"));
    let beside = [here.join("nvidia-sdk").join("Streamline").join("bin").join("x64"), here.to_path_buf()];
    named.into_iter().chain(ours).chain(beside).find(|d| has_streamline(d))
}

/// Where `victory get-fsr` puts AMD's files.
fn amd_home() -> Result<PathBuf> {
    Ok(home()?.join("amd-fidelityfx"))
}

fn has_fsr(dir: &Path) -> bool {
    FSR_FILES.iter().all(|f| dir.join(f).is_file())
}

/// The folder with AMD's FSR 3 files: the one `VICTORY_FIDELITYFX_DIR` names,
/// where `get-fsr` puts them, or beside this program (a `fidelityfx` folder,
/// a repository's `amd-sdk`, or the files themselves).
fn fidelityfx_dir(here: &Path) -> Option<PathBuf> {
    let named = std::env::var_os("VICTORY_FIDELITYFX_DIR").filter(|v| !v.is_empty()).map(PathBuf::from);
    let ours = amd_home().ok();
    let beside = [here.join("fidelityfx"), here.join("amd-sdk").join("FidelityFX").join("bin"), here.to_path_buf()];
    named.into_iter().chain(ours).chain(beside).find(|d| has_fsr(d))
}

/// The lines `NAME=value` of the menu's file.
fn parse_menu(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
        .filter(|(k, _)| {
            k.starts_with("VICTORY_") && k.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        })
        .collect()
}

/// `text` as one single-quoted string of the Windows PowerShell line the F1
/// menu starts the game again with (menu.rs, `restart`): every quote in it
/// doubled. PowerShell ends such a string at a typographic single quote as it
/// does at the plain one: with only `'` doubled, a value holding U+2019 left
/// "The string is missing the terminator" in place of a restart (tried with
/// Windows PowerShell 5.1, 2026-11-27).
fn quoted(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('\'');
    for c in text.chars() {
        // (U+2018 to U+201B: the four PowerShell reads as `'`.)
        if matches!(c, '\'' | '\u{2018}'..='\u{201B}') {
            out.push(c);
        }
        out.push(c);
    }
    out.push('\'');
    out
}

/// Why a restart from the F1 menu is not given a `--set` entry again, or
/// `None`: it is ([`carried`]). Each rule but the warm-up's was tried with
/// Windows PowerShell 5.1 and a program that prints its arguments.
fn left_behind(entry: &str) -> Option<&'static str> {
    // Nothing `settings` applies. An empty one has to stay out: PowerShell drops an empty
    // argument, and its `--set` then took the next `--set` as its value.
    let Some((name, value)) = entry.split_once('=') else {
        return Some("it has no NAME=VALUE and sets nothing");
    };
    // The restarted start would read it as an option of its own and end there.
    if entry.starts_with('-') {
        return Some("it begins with a dash");
    }
    // Carried, every restarted game would play its seconds and restart again. Whatever the
    // menu does not take for seconds (0: no warm-up start at all) is carried.
    if name.trim() == "VICTORY_WARMUP_RESTART" && value.trim().parse::<u64>().is_ok_and(|seconds| seconds > 0) {
        return Some("the restarted game would restart again");
    }
    // Windows PowerShell 5.1 puts an argument with a space between double quotes and escapes
    // nothing in it: a double quote inside it, or a backslash at its end, joins it with the
    // arguments after it (a folder with a space and a backslash at its end came out as one
    // argument with the next `--set`). A line break ends the line.
    if entry.contains('"') || entry.ends_with('\\') || entry.chars().any(char::is_control) {
        return Some("Windows PowerShell cannot hand on a double quote, a control character or a backslash at the end");
    }
    None
}

/// A start's options as the text that follows the title's executable in the
/// line the F1 menu starts the game again with (`VICTORY_MENU_ARGS`, read by
/// Windows PowerShell): the picture, DLSS, Ray Reconstruction, frame
/// generation, frame rate and HDR options and each `--set` entry that can be
/// handed on ([`left_behind`]), after `--restarted`.
///
/// `--res`, `--dlss` and `--fg-type` are words of the fixed lists above and
/// `--fps`, `--framegen` and `--hdr-white` numbers, so only the `--set`
/// entries are quoted.
/// `--preload` is not carried: the menu asks for a preload by itself
/// (`VICTORY_PRELOAD=1`), for that one start.
///
/// `res`: the picture the start has (`settings`' `VICTORY_MENU_RES`, the menu's
/// file over `--res`), not the option: the restart tells a picture chosen in F1
/// from it, and with `--res` handed on, a picture line the file already held at
/// the first start read as one chosen since.
///
/// `had`: the menu's lines `--set` goes over at this start ([`lost_to_set`]),
/// handed on as `--menu-had` by the same rules as the `--set` entries.
fn carried(o: &Play, res: &str, had: &[String]) -> String {
    let mut line = format!(" --restarted --res {res} --dlss {} --fg-type {} --fps {}", o.dlss, o.fg_type, o.fps);
    if o.series_s {
        line.push_str(" --series-s");
    }
    if let Some(times) = o.framegen {
        line.push_str(&format!(" --framegen {times}"));
    }
    // Both handed on as given: `--framegen-ready` is the default and changes nothing,
    // and `--no-framegen-ready` wins over it in `settings`.
    if o.framegen_ready {
        line.push_str(" --framegen-ready");
    }
    if o.no_framegen_ready {
        line.push_str(" --no-framegen-ready");
    }
    // Ray Reconstruction (on unless asked off) and HDR as options, under the menu's file as
    // at the first start: their F1 rows saved since still go over them (RAY RECONSTRUCTION
    // saved on, "1", over --no-ray-reconstruction; saved off, "0", over the default).
    if o.no_ray_reconstruction {
        line.push_str(" --no-ray-reconstruction");
    }
    if o.hdr {
        line.push_str(" --hdr");
    }
    if let Some(white) = o.hdr_white {
        line.push_str(&format!(" --hdr-white {white}"));
    }
    for entry in o.more.iter().filter(|entry| left_behind(entry).is_none()) {
        line.push_str(" --set ");
        line.push_str(&quoted(entry));
    }
    // A line left behind here only means the file's line wins at the restart, as it did
    // before lines were handed on at all: nothing to say for it.
    for entry in had.iter().filter(|entry| left_behind(entry).is_none()) {
        line.push_str(" --menu-had ");
        line.push_str(&quoted(entry));
    }
    line
}

/// The menu's lines that `--set` goes over at this start, as `NAME=value`
/// (the file's last line for each name): handed on to a restart from the menu
/// (`--menu-had`, [`carried`]), where a line still as it was loses to `--set`
/// again instead of going over it ([`settings`]).
///
/// At a first start, the file's line of each `--set` name. At a restart, the
/// lines handed on that are still in the file as they were, of a name `--set`
/// still gives: one the player changed in F1 went over `--set` here and is not
/// handed on, so a restart after that one keeps the player's choice too.
///
/// The file holds values, not when they were written: a row put back in F1 to
/// the very value the file had at the first start reads as unchanged, and
/// `--set` wins it.
fn lost_to_set(o: &Play, menu: &[(String, String)]) -> Vec<String> {
    let saved = |k: &str| menu.iter().rev().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
    // The names `--set` gives, trimmed as `settings` applies them.
    let by_hand: Vec<&str> = o.more.iter().filter_map(|m| m.split_once('=')).map(|(k, _)| k.trim()).collect();
    let mut lost: Vec<String> = Vec::new();
    let mut add = |k: &str, v: &str| {
        // Once a name; the menu's own choices are not read as switches (`settings`).
        if !k.starts_with("VICTORY_MENU_") && !lost.iter().any(|l| l.split_once('=').is_some_and(|(n, _)| n == k)) {
            lost.push(format!("{k}={v}"));
        }
    };
    if o.restarted {
        for (k, v) in o.menu_had.iter().filter_map(|h| h.split_once('=')) {
            let (k, v) = (k.trim(), v.trim());
            if by_hand.contains(&k) && saved(k) == Some(v) {
                add(k, v);
            }
        }
    } else {
        for k in &by_hand {
            if let Some(v) = saved(k) {
                add(k, v);
            }
        }
    }
    lost
}

/// The settings of a start and whether it is the Series S profile: the
/// options, what the menu saved over them (`menu`), `--set` over both.
///
/// A restart from the menu (`o.restarted`) has the last two the other way
/// round: its `--set` entries are the first start's, handed on, and what the
/// menu saved since goes over them. A line the file held at the first start,
/// which `--set` went over there, is handed on as well (`--menu-had`,
/// [`lost_to_set`]): still as it was, it is no change made in F1 and `--set`
/// keeps going over it.
///
/// `streamline`: the folder with NVIDIA's files, if there is one.
fn settings(o: &Play, menu: &[(String, String)], streamline: Option<&Path>) -> (BTreeMap<String, String>, bool) {
    let saved = |k: &str| menu.iter().rev().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
    let series_s = saved("VICTORY_MENU_CONSOLE").map_or(o.series_s, |c| c == "series-s");
    let res = saved("VICTORY_MENU_RES").filter(|r| RESOLUTIONS.contains(r)).unwrap_or(&o.res);
    let saved_dlss = saved("VICTORY_MENU_DLSS").filter(|d| DLSS_MODES.contains(d));
    let mut dlss = saved_dlss.unwrap_or(&o.dlss);
    // Series S picture: the scene's size, which with DLSS on is its mode (the menu keeps the
    // two matched); not saved yet, it is the DLSS mode's. DLAA has none (`S_SIZES`): 720.
    let s_res = saved("VICTORY_MENU_S_RES")
        .and_then(|r| S_SIZES.iter().find(|(h, _)| *h == r))
        .or_else(|| S_SIZES.iter().find(|(_, m)| *m == dlss))
        .map_or("720", |(h, _)| *h);
    if series_s
        && dlss != "off"
        && let Some((_, mode)) = S_SIZES.iter().find(|(h, _)| *h == s_res)
    {
        dlss = *mode;
    }
    // 0 or unset: off (not loaded); 2 to 6: that many frames shown for each one rendered
    // (1, from an older file: 2).
    let (mut framegen, mut times) = (o.framegen.is_some(), o.framegen.unwrap_or(2));
    let mut menu_fg_off = false;
    if let Some(saved) = saved("VICTORY_MENU_FRAMEGEN") {
        let n = saved.parse::<u32>().ok().filter(|n| (1..=6).contains(n));
        framegen = n.is_some();
        menu_fg_off = n.is_none();
        if let Some(n) = n.filter(|n| *n >= 2) {
            times = n;
        }
    }
    let ready_asked = o.framegen_ready && !o.no_framegen_ready && !menu_fg_off;
    let fg_type = saved("VICTORY_MENU_FG_TYPE").filter(|t| FG_TYPES.contains(t)).unwrap_or(&o.fg_type);
    let pc_fsr = fg_type == "fsr4";
    let fps = saved("VICTORY_MENU_FPS")
        .and_then(|f| f.parse::<u32>().ok())
        .filter(|f| (1..=1000).contains(f))
        .unwrap_or(o.fps);

    let mut s: BTreeMap<String, String> = SETTINGS.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
    let mut set = |k: &str, v: &str| drop(s.insert(k.to_owned(), v.to_owned()));
    if !series_s {
        match res {
            "1440" => set("VICTORY_NATIVE_1440P", "1"),
            "1080to1440" => set("VICTORY_RENDER_1080P", "1"),
            "wide" => {
                set("VICTORY_NATIVE_1440P", "1");
                set("VICTORY_DISPLAY_WIDE", "5120x1440");
            }
            // 21:9, made the same way as 32:9
            "ultrawide" => {
                set("VICTORY_NATIVE_1440P", "1");
                set("VICTORY_DISPLAY_WIDE", "3440x1440");
            }
            _ => {}
        }
    }
    let (mut dlss_on, mut framegen_x) = (false, None);
    if pc_fsr {
        set("VICTORY_PC_FSR", "1");
        set("VICTORY_DLSS_MODE", "quality");
    }
    if !pc_fsr && dlss != "off"
        && let Some(dir) = streamline
    {
        dlss_on = true;
        set("VICTORY_DLSS", "1");
        set("VICTORY_DLSS_MODE", dlss);
        set("VICTORY_STREAMLINE_DIR", &dir.to_string_lossy());
        // Ray Reconstruction takes Super Resolution's place at the upscale, so it is
        // asked for only with DLSS on, and then by default. Set here, before the menu's lines
        // are laid over: `--no-ray-reconstruction` writes the off value (so F1's row shows
        // OFF), F1's row saved on ("1") or off ("0") goes over either, an empty value in the
        // menu's file is the default and changes nothing, and `--set` (VICTORY_DLSS_RR=0
        // included) wins.
        set("VICTORY_DLSS_RR", if o.no_ray_reconstruction { "0" } else { "1" });
        if framegen {
            framegen_x = Some(times);
        } else if ready_asked {
            framegen_x = Some(0); // ready, off
        }
        if let Some(x) = framegen_x {
            set("VICTORY_FRAMEGEN", "1");
            set("VICTORY_FRAMEGEN_X", &x.to_string());
            // Frame generation takes 1.5 to 2 GB of the card's memory, which the layer
            // otherwise fills with textures: on from the start it is left a fifth of the
            // budget; ready but off, a little less is held back.
            set("VICTORY_TEXTURE_ROOM_PERCENT", if framegen { "80" } else { "86" });
            set("VICTORY_FRAMEGEN_ROOM_RESERVE", "1");
        }
    }
    // AMD FSR 3 frame generation, made ready when `--framegen` or `--framegen-ready` is asked:
    // auto, the layer uses it only where DLSS frame generation does not run; fsr, DLSS frame
    // generation is not asked.
    // The layer checks the files and the card and says at the start what runs and why not.
    // Only with DLSS upscaling on (not DLAA, which runs at native resolution): it never runs
    // without DLSS's upscaling, and made ready without it (the
    // title's FidelityFX then left with AMD's files) the title stopped during the boot screens
    // (0x80000003 at +0x2219650, or exit code 3; #331, #459: --no-framegen-ready avoided it).
    let wants_fg = framegen || ready_asked;
    if (pc_fsr || dlss_on && dlss != "dlaa" && fg_type != "dlss") && wants_fg {
        set("VICTORY_FSR_FRAMEGEN", if pc_fsr { "4" } else { "1" });
        if matches!(fg_type, "fsr" | "fsr4") {
            s.remove("VICTORY_FRAMEGEN");
        }
        let mut set = |k: &str, v: &str| drop(s.insert(k.to_owned(), v.to_owned()));
        let x = *framegen_x.get_or_insert(if framegen { times } else { 0 });
        set("VICTORY_FRAMEGEN_X", &x.to_string());
        if !s.contains_key("VICTORY_TEXTURE_ROOM_PERCENT") {
            s.insert("VICTORY_TEXTURE_ROOM_PERCENT".to_owned(), if framegen { "80" } else { "86" }.to_owned());
            s.insert("VICTORY_FRAMEGEN_ROOM_RESERVE".to_owned(), "1".to_owned());
        }
    }
    // Full-size scenes wider than 2560x1440 (`dlaa` or `off` on 21:9 `ultrawide`,
    // 32:9 `wide`, or `4k`) exceed the Series X stock 2,199 MB render-target heap
    // and 710 MB scene pool (`heap_budget.rs`), which are sized for a 2560x1440
    // scene and otherwise hit the title's out-of-memory break (+0x2219650 /
    // +0x2473e88). Set proportional defaults before `--set` and menu overrides so
    // explicit user values still win.
    if !series_s && (dlss == "dlaa" || dlss == "off") {
        let wide_custom = s.contains_key("VICTORY_DISPLAY_WIDE") && res != "wide" && res != "ultrawide";
        let heaps = if res == "wide" || res == "4k" {
            Some(("8000", "1600"))
        } else if res == "ultrawide" || wide_custom {
            Some(("2976", "960"))
        } else {
            None
        };
        if let Some((rt_mb, pool_mb)) = heaps {
            s.entry("VICTORY_RT_HEAP_MB".to_owned()).or_insert_with(|| rt_mb.to_owned());
            s.entry("VICTORY_SCENE_POOL_MB".to_owned()).or_insert_with(|| pool_mb.to_owned());
        }
    }
    let mut set = |k: &str, v: &str| drop(s.insert(k.to_owned(), v.to_owned()));
    set("VICTORY_FRAME_INTERVAL_US", &(1_000_000.0 / f64::from(fps)).round().to_string());
    // HDR10 output and its paper white: before `--set` and the menu's file, so both go over
    // them (an F1 choice saved empty turns VICTORY_HDR off).
    if o.hdr {
        set("VICTORY_HDR", "1");
    }
    if let Some(white) = o.hdr_white {
        set("VICTORY_HDR_WHITE", &white.to_string());
    }
    // `--set`: over the menu's file at a start, under it at a restart from the menu.
    // A picture chosen in F1 also takes the place of a wide size handed on from the first
    // start: left in, the title would be patched to that size whatever was chosen (run.rs
    // takes the wide path whenever VICTORY_DISPLAY_WIDE is set). Chosen means other than the
    // picture handed on (`--res` at a restart is the first start's, `carried`): the same
    // line in the file since the first start keeps the size it had there.
    let picture_changed = saved("VICTORY_MENU_RES").is_some_and(|r| RESOLUTIONS.contains(&r) && r != o.res);
    let by_hand = |s: &mut BTreeMap<String, String>| {
        for (k, v) in o.more.iter().filter_map(|m| m.split_once('=')) {
            let k = k.trim();
            if o.restarted && picture_changed && k == "VICTORY_DISPLAY_WIDE" {
                continue;
            }
            // A texture room given by hand is not frame generation's reserve, as with the
            // menu's line below.
            if k == "VICTORY_TEXTURE_ROOM_PERCENT" {
                s.remove("VICTORY_FRAMEGEN_ROOM_RESERVE");
            }
            s.insert(k.to_owned(), v.trim().to_owned());
        }
    };
    // At a restart: the lines `--set` went over at the first start and that are still as
    // they were, which go under `--set` again.
    let lost = if o.restarted { lost_to_set(o, menu) } else { Vec::new() };
    if o.restarted {
        by_hand(&mut s);
    }
    for (k, v) in menu.iter().filter(|(k, _)| !k.starts_with("VICTORY_MENU_")) {
        if lost.iter().any(|l| l.split_once('=').is_some_and(|(n, _)| n == k)) {
            continue;
        }
        if k == "VICTORY_TEXTURE_ROOM_PERCENT" {
            s.remove("VICTORY_FRAMEGEN_ROOM_RESERVE");
        }
        if v.is_empty() {
            // an empty RAY RECONSTRUCTION value is the default, which is on (as in PLAY.cmd)
            if k != "VICTORY_DLSS_RR" {
                s.remove(k);
            }
        } else {
            s.insert(k.clone(), v.clone());
        }
    }
    if !o.restarted {
        by_hand(&mut s);
    }
    // Native ray tracing adds ~1 GiB of card-resident `by_address` arenas; when no explicit
    // texture-room percentage was given (`VICTORY_FRAMEGEN_ROOM_RESERVE` still stands), lower
    // the texture line so 12 GB cards stay under the DXGI budget with frame generation on.
    if s.get("VICTORY_RT_NATIVE").is_some_and(|v| v == "1") && s.contains_key("VICTORY_FRAMEGEN_ROOM_RESERVE") {
        s.insert(
            "VICTORY_TEXTURE_ROOM_PERCENT".to_owned(),
            if framegen { "70" } else { "76" }.to_owned(),
        );
    }
    // The Series S profile has no 1440p-class output: a wide size given by `--set` or the
    // menu's file is left out, as `--res wide` is above (run.rs otherwise ends the start with
    // "1440p output needs the Series X profile"; a restart after CONSOLE was changed to
    // Series S in F1 hands on the first start's wide size). Said here, where it is known:
    // only `prepare` and a precompile's `settle` ask for these settings outside the tests,
    // each in a process of its own.
    if series_s && let Some(size) = s.remove("VICTORY_DISPLAY_WIDE") {
        println!("VICTORY_DISPLAY_WIDE={size} is left out: the Series S profile has no wide picture (it needs Series X).");
    }
    // For the menu: what it shows as the current choices.
    let mut set = |k: &str, v: &str| drop(s.insert(k.to_owned(), v.to_owned()));
    set("VICTORY_MENU_CONSOLE", if series_s { "series-s" } else { "series-x" });
    set("VICTORY_MENU_RES", res);
    set("VICTORY_MENU_S_RES", if dlss_on { s_res } else { "720" });
    // A failed SDK download disables the runtime for this start. F1 still edits the saved mode.
    set("VICTORY_MENU_DLSS", if dlss_on { dlss } else { saved_dlss.unwrap_or("off") });
    let menu_framegen = if pc_fsr && framegen { times } else { framegen_x.unwrap_or(0) };
    set("VICTORY_MENU_FRAMEGEN", &menu_framegen.to_string());
    set("VICTORY_MENU_FG_TYPE", fg_type);
    set("VICTORY_MENU_FPS", &fps.to_string());
    if !dlss_on {
        let mut off = Vec::new();
        // Said only where frame generation was asked for (on, or `--framegen-ready`): ready
        // by default, it would be said at every start without NVIDIA's files.
        if !pc_fsr && fg_type != "dlss" && (framegen || o.framegen_ready && !o.no_framegen_ready) {
            off.push("FRAME GEN OFF: DLSS IS OFF (FSR 3 NEEDS DLSS'S UPSCALING)");
        }
        if series_s && s_res != "720" {
            off.push("SERIES S PICTURE SET BACK TO 1280X720: OTHER SIZES NEED DLSS");
        }
        if !off.is_empty() {
            set(NO_DLSS_NOTE, &off.join("\n"));
        }
    }
    (s, series_s)
}

/// `year-month-day-hour-minute-second` (UTC) of `seconds` since 1970.
fn stamp(seconds: u64) -> String {
    let (days, rest) = (seconds / 86_400, seconds % 86_400);
    // (Howard Hinnant's civil-from-days.)
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (day, month) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}{month:02}{day:02}-{:02}{:02}{:02}", rest / 3600, rest % 3600 / 60, rest % 60)
}

/// A new log file's name under `logs`, the thirty newest of ours kept. The
/// process id is part of it: two starts in one second (a test beside a
/// player's own start, 2026-11-26) had the same name, and one of them was
/// left without a log. Ten were kept before: one evening's short test
/// starts (2026-11-27) pushed out every real session of the day, the
/// device removals among them.
fn log_file(logs: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(logs).with_context(|| format!("creating {}", logs.display()))?;
    let mut old: Vec<PathBuf> = std::fs::read_dir(logs)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        // ("play-": the name before 2026-11-27; it sorts first, so goes first.)
        .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with(LOG_PREFIX) || n.to_string_lossy().starts_with("play-")))
        .collect();
    old.sort();
    // 29 old ones and the new one: the thirty newest.
    for gone in old.iter().rev().skip(29) {
        let _ = std::fs::remove_file(gone);
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    Ok(logs.join(format!("{LOG_PREFIX}{}-{}.log", stamp(now), std::process::id())))
}

/// The start of the built-in launcher's log names (scripts\play-foxhound.ps1's
/// are `victory-nvidia-<date>-<time>.log`, kept apart from these).
const LOG_PREFIX: &str = "victory-nvidia-play-";

/// Runs the fetcher: NVIDIA's files from NVIDIA's GitHub into `to`. `rr`:
/// Ray Reconstruction's two as well. The script gets only what is not there
/// yet, so a second run for those two downloads nothing else.
fn fetch(to: &Path, rr: bool) -> Result<()> {
    std::fs::create_dir_all(to).with_context(|| format!("creating {}", to.display()))?;
    let script = to.join("get-nvidia-sdks.ps1");
    std::fs::write(&script, FETCH).with_context(|| format!("writing {}", script.display()))?;
    let mut fetcher = std::process::Command::new("powershell.exe");
    fetcher.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"]).arg(&script).arg("-To").arg(to);
    if rr {
        fetcher.arg("-RayReconstruction");
    }
    let status = fetcher.status().context("starting Windows PowerShell")?;
    let _ = std::fs::remove_file(&script);
    let bin = to.join("Streamline").join("bin").join("x64");
    // The script fails as a whole when any file it was asked for is missing. Where DLSS's
    // own are there and only Ray Reconstruction's two are not, that is what is said: the
    // title still runs with DLSS, and Super Resolution takes the upscaling.
    anyhow::ensure!(
        !(rr && has_streamline(&bin) && !has_rr(&bin)),
        "Ray Reconstruction's two files ({}) did not arrive (see above); Super Resolution runs",
        RR_FILES.join(", ")
    );
    anyhow::ensure!(
        status.success() && has_streamline(&bin),
        "NVIDIA's files did not arrive (see above); the title runs without DLSS and frame generation"
    );
    Ok(())
}

/// `victory get-dlss`; `rr` (`--ray-reconstruction`): Ray Reconstruction's
/// two files as well.
pub(crate) fn get_dlss(rr: bool) -> Result<()> {
    let to = nvidia_home()?;
    let _ = std::fs::remove_file(to.join("declined"));
    fetch(&to, rr)
}

/// The folder Ray Reconstruction's two files are missing from, at a start
/// whose settings `s` ask for it with DLSS on: the one the layer will load
/// NVIDIA's files from (`VICTORY_STREAMLINE_DIR`). `None`: not asked for, or
/// both are there.
fn rr_missing_from(s: &BTreeMap<String, String>) -> Option<PathBuf> {
    let on = |k: &str| s.get(k).is_some_and(|v| v.trim() == "1");
    if !on("VICTORY_DLSS") || !on("VICTORY_DLSS_RR") {
        return None;
    }
    let folder = PathBuf::from(s.get("VICTORY_STREAMLINE_DIR").filter(|d| !d.trim().is_empty())?);
    (!has_rr(&folder)).then_some(folder)
}

/// With Ray Reconstruction on and its two files missing from `folder` (the
/// start's NVIDIA folder): fetched first, with no question (it is on with DLSS
/// unless turned off, and `offer_dlss` names the 46 MB), but only into the folder `get-dlss`
/// fills. A folder `VICTORY_STREAMLINE_DIR` names, or one beside the program,
/// is someone's own: nothing is put there, and the reason is said.
fn bring_rr(folder: &Path) {
    let ours = nvidia_home().ok().filter(|to| same_folder(folder, &to.join("Streamline").join("bin").join("x64")));
    let Some(to) = ours else {
        println!(
            "RAY RECONSTRUCTION is on, but the NVIDIA folder in use ({}) has no {}, and it is not",
            folder.display(),
            RR_FILES.join(" / ")
        );
        println!("the one this program fills: DLSS Super Resolution runs in its place.");
        return;
    };
    println!("RAY RECONSTRUCTION is on and its two NVIDIA files are not on this PC yet: downloading them (46 MB, once).");
    if let Err(e) = fetch(&to, true) {
        println!("{e:#}");
    }
}

/// Asks once, at a start without NVIDIA's files, whether to fetch them.
/// `picked`: DLSS was turned on in the F1 menu, which says they are fetched at
/// the next start: they are, without asking, also after an earlier "no"
/// (players who said no and later picked DLSS in F1 saw it turn off again at
/// every start, #514).
fn offer_dlss(picked: bool) {
    let Ok(to) = nvidia_home() else { return };
    if picked {
        println!("DLSS was picked in the F1 menu: fetching NVIDIA's DLSS and frame generation files from");
        println!("github.com/NVIDIA-RTX/Streamline (NVIDIA's own, under NVIDIA's licences; about 70 MB, once).");
        let _ = std::fs::remove_file(to.join("declined"));
        // (Ray Reconstruction's two are fetched by `prepare`, once the settings say it is on.)
        if let Err(e) = fetch(&to, false) {
            println!("{e:#}");
        }
        return;
    }
    let declined = to.join("declined");
    if declined.exists() || !std::io::stdin().is_terminal() {
        println!("No NVIDIA files: running without DLSS and frame generation (`victory get-dlss` fetches them).");
        return;
    }
    println!("NVIDIA's DLSS and frame generation files are not on this PC yet. They are NVIDIA's own,");
    println!("under NVIDIA's licences, and come from github.com/NVIDIA-RTX/Streamline (about 70 MB, once).");
    println!("DLSS Ray Reconstruction, on with DLSS, then fetches its own two files (46 MB more) at that start, unless it is off.");
    print!("Download them now? [Y/n] ");
    let _ = std::io::stdout().flush();
    let mut answer = String::new();
    let _ = std::io::stdin().read_line(&mut answer);
    if answer.trim().to_ascii_lowercase().starts_with('n') {
        let _ = std::fs::create_dir_all(&to);
        let _ = std::fs::write(&declined, "asked once; `victory get-dlss` fetches them\r\n");
        println!("Not downloaded. `victory get-dlss` does it later; the title runs with its own upscaling.");
    } else if let Err(e) = fetch(&to, false) {
        // (Ray Reconstruction's two are fetched by `prepare`, once the settings say it is on.)
        println!("{e:#}");
    }
}

/// Runs the AMD fetcher: AMD's FSR 3 files from AMD's GitHub into `to`.
fn fetch_fsr(to: &Path) -> Result<()> {
    std::fs::create_dir_all(to).with_context(|| format!("creating {}", to.display()))?;
    let script = to.join("get-amd-fsr.ps1");
    std::fs::write(&script, FETCH_FSR).with_context(|| format!("writing {}", script.display()))?;
    let status = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(&script)
        .arg("-To")
        .arg(to)
        .status()
        .context("starting Windows PowerShell")?;
    let _ = std::fs::remove_file(&script);
    anyhow::ensure!(
        status.success() && has_fsr(to),
        "AMD's files did not arrive (see above); the title runs without FSR 3 frame generation"
    );
    Ok(())
}

/// `victory get-fsr`.
pub(crate) fn get_fsr() -> Result<()> {
    let to = amd_home()?;
    let _ = std::fs::remove_file(to.join("declined"));
    fetch_fsr(&to)
}

/// Asks once, at a start that would use FSR 3 without AMD's files, whether to fetch them.
fn offer_fsr(card: &str) {
    let Ok(to) = amd_home() else { return };
    let declined = to.join("declined");
    if declined.exists() || !std::io::stdin().is_terminal() {
        println!("No AMD FSR 3 files: frame generation stays off on this card (`victory get-fsr` fetches them).");
        return;
    }
    if card.is_empty() {
        println!("FSR 3 frame generation is chosen, and AMD's files for it are not on this PC yet.");
    } else {
        println!("This card ({card}) has no DLSS frame generation (it needs an RTX 40 or later), but AMD's");
        println!("FSR 3 frame generation runs on it (2x). AMD's files for it are not on this PC yet.");
    }
    println!("They are AMD's own, under AMD's licence, and come from github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK");
    println!("(about 30 MB, once).");
    print!("Download them now? [Y/n] ");
    let _ = std::io::stdout().flush();
    let mut answer = String::new();
    let _ = std::io::stdin().read_line(&mut answer);
    if answer.trim().to_ascii_lowercase().starts_with('n') {
        let _ = std::fs::create_dir_all(&to);
        let _ = std::fs::write(&declined, "asked once; `victory get-fsr` fetches them\r\n");
        println!("Not downloaded. `victory get-fsr` does it later; the title runs without frame generation.");
    } else if let Err(e) = fetch_fsr(&to) {
        println!("{e:#}");
    }
}

/// `scripts\get-mfg-unlocker.ps1`, run by Windows PowerShell.
const FETCH_MFG: &str = include_str!("../../../scripts/get-mfg-unlocker.ps1");

/// The mod's DLL, under its own name: loaded by this program (main.rs, [`load_mfg`]), not by
/// Windows in place of one of its own, so nothing is renamed or put beside the game.
const MFG_DLL: &str = "MFGUnlocker.dll";

/// Where `victory get-mfg` puts MFG Unlocker.
fn mfg_home() -> Result<PathBuf> {
    Ok(home()?.join("mfg-unlocker"))
}

/// A GeForce RTX of the 20 or 30 series ("NVIDIA GeForce RTX 3080", "... RTX 2060 SUPER"): DLSS
/// runs, DLSS Frame Generation only with MFG Unlocker. (Its model number is read as the layer
/// reads it, past a mark in the name.) Not the workstation cards: an "RTX 2000 Ada Generation"
/// runs DLSS Frame Generation itself (#312).
fn older_rtx(name: &str) -> bool {
    victory_hle::streamline::rtx_generation(name).is_some_and(|(series, workstation)| !workstation && matches!(series, 20 | 30))
}

/// Runs the fetcher: MFG Unlocker from its author's GitHub release into `to`.
fn fetch_mfg(to: &Path) -> Result<()> {
    std::fs::create_dir_all(to).with_context(|| format!("creating {}", to.display()))?;
    let script = to.join("get-mfg-unlocker.ps1");
    std::fs::write(&script, FETCH_MFG).with_context(|| format!("writing {}", script.display()))?;
    let status = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(&script)
        .arg("-To")
        .arg(to)
        .status()
        .context("starting Windows PowerShell")?;
    let _ = std::fs::remove_file(&script);
    anyhow::ensure!(
        status.success() && to.join(MFG_DLL).is_file(),
        "MFG Unlocker did not arrive (see above); the game runs without it"
    );
    Ok(())
}

/// `victory get-mfg`: fetches it (F1's MFG UNLOCKER turns it on).
pub(crate) fn get_mfg() -> Result<()> {
    let to = mfg_home()?;
    let _ = std::fs::remove_file(to.join("declined"));
    fetch_mfg(&to)?;
    println!("Turn it on in the game: F1, MFG UNLOCKER, ON (or `victory play --set VICTORY_MFG_UNLOCKER=1`).");
    Ok(())
}

/// Asks once, on an RTX 20 or 30 card, whether to turn MFG Unlocker on. No is the default: it is
/// someone else's mod, NVIDIA does not support what it does, and it was not tested here.
/// `true`: turned on (saved in `menu_file`, as the F1 menu would).
fn offer_mfg(card: &str, menu_file: &Path) -> bool {
    let Ok(to) = mfg_home() else { return false };
    let declined = to.join("declined");
    if declined.exists() || !std::io::stdin().is_terminal() {
        return false;
    }
    println!("This card ({card}) runs DLSS, but NVIDIA's DLSS frame generation only on RTX 40 and later.");
    println!("MFG Unlocker, someone else's mod (github.com/dashdogy/MFG-Unlocker, MIT licence, about 5 MB),");
    println!("unlocks it on RTX 20 and 30 cards. NVIDIA does not support that, and it was not tested with");
    println!("this game. On, it is downloaded now and loaded by victory.exe at every start with DLSS frame");
    println!("generation on or ready; F1, MFG UNLOCKER turns it off again. Off, the game uses AMD's FSR 3");
    println!("frame generation (2x) on this card.");
    print!("Turn MFG Unlocker on? [y/N] ");
    let _ = std::io::stdout().flush();
    let mut answer = String::new();
    let _ = std::io::stdin().read_line(&mut answer);
    let _ = std::fs::create_dir_all(&to);
    if !answer.trim().to_ascii_lowercase().starts_with('y') {
        let _ = std::fs::write(&declined, "asked once; F1, MFG UNLOCKER turns it on\r\n");
        println!("Left off. F1, MFG UNLOCKER turns it on later.");
        return false;
    }
    let mut text = std::fs::read_to_string(menu_file).unwrap_or_default();
    if !text.is_empty() && !text.ends_with('\n') {
        text.push_str("\r\n");
    }
    text.push_str("VICTORY_MFG_UNLOCKER=1\r\n");
    if let Err(e) = std::fs::write(menu_file, text) {
        println!("Could not save the choice ({e}); on for this start only.");
    }
    true
}

/// What FORCE 3X ON RTX 40 turns on in the start's settings: MFG Unlocker, and 3x frame
/// generation where it is on at 2x (off stays off; 4x to 6x stay).
fn force_mfg(s: &mut std::collections::BTreeMap<String, String>) {
    s.insert("VICTORY_MFG_UNLOCKER".to_owned(), "1".to_owned());
    if s.get("VICTORY_FRAMEGEN_X").is_some_and(|x| x == "2") {
        s.insert("VICTORY_FRAMEGEN_X".to_owned(), "3".to_owned());
        s.insert("VICTORY_MENU_FRAMEGEN".to_owned(), "3".to_owned());
    }
}

/// With MFG Unlocker on: the DLL, fetched first where it is missing (no question: turning it on
/// was the choice). `None`: not there (the reason said).
fn mfg_dll() -> Option<PathBuf> {
    let to = mfg_home().ok()?;
    let dll = to.join(MFG_DLL);
    if !dll.is_file() {
        println!("MFG UNLOCKER is on and not on this PC yet: downloading it.");
        if let Err(e) = fetch_mfg(&to) {
            println!("{e:#}");
            return None;
        }
    }
    Some(dll)
}

/// Whether a start with these settings loads MFG Unlocker: on (F1, MFG UNLOCKER), with DLSS frame
/// generation on or made ready (`VICTORY_FRAMEGEN=1`), the one thing it unlocks. Without that
/// (off, AMD's FSR 3 picked, or no DLSS) it would only be someone else's hooks in the game's
/// DirectX, for nothing: on an RTX 3060 with frame generation off, black and glitching textures
/// went away once it was off (#955).
fn mfg_loaded(s: &BTreeMap<String, String>) -> bool {
    let on = |k: &str| s.get(k).is_some_and(|v| v.trim() == "1");
    on("VICTORY_MFG_UNLOCKER") && on("VICTORY_FRAMEGEN")
}

/// Loads MFG Unlocker's DLL into this process, before the layer makes its device or loads
/// Streamline: it wraps NVIDIA's frame generation from there, as it would loaded by Windows in
/// place of `winmm.dll`. It writes its own logs and settings (`RTXMFG-...`) beside the program;
/// Backspace opens its menu.
fn load_mfg_dll(dll: &Path) {
    match victory_hle::streamline::load_mod("MFG Unlocker (F1, MFG UNLOCKER)", dll) {
        Ok(()) => println!("MFG Unlocker loaded ({}). Backspace opens its menu.", dll.display()),
        Err(code) => println!("MFG Unlocker did not load (Windows error {code}): running without it."),
    }
}

/// Loads MFG Unlocker (`VICTORY_MFG_UNLOCKER_DLL`, set by [`prepare`] with the option on).
pub(crate) fn load_mfg() {
    let Some(dll) = std::env::var_os("VICTORY_MFG_UNLOCKER_DLL").filter(|v| !v.is_empty()).map(PathBuf::from) else {
        return;
    };
    load_mfg_dll(&dll);
}

/// The same for `victory run` (what `scripts\play-foxhound.ps1` and the Steam program that runs
/// it start): that launcher only puts the F1 menu's `VICTORY_MFG_UNLOCKER=1` into the
/// environment and never named the DLL — that was `victory play`'s doing — so the mod was on in
/// the settings and never loaded in a game started from the script. Loaded under the condition
/// `victory play` uses (#955, #1089: with `VICTORY_FRAMEGEN=1`, the one thing it unlocks), and
/// with that off it is left out and not fetched either; the reason is said in this window and in
/// the start's log.
pub(crate) fn load_mfg_from_menu() {
    let on = |k: &str| std::env::var(k).is_ok_and(|v| v.trim() == "1");
    if !on("VICTORY_MFG_UNLOCKER") {
        return;
    }
    if !on("VICTORY_FRAMEGEN") {
        println!("MFG Unlocker is on but not loaded: this start has no DLSS frame generation (off, or");
        println!("AMD's FSR 3 picked), the one thing it unlocks. A start with it on or ready loads it.");
        return;
    }
    if let Some(dll) = mfg_dll() {
        load_mfg_dll(&dll);
    }
}

/// Loads every mod DLL of `%LOCALAPPDATA%\victory\mods`, by name, after MFG Unlocker's own
/// slot: mods that are not it, in their own place, each named in the log. A DLL that does not
/// load says so and costs the run nothing.
pub(crate) fn load_mods() {
    let Some(dir) = home().ok().map(|h| h.join("mods")) else {
        return;
    };
    let Ok(listed) = std::fs::read_dir(&dir) else {
        return;
    };
    let mut dlls: Vec<PathBuf> = listed
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|e| e.eq_ignore_ascii_case("dll")))
        .collect();
    dlls.sort();
    for dll in dlls {
        let name = dll.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        match victory_hle::streamline::load_mod(&format!("mod {name} (victory\\mods)"), &dll) {
            Ok(()) => println!("Mod {name} loaded ({}).", dll.display()),
            Err(code) => println!("Mod {name} did not load (Windows error {code}): running without it."),
        }
    }
}

/// `D3D12` beside this program: where Windows looks for Microsoft's newer
/// Direct3D 12 runtime (main.rs's `D3D12SDKPath`).
fn d3d12_dir() -> Result<PathBuf> {
    let program = std::env::current_exe().context("this program's own path")?;
    Ok(program.parent().map(Path::to_path_buf).unwrap_or_default().join("D3D12"))
}

/// The highest shader model the card the game runs on has (the one with the
/// most memory of its own, not Windows' first adapter), and that card's name,
/// asked by a process of our own (`victory shader-model`: a process keeps the
/// first Direct3D 12 runtime it loads, and this one is yet to choose). `None`:
/// no answer.
///
/// `adapter`: the `VICTORY_ADAPTER` the game is given (the start's settings,
/// else the launcher's, which is kept), handed to the probe in place of this
/// process's own: a `--set` or menu one is put in only before the game
/// starts, so the probe judged a card the game did not run on.
fn shader_model(adapter: Option<&str>) -> Option<((u32, u32), Option<String>)> {
    let program = std::env::current_exe().ok()?;
    let mut probe = std::process::Command::new(program);
    probe.arg("shader-model").env_remove("VICTORY_LOG_FILE").env_remove("VICTORY_ADAPTER");
    // The card the game's settings name, if they name one.
    if let Some(adapter) = adapter {
        probe.env("VICTORY_ADAPTER", adapter);
    }
    let out = probe
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    read_shader_model(&String::from_utf8_lossy(&out.stdout))
}

/// What `victory shader-model` printed: the model (the last line with a dot) and the card it
/// asked (its `card ...` line), so that a refusal names the card it measured (#1035).
fn read_shader_model(text: &str) -> Option<((u32, u32), Option<String>)> {
    let (major, minor) = text.lines().rev().find_map(|l| l.trim().split_once('.'))?;
    let card = text.lines().find_map(|l| l.trim().strip_prefix("card ")).map(str::trim).filter(|c| !c.is_empty());
    Some(((major.parse().ok()?, minor.parse().ok()?), card.map(str::to_owned)))
}

/// Runs the fetcher: Microsoft's D3D12Core.dll from nuget.org into `to`.
fn fetch_d3d12(to: &Path) -> Result<()> {
    std::fs::create_dir_all(to).with_context(|| format!("creating {} (beside victory.exe)", to.display()))?;
    let script = std::env::temp_dir().join(format!("victory-get-d3d12-{}.ps1", std::process::id()));
    std::fs::write(&script, FETCH_D3D12).with_context(|| format!("writing {}", script.display()))?;
    let status = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(&script)
        .arg("-To")
        .arg(to)
        .status()
        .context("starting Windows PowerShell")?;
    let _ = std::fs::remove_file(&script);
    anyhow::ensure!(
        status.success() && to.join("D3D12Core.dll").is_file(),
        "Microsoft's Direct3D 12 runtime did not arrive (see above)"
    );
    Ok(())
}

/// `victory get-d3d12`.
pub(crate) fn get_d3d12() -> Result<()> {
    fetch_d3d12(&d3d12_dir()?)
}

/// Makes sure the GPU runs the translated shaders' model (6.6) before the
/// title starts: where Windows' own Direct3D 12 does not (Windows 10),
/// Microsoft's newer runtime is fetched beside this program, after asking.
/// Below 6.6 every pipeline is refused and the title closes within seconds,
/// so a start that still cannot run it stops here, saying why.
///
/// On Windows 10 the runtime is fetched even where its own reports 6.6 or
/// more (an up-to-date driver says 6.8): Windows 10's own Direct3D 12
/// refuses the root signatures the translated shaders need (descriptor
/// heaps indexed directly), and the title closed a second after its first
/// frame (2026-11-27, Windows 10 21H2 LTSC with an RTX 4060, issue #290;
/// #123 and discussion #186 found the same refusal).
///
/// Under Wine and Proton nothing is checked or fetched: Wine says Windows 10,
/// but its Direct3D 12 is vkd3d-proton, which never loads Microsoft's
/// D3D12Core.dll and takes those root signatures (and the fetcher needs a
/// PowerShell that Proton does not have, so it asked at every start).
fn check_shader_model(adapter: Option<&str>) -> Result<()> {
    if crate::on_wine() {
        return Ok(());
    }
    let needed = victory_hle::streamline::SHADER_MODEL_NEEDED;
    // None: no device was made at all (Windows 10 22H2 with main.rs's D3D12SDKVersion and no
    // D3D12\ beside victory.exe), so there is no shader model to answer: fetch as below 6.6.
    let asked = shader_model(adapter);
    let on = asked.as_ref().and_then(|(_, card)| card.as_deref()).map(|c| format!(" on {c}")).unwrap_or_default();
    let found = asked.map(|(model, _)| model);
    let to = d3d12_dir()?;
    let had = to.join("D3D12Core.dll").is_file();
    let windows_10 = !had && crate::windows_build().is_some_and(|build| build < 22000);
    if found.is_some_and(|found| found >= needed) && !windows_10 {
        return Ok(());
    }
    if !had {
        match found {
            Some(found) if found < needed => {
                println!("This PC's Direct3D 12 runs shader model {}.{}{on}, and the game's translated shaders need 6.6.", found.0, found.1);
                println!("Windows 10's own Direct3D 12 stops at 6.5; Microsoft's newer runtime (the D3D12 Agility SDK)");
                println!("runs 6.6.");
            }
            Some(_) => {
                println!("This is Windows 10: its own Direct3D 12 refuses root signatures the game's translated shaders");
                println!("need, and the game would close at the start. Microsoft's newer runtime (the D3D12 Agility SDK)");
                println!("takes them.");
            }
            None => {
                println!("No Direct3D 12 device could be made with this PC's own runtime, and the game's translated");
                println!("shaders need shader model 6.6. Microsoft's newer runtime (the D3D12 Agility SDK) runs 6.6.");
            }
        }
        println!("It is Microsoft's own, under Microsoft's licence, from nuget.org (about 22 MB, once),");
        println!("and goes into {}.", to.display());
        let yes = if std::io::stdin().is_terminal() {
            print!("Download it now? [Y/n] ");
            let _ = std::io::stdout().flush();
            let mut answer = String::new();
            let _ = std::io::stdin().read_line(&mut answer);
            !answer.trim().to_ascii_lowercase().starts_with('n')
        } else {
            true
        };
        if yes {
            match fetch_d3d12(&to) {
                Ok(()) => {
                    // This process is yet to load Direct3D 12: it asks for the file now there.
                    crate::match_d3d12_core();
                    match shader_model(adapter).map(|(model, _)| model) {
                        Some(now) if now >= needed => {
                            println!("Shader model {}.{} with Microsoft's runtime. Starting the game.", now.0, now.1);
                            return Ok(());
                        }
                        Some(now) => {
                            println!("With Microsoft's runtime the GPU{on} still runs shader model {}.{}.", now.0, now.1);
                        }
                        None => println!("With Microsoft's runtime still no Direct3D 12 device could be made."),
                    }
                }
                Err(e) => println!("{e:#}"),
            }
        }
    }
    if found.is_some_and(|found| found >= needed) {
        println!("Starting with Windows 10's own Direct3D 12: the game may close at the start.");
        println!("`victory get-d3d12` fetches Microsoft's newer runtime later.");
        return Ok(());
    }
    // No answer either way: the start goes on, as it always did, and the host's log says why.
    let Some(now) = shader_model(adapter).map(|(model, _)| model).or(found) else { return Ok(()) };
    if now >= needed {
        return Ok(());
    }
    anyhow::bail!(
        "this PC's Direct3D 12 runs shader model {}.{}{on}, and the game needs 6.6: every shader would be \
         refused and the game would close at once. {}",
        now.0,
        now.1,
        if to.join("D3D12Core.dll").is_file() {
            runtime_in_place_advice(crate::windows_build())
        } else {
            "`victory get-d3d12` fetches Microsoft's newer runtime into D3D12 beside victory.exe; \
             or use Windows 11"
                .to_owned()
        }
    )
}

/// What to do when Microsoft's runtime is beside victory.exe and the card still runs below 6.6,
/// on Windows `build`. Windows 10 loads that runtime only from version 1909 with its updates
/// (build 18363.1350, or 19041.789 for 2004 and 20H2; Microsoft's "Getting started with the
/// Agility SDK"), so there an older Windows is as likely as the driver: #1035 had the runtime
/// fetched and still 6.5, on a card whose driver runs 6.8.
fn runtime_in_place_advice(build: Option<u32>) -> String {
    match build {
        Some(build) if build < 22000 => format!(
            "Microsoft's newer runtime is in place (D3D12 beside victory.exe), and this Windows 10 \
             (build {build}) did not take it. Windows 10 loads it from version 1909 with its updates \
             (build 18363.1350, or 19041.789 for 2004 and 20H2; 1809 and LTSC 2019 not at all): \
             update Windows (Windows Update), or the graphics driver"
        ),
        _ => "Microsoft's newer runtime is in place (D3D12 beside victory.exe), so it is the graphics \
              driver: update it, or use Windows 11"
            .to_owned(),
    }
}

/// DLLs beside this program under the names of Windows' own that it loads (a
/// mod's proxy: MFG Unlocker as `winmm.dll` unlocks DLSS Frame Generation on
/// RTX 20 and 30 cards), for the log: a report then says what else ran.
fn mod_dlls(here: &Path) -> Vec<String> {
    const NAMES: [&str; 7] = ["winmm.dll", "version.dll", "dxgi.dll", "d3d12.dll", "xinput1_4.dll", "dinput8.dll", "winhttp.dll"];
    NAMES.iter().filter(|n| here.join(n).is_file()).map(|n| (*n).to_owned()).collect()
}

/// RAM and page file together, in GB, that the game needs at least: while it runs
/// foxhound's test PC commits about 48 GB in all (31 GB of RAM, the rest in its page
/// file), and past Windows' limit allocations fail and the title stops ("Failed to
/// allocate ...").
const MEMORY_NEEDED_GB: u64 = 52;

/// The most the page files may grow to, in MB, from `PagingFiles` ("path min max"
/// a file, in MB): `None` where Windows manages a size (it grows as needed:
/// `?:\pagefile.sys`, a path alone, or `0 0`) or an entry cannot be read; 0 with no
/// page file.
fn page_files_most_mb(files: &[String]) -> Option<u64> {
    let mut most = 0;
    for file in files {
        if file.starts_with('?') {
            return None;
        }
        // From the end: a path may hold spaces.
        let mut words = file.split_whitespace().rev();
        let (Some(max), Some(min), Some(_path)) = (words.next(), words.next(), words.next()) else { return None };
        let (Ok(min), Ok(max)) = (min.parse::<u64>(), max.parse::<u64>()) else { return None };
        if min == 0 && max == 0 {
            return None;
        }
        most += max;
    }
    Some(most)
}

/// The warning before a start where Windows can give programs less memory than
/// [`MEMORY_NEEDED_GB`] (`ram` bytes, the page files as [`page_files_most_mb`]
/// reads them); `None` where there is enough or Windows manages the page file's size.
/// (foxhound 0.2.0-pre.4's launcher asks before Play; this one says so and starts,
/// since its restarts open a console of their own where a question would wait.)
fn memory_warning(ram: u64, files: &[String]) -> Option<String> {
    let most_mb = page_files_most_mb(files)?;
    let ram_gb = ram as f64 / (1u64 << 30) as f64;
    let total_gb = ram_gb + most_mb as f64 / 1024.0;
    if total_gb >= MEMORY_NEEDED_GB as f64 {
        return None;
    }
    let file = if most_mb == 0 { "no page file".to_owned() } else { format!("a page file of at most {:.0} GB", most_mb as f64 / 1024.0) };
    let needed_mb = (MEMORY_NEEDED_GB as f64 - ram_gb).ceil() * 1024.0;
    Some(format!(
        "Windows can give programs at most {total_gb:.0} GB of memory on this PC: {ram_gb:.0} GB of RAM and {file}.\n\
         While the game runs it can take about 48 GB; when Windows runs out, the game stops, often with \"Failed to allocate\".\n\
         Fix: Start, type \"View advanced system settings\", then Performance: Settings, Advanced, Virtual memory: Change.\n\
         Tick \"Automatically manage paging file size for all drives\" (or set a maximum of at least {needed_mb:.0} MB),\n\
         then restart Windows."
    ))
}

/// The file that says this victory.exe (its bytes) had its first start, where
/// every shader was made before the game ran: `%LOCALAPPDATA%\victory\warmed\<hash>`.
/// `None`: the exe could not be read.
fn warmup_mark(home: &Path, program: &Path) -> Option<PathBuf> {
    let bytes = std::fs::read(program).ok()?;
    let hash = blake3::hash(&bytes).to_hex();
    Some(home.join("warmed").join(&hash.as_str()[..16]))
}

/// The `VICTORY_ADAPTER` a start's settings will give the game, worked out
/// from `--set` and the menu's file by the order [`settings`] lays them in (a
/// start: `--set` over the file; a restart from the menu: the file over
/// `--set`, but for a line `--set` went over at the first start that is still
/// as it was). An empty value in the file unsets it, as there.
///
/// Known before the settings are: the shader model probe needs it before the
/// DLSS download is offered, so a PC that cannot run the game is told so first
/// (and `settings` says what it leaves out, which said twice would read as two
/// starts).
fn adapter_asked(o: &Play, menu: &[(String, String)]) -> Option<String> {
    const NAME: &str = "VICTORY_ADAPTER";
    // The last `--set` for it, trimmed as `settings` applies it.
    let by_hand = o
        .more
        .iter()
        .filter_map(|m| m.split_once('='))
        .rfind(|(k, _)| k.trim() == NAME)
        .map(|(_, v)| v.trim().to_owned());
    // The file's last line for it, unless it goes under `--set` at this restart.
    let under_set = o.restarted && lost_to_set(o, menu).iter().any(|l| l.split_once('=').is_some_and(|(n, _)| n == NAME));
    let saved = menu.iter().rev().find(|(k, _)| k == NAME).filter(|_| !under_set).map(|(_, v)| v.clone());
    if (o.restarted && saved.is_some()) || by_hand.is_none() {
        saved.filter(|v| !v.is_empty())
    } else {
        by_hand
    }
}

/// What a start needs once its settings are in the environment.
pub(crate) struct Ready {
    pub(crate) exe: PathBuf,
    pub(crate) series_s: bool,
    /// The first start of this victory.exe: every shader is made before the
    /// game runs (`preload`), since the driver has none of them yet.
    pub(crate) preload: bool,
}

/// The title's executable: the one `named`, else `GAME` beside this
/// program (`here`), else in the current folder; in its plain form.
fn title(named: Option<&Path>, here: &Path) -> Result<PathBuf> {
    let exe = match named {
        Some(exe) => exe.to_path_buf(),
        None => [here.join(GAME), PathBuf::from(GAME)].into_iter().find(|p| p.is_file()).with_context(|| {
            format!(
                "no {GAME} beside this program ({}): put the program into your own dump's folder, \
                 or name the title's executable (`victory play <path to {GAME}>`)",
                here.display()
            )
        })?,
    };
    anyhow::ensure!(exe.is_file(), "no {}", exe.display());
    Ok(std::fs::canonicalize(&exe).map_or(exe, |canonical| without_verbatim_prefix(&canonical)))
}

/// Puts a start's settings into the environment: every `VICTORY_...`
/// variable but those in `KEPT` (compared without case, [`stale_switch`]) is
/// cleared first, then `s` is set. Called first thing, before any thread of
/// ours is started.
fn put(s: &BTreeMap<String, String>) {
    let leftover = leftovers(std::env::vars_os().filter_map(|(k, _)| k.into_string().ok()));
    // SAFETY: the first thing this process does: no other thread of ours runs yet.
    unsafe {
        for k in leftover {
            std::env::remove_var(k);
        }
        for (k, v) in s {
            std::env::set_var(k, v);
        }
    }
}

/// `victory precompile`: what a start with the same options translates and
/// builds, made before the title is started.
#[derive(clap::Args, Clone, Debug)]
pub(crate) struct Precompile {
    /// Every option of `play`, so that the settings (some are in the shader
    /// cache's key) are the ones the game then starts with. The title's
    /// executable may be named by its folder here too.
    #[command(flatten)]
    pub(crate) play: Play,
    /// Translation threads (default: every logical core).
    #[arg(long)]
    pub(crate) jobs: Option<usize>,
    /// Every file of the title's folder read for shaders, as `victory
    /// shaders` does, not only its programs and its shader files.
    #[arg(long)]
    pub(crate) deep: bool,
    /// Only the shaders: no host pipelines.
    #[arg(long)]
    pub(crate) shaders_only: bool,
    /// Every pipeline the title ever created on this PC, not only those
    /// earlier runs drew with.
    #[arg(long)]
    pub(crate) every_pipeline: bool,
    /// Says whether a precompile is worth offering, once per build and
    /// translator settings: exit status 10 when it is, 0 when not. Does
    /// nothing else (no device is opened): PLAY.cmd asks with it at a start.
    #[arg(long)]
    pub(crate) offer: bool,
}

/// Defaults `VICTORY_CACHE_DIR` to `<game_folder>\Cache` when unset and the
/// title's executable lies outside the repository, so precompile, warm workers,
/// run, and F1 restarts share one folder beside the title.
fn default_title_cache_dir(exe: &Path) {
    if std::env::var_os("VICTORY_CACHE_DIR").is_some_and(|v| !v.is_empty()) {
        return;
    }
    if let Some(parent) = exe.parent()
        && parent.join(GAME).is_file()
    {
        let cache = parent.join("Cache");
        if victory_core::ensure_outside_repo(&cache).is_ok() {
            // SAFETY: single-threaded startup before any worker or title thread runs.
            unsafe {
                std::env::set_var("VICTORY_CACHE_DIR", &cache);
            }
        }
    }
}

/// The settings a start with these options would run with, put into the
/// environment, and the title's executable: nothing else a start does.
/// Called first thing, as `prepare` is. What `prepare` adds after
/// `settings` (AMD's folder, MFG Unlocker, the warm-up restart, the menu's
/// and the log's names) changes neither a translation nor a pipeline, and
/// nothing is asked or fetched here.
pub(crate) fn settle(o: &Play) -> Result<PathBuf> {
    let program = std::env::current_exe().context("this program's own path")?;
    let here = program.parent().map(Path::to_path_buf).unwrap_or_default();
    // A folder stands for the title's executable in it (`play` itself takes
    // only the executable, and goes on doing so).
    let named = o.exe.as_ref().map(|p| if p.is_dir() { p.join(GAME) } else { p.clone() });
    let exe = title(named.as_deref(), &here)?;
    default_title_cache_dir(&exe);
    // What the F1 menu saved goes over the options, as at a start.
    let home = home()?;
    let menu = parse_menu(&std::fs::read_to_string(home.join("victory-settings.txt")).unwrap_or_default());
    // NVIDIA's files where they already are; nothing is offered here.
    let streamline = streamline_dir(&here);
    let (s, _) = settings(o, &menu, streamline.as_deref());
    put(&s);
    Ok(exe)
}

/// Finds the title, puts the settings into the environment and names the
/// log file (`VICTORY_LOG_FILE`). Called first thing, before any thread of
/// ours is started and before logging is set up.
pub(crate) fn prepare(o: &Play) -> Result<Ready> {
    let program = std::env::current_exe().context("this program's own path")?;
    let here = program.parent().map(Path::to_path_buf).unwrap_or_default();
    let exe = title(o.exe.as_deref(), &here)?;
    default_title_cache_dir(&exe);

    let home = home()?;
    std::fs::create_dir_all(&home).with_context(|| format!("creating {}", home.display()))?;
    let menu_file = home.join("victory-settings.txt");
    let menu = parse_menu(&std::fs::read_to_string(&menu_file).unwrap_or_default());
    // The shader model of the card the game will run on, before anything is offered for
    // download: a PC that cannot run the game is told so first. Asked with the start's own
    // VICTORY_ADAPTER (a `--set` or menu one reaches only the game), else the launcher's,
    // which is kept (`KEPT`) when the settings name none.
    check_shader_model(adapter_asked(o, &menu).or_else(|| std::env::var("VICTORY_ADAPTER").ok()).as_deref())?;
    if let Some((ram, files)) = victory_hle::streamline::ram_and_page_files()
        && let Some(warning) = memory_warning(ram, &files)
    {
        println!("{warning}");
    }
    let picked = menu.iter().rev().find(|(k, _)| k == "VICTORY_MENU_DLSS").map(|(_, v)| v.as_str());
    let (planned, _) = settings(o, &menu, Some(Path::new(".")));
    let uses_pc_fsr = planned.get("VICTORY_PC_FSR").is_some_and(|v| v == "1");
    if !uses_pc_fsr && planned.contains_key("VICTORY_DLSS") && streamline_dir(&here).is_none() {
        offer_dlss(picked.is_some_and(|d| DLSS_MODES.contains(&d)));
    }
    let streamline = streamline_dir(&here);
    let (mut s, series_s) = settings(o, &menu, streamline.as_deref());
    let no_dlss_note = s.remove(NO_DLSS_NOTE).unwrap_or_default();
    // Mouse and keyboard (F1, MOUSE AND KEYBOARD; ItsMK1/VIctory-MnK-patches, GPL-3.0): the
    // bindings in `bindings.ini` here, written with the defaults the first time; a
    // VICTORY_MNK_BINDINGS already set (--set) names another file.
    if s.get("VICTORY_MNK").is_some_and(|v| v == "1") && !s.contains_key("VICTORY_MNK_BINDINGS") {
        let file = home.join("bindings.ini");
        if !file.is_file() {
            let _ = std::fs::write(&file, MNK_BINDINGS);
        }
        if file.is_file() {
            println!("mouse/keyboard on: keys and sensitivity in {}", file.display());
            s.insert("VICTORY_MNK_BINDINGS".to_owned(), file.to_string_lossy().into_owned());
        }
    }
    // Ray Reconstruction on (the default with DLSS, unless turned off) with
    // DLSS: its two NVIDIA files, where the folder this start loads from lacks them.
    if let Some(folder) = rr_missing_from(&s) {
        bring_rr(&folder);
    }
    // FSR 3 made ready: AMD's files, asked for only where they would be used (FSR 3 chosen,
    // or a card without DLSS Frame Generation).
    if s.contains_key("VICTORY_FSR_FRAMEGEN") || uses_pc_fsr {
        if !uses_pc_fsr && fidelityfx_dir(&here).is_none() {
            let chosen = s.get("VICTORY_MENU_FG_TYPE").is_some_and(|t| matches!(t.as_str(), "fsr" | "fsr4"));
            let card = victory_hle::streamline::adapter_name().unwrap_or_default();
            if chosen || !victory_hle::streamline::dlss_framegen_card(&card) {
                offer_fsr(if chosen { "" } else { &card });
            }
        }
        if let Some(dir) = fidelityfx_dir(&here) {
            s.insert("VICTORY_FIDELITYFX_DIR".to_owned(), dir.to_string_lossy().into_owned());
        }
    }
    // MFG Unlocker (F1, MFG UNLOCKER): DLSS frame generation on RTX 20 and 30 cards. Asked once
    // on such a card with DLSS on, where the choice was never made and no mod DLL is beside us.
    let mods = mod_dlls(&here);
    if s.contains_key("VICTORY_DLSS")
        && !menu.iter().any(|(k, _)| k == "VICTORY_MFG_UNLOCKER")
        && !s.contains_key("VICTORY_MFG_UNLOCKER")
        && mods.is_empty()
        && let Some(card) = victory_hle::streamline::adapter_name().filter(|c| older_rtx(c))
        && offer_mfg(&card, &menu_file)
    {
        s.insert("VICTORY_MFG_UNLOCKER".to_owned(), "1".to_owned());
    }
    // F1's FORCE 3X ON RTX 40 (`VICTORY_FORCE_MFG_RTX40=1`): MFG Unlocker on, and frame generation
    // at 3x where it was on at 2x. The layer still asks Streamline how many frames the card gives
    // and keeps 2x if the mod did not raise that (`streamline.rs`, "more frames asked").
    let forced = s.get("VICTORY_FORCE_MFG_RTX40").map(String::as_str)
        .or_else(|| menu.iter().find(|(k, _)| k == "VICTORY_FORCE_MFG_RTX40").map(|(_, v)| v.as_str()))
        == Some("1");
    if forced {
        force_mfg(&mut s);
    }
    // Fetched once it is on, as turning it on said; loaded only where it unlocks something.
    if s.get("VICTORY_MFG_UNLOCKER").is_some_and(|v| v == "1")
        && let Some(dll) = mfg_dll()
    {
        if mfg_loaded(&s) {
            s.insert("VICTORY_MFG_UNLOCKER_DLL".to_owned(), dll.to_string_lossy().into_owned());
        } else {
            println!("MFG Unlocker is on but not loaded: this start has no DLSS frame generation (off, or");
            println!("AMD's FSR 3 picked), the one thing it unlocks. A start with it on or ready loads it.");
        }
    }
    // The first start of this victory.exe (no mark for its bytes yet): every shader is made
    // before the game runs (main.rs calls `preload`), so the driver has them all before the
    // title's first frame instead of making them while the world loads.
    // `--set VICTORY_WARMUP_RESTART=<seconds>`: the warm-up restart instead.
    // Only with DLSS Frame Generation ready or on: its swap chain (Streamline's) is what held
    // a first run at 14 fps (#515, #574); without it a first run plays at full speed.
    // The mark is written here, not by the layer: its `warmup` only runs when
    // VICTORY_WARMUP_RESTART is above zero, so with that off nothing would ever write it and
    // every start would preload again.
    let mut preload = false;
    if !s.contains_key("VICTORY_WARMUP_RESTART")
        && s.get("VICTORY_FRAMEGEN").is_some_and(|v| v == "1")
        && let Some(mark) = warmup_mark(&home, &program)
        && !mark.exists()
    {
        if let Some(dir) = mark.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(&mark, "this victory.exe made every shader on its first start\r\n");
        println!("First start of this version of victory.exe: every shader is made before the game starts,");
        println!("once (this takes a while, and a new version's first run otherwise stays at about 14 fps).");
        preload = true;
    }
    // Where the menu saves, and how it starts the title again: with this start's options and
    // `--set` switches (`carried`). With the executable alone, a restart was a plain start:
    // the warm-up restart of a launcher's start came back with 54 switches for 89 (DLSS
    // quality for performance, a window for fullscreen, no pieces, send thread or sampler
    // table switch; 2026-11-27), and so did every "SAVE AND RESTART".
    for (entry, why) in o.more.iter().filter_map(|entry| left_behind(entry).map(|why| (entry, why))) {
        println!("--set {entry:?} is not kept at a restart from the F1 menu: {why}.");
    }
    s.insert("VICTORY_MENU_FILE".to_owned(), menu_file.to_string_lossy().into_owned());
    s.insert("VICTORY_MENU_PLAY".to_owned(), program.to_string_lossy().into_owned());
    s.insert("VICTORY_MENU_EXE".to_owned(), exe.to_string_lossy().into_owned());
    // The restart's console starts in the folder this start was made in (menu.rs, `restart`),
    // not the one the title may move to (`SetCurrentDirectoryA`): a relative `VICTORY_CONFIG`
    // is read from there again (upstream PR 563 by ghptc). No folder to name (it was removed
    // under us): the new console starts in the game process's folder, as before.
    match std::env::current_dir() {
        Ok(cwd) => drop(s.insert("VICTORY_MENU_CWD".to_owned(), cwd.to_string_lossy().into_owned())),
        Err(_) => drop(s.remove("VICTORY_MENU_CWD")),
    }
    // The picture this start resolved, handed on as the restart's `--res`, and the menu's
    // lines `--set` went over, as the restart's `--menu-had`.
    let res = s.get("VICTORY_MENU_RES").cloned().unwrap_or_else(|| o.res.clone());
    let had = lost_to_set(o, &menu);
    s.insert("VICTORY_MENU_ARGS".to_owned(), format!("play {}{}", quoted(&exe.to_string_lossy()), carried(o, &res, &had)));
    let log = log_file(&home.join("logs"))?;
    let console = if series_s { "series-s" } else { "series-x" };
    let line: Vec<String> = s.iter().map(|(k, v)| format!("{k}={v}")).collect();
    let mods_line = if mods.is_empty() {
        String::new()
    } else {
        println!("Beside this program, loaded in its place by Windows: {} (a mod, e.g. MFG Unlocker).", mods.join(", "));
        format!("# beside victory.exe (mods, loaded instead of Windows' own): {}\n", mods.join(" "))
    };
    // Windows' build under the switches: a player's log says which Windows the run had
    // (an issue named none), left out when Windows does not say.
    let windows_line = crate::windows_build().map_or(String::new(), |build| format!("# windows build {build}\n"));
    let note_lines: String = no_dlss_note.lines().map(|l| format!("# {l}\n")).collect();
    for l in no_dlss_note.lines() {
        println!("{l}");
    }
    std::fs::write(&log, format!("# console={console} build=release switches: {}\n{windows_line}{mods_line}{note_lines}", line.join(" ")))
        .with_context(|| format!("writing {}", log.display()))?;
    println!("Log: {}", log.display());
    s.insert("VICTORY_LOG_FILE".to_owned(), log.to_string_lossy().into_owned());

    put(&s);
    note_left_behind(&home);
    keep_ram();
    Ok(Ready { exe, series_s, preload })
}

/// `VICTORY_KEEP_RAM_GB=<n>` (unset: nothing): a hard minimum of `n` GB for
/// this process's working set, so that Windows does not trim the game's
/// memory out to the page file under pressure. On a 32 GB PC the game
/// commits about 28 GB; when the PC ran low, Windows cut its working set
/// from 15 GB to 2 GB at once and the game ran at half speed for minutes
/// while it read its memory back from disk. Other programs are paged out
/// instead. Too large a number for the PC, and Windows refuses it (logged).
fn keep_ram() {
    let Some(gb) = std::env::var("VICTORY_KEEP_RAM_GB")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|gb| *gb > 0)
    else {
        return;
    };
    unsafe extern "system" {
        // (The same signature as precompile.rs's declaration: one per program.)
        fn GetCurrentProcess() -> *mut std::ffi::c_void;
        fn SetProcessWorkingSetSizeEx(process: *mut std::ffi::c_void, min: usize, max: usize, flags: u32) -> i32;
        fn GetLastError() -> u32;
    }
    // QUOTA_LIMITS_HARDWS_MIN_ENABLE: the minimum is kept even under
    // pressure; QUOTA_LIMITS_HARDWS_MAX_DISABLE: the maximum is only a hint.
    const FLAGS: u32 = 0x1 | 0x8;
    let min = gb << 30;
    // SAFETY: our own process's pseudo handle and plain sizes.
    let (ok, error) = unsafe {
        let ok = SetProcessWorkingSetSizeEx(GetCurrentProcess(), min, min.saturating_mul(2), FLAGS) != 0;
        (ok, if ok { 0 } else { GetLastError() })
    };
    if ok {
        println!("Memory: at least {gb} GB of the game's memory is kept in RAM (VICTORY_KEEP_RAM_GB).");
    } else {
        println!("Memory: Windows refused to keep {gb} GB in RAM (error {error}); running without it.");
    }
}

/// The `VICTORY_...` variables to clear: every one but the kept paths.
/// Names compare without case, as Windows reads them: a differently cased
/// leftover would survive the clearing and still answer the settings'
/// lookups.
fn leftovers(names: impl Iterator<Item = String>) -> Vec<String> {
    names.filter(|k| stale_switch(k)).collect()
}

/// With `VICTORY_HOME` set: what starts from before it was kept wrote to
/// `%LOCALAPPDATA%\victory`, said once here (nothing is moved). The saves
/// there are read while the home has none of its own (`Config::resolve`);
/// the caches are not, since a home elsewhere is for a full C: drive.
/// Read after the environment is the title's, so it is what `run` sees.
fn note_left_behind(home: &Path) {
    let Ok(cfg) = victory_core::Config::load() else {
        // `run` says what is wrong with the config file.
        return;
    };
    if let Some(before) = victory_core::config::left_behind("data")
        && cfg.data_dir == before
    {
        println!(
            "Saves: read from {} (written there before VICTORY_HOME was kept); moving that folder to {} makes {} complete.",
            before.display(),
            home.join("data").display(),
            home.display()
        );
    }
    if let Some(before) = victory_core::config::left_behind("cache")
        && cfg.cache_dir == home.join("cache")
    {
        println!(
            "Caches: {} is no longer read with VICTORY_HOME set; moving it to {} saves translating the shaders again.",
            before.display(),
            cfg.cache_dir.display()
        );
    }
}

/// After a start that went wrong in a window of its own (a double click):
/// the text stays until a key is pressed.
pub(crate) fn hold_window() {
    if std::io::stdin().is_terminal() {
        print!("Press Enter to close this window.");
        let _ = std::io::stdout().flush();
        let _ = std::io::stdin().read_line(&mut String::new());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clearing_the_shader_cache_leaves_the_translated_title() {
        let cache = std::env::temp_dir().join(format!("victory-clear-shaders-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&cache);
        for (file, bytes) in [("shaders/00/a.bin", 3), ("shaders/01/b.bin", 4), ("pipelines/known-pipelines.bin", 5), ("images/title.dll", 7)] {
            let path = cache.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, vec![0u8; bytes]).unwrap();
        }
        assert_eq!(clear_shaders_in(&cache).unwrap(), 12);
        assert!(!cache.join("shaders").exists());
        assert!(!cache.join("pipelines").exists());
        assert!(cache.join("images/title.dll").is_file());
        // Again, with nothing left to clear.
        assert_eq!(clear_shaders_in(&cache).unwrap(), 0);
        let _ = std::fs::remove_dir_all(&cache);
    }

    fn options() -> Play {
        Play {
            exe: None,
            series_s: false,
            res: "1440".to_owned(),
            dlss: "quality".to_owned(),
            ray_reconstruction: false,
            no_ray_reconstruction: false,
            framegen: None,
            framegen_ready: false,
            no_framegen_ready: false,
            fg_type: "auto".to_owned(),
            fps: 1000,
            hdr: false,
            hdr_white: None,
            more: Vec::new(),
            preload: false,
            restarted: false,
            menu_had: Vec::new(),
        }
    }

    /// The clearing takes every `VICTORY_...` variable however it is
    /// cased, and leaves the kept paths: Windows reads the names without
    /// case, so `victory_framegen` would answer a `VICTORY_FRAMEGEN`
    /// lookup and survive the settings.
    #[test]
    fn a_differently_cased_victory_leftover_is_cleared_too() {
        let names = [
            "victory_framegen",
            "Victory_Fps",
            "VICTORY_GAME_DIR",
            "OTHER_VICTORY",
            "victory_lowercase",
        ];
        let gone = leftovers(names.into_iter().map(String::from));
        assert_eq!(
            gone,
            ["victory_framegen", "Victory_Fps", "victory_lowercase"]
        );
    }

    #[test]
    fn the_verbatim_prefix_goes_and_a_share_keeps_its_server() {
        let plain = |p: &str| without_verbatim_prefix(Path::new(p));
        assert_eq!(
            plain(r"\\?\C:\Games\title\game_scarlett_master.exe"),
            Path::new(r"C:\Games\title\game_scarlett_master.exe")
        );
        // What `canonicalize` gives a title on a network share or mapped drive: still a share.
        assert_eq!(
            plain(r"\\?\UNC\nas\games\title\game_scarlett_master.exe"),
            Path::new(r"\\nas\games\title\game_scarlett_master.exe")
        );
        assert_eq!(
            plain(r"D:\dump\game_scarlett_master.exe"),
            Path::new(r"D:\dump\game_scarlett_master.exe")
        );
    }

    #[test]
    fn a_plain_start_is_the_launchers() {
        let dir = Path::new(r"C:\nvidia");
        let (s, series_s) = settings(&options(), &[], Some(dir));
        assert!(!series_s);
        for (k, v) in SETTINGS {
            assert_eq!(s.get(*k).map(String::as_str), Some(*v), "{k}");
        }
        let get = |k: &str| s.get(k).map(String::as_str);
        assert_eq!(get("VICTORY_NATIVE_1440P"), Some("1"));
        assert_eq!((get("VICTORY_DLSS"), get("VICTORY_DLSS_MODE")), (Some("1"), Some("quality")));
        assert_eq!(get("VICTORY_STREAMLINE_DIR"), Some(r"C:\nvidia"));
        // frame generation is completely unloaded by default (native DXGI swap chain,
        // no Streamline proxy swap chain or texture-room clamp)
        assert!(!s.contains_key("VICTORY_FRAMEGEN") && !s.contains_key("VICTORY_FRAMEGEN_X"));
        assert!(!s.contains_key("VICTORY_FSR_FRAMEGEN") && !s.contains_key("VICTORY_TEXTURE_ROOM_PERCENT"));
        assert!(!s.contains_key("VICTORY_FRAMEGEN_ROOM_RESERVE"));
        assert_eq!((get("VICTORY_DLSS_PRESET"), get("VICTORY_REFLEX")), (Some("k"), Some("boost")));
        assert_eq!(get("VICTORY_FRAME_INTERVAL_US"), Some("1000"));
        assert_eq!((get("VICTORY_MENU_DLSS"), get("VICTORY_MENU_FRAMEGEN")), (Some("quality"), Some("0")));
        assert_eq!((get("VICTORY_MENU_CONSOLE"), get("VICTORY_MENU_FPS")), (Some("series-x"), Some("1000")));
        // `VICTORY_MENU_FRAMEGEN=0` also stays unloaded (not ready)
        let (s_zero, _) = settings(&options(), &parse_menu("VICTORY_MENU_FRAMEGEN=0\r\n"), Some(dir));
        assert!(!s_zero.contains_key("VICTORY_FRAMEGEN") && !s_zero.contains_key("VICTORY_FSR_FRAMEGEN"));
        // `--framegen-ready`: explicitly made ready, off, with memory held back
        let mut o = options();
        o.framegen_ready = true;
        let (s, _) = settings(&o, &[], Some(dir));
        let get = |k: &str| s.get(k).map(String::as_str);
        assert_eq!((get("VICTORY_FRAMEGEN"), get("VICTORY_FRAMEGEN_X")), (Some("1"), Some("0")));
        assert_eq!(get("VICTORY_FSR_FRAMEGEN"), Some("1"));
        assert_eq!(get("VICTORY_TEXTURE_ROOM_PERCENT"), Some("86"));
        assert_eq!(get("VICTORY_FRAMEGEN_ROOM_RESERVE"), Some("1"));
        // `--no-framegen-ready` wins over `--framegen-ready`
        o.no_framegen_ready = true;
        let (s, _) = settings(&o, &[], Some(dir));
        assert!(!s.contains_key("VICTORY_FRAMEGEN") && !s.contains_key("VICTORY_FRAMEGEN_X"));
        assert!(!s.contains_key("VICTORY_FSR_FRAMEGEN") && !s.contains_key("VICTORY_TEXTURE_ROOM_PERCENT"));
    }

    #[test]
    fn without_nvidias_files_there_is_no_dlss() {
        let (s, _) = settings(&options(), &[], None);
        let get = |k: &str| s.get(k).map(String::as_str);
        assert!(!s.contains_key("VICTORY_DLSS") && !s.contains_key("VICTORY_FRAMEGEN"));
        assert_eq!(get("VICTORY_MENU_DLSS"), Some("off"));
        // nor FSR 3 frame generation: not made ready without DLSS
        assert!(!s.contains_key("VICTORY_FSR_FRAMEGEN") && !s.contains_key("VICTORY_FRAMEGEN_X"));
        assert!(!s.contains_key("VICTORY_TEXTURE_ROOM_PERCENT"));
        assert_eq!(get("VICTORY_MENU_FG_TYPE"), Some("auto"));
        // nor when asked: made ready without DLSS, the title's own FidelityFX check stopped the
        // game (#331, #459)
        let mut o = options();
        o.framegen_ready = true;
        let (s, _) = settings(&o, &[], None);
        assert!(!s.contains_key("VICTORY_FSR_FRAMEGEN") && !s.contains_key("VICTORY_FRAMEGEN_X"));
    }

    #[test]
    fn saved_dlss_is_shown_even_when_the_download_failed() {
        let mut o = options();
        o.dlss = "off".into();
        let menu = parse_menu("VICTORY_MENU_DLSS=quality\r\nVICTORY_MENU_DLSS=balanced\r\n");
        let (missing, _) = settings(&o, &menu, None);
        assert_eq!(missing["VICTORY_MENU_DLSS"], "balanced");
        assert!(!missing.contains_key("VICTORY_DLSS"));
        assert!(!missing.contains_key("VICTORY_DLSS_MODE"));
        let (installed, _) = settings(&o, &menu, Some(Path::new("sdk")));
        assert_eq!(installed["VICTORY_DLSS_MODE"], "balanced");
        assert_eq!(installed["VICTORY_DLSS"], "1");
    }

    #[test]
    fn experimental_fsr4_uses_pc_upscaling_without_streamline() {
        let mut options = options();
        options.fg_type = "fsr4".to_owned();
        options.framegen = Some(2);
        let (settings, _) = settings(&options, &[], None);
        assert_eq!(settings["VICTORY_PC_FSR"], "1");
        assert_eq!(settings["VICTORY_FSR_FRAMEGEN"], "4");
        assert_eq!(settings["VICTORY_DLSS_MODE"], "quality");
        assert_eq!(settings["VICTORY_MENU_FRAMEGEN"], "2");
        assert!(!settings.contains_key("VICTORY_DLSS"));
        assert!(!settings.contains_key("VICTORY_FRAMEGEN"));
        // FSR 4 runs frame generation, so the "frame gen off" note must not be said
        assert!(!settings.contains_key(NO_DLSS_NOTE));
    }

    #[test]
    fn what_dlss_off_turns_off_is_said() {
        let note = |o: &Play, menu: &str, dir: Option<&Path>| settings(o, &parse_menu(menu), dir).0.remove(NO_DLSS_NOTE);
        let mut o = options();
        assert_eq!(note(&o, "", None), None);
        (o.series_s, o.framegen, o.dlss) = (true, Some(2), "performance".to_owned());
        let said = note(&o, "", None).unwrap();
        assert!(said.contains("FRAME GEN OFF") && said.contains("SERIES S PICTURE"), "{said}");
        assert_eq!(note(&o, "", Some(Path::new("x"))), None);
        // DLSS off chosen, at the game's own 720: only frame generation is lost
        let said = note(&o, "VICTORY_MENU_DLSS=off\r\nVICTORY_MENU_S_RES=720\r\n", Some(Path::new("x"))).unwrap();
        assert!(said.contains("FRAME GEN OFF") && !said.contains("SERIES S PICTURE"), "{said}");
    }

    #[test]
    fn fsr_chosen_leaves_dlss_frame_generation_unasked() {
        let mut o = options();
        o.framegen = Some(3);
        let menu = parse_menu("VICTORY_MENU_FG_TYPE=fsr\r\n");
        let (s, _) = settings(&o, &menu, Some(Path::new("x")));
        let get = |k: &str| s.get(k).map(String::as_str);
        assert_eq!((get("VICTORY_DLSS"), get("VICTORY_FRAMEGEN")), (Some("1"), None));
        assert_eq!((get("VICTORY_FSR_FRAMEGEN"), get("VICTORY_FRAMEGEN_X")), (Some("1"), Some("3")));
        assert_eq!((get("VICTORY_MENU_FG_TYPE"), get("VICTORY_MENU_FRAMEGEN")), (Some("fsr"), Some("3")));
        // dlss: no FSR 3
        o.fg_type = "dlss".to_owned();
        let (s, _) = settings(&o, &[], Some(Path::new("x")));
        assert_eq!((s.get("VICTORY_FRAMEGEN").map(String::as_str), s.get("VICTORY_FSR_FRAMEGEN")), (Some("1"), None));
    }

    #[test]
    fn dlaa_does_not_enable_fsr_frame_generation() {
        // DLAA runs at native resolution (scale 1.0), not upscaling; FSR 3 frame generation
        // crashes without DLSS upscaling (0x80000003 at +0x2219650, #663).
        let mut o = options();
        o.dlss = "dlaa".to_owned();
        o.framegen = Some(3);
        let (s, _) = settings(&o, &[], Some(Path::new("x")));
        let get = |k: &str| s.get(k).map(String::as_str);
        assert_eq!(get("VICTORY_DLSS"), Some("1"));
        assert_eq!(get("VICTORY_DLSS_MODE"), Some("dlaa"));
        // FSR 3 must not be set: DLAA is not upscaling
        assert!(!s.contains_key("VICTORY_FSR_FRAMEGEN"));
        // DLSS frame generation itself is fine with DLAA
        assert_eq!(get("VICTORY_FRAMEGEN"), Some("1"));
    }

    #[test]
    fn what_the_menu_saved_goes_over_the_options() {
        let menu = parse_menu(
            "# Saved by the F1 menu\r\nVICTORY_MENU_FRAMEGEN=6\r\nVICTORY_MENU_CONSOLE=series-s\r\n\
             VICTORY_MENU_DLSS=performance\r\nVICTORY_MENU_FPS=60\r\nVICTORY_BVH_BUILDER=\r\n\
             VICTORY_AMBIENT=0.5\r\nVICTORY_EARLY_DEPTH=\r\nnot a setting=1\r\n",
        );
        let (s, series_s) = settings(&options(), &menu, Some(Path::new("x")));
        let get = |k: &str| s.get(k).map(String::as_str);
        assert!(series_s);
        // the Series S profile has no picture size of its own
        assert_eq!(get("VICTORY_NATIVE_1440P"), None);
        assert_eq!((get("VICTORY_DLSS_MODE"), get("VICTORY_FRAMEGEN_X")), (Some("performance"), Some("6")));
        assert_eq!(get("VICTORY_TEXTURE_ROOM_PERCENT"), Some("80"));
        assert_eq!(get("VICTORY_FRAME_INTERVAL_US"), Some("16667"));
        // a switch with a value is set, an empty one unset; the menu's own choices are not switches
        assert_eq!((get("VICTORY_AMBIENT"), get("VICTORY_EARLY_DEPTH")), (Some("0.5"), None));
        assert_eq!(get("VICTORY_BVH_BUILDER"), None);
        assert_eq!(get("VICTORY_MENU_FRAMEGEN"), Some("6"));
    }

    #[test]
    fn the_series_s_picture_sets_the_scene() {
        let get = |s: &BTreeMap<String, String>, k: &str| s.get(k).cloned();
        let s_menu = |more: &str| parse_menu(&format!("VICTORY_MENU_CONSOLE=series-s\r\n{more}"));
        // not saved yet: the DLSS mode's size, and the mode as it was
        let (s, _) = settings(&options(), &s_menu("VICTORY_MENU_DLSS=balanced\r\n"), Some(Path::new("x")));
        assert_eq!(get(&s, "VICTORY_MENU_S_RES").as_deref(), Some("626"));
        assert_eq!(get(&s, "VICTORY_DLSS_MODE").as_deref(), Some("balanced"));
        // 540 with DLSS: its performance mode, whatever the DLSS line held
        let (s, _) = settings(&options(), &s_menu("VICTORY_MENU_DLSS=quality\r\nVICTORY_MENU_S_RES=540\r\n"), Some(Path::new("x")));
        assert_eq!(get(&s, "VICTORY_DLSS_MODE").as_deref(), Some("performance"));
        assert_eq!(get(&s, "VICTORY_MENU_DLSS").as_deref(), Some("performance"));
        assert_eq!(get(&s, "VICTORY_FSR_PATH"), None);
        // 360 with DLSS: ultra performance
        let (s, _) = settings(&options(), &s_menu("VICTORY_MENU_DLSS=quality
VICTORY_MENU_S_RES=360
"), Some(Path::new("x")));
        assert_eq!(get(&s, "VICTORY_DLSS_MODE").as_deref(), Some("ultraperformance"));
        assert_eq!(get(&s, "VICTORY_MENU_S_RES").as_deref(), Some("360"));
        // no DLAA on Series S (its game stops at that scene size): 720 at quality, from the
        // DLSS line, a 1080 saved before, or --dlss dlaa
        for more in ["VICTORY_MENU_DLSS=dlaa\r\n", "VICTORY_MENU_DLSS=dlaa\r\nVICTORY_MENU_S_RES=1080\r\n"] {
            let (s, _) = settings(&options(), &s_menu(more), Some(Path::new("x")));
            assert_eq!(get(&s, "VICTORY_DLSS_MODE").as_deref(), Some("quality"), "{more}");
            assert_eq!((get(&s, "VICTORY_MENU_S_RES").as_deref(), get(&s, "VICTORY_MENU_DLSS").as_deref()), (Some("720"), Some("quality")));
        }
        let mut o = options();
        (o.series_s, o.dlss) = (true, "dlaa".to_owned());
        let (s, series_s) = settings(&o, &[], Some(Path::new("x")));
        assert!(series_s);
        assert_eq!(get(&s, "VICTORY_DLSS_MODE").as_deref(), Some("quality"));
        // Series X keeps it
        let (s, _) = settings(&options(), &parse_menu("VICTORY_MENU_DLSS=dlaa\r\n"), Some(Path::new("x")));
        assert_eq!(get(&s, "VICTORY_DLSS_MODE").as_deref(), Some("dlaa"));
        // without DLSS (off, or no NVIDIA files): the game's 720, never the title's FidelityFX path
        for (more, dir) in [("VICTORY_MENU_DLSS=off\r\nVICTORY_MENU_S_RES=540\r\n", Some(Path::new("x"))), ("VICTORY_MENU_S_RES=540\r\n", None)] {
            let (s, _) = settings(&options(), &s_menu(more), dir);
            assert_eq!((get(&s, "VICTORY_DLSS"), get(&s, "VICTORY_FSR_PATH"), get(&s, "VICTORY_DLSS_MODE")), (None, None, None));
            assert_eq!(get(&s, "VICTORY_MENU_S_RES").as_deref(), Some("720"));
        }
        // 720 without DLSS: the game as it is
        let (s, _) = settings(&options(), &s_menu("VICTORY_MENU_DLSS=off\r\nVICTORY_MENU_S_RES=720\r\n"), None);
        assert_eq!((get(&s, "VICTORY_FSR_PATH"), get(&s, "VICTORY_DLSS_MODE")), (None, None));
        // Series X: the Series S size changes nothing
        let (s, series_s) = settings(&options(), &parse_menu("VICTORY_MENU_S_RES=540\r\n"), Some(Path::new("x")));
        assert!(!series_s);
        assert_eq!((get(&s, "VICTORY_DLSS_MODE").as_deref(), get(&s, "VICTORY_FSR_PATH")), (Some("quality"), None));
    }

    #[test]
    fn options_and_set_are_applied() {
        let mut o = options();
        (o.res, o.dlss, o.framegen, o.fps) = ("1080to1440".to_owned(), "off".to_owned(), Some(4), 30);
        o.more = vec!["VICTORY_AMBIENT=0".to_owned(), "VICTORY_NEW = 2".to_owned()];
        let (s, _) = settings(&o, &[], Some(Path::new("x")));
        let get = |k: &str| s.get(k).map(String::as_str);
        assert_eq!((get("VICTORY_RENDER_1080P"), get("VICTORY_NATIVE_1440P")), (Some("1"), None));
        // no DLSS, so no frame generation either
        assert_eq!((get("VICTORY_DLSS"), get("VICTORY_FRAMEGEN")), (None, None));
        assert_eq!(get("VICTORY_FRAME_INTERVAL_US"), Some("33333"));
        assert_eq!((get("VICTORY_AMBIENT"), get("VICTORY_NEW")), (Some("0"), Some("2")));
    }

    /// Ray Reconstruction is asked for by default, but only with DLSS on and NVIDIA's folder
    /// there; `--no-ray-reconstruction` leaves it out, what F1 saved goes over the default
    /// either way, and `--set` over both.
    #[test]
    fn ray_reconstruction_rides_on_dlss() {
        let dir = Path::new("x");
        let rr = |o: &Play, menu: &str, dir: Option<&Path>| settings(o, &parse_menu(menu), dir).0.get("VICTORY_DLSS_RR").cloned();
        let mut o = options();
        // on with DLSS by default, with or without the old option
        assert_eq!(rr(&o, "", Some(dir)).as_deref(), Some("1"));
        o.ray_reconstruction = true;
        assert_eq!(rr(&o, "", Some(dir)).as_deref(), Some("1"));
        // asked off: no switch, and the old option does not bring it back
        let mut declined = o.clone();
        declined.no_ray_reconstruction = true;
        assert_eq!(rr(&declined, "", Some(dir)).as_deref(), Some("0"));
        // F1's row saved on goes over the option off
        assert_eq!(rr(&declined, "VICTORY_DLSS_RR=1\r\n", Some(dir)).as_deref(), Some("1"));
        // no folder with NVIDIA's files, or DLSS off (the option, or F1's choice): none either
        assert_eq!(rr(&o, "", None), None);
        assert_eq!(rr(&o, "VICTORY_MENU_DLSS=off\r\n", Some(dir)), None);
        let mut off = o.clone();
        off.dlss = "off".to_owned();
        assert_eq!(rr(&off, "", Some(dir)), None);
        // F1's row saved off ("0") takes the default back; an empty value is the default, on
        assert_eq!(rr(&o, "VICTORY_DLSS_RR=0\r\n", Some(dir)).as_deref(), Some("0"));
        assert_eq!(rr(&o, "VICTORY_DLSS_RR=\r\n", Some(dir)).as_deref(), Some("1"));
        assert_eq!(rr(&declined, "VICTORY_DLSS_RR=\r\n", Some(dir)).as_deref(), Some("0"));
        assert_eq!(rr(&options(), "VICTORY_DLSS_RR=1\r\n", Some(dir)).as_deref(), Some("1"));
        // `--set` over what the menu saved, on or off
        o.more = vec!["VICTORY_DLSS_RR=1".to_owned()];
        assert_eq!(rr(&o, "VICTORY_DLSS_RR=\r\n", Some(dir)).as_deref(), Some("1"));
        o.more = vec!["VICTORY_DLSS_RR=0".to_owned()];
        assert_eq!(rr(&o, "", Some(dir)).as_deref(), Some("0"));
        assert_eq!(rr(&o, "VICTORY_DLSS_RR=1\r\n", Some(dir)).as_deref(), Some("0"));
    }

    /// The two files are looked for in the folder the start loads NVIDIA's files from, and
    /// only at a start that asks for Ray Reconstruction with DLSS on.
    #[test]
    fn ray_reconstructions_files_are_missed_only_where_it_is_on() {
        let dir = std::env::temp_dir().join(format!("victory-rr-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let other = dir.join("other");
        std::fs::create_dir_all(&other).unwrap();
        let mut o = options();
        // asked off: nothing is missed, whatever the folder holds
        o.no_ray_reconstruction = true;
        assert_eq!(rr_missing_from(&settings(&o, &[], Some(&dir)).0), None);
        // `--set VICTORY_DLSS_RR=0` too
        let mut zero = options();
        zero.more = vec!["VICTORY_DLSS_RR=0".to_owned()];
        assert_eq!(rr_missing_from(&settings(&zero, &[], Some(&dir)).0), None);
        // F1's row saved off ("0") fetches nothing either
        assert_eq!(rr_missing_from(&settings(&options(), &parse_menu("VICTORY_DLSS_RR=0\r\n"), Some(&dir)).0), None);
        // on by default with DLSS: missed until both are there
        o.no_ray_reconstruction = false;
        let (s, _) = settings(&o, &[], Some(&dir));
        assert_eq!(rr_missing_from(&s), Some(dir.clone()));
        // one of the two is not enough
        std::fs::write(dir.join(RR_FILES[0]), b"").unwrap();
        assert!(!has_rr(&dir));
        assert_eq!(rr_missing_from(&s), Some(dir.clone()));
        std::fs::write(dir.join(RR_FILES[1]), b"").unwrap();
        assert!(has_rr(&dir));
        assert_eq!(rr_missing_from(&s), None);
        // F1's row saved on while DLSS is off: the layer leaves it off, and nothing is fetched
        let menu = parse_menu("VICTORY_DLSS_RR=1\r\nVICTORY_MENU_DLSS=off\r\n");
        assert_eq!(rr_missing_from(&settings(&options(), &menu, Some(&other)).0), None);
        // one folder under two spellings is one folder; another is not
        assert!(same_folder(&dir, &other.join("..")));
        assert!(!same_folder(&dir, &other));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_explicit_texture_room_limit_is_not_marked_as_a_frame_generation_reserve() {
        let mut o = options();
        o.more = vec!["VICTORY_TEXTURE_ROOM_PERCENT=92".to_owned()];
        let (s, _) = settings(&o, &[], Some(Path::new(r"C:\nvidia")));
        assert_eq!(s.get("VICTORY_TEXTURE_ROOM_PERCENT").map(String::as_str), Some("92"));
        assert!(!s.contains_key("VICTORY_FRAMEGEN_ROOM_RESERVE"));
    }

    /// AMD's files are offered only to cards without DLSS Frame Generation (or FSR 3 chosen).
    #[test]
    fn cards_with_dlss_frame_generation() {
        use victory_hle::streamline::dlss_framegen_card as fg;
        assert!(fg("NVIDIA GeForce RTX 5070") && fg("NVIDIA GeForce RTX 4070 SUPER") && fg("NVIDIA GeForce RTX 5090 Laptop GPU"));
        assert!(!fg("NVIDIA GeForce RTX 3080 Ti") && !fg("NVIDIA GeForce RTX 2060") && !fg("NVIDIA GeForce GTX 1080"));
        assert!(!fg("AMD Radeon RX 7900 XTX") && !fg("Intel(R) Arc(TM) A770 Graphics") && !fg(""));
        // Workstation cards: the name says the generation, not the number (#312).
        assert!(fg("NVIDIA RTX PRO 4000 Blackwell SFF Edition") && fg("NVIDIA RTX PRO 6000 Blackwell Workstation Edition"));
        assert!(fg("NVIDIA RTX 2000 Ada Generation") && fg("NVIDIA RTX 6000 Ada Generation") && fg("NVIDIA RTX 3500 Ada Generation Laptop GPU"));
        assert!(!fg("Quadro RTX 5000") && !fg("NVIDIA Quadro RTX 4000") && !fg("NVIDIA RTX A4500") && !fg("NVIDIA RTX A500 Laptop GPU"));
        assert!(fg("NVIDIA GeForce RTX4070") && !fg("NVIDIA GeForce RTX3080"));
    }

    #[test]
    fn rtx_generations_from_names() {
        use victory_hle::streamline::rtx_generation as rg;
        assert_eq!(rg("NVIDIA GeForce RTX 3070"), Some((30, false)));
        assert_eq!(rg("NVIDIA GeForce RTX 5090 Laptop GPU"), Some((50, false)));
        assert_eq!(rg("NVIDIA RTX PRO 4000 Blackwell SFF Edition"), Some((50, true)));
        assert_eq!(rg("NVIDIA RTX 2000E Ada Generation"), Some((40, true)));
        assert_eq!(rg("NVIDIA RTX A2000 12GB"), Some((30, true)));
        assert_eq!(rg("Quadro RTX 8000"), Some((20, true)));
        // Written with no space after RTX: still the number after it.
        assert_eq!((rg("NVIDIA GeForce RTX4090"), rg("NVIDIA GEFORCE RTX3060-TI")), (Some((40, false)), Some((30, false))));
        assert_eq!((rg("NVIDIA GeForce GTX 1080"), rg("AMD Radeon RX 7900 XTX"), rg("")), (None, None, None));
    }

    /// With Microsoft's runtime in place and still below 6.6, Windows 10 is told its floor for
    /// that runtime, not only the driver.
    #[test]
    fn the_runtime_in_place_advice_names_windows_10s_floor() {
        // Windows 10: its version is as likely as the driver (#1035).
        let ten = runtime_in_place_advice(Some(17763));
        assert!(ten.contains("build 17763") && ten.contains("1909") && ten.contains("18363.1350"), "{ten}");
        assert!(ten.contains("update Windows") && ten.contains("graphics driver"), "{ten}");
        // Windows 11, or the build unknown: the driver, as before.
        for build in [Some(22631), None] {
            let other = runtime_in_place_advice(build);
            assert!(other.contains("so it is the graphics driver") && !other.contains("1909"), "{other}");
        }
    }

    /// MFG Unlocker is offered only to RTX 20 and 30 cards.
    #[test]
    fn cards_offered_mfg_unlocker() {
        assert!(older_rtx("NVIDIA GeForce RTX 3080 Ti") && older_rtx("NVIDIA GeForce RTX 2060 SUPER") && older_rtx("NVIDIA GeForce RTX 3050 Laptop GPU"));
        assert!(!older_rtx("NVIDIA GeForce RTX 5070") && !older_rtx("NVIDIA GeForce RTX 4090") && !older_rtx("NVIDIA GeForce GTX 1080"));
        assert!(!older_rtx("NVIDIA RTX A2000") && !older_rtx("AMD Radeon RX 7900 XTX") && !older_rtx(""));
        assert!(!older_rtx("NVIDIA RTX 2000 Ada Generation") && !older_rtx("NVIDIA RTX 3500 Ada Generation Laptop GPU"));
        assert!(!older_rtx("NVIDIA RTX PRO 2000 Blackwell") && !older_rtx("Quadro RTX 5000"));
        // A mark in the name (#1028).
        assert!(older_rtx("NVIDIA GeForce RTX\u{2122} 3080") && !older_rtx("NVIDIA GeForce RTX\u{2122} 5080"));
        // Ada workstation cards numbered 2000 and 3000 have DLSS Frame Generation of their own.
        assert!(!older_rtx("NVIDIA RTX 2000 Ada Generation") && !older_rtx("NVIDIA RTX 3000 Ada Generation Laptop GPU"));
        assert!(older_rtx("NVIDIA GeForce RTX3080") && !older_rtx("NVIDIA GeForce RTX4070"));
    }

    /// `victory shader-model`'s answer is read as the model and the card asked, so that a
    /// refusal names the card it measured (#1035); an answer without a card line still reads.
    #[test]
    fn the_shader_model_answer_names_its_card() {
        let answer = "card NVIDIA GeForce RTX 5070 Ti\r\nruntime C:\\WINDOWS\\SYSTEM32\\D3D12Core.dll\r\n6.8\r\n";
        assert_eq!(read_shader_model(answer), Some(((6, 8), Some("NVIDIA GeForce RTX 5070 Ti".to_owned()))));
        let older = "runtime C:\\Games\\D3D12\\D3D12Core.dll\r\n6.5\r\n";
        assert_eq!(read_shader_model(older), Some(((6, 5), None)));
        // no model: no answer, whatever else was printed
        let none = "card Intel(R) UHD Graphics 630\r\nruntime C:\\WINDOWS\\SYSTEM32\\D3D12Core.dll\r\nnone\r\n";
        assert_eq!(read_shader_model(none), None);
        assert_eq!(read_shader_model(""), None);
    }

    /// MFG Unlocker on is loaded only in a start with DLSS frame generation on or ready, the one
    /// thing it unlocks: not with it off, as in #955's run, nor with FSR 3 picked.
    #[test]
    fn mfg_unlocker_is_loaded_only_with_dlss_frame_generation() {
        let dir = Path::new(r"C:\nvidia");
        let on = parse_menu("VICTORY_MFG_UNLOCKER=1\r\n");
        let loaded = |o: &Play, menu: &[(String, String)]| mfg_loaded(&settings(o, menu, Some(dir)).0);
        let mut o = options();
        // frame generation off and not made ready
        o.no_framegen_ready = true;
        assert!(!loaded(&o, &on));
        o.framegen = Some(2);
        assert!(loaded(&o, &on));
        assert!(!loaded(&o, &parse_menu("VICTORY_MFG_UNLOCKER=1\r\nVICTORY_MENU_FG_TYPE=fsr\r\n")));
        // the option off: never asked, or turned off in the menu
        assert!(!loaded(&o, &[]));
        assert!(!loaded(&o, &parse_menu("VICTORY_MFG_UNLOCKER=1\r\nVICTORY_MFG_UNLOCKER=\r\n")));
        // default start: frame generation is off and not made ready, so MFG Unlocker stays unloaded;
        // `--framegen-ready` explicitly makes it ready, so the mod loads then
        (o.framegen, o.no_framegen_ready) = (None, false);
        assert!(!loaded(&o, &on));
        o.framegen_ready = true;
        assert!(loaded(&o, &on));
        // without NVIDIA's files there is no DLSS, nor its frame generation
        assert!(!mfg_loaded(&settings(&o, &on, None).0));
    }

    /// Settings read again after `prepare` clears the others survive it.
    #[test]
    fn paths_and_the_named_card_are_kept() {
        for k in ["VICTORY_HOME", "VICTORY_ADAPTER", "VICTORY_CACHE_DIR", "VICTORY_DATA_DIR"] {
            assert!(KEPT.contains(&k), "{k}");
        }
    }

    #[test]
    fn controller_menu_mode_survives_startup_cleanup() {
        assert!(KEPT.contains(&"VICTORY_MENU_PAD"));
        assert!(!KEPT.contains(&"VICTORY_MENU_ARGS"));
    }

    /// A kept name is kept however its case was stored; other switches go.
    #[test]
    fn play_keeps_the_storage_paths_when_resetting_switches() {
        for name in ["VICTORY_HOME", "VICTORY_Home", "VICTORY_CACHE_DIR", "VICTORY_DATA_DIR", "VICTORY_adapter"] {
            assert!(!stale_switch(name), "{name}");
        }
        assert!(stale_switch("VICTORY_PRELOAD"));
        assert!(stale_switch("VICTORY_LOG_FILE"));
        // Windows reads names without case: a lower-case switch is one too (upstream a95981e2).
        assert!(!stale_switch("PATH") && stale_switch("victory_preload"));
    }

    #[test]
    fn the_wide_picture_sets_the_display_size() {
        let mut o = options();
        o.res = "wide".to_owned();
        let (s, _) = settings(&o, &[], Some(Path::new("x")));
        let get = |k: &str| s.get(k).map(String::as_str);
        assert_eq!((get("VICTORY_NATIVE_1440P"), get("VICTORY_DISPLAY_WIDE")), (Some("1"), Some("5120x1440")));
        assert_eq!((get("VICTORY_MENU_RES"), get("VICTORY_RENDER_1080P")), (Some("wide"), None));
        // the Series S profile has no picture size of its own, wide included
        o.series_s = true;
        let (s, _) = settings(&o, &[], Some(Path::new("x")));
        assert_eq!((s.get("VICTORY_DISPLAY_WIDE"), s.get("VICTORY_NATIVE_1440P")), (None, None));
        // nor a wide size given by hand, which would end the start (run.rs)
        o.more = vec!["VICTORY_DISPLAY_WIDE=3440x1440".to_owned()];
        let (s, series_s) = settings(&o, &[], Some(Path::new("x")));
        assert!(series_s && !s.contains_key("VICTORY_DISPLAY_WIDE"));
        // and with Series S chosen in F1, at a start and at a restart that hands the size on
        let mut o = options();
        o.more = vec!["VICTORY_DISPLAY_WIDE=3440x1440".to_owned()];
        let series_s_saved = parse_menu("VICTORY_MENU_CONSOLE=series-s\r\n");
        for restarted in [false, true] {
            o.restarted = restarted;
            let (s, series_s) = settings(&o, &series_s_saved, Some(Path::new("x")));
            assert!(series_s && !s.contains_key("VICTORY_DISPLAY_WIDE"));
        }
        // the Series X profile keeps it
        let (s, _) = settings(&o, &[], Some(Path::new("x")));
        assert_eq!(s.get("VICTORY_DISPLAY_WIDE").map(String::as_str), Some("3440x1440"));
        // the picture the F1 menu saved is accepted too
        let menu = parse_menu("VICTORY_MENU_RES=wide\r\n");
        let (s, _) = settings(&options(), &menu, Some(Path::new("x")));
        assert_eq!(s.get("VICTORY_DISPLAY_WIDE").map(String::as_str), Some("5120x1440"));
        // and 21:9, from the command line or the menu
        let mut o = options();
        o.res = "ultrawide".to_owned();
        let (s, _) = settings(&o, &[], Some(Path::new("x")));
        let get = |k: &str| s.get(k).map(String::as_str);
        assert_eq!((get("VICTORY_NATIVE_1440P"), get("VICTORY_DISPLAY_WIDE")), (Some("1"), Some("3440x1440")));
        let menu = parse_menu("VICTORY_MENU_RES=ultrawide\r\n");
        let (s, _) = settings(&options(), &menu, Some(Path::new("x")));
        assert_eq!(s.get("VICTORY_DISPLAY_WIDE").map(String::as_str), Some("3440x1440"));
    }

    /// `VICTORY_HOME` stays in the environment like the two folders it stands
    /// in for. Cleared with the rest, a player who moved the folder off a full
    /// drive gets the caches back on that drive and starts without the saves.
    /// The named card (`VICTORY_ADAPTER`) stays as well.
    #[test]
    fn the_home_folder_is_kept_with_the_cache_and_data_folders() {
        for name in ["VICTORY_HOME", "VICTORY_ADAPTER", "VICTORY_CACHE_DIR", "VICTORY_DATA_DIR"] {
            assert!(KEPT.contains(&name), "{name} is cleared before the title's folders are worked out");
        }
    }

    /// The words of a line as Windows PowerShell reads them: split at spaces
    /// outside single quotes, a doubled quote inside them being one.
    fn words(line: &str) -> Vec<String> {
        let (mut out, mut word, mut inside, mut any) = (Vec::new(), String::new(), false, false);
        let mut chars = line.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '\'' if inside && chars.peek() == Some(&'\'') => {
                    chars.next();
                    word.push('\'');
                }
                '\'' => (inside, any) = (!inside, true),
                ' ' if !inside => {
                    if any || !word.is_empty() {
                        out.push(std::mem::take(&mut word));
                    }
                    any = false;
                }
                c => word.push(c),
            }
        }
        assert!(!inside, "a quote is left open in {line}");
        if any || !word.is_empty() {
            out.push(word);
        }
        out
    }

    /// What a start reads its options with, around `Play` alone.
    #[derive(clap::Parser)]
    struct Line {
        #[command(flatten)]
        play: Play,
    }

    /// `carried`'s text read back as the restarted start reads it.
    fn read_back(o: &Play) -> Play {
        use clap::Parser;
        Line::try_parse_from(std::iter::once("victory".to_owned()).chain(words(&carried(o, &o.res, &o.menu_had)))).unwrap().play
    }

    /// The restart's line, read back by the parser a start is read by, is the start's options
    /// again, without the entries PowerShell cannot hand on and the warm-up's seconds.
    #[test]
    fn a_restart_is_given_the_starts_options() {
        let mut o = options();
        (o.res, o.dlss, o.framegen, o.fps, o.fg_type) = ("wide".to_owned(), "balanced".to_owned(), Some(6), 144, "fsr".to_owned());
        o.preload = true;
        o.more = [
            "VICTORY_HDR=1",
            "VICTORY_LEAVE_OUT=a,b",
            "VICTORY_X=it's",
            "VICTORY_WARMUP_RESTART=20",
            "VICTORY_WARMUP_RESTART=0",
            "VICTORY_FOLDER=C:\\a b\\",
            "VICTORY_QUOTE=a\"b",
            "VICTORY_LINES=a\nb",
            "-VICTORY_DASH=1",
            "no value",
            "",
        ]
        .map(str::to_owned)
        .to_vec();
        let read = read_back(&o);
        assert_eq!((read.res, read.dlss, read.framegen), (o.res.clone(), o.dlss.clone(), o.framegen));
        assert_eq!((read.fps, read.fg_type), (o.fps, o.fg_type.clone()));
        assert!(read.restarted && !read.series_s && !read.framegen_ready && !read.no_framegen_ready && !read.preload);
        assert_eq!(read.more, ["VICTORY_HDR=1", "VICTORY_LEAVE_OUT=a,b", "VICTORY_X=it's", "VICTORY_WARMUP_RESTART=0"]);
        assert!(read.menu_had.is_empty());
        // every entry left behind has its reason, which `prepare` prints
        assert_eq!(o.more.iter().filter(|m| left_behind(m).is_some()).count(), o.more.len() - read.more.len());
        // the two options without a value, and a restart of a restart
        (o.series_s, o.framegen_ready, o.no_framegen_ready, o.framegen, o.restarted) = (true, true, true, None, true);
        o.more.clear();
        let read = read_back(&o);
        assert!(read.restarted && read.series_s && read.framegen_ready && read.no_framegen_ready);
        assert!(read.framegen.is_none() && read.more.is_empty());
        // the menu's lines `--set` went over, an empty value among them, by the same rules
        o.menu_had = ["VICTORY_HDR=", "VICTORY_X=it's", "VICTORY_FOLDER=C:\\a b\\"].map(str::to_owned).to_vec();
        assert_eq!(read_back(&o).menu_had, ["VICTORY_HDR=", "VICTORY_X=it's"]);
        // a start's own line does not have the option, and `--help` does not show it
        use clap::{CommandFactory, Parser};
        assert!(!Line::try_parse_from(["victory"]).unwrap().play.restarted);
        assert!(!Line::command().render_long_help().to_string().contains("restarted"));
        assert!(!Line::command().render_long_help().to_string().contains("menu-had"));
    }

    /// PowerShell ends a single-quoted string at a typographic quote too.
    #[test]
    fn every_quote_powershell_knows_is_doubled() {
        assert_eq!(quoted("C:\\games\\title.exe"), "'C:\\games\\title.exe'");
        assert_eq!(quoted("it's"), "'it''s'");
        assert_eq!(
            quoted("a\u{2018}b\u{2019}c\u{201A}d\u{201B}"),
            "'a\u{2018}\u{2018}b\u{2019}\u{2019}c\u{201A}\u{201A}d\u{201B}\u{201B}'"
        );
        assert_eq!(words(&quoted("it's a b")), ["it's a b"]);
    }

    /// At a restart from the menu, what the menu saved goes over the `--set` switches handed
    /// on from the first start; at a start, `--set` still goes over the menu's file.
    #[test]
    fn at_a_restart_the_menu_goes_over_set() {
        let mut o = options();
        o.restarted = true;
        o.more = ["VICTORY_HDR=1", "VICTORY_FULLSCREEN=1", "VICTORY_DISPLAY_WIDE=3840x1440"].map(str::to_owned).to_vec();
        let menu = parse_menu("VICTORY_HDR=\r\nVICTORY_MENU_DLSS=performance\r\n");
        let (s, _) = settings(&o, &menu, Some(Path::new("x")));
        let get = |k: &str| s.get(k).map(String::as_str);
        assert_eq!((get("VICTORY_HDR"), get("VICTORY_FULLSCREEN")), (None, Some("1")));
        assert_eq!((get("VICTORY_DLSS_MODE"), get("VICTORY_DISPLAY_WIDE")), (Some("performance"), Some("3840x1440")));
        // a picture chosen in F1 takes the place of the wide size handed on
        let chosen = parse_menu("VICTORY_HDR=\r\nVICTORY_MENU_DLSS=performance\r\nVICTORY_MENU_RES=4k\r\n");
        let (s, _) = settings(&o, &chosen, Some(Path::new("x")));
        assert_eq!((s.get("VICTORY_DISPLAY_WIDE"), s.get("VICTORY_MENU_RES").map(String::as_str)), (None, Some("4k")));
        let (s, _) = settings(&o, &parse_menu("VICTORY_MENU_RES=wide\r\n"), Some(Path::new("x")));
        assert_eq!(s.get("VICTORY_DISPLAY_WIDE").map(String::as_str), Some("5120x1440"));
        // the picture handed on, in the file since the first start: the wide size by hand kept
        let (s, _) = settings(&o, &parse_menu("VICTORY_MENU_RES=1440\r\n"), Some(Path::new("x")));
        assert_eq!(s.get("VICTORY_DISPLAY_WIDE").map(String::as_str), Some("3840x1440"));
        // a line the file had at the first start, which `--set` went over there: as it was,
        // `--set` still wins (handed on again); changed in F1 since, the menu wins (not handed on)
        o.menu_had = vec!["VICTORY_HDR=".to_owned(), "VICTORY_FULLSCREEN=0".to_owned()];
        let (s, _) = settings(&o, &menu, Some(Path::new("x")));
        assert_eq!(s.get("VICTORY_HDR").map(String::as_str), Some("1"));
        assert_eq!(lost_to_set(&o, &menu), ["VICTORY_HDR="]);
        let changed = parse_menu("VICTORY_HDR=0\r\n");
        let (s, _) = settings(&o, &changed, Some(Path::new("x")));
        assert_eq!(s.get("VICTORY_HDR").map(String::as_str), Some("0"));
        assert!(lost_to_set(&o, &changed).is_empty());
        // a line handed on whose `--set` was not: the file's line applies
        o.more.retain(|m| !m.starts_with("VICTORY_HDR="));
        let (s, _) = settings(&o, &menu, Some(Path::new("x")));
        assert_eq!(s.get("VICTORY_HDR"), None);
        o.more.push("VICTORY_HDR=1".to_owned());
        o.menu_had.clear();
        // a start that is no restart: `--set` over the file, the wide size by hand kept
        o.restarted = false;
        let (s, _) = settings(&o, &chosen, Some(Path::new("x")));
        let get = |k: &str| s.get(k).map(String::as_str);
        assert_eq!((get("VICTORY_HDR"), get("VICTORY_FULLSCREEN")), (Some("1"), Some("1")));
        assert_eq!((get("VICTORY_DLSS_MODE"), get("VICTORY_DISPLAY_WIDE")), (Some("performance"), Some("3840x1440")));
        // and the file's line `--set` went over is what the restart is handed (the menu's own
        // choices are not switches)
        assert_eq!(lost_to_set(&o, &chosen), ["VICTORY_HDR="]);
    }

    /// The card the shader model probe is asked about is the one the settings give the game,
    /// at a start and at a restart, from `--set`, the file, both, or neither.
    #[test]
    fn the_probe_asks_the_settings_card() {
        let files = ["", "VICTORY_ADAPTER=file\r\n", "VICTORY_ADAPTER=\r\n"];
        let sets: [&[&str]; 4] = [&[], &["VICTORY_ADAPTER=set"], &["VICTORY_ADAPTER="], &["VICTORY_ADAPTER=a", " VICTORY_ADAPTER = b "]];
        let hads: [&[&str]; 3] = [&[], &["VICTORY_ADAPTER=file"], &["VICTORY_ADAPTER="]];
        for restarted in [false, true] {
            for file in files {
                for set in sets {
                    for had in hads {
                        let mut o = options();
                        o.restarted = restarted;
                        o.more = set.iter().map(|s| (*s).to_owned()).collect();
                        o.menu_had = had.iter().map(|s| (*s).to_owned()).collect();
                        let menu = parse_menu(file);
                        let (s, _) = settings(&o, &menu, Some(Path::new("x")));
                        let case = format!("restarted={restarted} file={file:?} set={set:?} had={had:?}");
                        assert_eq!(adapter_asked(&o, &menu), s.get("VICTORY_ADAPTER").cloned(), "{case}");
                    }
                }
            }
        }
    }

    #[test]
    fn hdr_is_an_option_the_menu_and_set_go_over() {
        // not asked: no HDR switch at all
        let (s, _) = settings(&options(), &[], Some(Path::new("x")));
        assert_eq!((s.get("VICTORY_HDR"), s.get("VICTORY_HDR_WHITE")), (None, None));
        let mut o = options();
        (o.hdr, o.hdr_white) = (true, Some(160));
        let (s, _) = settings(&o, &[], Some(Path::new("x")));
        let get = |k: &str| s.get(k).map(String::as_str);
        assert_eq!((get("VICTORY_HDR"), get("VICTORY_HDR_WHITE")), (Some("1"), Some("160")));
        // HDR switched off in F1 (saved empty) and another white saved: the menu wins
        let menu = parse_menu("VICTORY_HDR=\r\nVICTORY_HDR_WHITE=250\r\n");
        let (s, _) = settings(&o, &menu, Some(Path::new("x")));
        let get = |k: &str| s.get(k).map(String::as_str);
        assert_eq!((get("VICTORY_HDR"), get("VICTORY_HDR_WHITE")), (None, Some("250")));
        // `--set` wins over both
        o.more = vec!["VICTORY_HDR=0".to_owned()];
        let menu = parse_menu("VICTORY_HDR=1\r\n");
        let (s, _) = settings(&o, &menu, Some(Path::new("x")));
        assert_eq!(s.get("VICTORY_HDR").map(String::as_str), Some("0"));
    }

    /// Ray Reconstruction, HDR and its paper white are handed on as the options they were,
    /// and left out when they were not given; the menu's file still goes over them.
    #[test]
    fn a_restart_carries_rr_and_hdr() {
        // not given: none of the three in the line, and none read back
        let o = options();
        let line = carried(&o, &o.res, &o.menu_had);
        assert!(!line.contains("--hdr") && !line.contains("ray-reconstruction"), "{line}");
        let read = read_back(&o);
        assert_eq!((read.hdr, read.hdr_white, read.no_ray_reconstruction), (false, None, false));
        // given: each read back as it was, beside the rest
        let mut o = options();
        (o.res, o.series_s, o.no_ray_reconstruction, o.hdr, o.hdr_white) = ("ultrawide".to_owned(), true, true, true, Some(400));
        let read = read_back(&o);
        assert_eq!((read.hdr, read.hdr_white, read.no_ray_reconstruction), (true, Some(400), true));
        assert!(read.restarted && read.series_s && read.res == "ultrawide");
        assert_eq!((read.dlss.as_str(), read.fps, read.fg_type.as_str()), (DEFAULT_DLSS, DEFAULT_FPS, DEFAULT_FG_TYPE));
        // at the restart, HDR switched off in F1 (saved empty) still wins over `--hdr`
        let (s, _) = settings(&read, &parse_menu("VICTORY_HDR=\r\nVICTORY_HDR_WHITE=250\r\n"), Some(Path::new("x")));
        let get = |k: &str| s.get(k).map(String::as_str);
        assert_eq!((get("VICTORY_HDR"), get("VICTORY_HDR_WHITE")), (None, Some("250")));
    }

    /// A precompile given PLAY.cmd's options translates under the settings
    /// the start with them runs with (`VICTORY_EARLY_DEPTH` is in the key),
    /// HDR, its paper white, Ray Reconstruction and the F1 menu's file among
    /// them.
    #[test]
    fn a_precompile_takes_a_starts_options() {
        use clap::Parser;
        #[derive(Parser)]
        struct AsPlay {
            #[command(flatten)]
            o: Play,
        }
        #[derive(Parser)]
        struct AsPrecompile {
            #[command(flatten)]
            o: Precompile,
        }
        let line = [
            "victory", "--res", "1440", "--dlss", "quality", "--ray-reconstruction", "--fps", "1000", "--hdr",
            "--hdr-white", "250", "--set", "VICTORY_FULLSCREEN=1", "--set", "VICTORY_PIPELINE_SAMPLER_TABLE=1",
            "--set", "VICTORY_PIPELINE_PIECES=1", "--set", "VICTORY_PIPELINE_PIECES_ONLY=graphics",
        ];
        let a = AsPlay::try_parse_from(line).expect("a start's options").o;
        let b = AsPrecompile::try_parse_from(line.iter().copied().chain(["--jobs", "8"])).expect("a precompile's").o;
        // its own options, beside the start's
        assert_eq!(b.jobs, Some(8));
        assert!(!b.shaders_only && !b.every_pipeline);
        // the same settings, those in the cache's key among them, with what
        // the F1 menu saved laid over the options as at the start
        let menu = parse_menu("VICTORY_LOOPS_WAVE=1
VICTORY_HDR_WHITE=300
");
        let nvidia = Some(Path::new("x"));
        let (s, _) = settings(&a, &menu, nvidia);
        assert_eq!(s, settings(&b.play, &menu, nvidia).0);
        let get = |k: &str| s.get(k).map(String::as_str);
        assert_eq!((get("VICTORY_EARLY_DEPTH"), get("VICTORY_PIPELINE_BOOK")), (Some("1"), Some("1")));
        assert_eq!((get("VICTORY_PIPELINE_SAMPLER_TABLE"), get("VICTORY_LOOPS_WAVE")), (Some("1"), Some("1")));
        assert_eq!((get("VICTORY_HDR"), get("VICTORY_HDR_WHITE"), get("VICTORY_DLSS_RR")), (Some("1"), Some("300"), Some("1")));
        assert!(!b.offer && !b.deep);
        // PRECOMPILE.cmd's own flags and PLAY.cmd's question, after the same options
        let c = AsPrecompile::try_parse_from(line.iter().copied().chain(["--offer", "--deep", "--every-pipeline"]))
            .expect("an offer's")
            .o;
        assert!(c.offer && c.deep && c.every_pipeline && !c.shaders_only);
        assert_eq!(s, settings(&c.play, &menu, nvidia).0);
    }

    #[test]
    fn stamps_are_dates() {
        assert_eq!(stamp(0), "19700101-000000");
        assert_eq!(stamp(1_795_753_200), "20261127-042000");
        assert_eq!(stamp(951_782_400), "20000229-000000");
    }

    /// The page files' most, as Windows keeps them; a size Windows manages is none.
    #[test]
    fn page_files_as_windows_keeps_them() {
        let files = |f: &[&str]| f.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(page_files_most_mb(&[]), Some(0), "no page file");
        assert_eq!(page_files_most_mb(&files(&[r"C:\pagefile.sys 16384 32768"])), Some(32768));
        assert_eq!(page_files_most_mb(&files(&[r"C:\pagefile.sys 1024 2048", r"D:\page files\pagefile.sys 4096 8192"])), Some(10240));
        // Managed by Windows: on every drive, for a drive, or "System managed size".
        assert_eq!(page_files_most_mb(&files(&[r"?:\pagefile.sys"])), None);
        assert_eq!(page_files_most_mb(&files(&[r"C:\pagefile.sys"])), None);
        assert_eq!(page_files_most_mb(&files(&[r"C:\pagefile.sys 0 0"])), None);
        assert_eq!(page_files_most_mb(&files(&[r"C:\pagefile.sys 1024 2048", r"D:\pagefile.sys 0 0"])), None);
        // Not read: no warning.
        assert_eq!(page_files_most_mb(&files(&[r"C:\pagefile.sys some 2048"])), None);
    }

    /// The warning before a start: RAM and page file under 52 GB, a size Windows manages never.
    #[test]
    fn memory_warned_under_52_gb() {
        const GB: u64 = 1 << 30;
        let files = |f: &[&str]| f.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let warning = memory_warning(32 * GB, &files(&[r"C:\pagefile.sys 4096 8192"])).expect("40 GB in all");
        assert!(warning.contains("at most 40 GB") && warning.contains("32 GB of RAM and a page file of at most 8 GB"), "{warning}");
        assert!(warning.contains("at least 20480 MB"), "{warning}");
        assert!(memory_warning(16 * GB, &[]).expect("16 GB in all").contains("no page file"));
        assert_eq!(memory_warning(32 * GB, &files(&[r"C:\pagefile.sys 16384 20480"])), None, "52 GB");
        assert_eq!(memory_warning(64 * GB, &[]), None);
        assert_eq!(memory_warning(16 * GB, &files(&[r"?:\pagefile.sys"])), None);
    }
}
