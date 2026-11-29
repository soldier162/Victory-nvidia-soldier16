//! HDR10 output: the one home of the state the other files ask about.
//!
//! Off unless `VICTORY_HDR=1`, and then only when the primary monitor's
//! output really reports the HDR10 colour space (Windows HDR switched on for
//! that display). With the switch unset nothing in this file does anything
//! but answer "no", so the layer behaves exactly as it did before.
//!
//! Two things are decided once at start and are not the same thing: whether
//! the display is HDR10 (`display`, `active`) and what the title is told about
//! it (`title`). Told HDR, the title renders HDR itself and its planes are
//! read by the colour space it states for them (`plane_space`); told SDR
//! (`VICTORY_HDR_TITLE=0`), its SDR picture is placed at paper white.
//!
//! A third thing is live: whether our swap chain is HDR10 right now
//! (`output_hdr10`). The swap chain has the last word on that
//! (`set_swap_chain`), and it can say no after the title was told HDR. Then
//! the output stays SDR and the title's HDR picture is converted down by the
//! composer (`Out::Sdr`), so PQ codes never go to a chain shown as SDR. It
//! also follows the display the window is on (`Follow`): when that display
//! stops reporting HDR10 (Windows HDR switched off, the window moved) the
//! output falls back to SDR the same way, and returns when it reports HDR10
//! again, for a run that started in HDR10.
//!
//! The pure parts (the switch, paper white, the PQ curve, the gamut matrices,
//! the SDR shoulder) build everywhere because the HLE crate builds on
//! non-windows hosts too; every DXGI item sits under `cfg(windows)`. The
//! compose shader carries the same curve, matrices and shoulder in HLSL, and
//! its tests compare its text with the numbers here.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

/// SMPTE ST 2084's constants, written as the standard writes them.
const PQ_M1: f64 = 2610.0 / 16384.0;
const PQ_M2: f64 = 2523.0 / 4096.0 * 128.0;
const PQ_C1: f64 = 3424.0 / 4096.0;
const PQ_C2: f64 = 2413.0 / 4096.0 * 32.0;
const PQ_C3: f64 = 2392.0 / 4096.0 * 32.0;

/// Linear Rec.709 to linear Rec.2020, rows applied to a column (r, g, b).
/// Follows from the two sets of primaries and D65 (the tests derive it); the
/// seven digits are the ones the compose shader carries.
pub const P709_TO_P2020: [[f64; 3]; 3] = [
    [0.6274039, 0.3292830, 0.0433131],
    [0.0690973, 0.9195404, 0.0113623],
    [0.0163914, 0.0880133, 0.8955953],
];

/// Linear Rec.2020 back to linear Rec.709: the inverse of `P709_TO_P2020`.
/// A Rec.2020 colour outside Rec.709 comes out with a negative channel.
pub const P2020_TO_P709: [[f64; 3]; 3] = [
    [1.6604910, -0.5876411, -0.0728499],
    [-0.1245505, 1.1328999, -0.0083494],
    [-0.0181508, -0.1005789, 1.1187297],
];

/// Where the shoulder of the SDR output starts, with 1.0 = SDR white.
pub const SDR_KNEE: f64 = 0.75;

/// The shoulder an HDR plane gets on its way to an SDR output, per channel,
/// with 1.0 = paper white (BT.2408 puts HDR reference white on SDR white, so
/// the plane was divided by the paper white before this). Up to the knee the
/// value stands as it is; above it the rest of the range is approached and
/// never reached, so highlights keep their order below white in place of all
/// being cut at it. Paper white itself lands at 0.908 (8-bit code 244).
pub fn sdr_shoulder(x: f64) -> f64 {
    // not a number is no light
    if x.is_nan() {
        return 0.0;
    }
    if x <= SDR_KNEE {
        return x;
    }
    let rest = 1.0 - SDR_KNEE;
    SDR_KNEE + rest * (1.0 - (-(x - SDR_KNEE) / rest).exp())
}

/// What the display says about itself, in nits. Read from the output's DXGI
/// description once, before the title has a window (see `display`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Display {
    /// Black level the panel reports.
    pub min_nits: f32,
    /// Peak luminance of a small highlight.
    pub max_nits: f32,
    /// Luminance the panel holds with the whole frame lit.
    pub max_full_frame_nits: f32,
}

/// Whether HDR output was asked for: `VICTORY_HDR=1`. Off unless exactly 1
/// (unset, 0, true and the rest all mean off), read once.
pub fn asked() -> bool {
    static ASKED: OnceLock<bool> = OnceLock::new();
    *ASKED.get_or_init(|| std::env::var_os("VICTORY_HDR").is_some_and(|v| v == "1"))
}

/// The display's luminances when HDR output is on: `Some` only if `asked()`
/// and the primary monitor reports G2084/P2020. Read once; logs why when not.
pub fn display() -> Option<Display> {
    static DISPLAY: OnceLock<Option<Display>> = OnceLock::new();
    *DISPLAY.get_or_init(|| {
        if !asked() {
            return None;
        }
        probe()
    })
}

/// Whether the display was HDR10 at the start of the run. What the title is
/// told about it is `title`; whether the swap chain is HDR10 now is
/// `output_hdr10`.
pub fn active() -> bool {
    display().is_some()
}

/// The states of `OUTPUT`.
const OUTPUT_AS_STARTED: u8 = 0;
#[cfg(windows)]
const OUTPUT_SDR: u8 = 1;
const OUTPUT_HDR10: u8 = 2;

/// What the swap chain is right now: as it was meant at start until a swap
/// chain has answered, then what `set_swap_chain` last got from it.
static OUTPUT: AtomicU8 = AtomicU8::new(OUTPUT_AS_STARTED);

/// The display the window is on does not report HDR10, after a start in
/// HDR10 (Windows HDR switched off for it, or the window is on a display
/// without it), so the output followed it to SDR (`Follow`). Only the F1
/// lines and the notice ask, to say why the output is SDR.
static LEFT: AtomicBool = AtomicBool::new(false);

/// Whether the swap chain is HDR10 right now: the one thing every writer of
/// the back buffer asks (the present, the F1/F3 text). It starts as
/// `active()` and follows the swap chain's own answer from then on, so it
/// turns false for the rest of the run when a chain refuses HDR10. One load.
pub fn output_hdr10() -> bool {
    match OUTPUT.load(Ordering::Relaxed) {
        OUTPUT_AS_STARTED => starts_hdr10(),
        state => state == OUTPUT_HDR10,
    }
}

/// The output meant at start: HDR10 on an HDR10 display, unless
/// `VICTORY_HDR_OUTPUT` is exactly "sdr". That switch keeps the swap chain
/// SDR although the display is HDR, while the title is still told HDR, so the
/// way down (the title's HDR picture converted to an SDR output, which is
/// what a swap chain refusing HDR10 leads to) can be run on an HDR display.
/// It is a test switch, not a player's: no F1 row. Read once.
fn starts_hdr10() -> bool {
    static START: OnceLock<bool> = OnceLock::new();
    *START.get_or_init(|| {
        // an SDR display has said why already (`probe`)
        if !active() {
            return false;
        }
        if std::env::var_os("VICTORY_HDR_OUTPUT").is_some_and(|v| v == "sdr") {
            tracing::info!(
                "HDR: the output is kept SDR (VICTORY_HDR_OUTPUT=sdr) although the display is HDR10; the title's HDR picture is converted down"
            );
            return false;
        }
        true
    })
}

/// What the title is told when it asks for HDR: the display's luminances when
/// it is told HDR is on, `None` when it is told SDR.
///
/// With `VICTORY_HDR=1` on an HDR10 output the title is told HDR and renders
/// HDR itself: its own tone curve to the nits handed to it, its interface at
/// its own white. `VICTORY_HDR_TITLE` set to exactly "0" keeps the title in
/// SDR, and its picture is placed at paper white in the HDR10 output; that is
/// what every run before this switch did (the query was answered with a value
/// the title does not take as on). Unset, and any other value, mean the title
/// renders HDR. Read once; one line says which it is and why.
pub fn title() -> Option<Display> {
    static TITLE: OnceLock<Option<Display>> = OnceLock::new();
    *TITLE.get_or_init(|| {
        // with HDR output not asked for nothing is said, as everywhere in this file
        if !asked() {
            return None;
        }
        let Some(shown) = display() else {
            tracing::info!("HDR: the title is told SDR, because the output is not HDR10");
            return None;
        };
        // off only for exactly 0, as `asked` is on only for exactly 1
        if std::env::var_os("VICTORY_HDR_TITLE").is_some_and(|v| v == "0") {
            tracing::info!(
                "HDR: the title is told SDR (VICTORY_HDR_TITLE=0); its SDR picture is placed at paper white, {} nits, in the HDR10 output",
                paper_white_nits()
            );
            return None;
        }
        tracing::info!(
            "HDR: the title is told HDR (VICTORY_HDR_TITLE is not 0) and renders HDR itself, for {} to {} nits, {} full frame",
            shown.min_nits,
            shown.max_nits,
            shown.max_full_frame_nits
        );
        Some(shown)
    })
}

/// The nits SDR content (the interface, intro videos, the F1/F3 text) is put
/// at on the HDR10 swap chain: `VICTORY_HDR_WHITE`, 80..=1000, default 203
/// (the BT.2408 reference white), and never above the peak the display
/// reported at start. Windows' own SDR white slider is not read. On the way
/// down to an SDR output it is the level of the title's HDR picture that
/// lands on SDR white.
pub fn paper_white_nits() -> f32 {
    paper_white().0
}

/// The paper white and how it came about: the nits, whether they come from
/// `VICTORY_HDR_WHITE` (not the default), and whether the display's peak
/// held them down. Read once.
fn paper_white() -> (f32, bool, bool) {
    static WHITE: OnceLock<(f32, bool, bool)> = OnceLock::new();
    *WHITE.get_or_init(|| {
        let asked = std::env::var("VICTORY_HDR_WHITE").ok().and_then(|v| v.trim().parse::<f32>().ok());
        paper_white_for(asked, display().map(|shown| shown.max_nits))
    })
}

/// `paper_white` without the environment: `asked` is the switch's number if
/// it parsed, `peak` the display's peak if there is an HDR10 display. A white
/// above the peak would put all SDR content on the panel's clip, so the peak
/// holds it; a panel that reports a peak under 80 is not believed below 80.
fn paper_white_for(asked: Option<f32>, peak: Option<f32>) -> (f32, bool, bool) {
    let asked = asked.filter(|v| v.is_finite());
    let nits = asked.map_or(203.0, |v| v.clamp(80.0, 1000.0));
    let ceiling = peak.filter(|p| p.is_finite()).map(|p| p.max(80.0));
    match ceiling {
        Some(ceiling) if ceiling < nits => (ceiling, asked.is_some(), true),
        _ => (nits, asked.is_some(), false),
    }
}

/// SMPTE ST 2084 inverse EOTF: absolute nits (clamped to 0..=10000) to the
/// 0..=1 PQ signal.
fn pq_encode(nits: f32) -> f32 {
    // a non-finite input would poison the code; treat it as black
    let y = if nits.is_finite() { (nits.clamp(0.0, 10000.0) / 10000.0) as f64 } else { 0.0 };
    let p = y.powf(PQ_M1);
    (((PQ_C1 + PQ_C2 * p) / (1.0 + PQ_C3 * p)).powf(PQ_M2)) as f32
}

/// SMPTE ST 2084 EOTF: the 0..=1 PQ signal (clamped) to absolute nits. The
/// reference the compose shader's decode is held to, and what reading a
/// saved PQ frame takes.
pub fn pq_decode(signal: f64) -> f64 {
    // a non-finite signal is no light
    let s = if signal.is_finite() { signal.clamp(0.0, 1.0) } else { 0.0 };
    let p = s.powf(1.0 / PQ_M2);
    ((p - PQ_C1).max(0.0) / (PQ_C2 - PQ_C3 * p)).powf(1.0 / PQ_M1) * 10000.0
}

/// One R10G10B10A2 pixel (little-endian word) holding paper white in red,
/// green and blue with alpha 3: what the panel and menu draw their text with,
/// since a full-code white on a PQ swap chain would be 10,000 nits.
pub fn paper_white_pixel() -> &'static [u8; 4] {
    static PIXEL: OnceLock<[u8; 4]> = OnceLock::new();
    PIXEL.get_or_init(|| {
        let code = (pq_encode(paper_white_nits()) * 1023.0).round() as u32;
        (code | code << 10 | code << 20 | 3 << 30).to_le_bytes()
    })
}

/// What the F1 menu's HDR lines and the start's notice are made from
/// (`about_of`, `notice_of`): a plain value, so the text can be checked
/// without a display. `status` fills it from the run.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Status {
    /// `VICTORY_HDR=1` was given.
    pub asked: bool,
    /// The display at start, when it was HDR10 (`display`).
    pub display: Option<Display>,
    /// The swap chain is HDR10 now (`output_hdr10`).
    pub hdr10: bool,
    /// A swap chain refused HDR10 this run.
    pub refused: bool,
    /// The display the window is on does not report HDR10 now, so the
    /// output followed it to SDR (`Follow`).
    pub left: bool,
    /// The title was told HDR is on (`title`).
    pub title_hdr: bool,
    /// Paper white, in nits (`paper_white_nits`).
    pub white: f32,
}

/// The run's HDR state as it is now. A few loads: every part is read once
/// already, and with `VICTORY_HDR` unset nothing is probed.
pub fn status() -> Status {
    Status {
        asked: asked(),
        display: display(),
        hdr10: output_hdr10(),
        refused: refused(),
        left: LEFT.load(Ordering::Relaxed),
        title_hdr: title().is_some(),
        white: paper_white_nits(),
    }
}

/// Whether a swap chain refused HDR10 this run (never, without DXGI).
#[cfg(windows)]
fn refused() -> bool {
    win::refused()
}

/// Whether a swap chain refused HDR10 this run (never, without DXGI).
#[cfg(not(windows))]
fn refused() -> bool {
    false
}

/// Nits as the menu writes them: whole, and a panel's nonsense held to
/// what PQ can carry so a line never runs out of its box.
fn shown_nits(nits: f32) -> u32 {
    if nits.is_finite() { nits.clamp(0.0, 10000.0).round() as u32 } else { 0 }
}

/// The three lines the F1 menu shows while one of its HDR rows is picked:
/// what the output is now (and why, when it is not HDR10), what the title
/// renders and what the white level then sets, and what HDR10+ is here.
/// At most 60 columns, in letters the menu's font has.
pub fn about_of(s: &Status) -> [String; 3] {
    let white = shown_nits(s.white);
    // the output, as the swap chain answered; the display at start says why it is SDR
    let now = match s.display {
        _ if !s.asked => "NOW: OFF".to_owned(),
        Some(shown) if s.hdr10 => format!("NOW: HDR10, PEAK {} NITS, WHITE {white} NITS", shown_nits(shown.max_nits)),
        None => "NOW: SDR. THIS DISPLAY IS NOT IN HDR (WINDOWS HDR OFF?)".to_owned(),
        Some(_) if s.refused => "NOW: SDR. THE SWAP CHAIN REFUSED HDR10".to_owned(),
        // Windows HDR switched off for it, or the window moved (`Follow`)
        Some(_) if s.left => "NOW: SDR. THE WINDOW IS ON A DISPLAY NOT IN HDR".to_owned(),
        // an HDR10 display, no refusal, and still SDR: the test switch kept it so
        Some(_) => "NOW: SDR, KEPT SO BY VICTORY_HDR_OUTPUT=SDR".to_owned(),
    };
    // what the title makes, and so what the white level is for
    let game = if !s.asked {
        "ON: HDR10 FROM THE NEXT START, WITH WINDOWS HDR ON"
    } else if s.title_hdr && s.hdr10 {
        "THE GAME RENDERS HDR ITSELF. WHITE IS FOR SDR PARTS"
    } else if s.title_hdr {
        "THE GAME RENDERS HDR, CONVERTED DOWN: WHITE IS SDR WHITE"
    } else if s.hdr10 {
        "THE GAME RENDERS SDR, PLACED AT WHITE"
    } else if s.display.is_none() {
        "THE GAME RENDERS SDR. WINDOWS HDR ON, THEN RESTART"
    } else {
        "THE GAME RENDERS SDR"
    };
    // DXGI can carry HDR10+ metadata, but it is made per scene from the
    // picture, which the title does not do: what is sent is HDR10's static set
    let plus = "HDR10+ NEEDS PER-SCENE METADATA THE GAME DOES NOT MAKE";
    [now, game.to_owned(), plus.to_owned()]
}

/// `about_of` the run as it is now.
pub fn about() -> [String; 3] {
    about_of(&status())
}

/// The HDR lines of the notice at the top of the picture early in a run
/// (`host::panel::Notice`): nothing unless HDR output was asked, else what
/// was chosen and why. At most 52 columns, in letters the font has.
pub fn notice_of(s: &Status) -> Vec<String> {
    if !s.asked {
        return Vec::new();
    }
    let white = shown_nits(s.white);
    let mut lines = Vec::new();
    match s.display {
        Some(shown) if s.hdr10 => {
            lines.push(format!("HDR10 ON: PEAK {} NITS, WHITE {white}", shown_nits(shown.max_nits)));
            lines.push(if s.title_hdr { "THE GAME RENDERS HDR ITSELF" } else { "THE GAME RENDERS SDR, PLACED AT THAT WHITE" }.to_owned());
        }
        None => {
            lines.push("HDR ASKED, BUT THIS DISPLAY IS NOT IN HDR: SDR".to_owned());
            lines.push("TURN WINDOWS HDR ON FOR IT, THEN START AGAIN".to_owned());
        }
        Some(_) => {
            let why = if s.refused {
                "HDR ASKED, BUT THE SWAP CHAIN REFUSED HDR10: SDR"
            } else if s.left {
                // Windows HDR switched off, the window moved, or it opened on another display than the start read
                "HDR ASKED, BUT THE WINDOW IS ON AN SDR DISPLAY: SDR"
            } else {
                "HDR10 KEPT OFF BY VICTORY_HDR_OUTPUT=SDR: SDR"
            };
            lines.push(why.to_owned());
            // the title already renders HDR then, and its picture is brought down
            if s.title_hdr {
                lines.push("THE GAME RENDERS HDR, CONVERTED DOWN TO SDR".to_owned());
            }
        }
    }
    lines
}

/// `notice_of` the run as it is now; called once the swap chain has answered.
pub fn notice() -> Vec<String> {
    notice_of(&status())
}

/// Every kind of `Status` the text is made for, with the extremes a panel
/// or the switch can give, for the tests of the lines' width and letters.
#[cfg(test)]
pub(crate) fn every_status() -> Vec<Status> {
    let mut all = Vec::new();
    let displays = [None, Some(400.0), Some(10000.0), Some(f32::MAX), Some(f32::NAN), Some(-5.0)]
        .map(|peak| peak.map(|max_nits| Display { min_nits: 0.0, max_nits, max_full_frame_nits: 0.0 }));
    for asked in [false, true] {
        for display in displays {
            for hdr10 in [false, true] {
                for refused in [false, true] {
                    for left in [false, true] {
                        for title_hdr in [false, true] {
                            for white in [80.0, 203.0, 1000.0, f32::NAN] {
                                all.push(Status { asked, display, hdr10, refused, left, title_hdr, white });
                            }
                        }
                    }
                }
            }
        }
    }
    all
}

/// Non-windows hosts have no DXGI, so there is never an HDR display.
#[cfg(not(windows))]
fn probe() -> Option<Display> {
    tracing::info!("HDR: VICTORY_HDR=1 was asked, but this host has no DXGI; it stays SDR");
    None
}

#[cfg(windows)]
pub(crate) use win::*;

/// The probe on windows is the same entry point `display` calls.
#[cfg(windows)]
fn probe() -> Option<Display> {
    win::probe()
}

#[cfg(windows)]
mod win {
    use super::Display;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use windows::core::Interface;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dxgi::Common::*;
    use windows::Win32::Graphics::Dxgi::*;
    use windows::Win32::Graphics::Gdi::{HMONITOR, MONITOR_DEFAULTTONEAREST, MonitorFromWindow};

    /// A plane colour space the title's present call did not give us (or one
    /// we could not read).
    pub(crate) const UNKNOWN_SPACE: u32 = u32::MAX;

    /// How the compose shader reads a plane; the numbers are its codes.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    #[repr(u32)]
    pub(crate) enum Space {
        /// Gamma 2.2 on Rec.709 primaries (SDR).
        Gamma22 = 0,
        /// Linear light on Rec.709 primaries, 1.0 = 80 nits (scRGB).
        Linear709 = 1,
        /// PQ on Rec.2020 primaries (HDR10).
        Pq2020 = 2,
        /// Linear light on Rec.709 primaries, 1.0 = paper white. What a
        /// sampler hands back for an `_SRGB` view: the hardware has already
        /// removed the curve, so the shader must not apply a gamma again.
        LinearPaper = 3,
    }

    /// What the composer writes when it converts; the numbers are the
    /// shader's codes (0 there is the plain blend of a run without HDR).
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    #[repr(u32)]
    pub(crate) enum Out {
        /// PQ on Rec.2020 primaries, for the HDR10 swap chain.
        Pq = 1,
        /// Gamma 2.2 on Rec.709 primaries, for an SDR swap chain: the way
        /// down for a title that was told HDR when the output is not HDR10.
        Sdr = 2,
    }

    /// What `Composer::record` needs to convert the planes. `over_on` false
    /// means there is no interface plane (the second view repeats the first).
    #[derive(Clone, Copy)]
    pub(crate) struct Compose {
        /// Colour space of the scene plane.
        pub base: Space,
        /// Colour space of the interface plane.
        pub over: Space,
        /// Whether an interface plane is blended at all.
        pub over_on: bool,
        /// Nits the SDR planes are put at; for `Out::Sdr` the nits of an HDR
        /// plane that land on SDR white.
        pub paper_nits: f32,
        /// What is written to the back buffer.
        pub out: Out,
    }

    /// The probe `display` runs once: pick the primary monitor's output and
    /// read its colour space and luminances.
    pub(super) fn probe() -> Option<Display> {
        // SAFETY: plain factory creation; the factory is owned and dropped here.
        let found = unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }.ok().and_then(|factory| {
            // no window yet, so no monitor: the (0,0) rule picks the output
            // SAFETY: the factory is live for the whole walk.
            unsafe { find_output(&factory, None) }
        });
        let Some(desc) = found else {
            tracing::info!("HDR: VICTORY_HDR=1 was asked, but no DXGI output was found; it stays SDR");
            return None;
        };
        let space = desc.ColorSpace;
        let hdr = space == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
        let Display { min_nits: min, max_nits: max, max_full_frame_nits: full } = luminances(&desc);
        tracing::info!(
            colour_space = space.0,
            bits_per_colour = desc.BitsPerColor,
            min_nits = min,
            max_nits = max,
            full_frame_nits = full,
            "HDR: primary output colour space {} ({} bits), {min} to {max} nits, {full} full frame: {}",
            space.0,
            desc.BitsPerColor,
            if hdr { "HDR10 on" } else { "not HDR10, it stays SDR (VICTORY_HDR=1 was asked; switch Windows HDR on for this display)" }
        );
        hdr.then_some(Display { min_nits: min, max_nits: max, max_full_frame_nits: full })
    }

    /// The luminances an output's description reports, held to what a
    /// panel can mean: one that reports nonsense must not hand the title a
    /// zero or NaN peak.
    fn luminances(desc: &DXGI_OUTPUT_DESC1) -> Display {
        let max = if desc.MaxLuminance.is_finite() && desc.MaxLuminance > 0.0 { desc.MaxLuminance } else { 1000.0 };
        let min = if desc.MinLuminance.is_finite() { desc.MinLuminance.clamp(0.0, max) } else { 0.0 };
        let full = if desc.MaxFullFrameLuminance.is_finite() { desc.MaxFullFrameLuminance.clamp(0.0, max) } else { 0.0 };
        Display { min_nits: min, max_nits: max, max_full_frame_nits: full }
    }

    /// The description of the output that shows `monitor` (the monitor the
    /// window is on), else of the one whose desktop rectangle holds (0,0),
    /// else of the first found (`pick_output`). The probe at start passes no
    /// monitor: the title's window does not exist yet at its first HDR query
    /// (that comes before the device), so there it is a GUESS that the window
    /// opens on the (0,0) monitor, which `Follow` corrects once it is there.
    ///
    /// # Safety
    /// Calls DXGI through `factory`, which must be live.
    unsafe fn find_output(factory: &IDXGIFactory1, monitor: Option<HMONITOR>) -> Option<DXGI_OUTPUT_DESC1> {
        // every output's description, in DXGI's order, then the pick among them
        let mut found = Vec::new();
        let mut adapter_index = 0;
        // SAFETY: the factory is live for the whole walk (the caller's promise).
        while let Ok(adapter) = unsafe { factory.EnumAdapters1(adapter_index) } {
            adapter_index += 1;
            let mut output_index = 0;
            // SAFETY: the adapter is live for the whole walk.
            while let Ok(output) = unsafe { adapter.EnumOutputs(output_index) } {
                output_index += 1;
                // an output without the sixth interface is an old runtime: skip it
                let Ok(output6) = output.cast::<IDXGIOutput6>() else { continue };
                // SAFETY: the output is live and the call fills a value we own.
                let Ok(desc) = (unsafe { output6.GetDesc1() }) else { continue };
                found.push(desc);
            }
        }
        // the monitor handle and the desktop rectangle are all the pick looks at
        let keys: Vec<(usize, [i32; 4])> = found
            .iter()
            .map(|d| {
                let r = d.DesktopCoordinates;
                (d.Monitor.0 as usize, [r.left, r.top, r.right, r.bottom])
            })
            .collect();
        let pick = pick_output(monitor.map(|m| m.0 as usize), &keys)?;
        found.into_iter().nth(pick)
    }

    /// Which of `outputs` (each its monitor handle and its desktop rectangle
    /// as left, top, right, bottom) shows `monitor`: the one with that
    /// handle; with none (or no monitor asked, or a null handle) the one
    /// whose rectangle holds desktop point (0,0), the primary monitor's
    /// corner; else the first. `None` only when there is no output at all.
    pub(crate) fn pick_output(monitor: Option<usize>, outputs: &[(usize, [i32; 4])]) -> Option<usize> {
        // a null handle names no monitor, and must not match an output that reports none
        if let Some(monitor) = monitor.filter(|&m| m != 0)
            && let Some(i) = outputs.iter().position(|&(m, _)| m == monitor)
        {
            return Some(i);
        }
        // (0,0) inside: left and top inclusive, right and bottom exclusive, as RECT is
        let primary = outputs
            .iter()
            .position(|&(_, [left, top, right, bottom])| left <= 0 && 0 < right && top <= 0 && 0 < bottom);
        primary.or((!outputs.is_empty()).then_some(0))
    }

    /// How often `Follow::check` looks at the display, in presents.
    const FOLLOW_EVERY: u32 = 32;

    /// Follows the display the window is on, for the swap chain it belongs
    /// to: the start's probe (`display`) reads one output once, before the
    /// window exists, and nothing else would notice Windows HDR switched off
    /// for that display or the window on another one. An HDR10 chain on a
    /// display that is not in HDR is shown far too bright by the compositor.
    ///
    /// A field of the host's presenter, made with each swap chain: it is
    /// only ever used under the presenter's lock on the presenting thread,
    /// so the factory it keeps needs no wrapper to be sent anywhere.
    pub(crate) struct Follow {
        /// Kept so `IsCurrent` can say when the system's outputs changed
        /// (Windows HDR switched, a display added, taken away or set up
        /// anew); made again once it says so, or it would stay stale and
        /// every look after would enumerate again.
        factory: Option<IDXGIFactory1>,
        /// The monitor the window was on at the last look.
        monitor: Option<HMONITOR>,
        /// Presents of this chain so far: a look at the first and at every
        /// `FOLLOW_EVERY`th.
        presents: u32,
        /// The window's display was read once (its line is said once).
        looked: bool,
        /// The luminances the window's display reported at the last look.
        shown: Option<Display>,
        /// A start in SDR met a display that reports HDR10, and that was said.
        said_restart: bool,
    }

    impl Follow {
        /// Nothing is read until the first `check`.
        pub(crate) fn new() -> Follow {
            Follow { factory: None, monitor: None, presents: 0, looked: false, shown: None, said_restart: false }
        }

        /// Looks at the display `hwnd` is on, on the first call and on every
        /// `FOLLOW_EVERY`th after; returns the output it calls for when that
        /// is not what `output_hdr10` says, so the caller sets it
        /// (`follow_output`) and decides the frame again. Between looks a
        /// counter; at a look `IsCurrent` and `MonitorFromWindow`, a few
        /// microseconds. Only when either changed are the outputs enumerated
        /// again (a few milliseconds, on the presenting thread under the
        /// presenter's lock, so it must stay rare: Windows HDR switched, a
        /// display changed, the window moved to another monitor).
        ///
        /// The output is HDR10 exactly when the start was HDR10 (`display` is
        /// some: the title and the paper white were set up for it), the
        /// display the window is on reports G2084/P2020 now, no swap chain
        /// refused it and `VICTORY_HDR_OUTPUT` is not "sdr". A run that
        /// started in SDR stays SDR: Windows shows an SDR chain right on an
        /// HDR display, and an HDR10 container around the same SDR picture
        /// adds nothing, so that is said once with what to do.
        pub(crate) fn check(&mut self, hwnd: HWND) -> Option<bool> {
            let due = self.presents % FOLLOW_EVERY == 0;
            // (FOLLOW_EVERY divides 2^32, so the count keeps its rhythm when it wraps)
            self.presents = self.presents.wrapping_add(1);
            if !due {
                return None;
            }
            // a window that is gone has no display to follow
            if hwnd.is_invalid() {
                return None;
            }
            // SAFETY: our own live factory; the call only answers.
            let stale = self.factory.as_ref().is_none_or(|f| !unsafe { f.IsCurrent() }.as_bool());
            if stale {
                // SAFETY: plain factory creation.
                self.factory = unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }.ok();
            }
            // SAFETY: a window of this process; the call only answers, and nearest always names a monitor.
            let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
            if !stale && self.monitor == Some(monitor) {
                return None;
            }
            self.monitor = Some(monitor);
            // no factory: nothing to read now, and the next look tries to make one again
            let factory = self.factory.as_ref()?;
            let asked = (!monitor.is_invalid()).then_some(monitor);
            // SAFETY: the factory is live for the whole walk.
            let Some(desc) = (unsafe { find_output(factory, asked) }) else {
                if !self.looked {
                    tracing::info!("HDR: no DXGI output was found for the display the window is on; the output stays as it is");
                }
                return None;
            };
            let first = !std::mem::replace(&mut self.looked, true);
            let here = desc.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
            let shown = luminances(&desc);
            if first {
                // the output's own name (\\.\DISPLAYn), up to its terminating zero
                let len = desc.DeviceName.iter().position(|&c| c == 0).unwrap_or(desc.DeviceName.len());
                let name = String::from_utf16_lossy(&desc.DeviceName[..len]);
                let r = desc.DesktopCoordinates;
                tracing::info!(
                    colour_space = desc.ColorSpace.0,
                    hdr10 = here,
                    "HDR: the window is on {name} at ({}, {}), {} by {}, colour space {} ({} bits), {} to {} nits, {} full frame: {}",
                    r.left,
                    r.top,
                    r.right.saturating_sub(r.left),
                    r.bottom.saturating_sub(r.top),
                    desc.ColorSpace.0,
                    desc.BitsPerColor,
                    shown.min_nits,
                    shown.max_nits,
                    shown.max_full_frame_nits,
                    if here { "HDR10" } else { "not HDR10" }
                );
            }
            let start = super::display();
            // a start in SDR: the title was told SDR, so this run stays SDR
            if here && start.is_none() && !self.said_restart {
                self.said_restart = true;
                // The start read the display holding desktop point (0,0), and
                // a new start opens the window there again: a start again only
                // helps when that is this display. One more walk of the
                // outputs, said once a run.
                // SAFETY: the factory is live for the whole walk.
                let start_monitor = unsafe { find_output(factory, None) }.map(|d| d.Monitor);
                if start_monitor.is_none_or(|m| m == desc.Monitor) {
                    tracing::info!("HDR: this display reports HDR10 now; the title was told SDR at the start, start again for HDR");
                } else {
                    tracing::info!(
                        "HDR: this display reports HDR10, but the title was told SDR at the start because the display at (0,0) is not in HDR; HDR needs that display in HDR (or this one made the main display), then a new start"
                    );
                }
            }
            // Other luminances than the start's (the window on another HDR
            // display): the title keeps rendering for the ones it was told
            // at the start (`title` is read once), and the HDR10 metadata
            // describes that picture, not the panel, so it is not sent
            // again; this display maps the picture to what it can show.
            if here && self.shown != Some(shown) && start.is_some_and(|told| told != shown) {
                tracing::info!(
                    "HDR: the display the window is on reports {} to {} nits, {} full frame; the title keeps rendering for the start's {} nits, which the HDR10 metadata says, and this display maps it",
                    shown.min_nits,
                    shown.max_nits,
                    shown.max_full_frame_nits,
                    start.map_or(0.0, |told| told.max_nits)
                );
            }
            self.shown = Some(shown);
            let wanted = super::starts_hdr10() && here && !REFUSED.load(Ordering::Relaxed);
            // why the output is SDR, for the F1 lines: only after a start in HDR10
            super::LEFT.store(start.is_some() && !here, Ordering::Relaxed);
            if wanted == super::output_hdr10() {
                return None;
            }
            let told_hdr = super::title().is_some();
            if wanted {
                tracing::info!(
                    "HDR: the display the window is on reports HDR10 again (Windows HDR switched on, or the window moved): the output returns to HDR10; the title keeps rendering {}",
                    if told_hdr {
                        "HDR, as it was told at the start".to_owned()
                    } else {
                        format!("SDR, as it was told at the start, placed at paper white, {} nits", super::paper_white_nits())
                    }
                );
            } else {
                tracing::info!(
                    "HDR: the display the window is on no longer reports HDR10 ({}): the output falls back to SDR; {}",
                    if first {
                        "the window opened on another display than the one read at the start"
                    } else {
                        "Windows HDR switched off, or the window moved"
                    },
                    if told_hdr {
                        "the title keeps rendering HDR and is converted down"
                    } else {
                        "the title keeps rendering SDR, shown as it is"
                    }
                );
            }
            Some(wanted)
        }
    }

    /// Sets the output `Follow::check` called for. Out of HDR10 at once:
    /// `format` (the chain's buffers) is still what it was, and G22 is a
    /// space for a 10-bit buffer, so the colour space goes back before any
    /// change of buffers makes them 8-bit. Into HDR10 at once only on 10-bit
    /// buffers; on others only the state is set, the present then picks the
    /// 10-bit format, and the change of buffers puts the chain in HDR10
    /// after ResizeBuffers (G2084 is not a space for an 8-bit buffer, and a
    /// chain asked about it then would refuse it for the rest of the run).
    pub(crate) fn follow_output(swap_chain: &IDXGISwapChain3, format: DXGI_FORMAT, hdr10: bool) {
        if hdr10 && format != DXGI_FORMAT_R10G10B10A2_UNORM {
            super::OUTPUT.store(super::OUTPUT_HDR10, Ordering::Relaxed);
            return;
        }
        set_swap_chain(swap_chain, hdr10);
    }

    /// The colour space a plane is in. The word the title states for the
    /// plane in its present call decides, as on the console; the format
    /// decides only for a word we do not know (`UNKNOWN_SPACE` from the ways
    /// in that have no word, or whatever a caller of the 24-byte prefix
    /// leaves where the word would be). The words are DXGI_COLOR_SPACE_TYPE:
    /// 0 full range G22 709, 1 scRGB, 2 studio G22 709, 12 full range G2084
    /// 2020, 14 studio G2084 2020. `told_hdr` is whether the title was told
    /// HDR is on (`title`). In this order:
    ///
    /// - an `_SRGB` view (29, 91) is sampled already linear, whatever is said;
    /// - 12 and 14 are PQ. 14 is studio range and is read as full range,
    ///   which is said once;
    /// - 1 is linear scRGB;
    /// - 0 and 2 are SDR, on any format: a 10-bit or float plane the title
    ///   calls SDR is read as SDR. From a title that was told HDR that pair
    ///   is said once, because it is the one case that would mean the word is
    ///   read from the wrong place (`RetailPlane` in queue.rs: its 72-byte
    ///   stride is proven by two-plane Series S runs, the word's offset
    ///   follows the public struct's field order). The format does not
    ///   overrule a stated word here; if a run shows the word wrong, the fix
    ///   is that field's offset;
    /// - any other word, by format: float (9, 10, 26) is linear scRGB; 10-bit
    ///   (23..=25) is PQ from a title told HDR and SDR from one told SDR,
    ///   which does not present PQ; integer 16-bit (11..=14) and the rest are
    ///   SDR.
    ///
    /// Called for both planes of every present, so each of the two warnings
    /// costs one load after its first time.
    pub(crate) fn plane_space(colour_space: u32, format: DXGI_FORMAT, told_hdr: bool) -> Space {
        // an _SRGB view is sampled already linear, whatever the word says
        if matches!(format.0, 29 | 91) {
            return Space::LinearPaper;
        }
        match colour_space {
            12 => Space::Pq2020,
            14 => {
                static ONCE: std::sync::Once = std::sync::Once::new();
                ONCE.call_once(|| {
                    tracing::warn!(
                        "HDR: the title presents a format {} plane in studio range PQ (colour space 14); read as full range",
                        format.0
                    );
                });
                Space::Pq2020
            }
            1 => Space::Linear709,
            0 | 2 => {
                // the pair a misread word would give: an HDR format called SDR
                if told_hdr && matches!(format.0, 9 | 10 | 23..=26) {
                    static ONCE: std::sync::Once = std::sync::Once::new();
                    ONCE.call_once(|| {
                        tracing::warn!(
                            "HDR: the title was told HDR and presents a format {} plane it calls SDR (colour space {colour_space}); read as it says",
                            format.0
                        );
                    });
                }
                Space::Gamma22
            }
            // no word we know: the format is all there is to go by
            _ => match format.0 {
                9 | 10 | 26 => Space::Linear709,
                23..=25 if told_hdr => Space::Pq2020,
                _ => Space::Gamma22,
            },
        }
    }

    /// Whether the two planes of a present came in the wrong order: the
    /// title, told HDR, has been seen to present its SDR interface first
    /// (`base`: gamma 2.2 or linear paper white) and its HDR scene second
    /// (`over`: PQ or scRGB). The scene has to go to the bottom, so the
    /// caller swaps the planes when this is true.
    pub(crate) fn scene_second(base: Space, over: Space) -> bool {
        matches!(over, Space::Pq2020 | Space::Linear709)
            && matches!(base, Space::Gamma22 | Space::LinearPaper)
    }

    /// A single plane that can be copied untouched into the R10G10B10A2
    /// HDR10 back buffer.
    pub(crate) fn passthrough(space: Space, format: DXGI_FORMAT) -> bool {
        space == Space::Pq2020 && matches!(format.0, 23..=25)
    }

    /// Rec.2020's primaries and the D65 white point as the HDR10 metadata
    /// carries them: CIE xy in units of 0.00002, x then y.
    pub(crate) const META_RED: [u16; 2] = [35400, 14600];
    pub(crate) const META_GREEN: [u16; 2] = [8500, 39850];
    pub(crate) const META_BLUE: [u16; 2] = [6550, 2300];
    pub(crate) const META_WHITE: [u16; 2] = [15635, 16450];

    /// The swap chain last put in HDR10, as its interface pointer (0: none).
    /// Only ever compared, never called through: it answers "was this chain
    /// HDR10" on the way back, so a chain that never was is left alone.
    static HDR10_CHAIN: AtomicUsize = AtomicUsize::new(0);

    /// A swap chain refused HDR10 this run. Nothing asks for it again: the
    /// title's picture is converted down from then on, and a chain that says
    /// yes on one frame and no on the next would make the picture jump.
    static REFUSED: AtomicBool = AtomicBool::new(false);

    /// Whether a swap chain refused HDR10 this run (for the F1 menu's lines).
    pub(super) fn refused() -> bool {
        REFUSED.load(Ordering::Relaxed)
    }

    /// Put the swap chain in HDR10 (`want_hdr10`: G2084/P2020 and the
    /// display's metadata) or take it out again. Returns whether the chain is
    /// HDR10 now, and that answer is what `output_hdr10` says from here on:
    /// the caller must not write PQ into a chain this answered false for.
    ///
    /// The title may have been told HDR already when a chain refuses. That
    /// is said once, latched for the run, and the output stays SDR with the
    /// title's picture converted down.
    ///
    /// Called with the presenter's lock held, at the making of the swap chain
    /// and around a change of its buffers: a few DXGI calls, not per frame.
    pub(crate) fn set_swap_chain(swap_chain: &IDXGISwapChain3, want_hdr10: bool) -> bool {
        let hdr10 = if want_hdr10 && !REFUSED.load(Ordering::Relaxed) { enter(swap_chain) } else { leave(swap_chain) };
        super::OUTPUT.store(if hdr10 { super::OUTPUT_HDR10 } else { super::OUTPUT_SDR }, Ordering::Relaxed);
        hdr10
    }

    /// The way in: the chain is asked whether it can present G2084/P2020, the
    /// space is set, then the metadata. Returns whether the chain is HDR10.
    fn enter(swap_chain: &IDXGISwapChain3) -> bool {
        // no display numbers, nothing to master for (the callers ask `output_hdr10` first, which is false then)
        let Some(shown) = super::display() else { return leave(swap_chain) };
        let space = DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020;
        // SAFETY: a live swap chain; the call only answers.
        let refused = match unsafe { swap_chain.CheckColorSpaceSupport(space) } {
            Err(e) => Some(format!("CheckColorSpaceSupport: {e}")),
            Ok(support) if support & DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT.0 as u32 == 0 => {
                Some(format!("CheckColorSpaceSupport answers {support:#x}, which lacks the present bit"))
            }
            // SAFETY: a live swap chain and a colour space it just reported as presentable.
            Ok(_) => unsafe { swap_chain.SetColorSpace1(space) }.err().map(|e| format!("SetColorSpace1: {e}")),
        };
        if let Some(why) = refused {
            // the latch is what makes this the only time it is said
            REFUSED.store(true, Ordering::Relaxed);
            tracing::warn!("HDR10 refused by this swap chain ({why}): the output stays SDR and the title's picture is converted down");
            // a chain that was HDR10 before (a change of its buffers) is still 10-bit here, which G22 is a space for
            return leave(swap_chain);
        }
        HDR10_CHAIN.store(swap_chain.as_raw() as usize, Ordering::Relaxed);
        let meta = DXGI_HDR_METADATA_HDR10 {
            RedPrimary: META_RED,
            GreenPrimary: META_GREEN,
            BluePrimary: META_BLUE,
            WhitePoint: META_WHITE,
            MaxMasteringLuminance: shown.max_nits as u32,
            // in units of 0.0001 nits; rounded, since a 0.00005 black level must not become 0
            MinMasteringLuminance: (shown.min_nits * 10000.0).round() as u32,
            MaxContentLightLevel: shown.max_nits as u16,
            MaxFrameAverageLightLevel: shown.max_full_frame_nits as u16,
        };
        // the proxy swap chain may not forward the fourth interface (a GUESS), so this only warns
        let sent = swap_chain.cast::<IDXGISwapChain4>().and_then(|sc4| {
            // SAFETY: `meta` is a live DXGI_HDR_METADATA_HDR10 and the size passed is its own.
            unsafe {
                sc4.SetHDRMetaData(
                    DXGI_HDR_METADATA_TYPE_HDR10,
                    Some(std::slice::from_raw_parts(
                        &meta as *const DXGI_HDR_METADATA_HDR10 as *const u8,
                        size_of::<DXGI_HDR_METADATA_HDR10>(),
                    )),
                )
            }
        });
        if let Err(e) = sent {
            tracing::warn!("HDR: the swap chain is G2084/P2020 but the HDR10 metadata was refused ({e})");
        }
        let (white, from_switch, held) = super::paper_white();
        tracing::info!(
            "HDR: swap chain set to HDR10 (G2084, P2020), mastering {} to {} nits, content peak {}, frame average {}, paper white {} nits ({}{})",
            shown.min_nits,
            shown.max_nits,
            meta.MaxContentLightLevel,
            meta.MaxFrameAverageLightLevel,
            white,
            if from_switch { "VICTORY_HDR_WHITE" } else { "the default" },
            if held { ", held to the display's peak" } else { "" }
        );
        true
    }

    /// The way back. Only a chain that was put in HDR10 is touched: with
    /// `VICTORY_HDR` asked on an SDR display a float plane still gets the
    /// float swap chain, and G22 is not a space for that one. Must run before
    /// the chain's buffers become 8-bit (G2084 is not a space for those).
    /// Returns whether the chain is HDR10 still.
    fn leave(swap_chain: &IDXGISwapChain3) -> bool {
        if HDR10_CHAIN.load(Ordering::Relaxed) != swap_chain.as_raw() as usize {
            return false;
        }
        // SAFETY: a live swap chain; G22/P709 is the space every 8-bit and 10-bit chain starts in.
        match unsafe { swap_chain.SetColorSpace1(DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709) } {
            Ok(()) => {
                HDR10_CHAIN.store(0, Ordering::Relaxed);
                tracing::info!("HDR: swap chain set back to SDR (G22, P709)");
                false
            }
            Err(e) => {
                // still G2084 as far as anyone can tell, so PQ is still what it must be given
                tracing::warn!("HDR: the swap chain could not be set back to SDR (SetColorSpace1: {e}); it stays HDR10");
                true
            }
        }
    }

    /// Distinct plane layouts already logged.
    static SEEN: Mutex<Vec<[i32; 5]>> = Mutex::new(Vec::new());

    /// Log the first eight distinct (count, spaces, formats) the title
    /// presents. This line is how a run answers the unknowns about the title's
    /// colour space field, so keep the wording stable. A second line for the
    /// same layout says what `plane_space` made of it (`read`: the base plane
    /// and the overlay) and what the title had been told, so one run shows
    /// both what was stated and how it was shown.
    pub(crate) fn note_planes(count: u32, spaces: [u32; 2], formats: [DXGI_FORMAT; 2], read: [Space; 2]) {
        if !super::asked() {
            return;
        }
        let key = [count as i32, spaces[0] as i32, spaces[1] as i32, formats[0].0, formats[1].0];
        {
            let Ok(mut seen) = SEEN.lock() else { return };
            if seen.len() >= 8 || seen.contains(&key) {
                return;
            }
            seen.push(key);
        }
        tracing::info!(
            "HDR: the title presents {count} planes, colour spaces {} and {} (4294967295: unreadable), formats {} and {}",
            spaces[0],
            spaces[1],
            formats[0].0,
            formats[1].0
        );
        tracing::info!(
            "HDR: read as {:?} and {:?} (the title was told {})",
            read[0],
            read[1],
            if super::title().is_some() { "HDR" } else { "SDR" }
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pq_ends_and_order() {
        assert!(pq_encode(0.0) < 1e-5);
        assert!((pq_encode(10000.0) - 1.0).abs() < 1e-6);
        let mut last = -1.0;
        for n in [0.0, 0.1, 1.0, 80.0, 203.0, 1000.0, 4000.0, 10000.0] {
            let v = pq_encode(n);
            assert!(v > last);
            last = v;
        }
    }

    #[test]
    fn paper_white_word() {
        // computed from the curve, not the cached pixel, so the env cannot make it brittle
        let code = (pq_encode(203.0) * 1023.0).round() as u32;
        assert!((592..=595).contains(&code));
        let word = u32::from_le_bytes((code | code << 10 | code << 20 | 3 << 30).to_le_bytes());
        assert_eq!(word >> 30, 3);
        assert_eq!(word & 1023, code);
        assert_eq!((word >> 20) & 1023, code);
    }

    /// SMPTE ST 2084, table values: nits and the 10-bit full range code.
    #[test]
    fn pq_matches_st_2084() {
        for (nits, code) in [(80.0, 497), (100.0, 520), (203.0, 594), (400.0, 668), (1000.0, 769), (10000.0, 1023)] {
            assert_eq!((pq_encode(nits) * 1023.0).round() as u32, code, "{nits} nits");
        }
        assert!((pq_encode(100.0) as f64 - 0.508078).abs() < 2e-6);
        assert!((pq_encode(1000.0) as f64 - 0.751827).abs() < 2e-6);
        // the other direction, at two signals the standard's tables carry
        assert!((pq_decode(0.5) - 92.2457).abs() < 1e-3);
        assert!((pq_decode(0.75) - 983.378).abs() < 1e-2);
        assert_eq!(pq_decode(0.0), 0.0);
        assert!((pq_decode(1.0) - 10000.0).abs() < 1e-6);
        // there and back; the encoder answers in f32, so within its last digits
        for nits in [0.005f32, 0.1, 1.0, 80.0, 203.0, 1000.0, 4000.0, 10000.0] {
            let back = pq_decode(pq_encode(nits) as f64);
            assert!((back - nits as f64).abs() <= nits as f64 * 1e-4, "{nits} came back as {back}");
        }
        // garbage is black, out of range is the end of the range
        assert_eq!(pq_decode(f64::NAN), 0.0);
        assert_eq!(pq_decode(-1.0), 0.0);
        assert!((pq_decode(7.0) - 10000.0).abs() < 1e-6);
    }

    /// CIE xy of the primaries (red, green, blue) as BT.709 and BT.2020 give
    /// them, and of D65.
    const XY_709: [[f64; 2]; 3] = [[0.64, 0.33], [0.30, 0.60], [0.15, 0.06]];
    const XY_2020: [[f64; 2]; 3] = [[0.708, 0.292], [0.170, 0.797], [0.131, 0.046]];
    const XY_D65: [f64; 2] = [0.3127, 0.3290];

    type M3 = [[f64; 3]; 3];

    fn mul(a: &M3, b: &M3) -> M3 {
        std::array::from_fn(|r| std::array::from_fn(|c| (0..3).map(|k| a[r][k] * b[k][c]).sum()))
    }

    fn inverse(m: &M3) -> M3 {
        let [[a, b, c], [d, e, f], [g, h, i]] = *m;
        let det = a * (e * i - f * h) - b * (d * i - f * g) + c * (d * h - e * g);
        [
            [(e * i - f * h) / det, (c * h - b * i) / det, (b * f - c * e) / det],
            [(f * g - d * i) / det, (a * i - c * g) / det, (c * d - a * f) / det],
            [(d * h - e * g) / det, (b * g - a * h) / det, (a * e - b * d) / det],
        ]
    }

    /// Linear RGB of the given primaries to CIE XYZ, white at D65 with Y = 1.
    fn to_xyz(primaries: &[[f64; 2]; 3]) -> M3 {
        let xyz = |[x, y]: [f64; 2]| [x / y, 1.0, (1.0 - x - y) / y];
        let columns = primaries.map(xyz);
        let unscaled: M3 = std::array::from_fn(|r| std::array::from_fn(|c| columns[c][r]));
        let white = xyz(XY_D65);
        let inv = inverse(&unscaled);
        // how much of each primary makes the white
        let scale: [f64; 3] = std::array::from_fn(|r| (0..3).map(|c| inv[r][c] * white[c]).sum());
        std::array::from_fn(|r| std::array::from_fn(|c| unscaled[r][c] * scale[c]))
    }

    #[test]
    fn gamut_matrices_follow_from_the_primaries() {
        let (from_709, from_2020) = (to_xyz(&XY_709), to_xyz(&XY_2020));
        let up = mul(&inverse(&from_2020), &from_709);
        let down = mul(&inverse(&from_709), &from_2020);
        let product = mul(&P2020_TO_P709, &P709_TO_P2020);
        for r in 0..3 {
            for c in 0..3 {
                assert!((up[r][c] - P709_TO_P2020[r][c]).abs() < 5e-7, "709 to 2020 [{r}][{c}]");
                assert!((down[r][c] - P2020_TO_P709[r][c]).abs() < 5e-7, "2020 to 709 [{r}][{c}]");
                // there and back is the identity as far as seven digits go
                let identity = if r == c { 1.0 } else { 0.0 };
                assert!((product[r][c] - identity).abs() < 1e-6, "product [{r}][{c}]");
            }
            // white stays white: each row sums to one
            assert!((P709_TO_P2020[r].iter().sum::<f64>() - 1.0).abs() < 1e-6);
            assert!((P2020_TO_P709[r].iter().sum::<f64>() - 1.0).abs() < 1e-6);
        }
    }

    #[cfg(windows)]
    #[test]
    fn metadata_is_rec_2020_and_d65() {
        // the metadata's unit is 0.00002
        let units = |[x, y]: [f64; 2]| [(x * 50000.0).round() as u16, (y * 50000.0).round() as u16];
        assert_eq!(META_RED, units(XY_2020[0]));
        assert_eq!(META_GREEN, units(XY_2020[1]));
        assert_eq!(META_BLUE, units(XY_2020[2]));
        assert_eq!(META_WHITE, units(XY_D65));
        assert_eq!((META_RED, META_GREEN), ([35400, 14600], [8500, 39850]));
        assert_eq!((META_BLUE, META_WHITE), ([6550, 2300], [15635, 16450]));
    }

    #[test]
    fn shoulder_shape() {
        // unchanged up to the knee, and continuous at it
        for x in [0.0, 0.1, 0.5, SDR_KNEE] {
            assert_eq!(sdr_shoulder(x), x);
        }
        assert!((sdr_shoulder(SDR_KNEE + 1e-9) - SDR_KNEE).abs() < 1e-8);
        // paper white: 8-bit code 244 after the 2.2 curve
        assert!((sdr_shoulder(1.0) - 0.90803).abs() < 1e-5);
        assert_eq!((sdr_shoulder(1.0).powf(1.0 / 2.2) * 255.0).round(), 244.0);
        // rising all the way, and always below white
        let mut last = sdr_shoulder(SDR_KNEE);
        for step in 1..=400 {
            let x = SDR_KNEE + step as f64 * 0.01;
            let y = sdr_shoulder(x);
            assert!(y > last && y < 1.0, "{x} gives {y} after {last}");
            last = y;
        }
        assert!(sdr_shoulder(50.0) <= 1.0);
        assert_eq!(sdr_shoulder(f64::NAN), 0.0);
    }

    #[test]
    fn paper_white_is_held_to_the_peak() {
        // (nits, from the switch, held)
        assert_eq!(paper_white_for(None, None), (203.0, false, false));
        assert_eq!(paper_white_for(None, Some(1000.0)), (203.0, false, false));
        assert_eq!(paper_white_for(Some(300.0), Some(1000.0)), (300.0, true, false));
        assert_eq!(paper_white_for(Some(300.0), Some(250.0)), (250.0, true, true));
        assert_eq!(paper_white_for(None, Some(150.0)), (150.0, false, true));
        // the switch's own range, and a peak nobody believes
        assert_eq!(paper_white_for(Some(5.0), None), (80.0, true, false));
        assert_eq!(paper_white_for(Some(5000.0), None), (1000.0, true, false));
        assert_eq!(paper_white_for(Some(120.0), Some(10.0)), (80.0, true, true));
        assert_eq!(paper_white_for(Some(f32::NAN), Some(f32::NAN)), (203.0, false, false));
    }

    /// What the F1 menu and the notice say for each kind of run.
    #[test]
    fn hdr_lines_say_what_was_chosen_and_why() {
        let shown = Display { min_nits: 0.0, max_nits: 400.0, max_full_frame_nits: 270.0 };
        let on = Status { asked: true, display: Some(shown), hdr10: true, refused: false, left: false, title_hdr: true, white: 203.0 };
        let plus = "HDR10+ NEEDS PER-SCENE METADATA THE GAME DOES NOT MAKE";
        assert_eq!(about_of(&on), ["NOW: HDR10, PEAK 400 NITS, WHITE 203 NITS", "THE GAME RENDERS HDR ITSELF. WHITE IS FOR SDR PARTS", plus]);
        assert_eq!(notice_of(&on), ["HDR10 ON: PEAK 400 NITS, WHITE 203", "THE GAME RENDERS HDR ITSELF"]);
        // the title kept SDR (VICTORY_HDR_TITLE=0), its picture at paper white
        let placed = Status { title_hdr: false, white: 160.0, ..on };
        assert_eq!(about_of(&placed)[..2], ["NOW: HDR10, PEAK 400 NITS, WHITE 160 NITS", "THE GAME RENDERS SDR, PLACED AT WHITE"]);
        assert_eq!(notice_of(&placed)[1], "THE GAME RENDERS SDR, PLACED AT THAT WHITE");
        // Windows HDR off: the title was told SDR, nothing to convert
        let sdr_display = Status { display: None, hdr10: false, title_hdr: false, ..on };
        assert_eq!(about_of(&sdr_display)[0], "NOW: SDR. THIS DISPLAY IS NOT IN HDR (WINDOWS HDR OFF?)");
        assert_eq!(notice_of(&sdr_display), ["HDR ASKED, BUT THIS DISPLAY IS NOT IN HDR: SDR", "TURN WINDOWS HDR ON FOR IT, THEN START AGAIN"]);
        // a refusal after the title was told HDR: its picture is converted down
        let refused = Status { hdr10: false, refused: true, ..on };
        assert_eq!(about_of(&refused)[..2], ["NOW: SDR. THE SWAP CHAIN REFUSED HDR10", "THE GAME RENDERS HDR, CONVERTED DOWN: WHITE IS SDR WHITE"]);
        assert_eq!(notice_of(&refused), ["HDR ASKED, BUT THE SWAP CHAIN REFUSED HDR10: SDR", "THE GAME RENDERS HDR, CONVERTED DOWN TO SDR"]);
        // the window's display no longer in HDR (Windows HDR off, or a move): followed down to SDR
        let left = Status { hdr10: false, left: true, ..on };
        assert_eq!(about_of(&left)[..2], ["NOW: SDR. THE WINDOW IS ON A DISPLAY NOT IN HDR", "THE GAME RENDERS HDR, CONVERTED DOWN: WHITE IS SDR WHITE"]);
        assert_eq!(notice_of(&left), ["HDR ASKED, BUT THE WINDOW IS ON AN SDR DISPLAY: SDR", "THE GAME RENDERS HDR, CONVERTED DOWN TO SDR"]);
        // a refusal is latched for the run, so it is the reason even when the display left too
        assert_eq!(about_of(&Status { refused: true, ..left })[0], "NOW: SDR. THE SWAP CHAIN REFUSED HDR10");
        // the test switch's way down
        let kept = Status { hdr10: false, ..on };
        assert_eq!(about_of(&kept)[0], "NOW: SDR, KEPT SO BY VICTORY_HDR_OUTPUT=SDR");
        assert_eq!(notice_of(&kept)[0], "HDR10 KEPT OFF BY VICTORY_HDR_OUTPUT=SDR: SDR");
        // not asked: the menu says what on does, the notice says nothing
        let off = Status { asked: false, display: None, hdr10: false, refused: false, left: false, title_hdr: false, white: 203.0 };
        assert_eq!(about_of(&off), ["NOW: OFF", "ON: HDR10 FROM THE NEXT START, WITH WINDOWS HDR ON", plus]);
        assert!(notice_of(&off).is_empty());
        // a panel's nonsense peak never makes a line longer than PQ's own end
        let wild = Status { display: Some(Display { max_nits: f32::MAX, ..shown }), white: f32::NAN, ..on };
        assert_eq!(about_of(&wild)[0], "NOW: HDR10, PEAK 10000 NITS, WHITE 0 NITS");
    }

    /// The output the window is on: its monitor's, else the one holding
    /// (0,0), else the first.
    #[cfg(windows)]
    #[test]
    fn the_window_output_is_picked() {
        // a 32:9 primary at (0,0), a 16:9 one to its left, a 21:9 one above
        let outputs = [
            (0x20, [-2560, 0, 0, 1440]),
            (0x10, [0, 0, 5120, 1440]),
            (0x30, [0, -1440, 3440, 0]),
        ];
        // the window's monitor decides
        assert_eq!(pick_output(Some(0x10), &outputs), Some(1));
        assert_eq!(pick_output(Some(0x20), &outputs), Some(0));
        assert_eq!(pick_output(Some(0x30), &outputs), Some(2));
        // no monitor, an unknown one or a null handle: the one holding (0,0)
        assert_eq!(pick_output(None, &outputs), Some(1));
        assert_eq!(pick_output(Some(0x99), &outputs), Some(1));
        assert_eq!(pick_output(Some(0), &outputs), Some(1));
        // a null handle never matches an output that reports none
        assert_eq!(pick_output(Some(0), &[(0, [100, 100, 200, 200]), (0x10, [0, 0, 10, 10])]), Some(1));
        // (0,0) on a right or bottom edge is outside, as RECT is
        assert_eq!(pick_output(None, &[(1, [-100, 0, 0, 100]), (2, [0, 0, 100, 100])]), Some(1));
        assert_eq!(pick_output(None, &[(1, [0, -100, 100, 0]), (2, [0, 0, 100, 100])]), Some(1));
        // nothing holds (0,0): the first; no outputs at all: none
        assert_eq!(pick_output(None, &[(1, [10, 10, 20, 20]), (2, [30, 30, 40, 40])]), Some(0));
        assert_eq!(pick_output(Some(5), &[]), None);
        assert_eq!(pick_output(None, &[]), None);
    }

    #[cfg(windows)]
    #[test]
    fn the_hdr_scene_goes_under_an_sdr_interface_presented_first() {
        use Space::*;
        // an SDR interface first and an HDR scene second: swapped
        // (four cases; seven with the three below)
        for base in [Gamma22, LinearPaper] {
            for over in [Pq2020, Linear709] {
                assert!(scene_second(base, over), "{base:?} under {over:?}");
            }
        }
        // the scene first (so the swap cannot repeat), two SDR planes, two HDR planes:
        // left as they are
        assert!(!scene_second(Pq2020, Gamma22));
        assert!(!scene_second(Gamma22, Gamma22));
        assert!(!scene_second(Pq2020, Pq2020));
    }

    #[cfg(windows)]
    #[test]
    fn spaces() {
        use windows::Win32::Graphics::Dxgi::Common::*;
        // a stated word decides, whatever the format and whatever the title was told
        for told in [false, true] {
            assert_eq!(plane_space(12, DXGI_FORMAT_R8G8B8A8_UNORM, told), Space::Pq2020);
            assert_eq!(plane_space(12, DXGI_FORMAT_R10G10B10A2_UNORM, told), Space::Pq2020);
            // studio range PQ is read as full range
            assert_eq!(plane_space(14, DXGI_FORMAT_R10G10B10A2_UNORM, told), Space::Pq2020);
            assert_eq!(plane_space(1, DXGI_FORMAT_R8G8B8A8_UNORM, told), Space::Linear709);
            assert_eq!(plane_space(2, DXGI_FORMAT_R8G8B8A8_UNORM, told), Space::Gamma22);
            // an HDR format the title calls SDR stays SDR (said once when it was told HDR)
            assert_eq!(plane_space(0, DXGI_FORMAT_R16G16B16A16_FLOAT, told), Space::Gamma22);
            assert_eq!(plane_space(0, DXGI_FORMAT_R10G10B10A2_UNORM, told), Space::Gamma22);
            assert_eq!(plane_space(2, DXGI_FORMAT_R10G10B10A2_UNORM, told), Space::Gamma22);
            // an _SRGB view is linear before any word is looked at
            assert_eq!(plane_space(0, DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, told), Space::LinearPaper);
            assert_eq!(plane_space(12, DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, told), Space::LinearPaper);
            assert_eq!(plane_space(UNKNOWN_SPACE, DXGI_FORMAT_B8G8R8A8_UNORM_SRGB, told), Space::LinearPaper);
            // an unknown word goes by the format: float is scRGB, 8-bit and integer 16-bit are SDR
            assert_eq!(plane_space(UNKNOWN_SPACE, DXGI_FORMAT_R16G16B16A16_FLOAT, told), Space::Linear709);
            assert_eq!(plane_space(UNKNOWN_SPACE, DXGI_FORMAT_R16G16B16A16_TYPELESS, told), Space::Linear709);
            assert_eq!(plane_space(UNKNOWN_SPACE, DXGI_FORMAT_R11G11B10_FLOAT, told), Space::Linear709);
            assert_eq!(plane_space(UNKNOWN_SPACE, DXGI_FORMAT_R8G8B8A8_UNORM, told), Space::Gamma22);
            assert_eq!(plane_space(UNKNOWN_SPACE, DXGI_FORMAT_R16G16B16A16_UNORM, told), Space::Gamma22);
            assert_eq!(plane_space(UNKNOWN_SPACE, DXGI_FORMAT_R16G16B16A16_SNORM, told), Space::Gamma22);
            // a number that is no colour space at all is as unknown as the marker
            assert_eq!(plane_space(77, DXGI_FORMAT_R16G16B16A16_FLOAT, told), Space::Linear709);
            assert_eq!(plane_space(77, DXGI_FORMAT_R8G8B8A8_UNORM, told), Space::Gamma22);
        }
        // only a 10-bit plane without a word depends on what the title was told
        for f in 23..=25 {
            assert_eq!(plane_space(UNKNOWN_SPACE, DXGI_FORMAT(f), true), Space::Pq2020);
            assert_eq!(plane_space(UNKNOWN_SPACE, DXGI_FORMAT(f), false), Space::Gamma22);
            assert_eq!(plane_space(77, DXGI_FORMAT(f), true), Space::Pq2020);
            assert_eq!(plane_space(77, DXGI_FORMAT(f), false), Space::Gamma22);
        }
        for f in 0..40 {
            let want = matches!(f, 23..=25);
            assert_eq!(passthrough(Space::Pq2020, DXGI_FORMAT(f)), want);
            assert!(!passthrough(Space::Gamma22, DXGI_FORMAT(f)));
        }
    }
}
