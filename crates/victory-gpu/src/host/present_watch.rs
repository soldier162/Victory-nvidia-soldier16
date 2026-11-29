//! The present watch: what makes a start with a white window explain itself in the log.
//!
//! A white window after the title started has several possible causes that look alike from
//! outside: the swap chain was made for a window that is not the title's (a console's), the
//! presents are refused or only answer a status, a window covers ours, or the picture really is
//! white. Each leaves different facts behind, and this module writes them:
//!
//! - a picture check on the card: 36 pixels of the back buffer, and the counter's row, read back
//!   after the title's frame and our own copies went in;
//! - the windows of this process at the start and every change of the one the chain is made for;
//! - the answer of every present by code, and DXGI's own counts;
//! - one `verdict` line that names the cause (see [`verdict`]).
//!
//! Switch `VICTORY_PRESENT_WATCH`: unset, it runs for the first minute after a swap chain is made
//! and for ten seconds after any change it sees; `=1` the whole run; `=0` nothing of it runs and
//! nothing is written. This default-on start window is the one exception to "new behaviour is off
//! by default": a white start is seen once in a run and has to be explained by that run's log,
//! and the cost of the window is a few queries a second for a minute.
//!
//! Where the bytes are: the back buffer is on the card, after the frame and our panel, notice and
//! menu were copied into it. The hop added is card to a readback buffer in PC memory, 68 pixels
//! (272 bytes, 544 for half floats) on a checked frame and none on any other. The reader is us,
//! once, for a log line.
//!
//! Thread: everything here runs on the thread that presents, inside the presenter's lock, as the
//! frame meter does. Nothing here may call a `Host` method that takes that lock again
//! (`present_counts`, `present_window_focused`, `foreground_owner`, `focus_present_window`,
//! `drop_presenter`). Only queries that send no message to a window's thread are made on windows
//! (the title's thread may not pump messages); no window text is read, and the class of a window
//! the title made is never printed (it can hold the title's name).

use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::{ClientToScreen, EnumDisplayMonitors, HDC, HMONITOR};
use windows::Win32::UI::WindowsAndMessaging::*;

use super::{FINISHED, Host, HostList, Picked, TITLE_HOOK, thread_id, transition};

/// How much of the switch is on ([`mode`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Mode {
    /// `VICTORY_PRESENT_WATCH=0`: nothing runs, nothing is written.
    Off,
    /// Unset: the first [`START_WINDOW`] after a chain is made, and [`CHANGE_WINDOW`] after any change seen.
    Start,
    /// `=1`: the whole run.
    Always,
}

/// Read once. `toggled!` is on unless the variable is `0`, `asked_for!` only with `1`; the first
/// is the start window's default (see the module comment), the second the whole run.
fn mode() -> Mode {
    if !crate::toggled!("VICTORY_PRESENT_WATCH") {
        Mode::Off
    } else if crate::asked_for!("VICTORY_PRESENT_WATCH") {
        Mode::Always
    } else {
        Mode::Start
    }
}

/// Whether `VICTORY_PRESENT_REBIND=1` still has a chain to make again this run: the watch keeps
/// looking at the windows for it (silently) after its start window is over.
fn rebind_open() -> bool {
    crate::asked_for!("VICTORY_PRESENT_REBIND")
        && super::REBINDS.load(std::sync::atomic::Ordering::Relaxed) < 2
}

/// How long the watch runs after a chain is made when the switch is unset.
const START_WINDOW: Duration = Duration::from_secs(60);
/// How long it runs, and checks every second, after a change it saw.
const CHANGE_WINDOW: Duration = Duration::from_secs(10);
/// The presents of a chain whose picture is checked, besides the timed ones.
const EARLY_CHECKS: [u64; 8] = [1, 2, 3, 4, 8, 16, 32, 64];
/// Most lines about present answers in a run; after that only the counts.
const MOST_ANSWER_LINES: u32 = 32;
/// Most lines of window changes in a run (a flood is a fault of its own, said once).
const MOST_WINDOW_LINES: u32 = 200;
/// The windows listed at the start.
const MOST_LISTED: usize = 40;

/// Pixels of the grid the picture is read from: 6 by 6, at the centres of its cells.
const GRID: u32 = 6;
/// Bytes between the readback buffer's slots (the placement alignment of a copy's destination).
const SLOT: usize = 512;
/// Slots of the buffer: the grid's 36 pixels and the counter's row.
const SLOTS: usize = (GRID * GRID) as usize + 1;
/// Pixels of the counter's row, from the box's left edge, halfway down it.
const ROW: u32 = 32;

/// What a checked frame looks like.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Kind {
    /// All 36 pixels within the tolerance of each other and at white, or at paper white on an HDR10 chain.
    White,
    /// All within the tolerance of each other and at or under 2 % of the range.
    Black,
    /// All within the tolerance of each other, neither.
    Colour,
    /// Anything else.
    Picture,
}

impl Kind {
    fn text(self) -> &'static str {
        match self {
            Kind::White => "uniform white",
            Kind::Black => "uniform black",
            Kind::Colour => "uniform colour",
            Kind::Picture => "a picture",
        }
    }
}

/// Whether the frame-rate counter is in the frame the card has.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Counter {
    /// Dark pixels (the box's rim and background) and at least one that is not (its text).
    Seen,
    /// The menu drew it and its row is not in the frame.
    NotInFrame,
    /// The menu did not draw it (the first second, F3's panel, `VICTORY_FPS_LINE=0`, the menu open).
    NotDrawn,
}

impl Counter {
    fn text(self) -> &'static str {
        match self {
            Counter::Seen => "seen",
            Counter::NotInFrame => "drawn but not in the frame",
            Counter::NotDrawn => "not drawn",
        }
    }
}

/// What 36 pixels and a row say of a frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Picture {
    pub kind: Kind,
    /// Each channel's lowest and highest value of the 36 pixels, and the mean.
    pub low: [u32; 3],
    pub high: [u32; 3],
    pub mean: [u32; 3],
    /// What the channels' full scale is: 255, 1023, or 1000 for half floats (value times 1000).
    pub range: u32,
    pub counter: Counter,
}

/// The value of one channel's full scale, and the format's bytes for a pixel; `None` for a format
/// the swap chain is never made as.
fn format_scale(format: i32) -> Option<(u32, usize)> {
    match format {
        28 | 87 => Some((255, 4)),
        24 => Some((1023, 4)),
        10 => Some((1000, 8)),
        _ => None,
    }
}

/// How far channels of one pixel colour may differ and still be the same: 2 of 255, 8 of 1023, 8 of 1000.
fn tolerance(range: u32) -> u32 {
    if range == 255 { 2 } else { 8 }
}

/// A half float as a thousandth of 1.0, capped at 65535 (negative values and not-a-number are 0
/// and infinity is the cap).
fn half_milli(bits: u16) -> u32 {
    if bits >> 15 != 0 {
        return 0;
    }
    let exponent = i32::from((bits >> 10) & 0x1f);
    let fraction = f32::from(bits & 0x3ff) / 1024.0;
    let value = match exponent {
        0 => fraction * 2f32.powi(-14),
        31 if fraction == 0.0 => return 65535,
        31 => return 0,
        e => (1.0 + fraction) * 2f32.powi(e - 15),
    };
    (value * 1000.0).round().clamp(0.0, 65535.0) as u32
}

/// The red, green and blue of the pixel at `at` in `bytes`, as `format` lays them out.
fn pixel(bytes: &[u8], at: usize, format: i32) -> Option<[u32; 3]> {
    let (_, size) = format_scale(format)?;
    let p = bytes.get(at..at + size)?;
    Some(match format {
        28 => [p[0].into(), p[1].into(), p[2].into()],
        // blue first
        87 => [p[2].into(), p[1].into(), p[0].into()],
        24 => {
            let word = u32::from_le_bytes([p[0], p[1], p[2], p[3]]);
            [word & 0x3ff, (word >> 10) & 0x3ff, (word >> 20) & 0x3ff]
        }
        _ => {
            let half = |i: usize| half_milli(u16::from_le_bytes([p[i], p[i + 1]]));
            [half(0), half(2), half(4)]
        }
    })
}

/// What `bytes` (the readback buffer: [`SLOTS`] slots of [`SLOT`] bytes, the grid's 36 pixels in
/// the first 36 and the counter's row of [`ROW`] pixels in the last) say of the frame.
/// `hdr10_paper` is paper white's code on an HDR10 chain, which is "white" there (a full code on a
/// PQ chain would be 10,000 nits and nothing draws it). `counter_drawn`: the menu drew the
/// counter's box and its row was copied. `None` for a short buffer or a format the chain is not made as.
pub(super) fn picture(
    bytes: &[u8],
    format: DXGI_FORMAT,
    hdr10_paper: Option<[u16; 3]>,
    counter_drawn: bool,
) -> Option<Picture> {
    let (range, size) = format_scale(format.0)?;
    if bytes.len() < SLOT * SLOTS {
        return None;
    }
    let mut low = [u32::MAX; 3];
    let mut high = [0u32; 3];
    let mut sum = [0u64; 3];
    for i in 0..(GRID * GRID) as usize {
        let p = pixel(bytes, i * SLOT, format.0)?;
        for c in 0..3 {
            low[c] = low[c].min(p[c]);
            high[c] = high[c].max(p[c]);
            sum[c] += u64::from(p[c]);
        }
    }
    let n = u64::from(GRID * GRID);
    let mean = [
        (sum[0] / n) as u32,
        (sum[1] / n) as u32,
        (sum[2] / n) as u32,
    ];
    let tol = tolerance(range);
    let uniform = (0..3).all(|c| high[c] - low[c] <= tol);
    // (at least 98 % of the range, in whole numbers)
    let white_at = |v: u32| u64::from(v) * 100 >= u64::from(range) * 98;
    let dark_at = |v: u32| u64::from(v) * 100 <= u64::from(range) * 2;
    let paper = hdr10_paper.filter(|_| format.0 == 24).is_some_and(|code| {
        (0..3).all(|c| {
            low[c].abs_diff(code[c].into()) <= tol && high[c].abs_diff(code[c].into()) <= tol
        })
    });
    let kind = if uniform && ((0..3).all(|c| white_at(low[c])) || paper) {
        Kind::White
    } else if uniform && (0..3).all(|c| dark_at(high[c])) {
        Kind::Black
    } else if uniform {
        Kind::Colour
    } else {
        Kind::Picture
    };
    let counter = if !counter_drawn {
        Counter::NotDrawn
    } else {
        let row = SLOT * (SLOTS - 1);
        let mut dark = 0;
        let mut lit = 0;
        for i in 0..ROW as usize {
            let Some(p) = pixel(bytes, row + i * size, format.0) else {
                break;
            };
            if p.iter().all(|&v| dark_at(v)) {
                dark += 1;
            } else {
                lit += 1;
            }
        }
        if dark >= 8 && lit >= 1 {
            Counter::Seen
        } else {
            Counter::NotInFrame
        }
    };
    Some(Picture {
        kind,
        low,
        high,
        mean,
        range,
        counter,
    })
}

/// What a window of this process is, by its class.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum WinClass {
    /// One the title made (carries [`TITLE_HOOK`]): its class is never printed.
    Titles,
    /// A pseudoconsole's window, 0x0 and shown, that reports the process that was the console's first.
    PseudoConsole,
    /// The old console host's window.
    Console,
    /// The black window lifecycle puts behind a fitted full-screen one.
    Backdrop,
    /// The window `make_window` makes when the title has made none.
    Ours,
    Other(String),
}

impl WinClass {
    fn of(name: &str, hooked: bool) -> WinClass {
        if hooked {
            return WinClass::Titles;
        }
        match name {
            "PseudoConsoleWindow" => WinClass::PseudoConsole,
            "ConsoleWindowClass" => WinClass::Console,
            "VictoryBackdrop" => WinClass::Backdrop,
            "VIctory" => WinClass::Ours,
            other => WinClass::Other(other.to_owned()),
        }
    }

    fn text(&self) -> String {
        match self {
            WinClass::Titles => "(the title's)".to_owned(),
            WinClass::PseudoConsole => "PseudoConsoleWindow".to_owned(),
            WinClass::Console => "ConsoleWindowClass".to_owned(),
            WinClass::Backdrop => "VictoryBackdrop".to_owned(),
            WinClass::Ours => "VIctory".to_owned(),
            WinClass::Other(name) => name.clone(),
        }
    }

    fn is_console(&self) -> bool {
        matches!(self, WinClass::PseudoConsole | WinClass::Console)
    }
}

/// What the `window` line prints of one top-level window of the process.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct WindowFacts {
    pub hwnd: usize,
    /// Its place among every top-level window of the desktop, topmost 0 (not compared by [`changes`]).
    pub z: usize,
    pub class: WinClass,
    pub hooked: bool,
    pub visible: bool,
    pub iconic: bool,
    pub cloaked: bool,
    pub style: u32,
    pub ex: u32,
    /// The window's rectangle on the screen: left, top, right, bottom.
    pub rect: [i32; 4],
    /// The client area's size, and where it starts on the screen.
    pub client: (i32, i32),
    pub client_at: (i32, i32),
    pub owner: usize,
    pub parent: usize,
    pub tid: u32,
    /// Its children that are shown, and all of them.
    pub children_shown: u32,
    pub children_all: u32,
    /// A shown child that covers 90 % of its client area, and its class.
    pub covering_child: Option<(usize, WinClass)>,
    pub foreground: bool,
    /// The nearest shown window of ours above it in z-order (0: none).
    pub above: usize,
}

impl WindowFacts {
    fn client_rect(&self) -> [i32; 4] {
        [
            self.client_at.0,
            self.client_at.1,
            self.client_at.0 + self.client.0,
            self.client_at.1 + self.client.1,
        ]
    }
}

/// The area of `a` and `b`'s overlap.
fn overlap(a: [i32; 4], b: [i32; 4]) -> i64 {
    let w = (a[2].min(b[2]) - a[0].max(b[0])).max(0);
    let h = (a[3].min(b[3]) - a[1].max(b[1])).max(0);
    i64::from(w) * i64::from(h)
}

/// Whether `over` covers 90 % of `area`.
fn covers(over: [i32; 4], area: [i32; 4]) -> bool {
    let whole = i64::from((area[2] - area[0]).max(0)) * i64::from((area[3] - area[1]).max(0));
    whole > 0 && overlap(over, area) * 10 >= whole * 9
}

/// What the windows say about the one the swap chain was made for.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum WindowVerdict {
    /// The chain's window is not one the title made while one it made exists (the window pick:
    /// a console's window got the chain, and the title's shows its own background).
    /// `titles_ready`: that window is shown and has a client area, so the chain can be made again for it.
    NotTitles {
        class: String,
        client: (i32, i32),
        titles: usize,
        titles_ready: bool,
    },
    /// The window is gone, hidden, minimised, cloaked, or has no client area.
    State(&'static str),
    /// Its client area lies outside every screen (expected with `VICTORY_WINDOW_OFFSCREEN=1`).
    OffScreen,
    /// A shown child of it, or a shown window of ours above it, covers 90 % of its client area.
    Covered {
        hwnd: usize,
        class: String,
        how: &'static str,
    },
    /// Nothing wrong with the window. `titles`: it is the title's.
    Fine { titles: bool },
}

/// [`WindowVerdict`] of the window `chain` among `ours` (every top-level window of the process,
/// topmost first) on a desktop of `screens` (left, top, right, bottom each). Pure, for testing.
pub(super) fn window_verdict(
    chain: usize,
    ours: &[WindowFacts],
    screens: &[[i32; 4]],
) -> WindowVerdict {
    // The title's window: a marked one that is shown and has a client area, else the first marked
    // one (a hidden helper window above the shown main one must not hide it).
    let ready = ours
        .iter()
        .find(|w| w.hooked && w.visible && !w.iconic && w.client.0 > 0 && w.client.1 > 0);
    let title = ready.or_else(|| ours.iter().find(|w| w.hooked));
    let Some(index) = ours.iter().position(|w| w.hwnd == chain) else {
        // A destroyed window carries no mark: while a shown marked window exists, the chain is on
        // a window that is not the title's, and can be made again for that one.
        return match ready {
            Some(titles) => WindowVerdict::NotTitles {
                class: "(gone)".to_owned(),
                client: (0, 0),
                titles: titles.hwnd,
                titles_ready: true,
            },
            None => WindowVerdict::State("gone"),
        };
    };
    let window = &ours[index];
    if !window.hooked
        && let Some(titles) = title
    {
        return WindowVerdict::NotTitles {
            class: window.class.text(),
            client: window.client,
            titles: titles.hwnd,
            titles_ready: ready.is_some(),
        };
    }
    if !window.visible {
        return WindowVerdict::State("hidden");
    }
    if window.iconic {
        return WindowVerdict::State("minimised");
    }
    if window.cloaked {
        return WindowVerdict::State("cloaked");
    }
    if window.client.0 <= 0 || window.client.1 <= 0 {
        return WindowVerdict::State("empty (its client area has no size)");
    }
    let area = window.client_rect();
    if !screens.is_empty() && !screens.iter().any(|&s| overlap(s, area) > 0) {
        return WindowVerdict::OffScreen;
    }
    if let Some((hwnd, class)) = &window.covering_child {
        return WindowVerdict::Covered {
            hwnd: *hwnd,
            class: class.text(),
            how: "child",
        };
    }
    if let Some(over) = ours[..index]
        .iter()
        .find(|w| w.visible && !w.iconic && covers(w.rect, area))
    {
        return WindowVerdict::Covered {
            hwnd: over.hwnd,
            class: over.class.text(),
            how: "above",
        };
    }
    WindowVerdict::Fine {
        titles: window.hooked,
    }
}

/// What differs between two looks at the same window, one entry for each field, `field old -> new`.
pub(super) fn changes(before: &WindowFacts, now: &WindowFacts) -> Vec<String> {
    let mut out = Vec::new();
    let mut note = |field: &str, old: String, new: String, same: bool| {
        if !same {
            out.push(format!("{field} {old} -> {new}"));
        }
    };
    note(
        "visible",
        before.visible.to_string(),
        now.visible.to_string(),
        before.visible == now.visible,
    );
    note(
        "iconic",
        before.iconic.to_string(),
        now.iconic.to_string(),
        before.iconic == now.iconic,
    );
    note(
        "cloaked",
        before.cloaked.to_string(),
        now.cloaked.to_string(),
        before.cloaked == now.cloaked,
    );
    note(
        "style",
        format!("{:#010x}", before.style),
        format!("{:#010x}", now.style),
        before.style == now.style,
    );
    note(
        "ex",
        format!("{:#010x}", before.ex),
        format!("{:#010x}", now.ex),
        before.ex == now.ex,
    );
    let rect = |r: [i32; 4]| format!("({},{},{},{})", r[0], r[1], r[2], r[3]);
    note(
        "rect",
        rect(before.rect),
        rect(now.rect),
        before.rect == now.rect,
    );
    let client = |w: &WindowFacts| {
        format!(
            "{}x{} at ({},{})",
            w.client.0, w.client.1, w.client_at.0, w.client_at.1
        )
    };
    note(
        "client",
        client(before),
        client(now),
        (before.client, before.client_at) == (now.client, now.client_at),
    );
    note(
        "owner",
        format!("{:#x}", before.owner),
        format!("{:#x}", now.owner),
        before.owner == now.owner,
    );
    note(
        "parent",
        format!("{:#x}", before.parent),
        format!("{:#x}", now.parent),
        before.parent == now.parent,
    );
    note(
        "hooked",
        before.hooked.to_string(),
        now.hooked.to_string(),
        before.hooked == now.hooked,
    );
    note(
        "foreground",
        before.foreground.to_string(),
        now.foreground.to_string(),
        before.foreground == now.foreground,
    );
    note(
        "above",
        format!("{:#x}", before.above),
        format!("{:#x}", now.above),
        before.above == now.above,
    );
    out
}

/// A look at every top-level window of this process (shown or not), topmost first, and the
/// foreground window. Queries only: none sends a message to a window's thread.
fn look() -> Vec<WindowFacts> {
    struct Scan {
        process: u32,
        found: Vec<(HWND, usize)>,
        seen: usize,
    }
    extern "system" fn visit(hwnd: HWND, scan: LPARAM) -> windows::core::BOOL {
        // SAFETY: `scan` is the `Scan` of the call below, which outlives the enumeration.
        let scan = unsafe { &mut *(scan.0 as *mut Scan) };
        let mut process = 0;
        // SAFETY: a window handle from the enumeration.
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut process)) };
        if process == scan.process {
            scan.found.push((hwnd, scan.seen));
        }
        scan.seen += 1;
        true.into()
    }
    let mut scan = Scan {
        // SAFETY: a plain query.
        process: unsafe { windows::Win32::System::Threading::GetCurrentProcessId() },
        found: Vec::new(),
        seen: 0,
    };
    // SAFETY: the callback only adds to `scan`, which outlives the call.
    let _ = unsafe { EnumWindows(Some(visit), LPARAM(&raw mut scan as isize)) };
    // SAFETY: a plain query.
    let foreground = unsafe { GetForegroundWindow() };
    let mut facts: Vec<WindowFacts> = scan
        .found
        .iter()
        .map(|&(hwnd, z)| facts_of(hwnd, z, foreground))
        .collect();
    // the nearest shown window of ours above each
    let mut above = 0;
    for w in &mut facts {
        w.above = above;
        if w.visible {
            above = w.hwnd;
        }
    }
    facts
}

/// The class name of `hwnd`.
fn class_of(hwnd: HWND) -> String {
    let mut name = [0u16; 128];
    // SAFETY: a plain query into a buffer of ours.
    let length = unsafe { GetClassNameW(hwnd, &mut name) }.max(0) as usize;
    String::from_utf16_lossy(&name[..length.min(name.len())])
}

/// One window's facts (see [`look`]).
fn facts_of(hwnd: HWND, z: usize, foreground: HWND) -> WindowFacts {
    // SAFETY: plain queries on a window handle; each answers for a window that is gone.
    unsafe {
        let hooked = !GetPropW(hwnd, TITLE_HOOK).0.is_null();
        let mut rect = RECT::default();
        let _ = GetWindowRect(hwnd, &mut rect);
        let mut area = RECT::default();
        let _ = GetClientRect(hwnd, &mut area);
        let mut origin = POINT::default();
        let _ = ClientToScreen(hwnd, &mut origin);
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&raw mut cloaked).cast(),
            size_of::<u32>() as u32,
        );
        let client = (area.right - area.left, area.bottom - area.top);
        let client_rect = [origin.x, origin.y, origin.x + client.0, origin.y + client.1];
        // The children: how many are shown, and whether one covers the client area.
        struct Kids {
            area: [i32; 4],
            shown: u32,
            all: u32,
            covering: Option<(usize, WinClass)>,
        }
        extern "system" fn child(hwnd: HWND, kids: LPARAM) -> windows::core::BOOL {
            // SAFETY: `kids` is the `Kids` of the call below, which outlives the enumeration.
            let kids = unsafe { &mut *(kids.0 as *mut Kids) };
            kids.all += 1;
            // SAFETY: plain queries on a window handle from the enumeration.
            unsafe {
                if IsWindowVisible(hwnd).as_bool() {
                    kids.shown += 1;
                    let mut r = RECT::default();
                    if kids.covering.is_none()
                        && GetWindowRect(hwnd, &mut r).is_ok()
                        && covers([r.left, r.top, r.right, r.bottom], kids.area)
                    {
                        let marked = !GetPropW(hwnd, TITLE_HOOK).0.is_null();
                        kids.covering =
                            Some((hwnd.0 as usize, WinClass::of(&class_of(hwnd), marked)));
                    }
                }
            }
            true.into()
        }
        let mut kids = Kids {
            area: client_rect,
            shown: 0,
            all: 0,
            covering: None,
        };
        let _ = EnumChildWindows(Some(hwnd), Some(child), LPARAM(&raw mut kids as isize));
        WindowFacts {
            hwnd: hwnd.0 as usize,
            z,
            class: WinClass::of(&class_of(hwnd), hooked),
            hooked,
            visible: IsWindowVisible(hwnd).as_bool(),
            iconic: IsIconic(hwnd).as_bool(),
            cloaked: cloaked != 0,
            style: GetWindowLongW(hwnd, GWL_STYLE) as u32,
            ex: GetWindowLongW(hwnd, GWL_EXSTYLE) as u32,
            rect: [rect.left, rect.top, rect.right, rect.bottom],
            client,
            client_at: (origin.x, origin.y),
            owner: GetWindow(hwnd, GW_OWNER).map_or(0, |w| w.0 as usize),
            parent: GetAncestor(hwnd, GA_PARENT).0 as usize,
            tid: GetWindowThreadProcessId(hwnd, None),
            children_shown: kids.shown,
            children_all: kids.all,
            covering_child: kids.covering,
            foreground: hwnd == foreground,
            above: 0,
        }
    }
}

/// The rectangles of the desktop's monitors.
fn screens() -> Vec<[i32; 4]> {
    extern "system" fn visit(
        _: HMONITOR,
        _: HDC,
        rect: *mut RECT,
        found: LPARAM,
    ) -> windows::core::BOOL {
        // SAFETY: `found` is the vector of the call below; `rect` is the monitor's, given by the system.
        unsafe {
            if let Some(r) = rect.as_ref() {
                (*(found.0 as *mut Vec<[i32; 4]>)).push([r.left, r.top, r.right, r.bottom]);
            }
        }
        true.into()
    }
    let mut found: Vec<[i32; 4]> = Vec::new();
    // SAFETY: the callback only adds to `found`, which outlives the call.
    let _ =
        unsafe { EnumDisplayMonitors(None, None, Some(visit), LPARAM(&raw mut found as isize)) };
    found
}

/// A window's line.
fn window_line(i: usize, n: usize, w: &WindowFacts, chain: usize, suffix: &str) -> String {
    let mut mark = String::new();
    if w.hwnd == chain {
        mark.push_str(" <- the swap chain's");
    }
    if w.hooked {
        mark.push_str(if mark.is_empty() {
            " <- the title's"
        } else {
            " and the title's"
        });
    }
    format!(
        "present watch: window {i}/{n} z={z} hwnd={hwnd:#x} class={class} hooked={hooked} visible={visible} iconic={iconic} cloaked={cloaked} \
         style={style:#010x} ex={ex:#010x} rect=({l},{t},{r},{b}) client={cw}x{ch} at ({cx},{cy}) owner={owner:#x} parent={parent:#x} \
         tid={tid} children={shown}/{all}{mark}{suffix}",
        z = w.z,
        hwnd = w.hwnd,
        class = w.class.text(),
        hooked = w.hooked,
        visible = w.visible,
        iconic = w.iconic,
        cloaked = w.cloaked,
        style = w.style,
        ex = w.ex,
        l = w.rect[0],
        t = w.rect[1],
        r = w.rect[2],
        b = w.rect[3],
        cw = w.client.0,
        ch = w.client.1,
        cx = w.client_at.0,
        cy = w.client_at.1,
        owner = w.owner,
        parent = w.parent,
        tid = w.tid,
        shown = w.children_shown,
        all = w.children_all,
    )
}

/// The name of a present's answer, or "" for one this table does not know.
pub(super) fn result_name(code: i32) -> &'static str {
    match code as u32 {
        0x0000_0000 => "S_OK",
        0x087A_0001 => "DXGI_STATUS_OCCLUDED",
        0x087A_0002 => "DXGI_STATUS_CLIPPED",
        0x087A_0004 => "DXGI_STATUS_NO_REDIRECTION",
        0x087A_0007 => "DXGI_STATUS_MODE_CHANGED",
        0x887A_0001 => "DXGI_ERROR_INVALID_CALL",
        0x887A_0005 => "DXGI_ERROR_DEVICE_REMOVED",
        0x887A_0007 => "DXGI_ERROR_DEVICE_RESET",
        0x887A_000A => "DXGI_ERROR_WAS_STILL_DRAWING",
        0x887A_0022 => "DXGI_ERROR_NOT_CURRENTLY_AVAILABLE",
        _ => "",
    }
}

/// `0x887a0001 (DXGI_ERROR_INVALID_CALL)`, or the hex alone.
fn code_text(code: i32) -> String {
    match result_name(code) {
        "" => format!("{code:#010x}"),
        name => format!("{code:#010x} ({name})"),
    }
}

/// How often each answer came, for eight distinct codes; the rest are "other".
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Tally {
    codes: Vec<(i32, u64)>,
    other: u64,
}

impl Tally {
    pub(super) fn add(&mut self, code: i32) {
        if let Some((_, n)) = self.codes.iter_mut().find(|(c, _)| *c == code) {
            *n += 1;
        } else if self.codes.len() < 8 {
            self.codes.push((code, 1));
        } else {
            self.other += 1;
        }
    }

    fn total(&self) -> u64 {
        self.codes.iter().map(|(_, n)| n).sum::<u64>() + self.other
    }

    fn count(&self, want: impl Fn(i32) -> bool) -> u64 {
        self.codes
            .iter()
            .filter(|(c, _)| want(*c))
            .map(|(_, n)| n)
            .sum()
    }

    /// Every present answered an error.
    fn all_failed(&self) -> Option<i32> {
        let failed = self.count(|c| c < 0);
        (failed > 0 && failed == self.total()).then(|| {
            self.codes
                .iter()
                .filter(|(c, _)| *c < 0)
                .max_by_key(|(_, n)| *n)
                .map_or(0, |(c, _)| *c)
        })
    }

    /// No present answered S_OK and some answered a status.
    fn only_status(&self) -> Option<i32> {
        let status = self.count(|c| c > 0);
        (status > 0 && self.count(|c| c == 0) == 0 && self.count(|c| c < 0) == 0).then(|| {
            self.codes
                .iter()
                .filter(|(c, _)| *c > 0)
                .max_by_key(|(_, n)| *n)
                .map_or(0, |(c, _)| *c)
        })
    }

    fn text(&self) -> String {
        let mut parts: Vec<String> = self
            .codes
            .iter()
            .map(|&(c, n)| format!("{n} presents answered {}", code_text(c)))
            .collect();
        if self.other > 0 {
            parts.push(format!("{} presents answered other codes", self.other));
        }
        if parts.is_empty() {
            "no presents".to_owned()
        } else {
            parts.join(", ")
        }
    }
}

/// DXGI's counts of a swap chain.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Counts {
    /// `GetLastPresentCount`: the presents submitted.
    pub submitted: u32,
    /// `GetFrameStatistics`: present count, present refresh count, sync refresh count; or its error code.
    pub stats: Result<[u32; 3], i32>,
}

/// Whether DXGI counts the presents as shown.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Shown {
    /// Submitted and shown both rose.
    Advancing,
    /// Submitted rose and shown did not.
    Stuck,
    /// Nothing was submitted in between, or a count failed (what DXGI answers for a proxied chain is not known).
    Unknown,
}

/// Compares two looks at the counts.
pub(super) fn shown(before: &Counts, now: &Counts) -> Shown {
    match (before.stats, now.stats) {
        (Ok(a), Ok(b)) if now.submitted != before.submitted => {
            if b[0] != a[0] {
                Shown::Advancing
            } else {
                Shown::Stuck
            }
        }
        _ => Shown::Unknown,
    }
}

/// Whether a picture check is to be recorded for this present: presents 1, 2, 3, 4, 8, 16, 32
/// and 64 of a chain; then every 2 s to a minute; then every 5 s with the whole run asked for;
/// every second for ten seconds after a change. Never while one is in flight.
pub(super) fn due(
    mode: Mode,
    presents: u64,
    since_chain: Duration,
    since_check: Duration,
    since_change: Option<Duration>,
    in_flight: bool,
) -> bool {
    if mode == Mode::Off || in_flight {
        return false;
    }
    if EARLY_CHECKS.contains(&presents) {
        return true;
    }
    if since_change.is_some_and(|d| d < CHANGE_WINDOW) {
        return since_check >= Duration::from_secs(1);
    }
    if since_chain < START_WINDOW {
        return since_check >= Duration::from_secs(2);
    }
    mode == Mode::Always && since_check >= Duration::from_secs(5)
}

/// Whether the watch has nothing more to do this run (the start window is over and no change is
/// recent); with `Always` never.
pub(super) fn finished(
    mode: Mode,
    since_chain: Duration,
    since_change: Option<Duration>,
    in_flight: bool,
) -> bool {
    match mode {
        Mode::Off => true,
        Mode::Always => false,
        Mode::Start => {
            since_chain >= START_WINDOW
                && !in_flight
                && since_change.is_none_or(|d| d >= CHANGE_WINDOW)
        }
    }
}

/// The `verdict` line's text, and whether it is the last row of the table ("nothing wrong seen").
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Verdict {
    pub text: String,
    pub fine: bool,
}

/// What the watch makes of what it has seen; the first row that holds wins.
///
/// | when | text |
/// |---|---|
/// | the chain's window is not the title's and the title made one | the chain is on another window; the title's has none (window pick) |
/// | its window is gone, hidden, minimised, cloaked or empty | the window's state |
/// | it lies outside every screen | off the screen |
/// | a child or a window of ours above it covers it | what covers it |
/// | the last 5 s of presents all failed | the code |
/// | they answered a status and no success | the code |
/// | the picture is white (and what the counter says) | we present white |
/// | the picture is uniform black or one colour | said as such |
/// | a picture, presents succeed, DXGI counts none shown twice in a row | not shown |
/// | otherwise | nothing wrong seen |
///
/// A white run that ends on the last row has its fault past DXGI: the window lines and the title
/// window lines before it are what to read. `changes` is how many changes of the window were seen.
pub(super) fn verdict(
    picture: Option<&Picture>,
    tally: &Tally,
    shown: Shown,
    window: &WindowVerdict,
    changes: u32,
) -> Verdict {
    let say = |text: String| Verdict { text, fine: false };
    match window {
        WindowVerdict::NotTitles {
            class,
            client,
            titles,
            ..
        } => {
            return say(format!(
                "the swap chain is on a window that is not the title's (class={class}, client {}x{}); the title's window {titles:#x} has no swap chain and shows its own background (window pick)",
                client.0, client.1
            ));
        }
        WindowVerdict::State(state) => return say(format!("the swap chain's window is {state}")),
        WindowVerdict::OffScreen => {
            return say("the swap chain's window is off the screen".to_owned());
        }
        WindowVerdict::Covered { hwnd, class, how } => {
            return say(format!(
                "a window covers the swap chain's window: hwnd={hwnd:#x} class={class} ({how})"
            ));
        }
        WindowVerdict::Fine { .. } => {}
    }
    if let Some(code) = tally.all_failed() {
        return say(format!("presents fail: {}", code_text(code)));
    }
    if let Some(code) = tally.only_status() {
        return say(format!("presents answer a status: {}", code_text(code)));
    }
    if let Some(p) = picture {
        match (p.kind, p.counter) {
            (Kind::White, Counter::NotInFrame) => {
                return say("we present a white frame with our counter gone: the frame is written after our copies".to_owned());
            }
            (Kind::White, Counter::Seen) => {
                return say(
                    "the title's own picture is white; our counter is in the frame".to_owned(),
                );
            }
            (Kind::White, Counter::NotDrawn) => {
                return say("we present a white frame (no counter drawn yet)".to_owned());
            }
            (Kind::Black, _) => return say("we present a black frame".to_owned()),
            (Kind::Colour, _) => return say("we present one colour all over the frame".to_owned()),
            (Kind::Picture, _) if shown == Shown::Stuck => {
                return say("we present a picture to the title's window and every present succeeds, but DXGI counts none as shown".to_owned());
            }
            (Kind::Picture, _) => {}
        }
    }
    let titles = matches!(window, WindowVerdict::Fine { titles: true });
    let what = match (picture.is_some(), titles) {
        (true, true) => "a picture goes to the title's shown window",
        (true, false) => "a picture goes to our own window (the title made none)",
        (false, true) => "no picture read yet; the title's shown window has the chain",
        (false, false) => "no picture read yet; our own window has the chain (the title made none)",
    };
    let counted = if shown == Shown::Advancing {
        ", and DXGI counts the presents as shown"
    } else {
        ""
    };
    Verdict {
        text: format!(
            "nothing wrong seen: {what}{counted}; {changes} changes of the window since the chain was made"
        ),
        fine: true,
    }
}

/// A picture check recorded into the present's list and not read yet.
struct Pending {
    frame: u64,
    size: (u32, u32),
    format: DXGI_FORMAT,
    /// The counter's row was copied.
    counter: bool,
    /// The output was HDR10 when the check was recorded (it can change mid-run).
    hdr10: bool,
    /// The submission it flew as, once the list is sent (0: it ran and was waited for).
    flown: Option<u64>,
}

/// What the watch keeps for one swap chain; a field of the presenter.
pub(super) struct Watch {
    mode: Mode,
    made: Instant,
    /// `Streamline proxy`, `FidelityFX`, `plain`.
    kind: &'static str,
    chain: usize,
    /// The chain is made as HDR10 (paper white is "white" then).
    hdr10: bool,
    /// Nothing more to do this run ([`finished`]).
    expired: bool,
    // the picture
    presents: u64,
    last_check: Option<Instant>,
    pending: Option<Pending>,
    readback: Option<ID3D12Resource>,
    readback_failed: bool,
    said_format: bool,
    picture: Option<Picture>,
    // the windows
    windows: Vec<WindowFacts>,
    changes: u32,
    last_change: Option<Instant>,
    window_verdict: WindowVerdict,
    /// Looks in a row at which the chain was on a window not the title's, with the title's shown.
    mistaken_looks: u32,
    window_lines: u32,
    look_us: u128,
    // the answers
    window_tally: Tally,
    last_tally: Option<Tally>,
    last_code: Option<i32>,
    run_of_code: u64,
    answer_lines: u32,
    last_report: Instant,
    counts: Option<Counts>,
    stuck_looks: u32,
    shown_now: Shown,
    // the verdict
    last_verdict: Instant,
    last_verdict_fine: bool,
    said_fidelityfx: bool,
    /// The present's answer changed since the last verdict.
    answer_changed: bool,
}

impl Watch {
    /// Starts the watch for a swap chain just made for `hwnd` and writes what it is and what
    /// windows the process has. `picked` is how the window was chosen (`None`: ours, as the title
    /// had made none); `kind` what the chain is.
    pub(super) fn new(
        chain: &IDXGISwapChain3,
        hwnd: HWND,
        picked: Option<Picked>,
        kind: &'static str,
    ) -> Watch {
        let mode = mode();
        let now = Instant::now();
        let mut watch = Watch::bare(mode, now, hwnd, kind);
        if mode == Mode::Off {
            if crate::asked_for!("VICTORY_PRESENT_REBIND") {
                tracing::info!(
                    "present watch: VICTORY_PRESENT_REBIND=1 does nothing with VICTORY_PRESENT_WATCH=0"
                );
            }
            return watch;
        }
        // SAFETY: plain queries on our live swap chain and on windows.
        unsafe {
            let desc = chain.GetDesc1().unwrap_or_default();
            let answer = chain.GetHwnd().map_or(0, |h| h.0 as usize);
            let foreground = GetForegroundWindow();
            let mut pid = 0;
            GetWindowThreadProcessId(foreground, Some(&mut pid));
            let ours = pid == windows::Win32::System::Threading::GetCurrentProcessId();
            let how = match picked {
                Some(Picked::Titles) => "the title's",
                Some(Picked::TitlesNotShown) => "the title's, not shown yet",
                Some(Picked::FirstSized) => "the first with a client area",
                None => "our own window",
            };
            tracing::info!(
                "present watch: swap chain made tid={tid}: {kind} chain {w}x{h} format={f} buffers={n} swap_effect={e} scaling={s} alpha={a} flags={flags:#x} hdr10={hdr}; \
                 its window hwnd={hwnd:#x} (GetHwnd answers {answer:#x}) picked as \"{how}\"; foreground hwnd={fg:#x} pid={pid} ours={ours}",
                tid = thread_id(),
                w = desc.Width,
                h = desc.Height,
                f = desc.Format.0,
                n = desc.BufferCount,
                e = desc.SwapEffect.0,
                s = desc.Scaling.0,
                a = desc.AlphaMode.0,
                flags = desc.Flags,
                hdr = watch.hdr10,
                hwnd = hwnd.0 as usize,
                fg = foreground.0 as usize,
            );
        }
        watch.windows = look();
        let n = watch.windows.len();
        for (i, w) in watch.windows.iter().take(MOST_LISTED).enumerate() {
            tracing::info!("{}", window_line(i + 1, n, w, watch.chain, ""));
        }
        if n > MOST_LISTED {
            tracing::info!("present watch: {} more windows not listed", n - MOST_LISTED);
        }
        if watch.windows.iter().any(|w| w.class.is_console()) {
            tracing::info!(
                "present watch: this process is the first client of its console: the console's window reports our pid"
            );
        }
        watch.window_verdict = window_verdict(watch.chain, &watch.windows, &screens());
        watch.say_verdict(now);
        watch
    }

    /// A watch with nothing looked at and nothing written (the state [`Watch::new`] starts from).
    fn bare(mode: Mode, now: Instant, hwnd: HWND, kind: &'static str) -> Watch {
        Watch {
            mode,
            made: now,
            kind,
            chain: hwnd.0 as usize,
            hdr10: crate::hdr::output_hdr10(),
            expired: mode == Mode::Off,
            presents: 0,
            last_check: None,
            pending: None,
            readback: None,
            readback_failed: false,
            said_format: false,
            picture: None,
            windows: Vec::new(),
            changes: 0,
            last_change: None,
            window_verdict: WindowVerdict::Fine { titles: false },
            mistaken_looks: 0,
            window_lines: 0,
            look_us: 0,
            window_tally: Tally::default(),
            last_tally: None,
            last_code: None,
            run_of_code: 0,
            answer_lines: 0,
            last_report: now,
            counts: None,
            stuck_looks: 0,
            shown_now: Shown::Unknown,
            last_verdict: now,
            last_verdict_fine: false,
            said_fidelityfx: false,
            answer_changed: false,
        }
    }

    /// Whether the watch still has something to do.
    fn running(&self) -> bool {
        !self.expired
    }

    /// The buffers of the chain were made again: the watch looks closely for ten seconds.
    pub(super) fn resized(&mut self) {
        if self.mode == Mode::Off {
            return;
        }
        self.expired = false;
        self.last_change = Some(Instant::now());
    }

    /// Writes the verdict line.
    fn say_verdict(&mut self, now: Instant) {
        let tally = self.last_tally.as_ref().unwrap_or(&self.window_tally);
        let v = verdict(
            self.picture.as_ref(),
            tally,
            self.shown_state(),
            &self.window_verdict,
            self.changes,
        );
        tracing::info!("present watch: verdict: {}", v.text);
        self.last_verdict = now;
        self.last_verdict_fine = v.fine;
    }

    /// What DXGI's counts say, "stuck" only after two looks in a row.
    fn shown_state(&self) -> Shown {
        match self.shown_now {
            Shown::Stuck if self.stuck_looks < 2 => Shown::Unknown,
            state => state,
        }
    }

    /// Records the grid of a picture check into `list` when one is due, and reads the last one if
    /// it has run. Called before our own panel, notice, advisor and menu are copied, with `back`
    /// in the copy-destination state, which it is left in: the grid sees the title's frame, not
    /// the opaque boxes drawn over it ([`Watch::sample_row`] takes the counter's row after them).
    pub(super) fn sample_grid(
        &mut self,
        host: &Host,
        list: &HostList,
        back: &ID3D12Resource,
        size: (u32, u32),
        format: DXGI_FORMAT,
        frame: u64,
    ) {
        if !self.running() {
            return;
        }
        // A check recorded and never sent (the present returned in between) is let go.
        if self.pending.as_ref().is_some_and(|p| p.flown.is_none()) {
            self.pending = None;
        }
        self.collect();
        self.presents += 1;
        let now = Instant::now();
        let since_chain = now - self.made;
        let since_change = self.last_change.map(|t| now - t);
        if finished(self.mode, since_chain, since_change, self.pending.is_some()) {
            // A rebind still to come keeps the watch looking at the windows (see `frame`).
            if !rebind_open() {
                self.expired = true;
            }
            return;
        }
        let since_check = self.last_check.map_or(Duration::MAX, |t| now - t);
        if !due(
            self.mode,
            self.presents,
            since_chain,
            since_check,
            since_change,
            self.pending.is_some(),
        ) {
            return;
        }
        if self.record_grid(host, list, back, size, format, frame) {
            self.last_check = Some(now);
        }
    }

    /// Records the counter's row of the check [`Watch::sample_grid`] started on this frame, after
    /// the menu's copy. `counter` is what `Menu::draw` answered. Leaves `back` in the
    /// copy-destination state.
    pub(super) fn sample_row(
        &mut self,
        list: &HostList,
        back: &ID3D12Resource,
        (width, height): (u32, u32),
        format: DXGI_FORMAT,
        counter: Option<(u32, u32)>,
    ) {
        let Some((_, box_h)) = counter.filter(|&(w, _)| w >= ROW && width >= ROW) else {
            return;
        };
        let (Some(buffer), Some(pending)) = (self.readback.as_ref(), self.pending.as_mut()) else {
            return;
        };
        // only the check of this present, not yet sent, and only once
        if pending.flown.is_some() || pending.counter || pending.format != format || height == 0 {
            return;
        }
        #[cfg(feature = "diagnostics")]
        let _ours = crate::replay::record::unrecorded();
        list.keep(buffer);
        let list = &list.list;
        // SAFETY: an open list; our live back buffer in the copy-destination state, put back in it;
        // a readback buffer kept alive by the list; the row lies inside the back buffer.
        unsafe {
            crate::barstat::rb(
                list,
                &[transition(
                    back,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )],
            );
            copy_pixels(
                list,
                buffer,
                back,
                (SLOT * (SLOTS - 1)) as u64,
                format,
                (0, (box_h / 2).min(height - 1)),
                ROW,
            );
            crate::barstat::rb(
                list,
                &[transition(
                    back,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                )],
            );
        }
        pending.counter = true;
    }

    /// Records the grid's copies of the check; whether it did.
    fn record_grid(
        &mut self,
        host: &Host,
        list: &HostList,
        back: &ID3D12Resource,
        (width, height): (u32, u32),
        format: DXGI_FORMAT,
        frame: u64,
    ) -> bool {
        if self.readback_failed || width == 0 || height == 0 {
            return false;
        }
        if format_scale(format.0).is_none() {
            if !std::mem::replace(&mut self.said_format, true) {
                tracing::info!("present watch: no picture check for format {}", format.0);
            }
            return false;
        }
        if self.readback.is_none() {
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: (SLOT * SLOTS) as u64,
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
            let heap = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_READBACK,
                ..Default::default()
            };
            let mut buffer: Option<ID3D12Resource> = None;
            // SAFETY: plain creation of a buffer.
            let made = unsafe {
                host.device.CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut buffer,
                )
            };
            match (made, buffer) {
                (Ok(()), Some(buffer)) => self.readback = Some(buffer),
                (made, _) => {
                    self.readback_failed = true;
                    tracing::info!(
                        "present watch: no picture check: the readback buffer was not made ({made:?})"
                    );
                    return false;
                }
            }
        }
        let Some(buffer) = self.readback.as_ref() else {
            return false;
        };
        // Our own copies are not part of a recorded frame (the recorder is in diagnostics builds).
        #[cfg(feature = "diagnostics")]
        let _ours = crate::replay::record::unrecorded();
        // kept alive for as long as the list's flights
        list.keep(buffer);
        let list = &list.list;
        // SAFETY: an open list; our live back buffer in the copy-destination state, put back in it;
        // a readback buffer kept alive by the list; every pixel lies inside the back buffer.
        unsafe {
            crate::barstat::rb(
                list,
                &[transition(
                    back,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )],
            );
            for i in 0..GRID * GRID {
                let x = (2 * (i % GRID) + 1) * width / (2 * GRID);
                let y = (2 * (i / GRID) + 1) * height / (2 * GRID);
                copy_pixels(
                    list,
                    buffer,
                    back,
                    (SLOT * i as usize) as u64,
                    format,
                    (x, y),
                    1,
                );
            }
            crate::barstat::rb(
                list,
                &[transition(
                    back,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                )],
            );
        }
        self.pending = Some(Pending {
            frame,
            size: (width, height),
            format,
            counter: false,
            hdr10: crate::hdr::output_hdr10(),
            flown: None,
        });
        true
    }

    /// The list that took the check was sent as submission `flown` (0: it ran and was waited for).
    pub(super) fn sent(&mut self, flown: u64) {
        if let Some(p) = self.pending.as_mut() {
            p.flown.get_or_insert(flown);
        }
    }

    /// Reads the check once the card has run it; never waits for it.
    fn collect(&mut self) {
        let Some(flown) = self.pending.as_ref().and_then(|p| p.flown) else {
            return;
        };
        if FINISHED.load(std::sync::atomic::Ordering::Acquire) < flown {
            return;
        }
        let Some(pending) = self.pending.take() else {
            return;
        };
        let Some(buffer) = self.readback.as_ref() else {
            return;
        };
        let mut mapped = std::ptr::null_mut();
        let range = D3D12_RANGE {
            Begin: 0,
            End: SLOT * SLOTS,
        };
        // SAFETY: the buffer is ours and its check has run (the submission finished); the mapping
        // is read inside this block and given back before anything else touches the buffer.
        let read = unsafe {
            match buffer.Map(0, Some(&range), Some(&mut mapped)) {
                Ok(()) if !mapped.is_null() => {
                    let bytes = std::slice::from_raw_parts(mapped.cast::<u8>(), SLOT * SLOTS);
                    let paper = (pending.hdr10 && pending.format.0 == 24).then(|| {
                        let word = u32::from_le_bytes(*crate::hdr::paper_white_pixel());
                        [
                            (word & 0x3ff) as u16,
                            ((word >> 10) & 0x3ff) as u16,
                            ((word >> 20) & 0x3ff) as u16,
                        ]
                    });
                    let read = picture(bytes, pending.format, paper, pending.counter);
                    buffer.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
                    read
                }
                _ => None,
            }
        };
        let Some(read) = read else { return };
        tracing::info!(
            "present watch: picture frame={frame} {w}x{h} format={f} hdr10={hdr}: {kind} low=({l0},{l1},{l2}) high=({h0},{h1},{h2}) mean=({m0},{m1},{m2}) of {range}; counter {counter}",
            frame = pending.frame,
            w = pending.size.0,
            h = pending.size.1,
            f = pending.format.0,
            hdr = pending.hdr10,
            kind = read.kind.text(),
            l0 = read.low[0],
            l1 = read.low[1],
            l2 = read.low[2],
            h0 = read.high[0],
            h1 = read.high[1],
            h2 = read.high[2],
            m0 = read.mean[0],
            m1 = read.mean[1],
            m2 = read.mean[2],
            range = read.range,
            counter = read.counter.text(),
        );
        self.picture = Some(read);
        self.say_verdict(Instant::now());
    }

    /// A present answered `first`, and `retry` for the one made again after it.
    pub(super) fn presented(&mut self, first: i32, retry: Option<i32>, frame: u64) {
        if !self.running() {
            return;
        }
        self.answer(first, frame);
        if let Some(code) = retry {
            self.answer(code, frame);
        }
    }

    fn answer(&mut self, code: i32, frame: u64) {
        self.window_tally.add(code);
        if self.last_code == Some(code) {
            self.run_of_code += 1;
            return;
        }
        if self.answer_lines < MOST_ANSWER_LINES {
            self.answer_lines += 1;
            match self.last_code {
                None => tracing::info!(
                    "present watch: present answered {} at frame {frame}, the first of this chain",
                    code_text(code)
                ),
                Some(before) => tracing::info!(
                    "present watch: present answered {} at frame {frame}, after {} presents answering {}",
                    code_text(code),
                    self.run_of_code,
                    code_text(before)
                ),
            }
            if self.answer_lines == MOST_ANSWER_LINES {
                tracing::info!("present watch: further changes of the answer are only counted");
            }
        }
        // a new answer is a change: close looks for a while, and a verdict
        if self.last_code.is_some() {
            self.last_change = Some(Instant::now());
            self.answer_changed = true;
        }
        self.last_code = Some(code);
        self.run_of_code = 1;
    }

    /// Once a second (`second`): looks at the windows again, writes what changed, and every 5 s
    /// the counts of the presents and DXGI's. `chain` is the live swap chain.
    pub(super) fn frame(&mut self, chain: &IDXGISwapChain3, frame: u64, second: bool) {
        if !self.running() || !second {
            return;
        }
        let now = Instant::now();
        // Past the start window with only a rebind still to come: look at the windows, write nothing.
        if finished(
            self.mode,
            now - self.made,
            self.last_change.map(|t| now - t),
            self.pending.is_some(),
        ) {
            self.windows = look();
            self.window_verdict = window_verdict(self.chain, &self.windows, &screens());
            self.count_mistaken_look();
            return;
        }
        let started = now;
        let list = look();
        let monitors = screens();
        self.look_us = started.elapsed().as_micros();
        let mut changed = false;
        let since = now - self.made;
        // the chain's window, field by field
        let before = self.windows.iter().find(|w| w.hwnd == self.chain).cloned();
        let after = list.iter().find(|w| w.hwnd == self.chain);
        match (&before, after) {
            (Some(b), Some(a)) => {
                let diff = changes(b, a);
                if !diff.is_empty() {
                    changed = true;
                    self.changes += 1;
                    tracing::info!(
                        "present watch: the swap chain's window changed at frame {frame} tid={tid}, {ms} ms after the chain was made: {fields}",
                        tid = thread_id(),
                        ms = since.as_millis(),
                        fields = diff.join("; ")
                    );
                }
            }
            (Some(_), None) => {
                changed = true;
                self.changes += 1;
                tracing::info!(
                    "present watch: the swap chain's window changed at frame {frame} tid={tid}, {ms} ms after the chain was made: exists true -> false",
                    tid = thread_id(),
                    ms = since.as_millis()
                );
            }
            _ => {}
        }
        // the other windows of ours: new, gone, or shown or hidden
        let n = list.len();
        for (i, w) in list.iter().enumerate() {
            if w.hwnd == self.chain {
                continue;
            }
            let tag = match self.windows.iter().find(|o| o.hwnd == w.hwnd) {
                None => Some(" (new)"),
                Some(old) if old.visible != w.visible => Some(" (changed)"),
                Some(_) => None,
            };
            if let Some(tag) = tag {
                changed = true;
                self.window_line(i + 1, n, w, tag);
            }
        }
        for (i, old) in self.windows.clone().iter().enumerate() {
            if old.hwnd != self.chain && !list.iter().any(|w| w.hwnd == old.hwnd) {
                changed = true;
                self.window_line(i + 1, self.windows.len(), old, " (gone)");
            }
        }
        self.windows = list;
        self.window_verdict = window_verdict(self.chain, &self.windows, &monitors);
        self.count_mistaken_look();
        if std::mem::take(&mut self.answer_changed) {
            changed = true;
        }
        if changed {
            self.last_change = Some(now);
        }
        // the answers, and DXGI's counts
        let mut said = false;
        if now - self.last_report >= Duration::from_secs(5) {
            self.report(chain, now);
            said = true;
        }
        if changed
            || (!self.last_verdict_fine && now - self.last_verdict >= Duration::from_secs(5))
            || (said && !self.last_verdict_fine)
        {
            self.say_verdict(now);
        }
    }

    /// Counts the look just taken if the chain stands on a window that is not the title's while
    /// the title's is shown; any other look starts the count again.
    fn count_mistaken_look(&mut self) {
        if matches!(
            self.window_verdict,
            WindowVerdict::NotTitles {
                titles_ready: true,
                ..
            }
        ) {
            self.mistaken_looks += 1;
        } else {
            self.mistaken_looks = 0;
        }
    }

    fn window_line(&mut self, i: usize, n: usize, w: &WindowFacts, tag: &str) {
        if self.window_lines >= MOST_WINDOW_LINES {
            return;
        }
        self.window_lines += 1;
        tracing::info!("{}", window_line(i, n, w, self.chain, tag));
        if self.window_lines == MOST_WINDOW_LINES {
            tracing::info!("present watch: further window changes are not logged");
        }
    }

    /// The 5 s line: the answers of the presents, and DXGI's counts.
    fn report(&mut self, chain: &IDXGISwapChain3, now: Instant) {
        let before = self.counts;
        let tally = std::mem::take(&mut self.window_tally);
        // SAFETY: plain queries on our live swap chain, as `Host::present_counts` makes them.
        let counts = unsafe {
            chain.GetLastPresentCount().ok().map(|submitted| {
                let mut stats = DXGI_FRAME_STATISTICS::default();
                let stats = match chain.GetFrameStatistics(&mut stats) {
                    Ok(()) => Ok([
                        stats.PresentCount,
                        stats.PresentRefreshCount,
                        stats.SyncRefreshCount,
                    ]),
                    Err(e) => Err(e.code().0),
                };
                Counts { submitted, stats }
            })
        };
        let delta = |now: u32, then: u32| now.wrapping_sub(then);
        let (b_sub, b_stats) =
            before.map_or((0, [0; 3]), |c| (c.submitted, c.stats.unwrap_or([0; 3])));
        let dxgi = match counts {
            Some(Counts {
                submitted,
                stats: Ok(s),
            }) => format!(
                "DXGI: submitted {submitted} (+{}), shown {} (+{}) at refresh {} (+{}), sync refresh {} (+{})",
                delta(submitted, b_sub),
                s[0],
                delta(s[0], b_stats[0]),
                s[1],
                delta(s[1], b_stats[1]),
                s[2],
                delta(s[2], b_stats[2])
            ),
            Some(Counts {
                submitted,
                stats: Err(code),
            }) => format!(
                "DXGI: submitted {submitted} (+{}), GetFrameStatistics answered {code:#010x}",
                delta(submitted, b_sub)
            ),
            None => "DXGI: GetLastPresentCount failed".to_owned(),
        };
        tracing::info!(
            "present watch: {ms} ms: {tally}; {dxgi}; look took {us} us",
            ms = (now - self.made).as_millis(),
            tally = tally.text(),
            us = self.look_us
        );
        if let (Some(b), Some(n)) = (before, counts) {
            self.shown_now = shown(&b, &n);
            self.stuck_looks = if self.shown_now == Shown::Stuck {
                self.stuck_looks + 1
            } else {
                0
            };
        }
        self.counts = counts;
        self.last_tally = Some(tally);
        self.last_report = now;
    }

    /// Whether the chain is to be made again for the title's window (`VICTORY_PRESENT_REBIND=1`):
    /// the chain has stood on a window that is not the title's, with the title's shown, at two
    /// looks one second apart. Not on a FidelityFX chain (said once).
    pub(super) fn rebind_due(&mut self) -> bool {
        if self.mistaken_looks < 2 || !self.running() {
            return false;
        }
        if self.kind == "FidelityFX" {
            if !std::mem::replace(&mut self.said_fidelityfx, true) {
                tracing::info!(
                    "present watch: the swap chain is not made again: it is a FidelityFX chain"
                );
            }
            return false;
        }
        true
    }

    /// The window the chain is on, its class, and whether it is the one the layer made itself.
    pub(super) fn chain_window(&self) -> (usize, String, bool) {
        let class = self
            .windows
            .iter()
            .find(|w| w.hwnd == self.chain)
            .map(|w| w.class.clone());
        let ours = class == Some(WinClass::Ours);
        (
            self.chain,
            class.map_or_else(|| "(gone)".to_owned(), |c| c.text()),
            ours,
        )
    }
}

/// Copies `width` pixels of one row of `back` from `at` into `buffer` at `offset`.
///
/// # Safety
/// `list` is open, `back` is in the copy-source state and the pixels lie inside it.
unsafe fn copy_pixels(
    list: &ID3D12GraphicsCommandList,
    buffer: &ID3D12Resource,
    back: &ID3D12Resource,
    offset: u64,
    format: DXGI_FORMAT,
    at: (u32, u32),
    width: u32,
) {
    // SAFETY: the caller's; both locations name live resources.
    unsafe {
        let to = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(buffer),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: offset,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: format,
                        Width: width,
                        Height: 1,
                        Depth: 1,
                        RowPitch: 256,
                    },
                },
            },
        };
        let from = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(back),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: 0,
            },
        };
        let part = D3D12_BOX {
            left: at.0,
            top: at.1,
            front: 0,
            right: at.0 + width,
            bottom: at.1 + 1,
            back: 1,
        };
        list.CopyTextureRegion(&to, 0, 0, 0, &from, Some(&part));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RGBA8: DXGI_FORMAT = DXGI_FORMAT(28);
    const BGRA8: DXGI_FORMAT = DXGI_FORMAT(87);
    const TEN: DXGI_FORMAT = DXGI_FORMAT(24);
    const HALF: DXGI_FORMAT = DXGI_FORMAT(10);

    /// A readback buffer of `SLOTS` slots with `fill(slot)` written at the start of each, as one pixel.
    fn buffer(fill: impl Fn(usize) -> Vec<u8>) -> Vec<u8> {
        let mut bytes = vec![0u8; SLOT * SLOTS];
        for slot in 0..SLOTS {
            let p = fill(slot);
            bytes[slot * SLOT..slot * SLOT + p.len()].copy_from_slice(&p);
        }
        bytes
    }

    /// The counter's row: `dark` black pixels then `pixel`s, for 4-byte pixels.
    fn row(bytes: &mut [u8], dark: usize, pixel: [u8; 4]) {
        for i in 0..ROW as usize {
            let at = SLOT * (SLOTS - 1) + i * 4;
            bytes[at..at + 4].copy_from_slice(if i < dark { &[0, 0, 0, 255] } else { &pixel });
        }
    }

    fn kind(bytes: &[u8], format: DXGI_FORMAT, paper: Option<[u16; 3]>) -> Kind {
        picture(bytes, format, paper, false)
            .expect("a picture")
            .kind
    }

    #[test]
    fn eight_bit_white_black_colour_and_gradient() {
        let white = buffer(|_| vec![255, 255, 255, 255]);
        let black = buffer(|_| vec![0, 0, 0, 255]);
        let colour = buffer(|_| vec![200, 30, 90, 255]);
        let gradient = buffer(|i| vec![(i * 7) as u8, (i * 3) as u8, 10, 255]);
        assert_eq!(kind(&white, RGBA8, None), Kind::White);
        assert_eq!(kind(&black, RGBA8, None), Kind::Black);
        assert_eq!(kind(&colour, RGBA8, None), Kind::Colour);
        assert_eq!(kind(&gradient, RGBA8, None), Kind::Picture);
        // within the tolerance of 2 is still uniform; 3 apart is not
        let near = buffer(|i| vec![253 + (i % 3) as u8, 255, 254, 255]);
        assert_eq!(kind(&near, RGBA8, None), Kind::White);
        let apart = buffer(|i| vec![252 + (i % 4) as u8, 255, 255, 255]);
        assert_eq!(kind(&apart, RGBA8, None), Kind::Picture);
    }

    #[test]
    fn statistics_of_a_picture() {
        let p = picture(
            &buffer(|i| vec![i as u8, 100, 255 - i as u8, 255]),
            RGBA8,
            None,
            false,
        )
        .expect("a picture");
        assert_eq!(
            (p.low, p.high, p.range),
            ([0, 100, 220], [35, 100, 255], 255)
        );
        assert_eq!(p.mean, [17, 100, 237]);
    }

    /// Format 87 has blue first: the same bytes are another colour than in format 28.
    #[test]
    fn blue_first_format_keeps_the_channel_order() {
        let bytes = buffer(|_| vec![10, 20, 30, 255]);
        let rgba = picture(&bytes, RGBA8, None, false).expect("a picture");
        let bgra = picture(&bytes, BGRA8, None, false).expect("a picture");
        assert_eq!(rgba.low, [10, 20, 30]);
        assert_eq!(bgra.low, [30, 20, 10]);
    }

    #[test]
    fn ten_bit_codes_and_paper_white() {
        let code =
            |r: u32, g: u32, b: u32| (r | g << 10 | b << 20 | 3 << 30).to_le_bytes().to_vec();
        let full = buffer(|_| code(1023, 1023, 1023));
        assert_eq!(kind(&full, TEN, None), Kind::White);
        // a paper white code (520 here): white only on an HDR10 chain
        let paper = buffer(|_| code(520, 520, 520));
        assert_eq!(kind(&paper, TEN, None), Kind::Colour);
        assert_eq!(kind(&paper, TEN, Some([520, 520, 520])), Kind::White);
        assert_eq!(kind(&paper, TEN, Some([700, 700, 700])), Kind::Colour);
        // within 8 of the paper code
        let near = buffer(|i| code(516 + (i % 8) as u32, 520, 520));
        assert_eq!(kind(&near, TEN, Some([520, 520, 520])), Kind::White);
        let black = buffer(|_| code(0, 0, 0));
        assert_eq!(kind(&black, TEN, None), Kind::Black);
    }

    #[test]
    fn half_floats_of_zero_and_one() {
        assert_eq!(half_milli(0x0000), 0);
        assert_eq!(half_milli(0x3C00), 1000);
        assert_eq!(half_milli(0x3800), 500);
        // negative, infinity, not-a-number
        assert_eq!(half_milli(0xBC00), 0);
        assert_eq!(half_milli(0x7C00), 65535);
        assert_eq!(half_milli(0x7E00), 0);
        // above the cap
        assert_eq!(half_milli(0x7BFF), 65535);
        let pixel = |h: u16| {
            let b = h.to_le_bytes();
            vec![b[0], b[1], b[0], b[1], b[0], b[1], 0, 0x3C]
        };
        assert_eq!(kind(&buffer(|_| pixel(0x3C00)), HALF, None), Kind::White);
        assert_eq!(kind(&buffer(|_| pixel(0x0000)), HALF, None), Kind::Black);
        let p = picture(&buffer(|_| pixel(0x3C00)), HALF, None, false).expect("a picture");
        assert_eq!(p.range, 1000);
    }

    #[test]
    fn the_counter_is_seen_in_its_row_or_it_is_not() {
        let mut bytes = buffer(|_| vec![255, 255, 255, 255]);
        // 8 black pixels, 24 white: the box's dark side and its text
        row(&mut bytes, 8, [255, 255, 255, 255]);
        assert_eq!(
            picture(&bytes, RGBA8, None, true)
                .expect("a picture")
                .counter,
            Counter::Seen
        );
        // all white with the counter drawn: it is not in the frame
        row(&mut bytes, 0, [255, 255, 255, 255]);
        assert_eq!(
            picture(&bytes, RGBA8, None, true)
                .expect("a picture")
                .counter,
            Counter::NotInFrame
        );
        // not drawn: whatever the row holds
        assert_eq!(
            picture(&bytes, RGBA8, None, false)
                .expect("a picture")
                .counter,
            Counter::NotDrawn
        );
        // all dark: no text either
        row(&mut bytes, 32, [0, 0, 0, 255]);
        assert_eq!(
            picture(&bytes, RGBA8, None, true)
                .expect("a picture")
                .counter,
            Counter::NotInFrame
        );
        // 7 dark is not enough
        row(&mut bytes, 7, [255, 255, 255, 255]);
        assert_eq!(
            picture(&bytes, RGBA8, None, true)
                .expect("a picture")
                .counter,
            Counter::NotInFrame
        );
    }

    #[test]
    fn a_short_buffer_or_an_unknown_format_gives_no_picture_and_no_panic() {
        let bytes = buffer(|_| vec![255, 255, 255, 255]);
        assert_eq!(picture(&bytes[..SLOT * 36], RGBA8, None, true), None);
        assert_eq!(
            picture(&bytes[..SLOT * SLOTS - 1], RGBA8, None, false),
            None
        );
        assert_eq!(picture(&[], RGBA8, None, false), None);
        assert_eq!(picture(&bytes, DXGI_FORMAT(2), None, false), None);
    }

    fn facts(hwnd: usize) -> WindowFacts {
        WindowFacts {
            hwnd,
            z: 0,
            class: WinClass::Titles,
            hooked: true,
            visible: true,
            iconic: false,
            cloaked: false,
            style: 0x1000_0000,
            ex: 0,
            rect: [0, 0, 1920, 1080],
            client: (1920, 1080),
            client_at: (0, 0),
            owner: 0,
            parent: 0x10,
            tid: 7,
            children_shown: 0,
            children_all: 0,
            covering_child: None,
            foreground: true,
            above: 0,
        }
    }

    fn console(hwnd: usize) -> WindowFacts {
        WindowFacts {
            class: WinClass::PseudoConsole,
            hooked: false,
            rect: [0, 0, 0, 0],
            client: (0, 0),
            foreground: false,
            ..facts(hwnd)
        }
    }

    const SCREEN: [[i32; 4]; 1] = [[0, 0, 1920, 1080]];

    #[test]
    fn a_pseudo_console_holding_the_chain_above_the_titles_window() {
        let ours = [console(1), facts(2)];
        match window_verdict(1, &ours, &SCREEN) {
            WindowVerdict::NotTitles {
                titles,
                titles_ready,
                client,
                ..
            } => {
                assert_eq!((titles, titles_ready, client), (2, true, (0, 0)));
            }
            other => panic!("{other:?}"),
        }
        // the title's window not shown yet: not ready to bind to
        let hidden = WindowFacts {
            visible: false,
            ..facts(2)
        };
        assert!(matches!(
            window_verdict(1, &[console(1), hidden], &SCREEN),
            WindowVerdict::NotTitles {
                titles_ready: false,
                ..
            }
        ));
    }

    #[test]
    fn our_own_window_or_the_backdrop_holding_the_chain() {
        let own = WindowFacts {
            class: WinClass::Ours,
            hooked: false,
            ..facts(1)
        };
        assert!(matches!(
            window_verdict(1, &[own.clone(), facts(2)], &SCREEN),
            WindowVerdict::NotTitles { .. }
        ));
        let backdrop = WindowFacts {
            class: WinClass::Backdrop,
            hooked: false,
            ..facts(1)
        };
        assert!(matches!(
            window_verdict(1, &[backdrop, facts(2)], &SCREEN),
            WindowVerdict::NotTitles { .. }
        ));
        // with the title having made no window, our own is fine
        assert_eq!(
            window_verdict(1, &[own], &SCREEN),
            WindowVerdict::Fine { titles: false }
        );
    }

    #[test]
    fn the_states_of_the_chains_window() {
        let hidden = WindowFacts {
            visible: false,
            ..facts(1)
        };
        let minimised = WindowFacts {
            iconic: true,
            ..facts(1)
        };
        let cloaked = WindowFacts {
            cloaked: true,
            ..facts(1)
        };
        let empty = WindowFacts {
            client: (0, 0),
            ..facts(1)
        };
        assert_eq!(
            window_verdict(1, &[hidden], &SCREEN),
            WindowVerdict::State("hidden")
        );
        assert_eq!(
            window_verdict(1, &[minimised], &SCREEN),
            WindowVerdict::State("minimised")
        );
        assert_eq!(
            window_verdict(1, &[cloaked], &SCREEN),
            WindowVerdict::State("cloaked")
        );
        assert!(
            matches!(window_verdict(1, &[empty], &SCREEN), WindowVerdict::State(s) if s.starts_with("empty"))
        );
        // gone, with a shown marked window left: the chain is to be moved, not just "gone"
        assert!(matches!(
            window_verdict(9, &[facts(1)], &SCREEN),
            WindowVerdict::NotTitles {
                titles: 1,
                titles_ready: true,
                ..
            }
        ));
        // gone, with no marked window at all
        assert_eq!(
            window_verdict(9, &[console(1)], &SCREEN),
            WindowVerdict::State("gone")
        );
        assert_eq!(
            window_verdict(1, &[], &SCREEN),
            WindowVerdict::State("gone")
        );
    }

    #[test]
    fn off_every_screen_and_covered() {
        let away = WindowFacts {
            client_at: (-32000, -32000),
            rect: [-32000, -32000, -30080, -30920],
            ..facts(1)
        };
        assert_eq!(
            window_verdict(1, std::slice::from_ref(&away), &SCREEN),
            WindowVerdict::OffScreen
        );
        // no screens known: not said
        assert_eq!(
            window_verdict(1, &[away], &[]),
            WindowVerdict::Fine { titles: true }
        );
        let child = WindowFacts {
            covering_child: Some((5, WinClass::Other("Cover".into()))),
            ..facts(1)
        };
        assert_eq!(
            window_verdict(1, &[child], &SCREEN),
            WindowVerdict::Covered {
                hwnd: 5,
                class: "Cover".into(),
                how: "child"
            }
        );
        // a shown window of ours above it that covers it; one that covers little does not
        let over = WindowFacts {
            class: WinClass::Other("Over".into()),
            hooked: false,
            ..facts(3)
        };
        assert!(matches!(
            window_verdict(1, &[over.clone(), facts(1)], &SCREEN),
            WindowVerdict::Covered { how: "above", .. }
        ));
        let small = WindowFacts {
            rect: [0, 0, 100, 100],
            ..over
        };
        assert_eq!(
            window_verdict(1, &[small, facts(1)], &SCREEN),
            WindowVerdict::Fine { titles: true }
        );
    }

    #[test]
    fn a_backdrop_below_the_chains_window_is_fine_and_so_is_the_window_alone() {
        let backdrop = WindowFacts {
            class: WinClass::Backdrop,
            hooked: false,
            rect: [0, 0, 5120, 1440],
            ..facts(2)
        };
        assert_eq!(
            window_verdict(1, &[facts(1), backdrop], &SCREEN),
            WindowVerdict::Fine { titles: true }
        );
        assert_eq!(
            window_verdict(1, &[facts(1)], &SCREEN),
            WindowVerdict::Fine { titles: true }
        );
    }

    #[test]
    fn each_changed_field_gives_one_entry_and_equal_facts_none() {
        let base = facts(1);
        assert!(changes(&base, &base.clone()).is_empty());
        // z, tid, children and the covering child are not compared
        assert!(
            changes(
                &base,
                &WindowFacts {
                    z: 9,
                    tid: 1,
                    children_all: 2,
                    ..base.clone()
                }
            )
            .is_empty()
        );
        let cases: Vec<(WindowFacts, &str)> = vec![
            (
                WindowFacts {
                    visible: false,
                    ..base.clone()
                },
                "visible true -> false",
            ),
            (
                WindowFacts {
                    iconic: true,
                    ..base.clone()
                },
                "iconic false -> true",
            ),
            (
                WindowFacts {
                    cloaked: true,
                    ..base.clone()
                },
                "cloaked false -> true",
            ),
            (
                WindowFacts {
                    style: 0x16cf_0000,
                    ..base.clone()
                },
                "style 0x10000000 -> 0x16cf0000",
            ),
            (
                WindowFacts {
                    ex: 0x8,
                    ..base.clone()
                },
                "ex 0x00000000 -> 0x00000008",
            ),
            (
                WindowFacts {
                    rect: [0, 0, 1, 1],
                    ..base.clone()
                },
                "rect (0,0,1920,1080) -> (0,0,1,1)",
            ),
            (
                WindowFacts {
                    client: (10, 20),
                    ..base.clone()
                },
                "client 1920x1080 at (0,0) -> 10x20 at (0,0)",
            ),
            (
                WindowFacts {
                    owner: 4,
                    ..base.clone()
                },
                "owner 0x0 -> 0x4",
            ),
            (
                WindowFacts {
                    parent: 0,
                    ..base.clone()
                },
                "parent 0x10 -> 0x0",
            ),
            (
                WindowFacts {
                    hooked: false,
                    ..base.clone()
                },
                "hooked true -> false",
            ),
            (
                WindowFacts {
                    foreground: false,
                    ..base.clone()
                },
                "foreground true -> false",
            ),
            (
                WindowFacts {
                    above: 3,
                    ..base.clone()
                },
                "above 0x0 -> 0x3",
            ),
        ];
        for (now, want) in cases {
            assert_eq!(changes(&base, &now), vec![want.to_owned()]);
        }
        let two = changes(
            &base,
            &WindowFacts {
                visible: false,
                iconic: true,
                ..base.clone()
            },
        );
        assert_eq!(two.len(), 2);
    }

    fn counts(submitted: u32, shown: u32) -> Counts {
        Counts {
            submitted,
            stats: Ok([shown, 5, 5]),
        }
    }

    #[test]
    fn shown_advances_stands_still_or_is_unknown() {
        assert_eq!(shown(&counts(10, 10), &counts(70, 70)), Shown::Advancing);
        assert_eq!(shown(&counts(10, 10), &counts(70, 10)), Shown::Stuck);
        // nothing submitted in between
        assert_eq!(shown(&counts(10, 10), &counts(10, 10)), Shown::Unknown);
        // a failing call is unknown, not a fault
        let failed = Counts {
            submitted: 70,
            stats: Err(-2005270523),
        };
        assert_eq!(shown(&counts(10, 10), &failed), Shown::Unknown);
        assert_eq!(shown(&failed, &counts(70, 70)), Shown::Unknown);
        // counts wrap
        assert_eq!(
            shown(&counts(u32::MAX, u32::MAX), &counts(3, 3)),
            Shown::Advancing
        );
    }

    #[test]
    fn names_of_the_answers() {
        assert_eq!(result_name(0), "S_OK");
        assert_eq!(result_name(0x087A_0001), "DXGI_STATUS_OCCLUDED");
        assert_eq!(result_name(0x087A_0002), "DXGI_STATUS_CLIPPED");
        assert_eq!(result_name(0x087A_0004), "DXGI_STATUS_NO_REDIRECTION");
        assert_eq!(result_name(0x087A_0007), "DXGI_STATUS_MODE_CHANGED");
        assert_eq!(
            result_name(0x887A_0001u32 as i32),
            "DXGI_ERROR_INVALID_CALL"
        );
        assert_eq!(
            result_name(0x887A_0005u32 as i32),
            "DXGI_ERROR_DEVICE_REMOVED"
        );
        assert_eq!(
            result_name(0x887A_0007u32 as i32),
            "DXGI_ERROR_DEVICE_RESET"
        );
        assert_eq!(
            result_name(0x887A_000Au32 as i32),
            "DXGI_ERROR_WAS_STILL_DRAWING"
        );
        assert_eq!(
            result_name(0x887A_0022u32 as i32),
            "DXGI_ERROR_NOT_CURRENTLY_AVAILABLE"
        );
        assert_eq!(result_name(0x8007_000Eu32 as i32), "");
        assert_eq!(code_text(0x8007_000Eu32 as i32), "0x8007000e");
        assert_eq!(
            code_text(0x887A_0001u32 as i32),
            "0x887a0001 (DXGI_ERROR_INVALID_CALL)"
        );
        assert_eq!(code_text(0), "0x00000000 (S_OK)");
    }

    #[test]
    fn the_tally_keeps_eight_codes_and_counts_the_rest() {
        let mut t = Tally::default();
        assert_eq!(t.text(), "no presents");
        for _ in 0..3 {
            t.add(0);
        }
        t.add(0x087A_0001);
        assert_eq!(
            t.text(),
            "3 presents answered 0x00000000 (S_OK), 1 presents answered 0x087a0001 (DXGI_STATUS_OCCLUDED)"
        );
        assert_eq!((t.all_failed(), t.only_status()), (None, None));
        for code in 1..=10 {
            t.add(-code);
        }
        assert_eq!(t.codes.len(), 8);
        assert_eq!(t.total(), 14);
        let mut failed = Tally::default();
        failed.add(-5);
        failed.add(-5);
        failed.add(-6);
        assert_eq!(failed.all_failed(), Some(-5));
        let mut status = Tally::default();
        status.add(0x087A_0001);
        assert_eq!(status.only_status(), Some(0x087A_0001));
        status.add(0);
        assert_eq!(status.only_status(), None);
    }

    fn secs(s: u64) -> Duration {
        Duration::from_secs(s)
    }

    #[test]
    fn checks_are_due_at_the_early_presents_then_by_the_clock() {
        let check = |mode, presents, chain, since: Option<u64>, change: Option<u64>, flight| {
            due(
                mode,
                presents,
                secs(chain),
                since.map_or(Duration::MAX, secs),
                change.map(secs),
                flight,
            )
        };
        for presents in [1, 2, 3, 4, 8, 16, 32, 64] {
            assert!(
                check(Mode::Start, presents, 0, Some(0), None, false),
                "present {presents}"
            );
        }
        for presents in [5, 6, 7, 9, 63, 65, 100] {
            assert!(
                !check(Mode::Start, presents, 1, Some(1), None, false),
                "present {presents}"
            );
        }
        // every 2 s for the first minute
        assert!(!check(Mode::Start, 100, 10, Some(1), None, false));
        assert!(check(Mode::Start, 100, 10, Some(2), None, false));
        assert!(check(Mode::Start, 100, 10, None, None, false));
        // then nothing when unset, every 5 s with the whole run
        assert!(!check(Mode::Start, 1000, 60, Some(30), None, false));
        assert!(!check(Mode::Always, 1000, 60, Some(4), None, false));
        assert!(check(Mode::Always, 1000, 60, Some(5), None, false));
        // after a change every second for 10 s
        assert!(check(Mode::Start, 1000, 90, Some(1), Some(3), false));
        assert!(!check(Mode::Start, 1000, 90, Some(0), Some(3), false));
        assert!(!check(Mode::Start, 1000, 90, Some(1), Some(10), false));
        // off, and one in flight
        assert!(!check(Mode::Off, 1, 0, None, None, false));
        assert!(!check(Mode::Start, 1, 0, None, None, true));
        assert!(!check(Mode::Always, 64, 0, None, None, true));
    }

    #[test]
    fn the_watch_is_finished_after_the_start_window_when_unset() {
        assert!(finished(Mode::Off, secs(0), None, false));
        assert!(!finished(Mode::Always, secs(1000), None, false));
        assert!(!finished(Mode::Start, secs(59), None, false));
        assert!(finished(Mode::Start, secs(60), None, false));
        assert!(!finished(Mode::Start, secs(60), None, true));
        assert!(!finished(Mode::Start, secs(100), Some(secs(9)), false));
        assert!(finished(Mode::Start, secs(100), Some(secs(10)), false));
    }

    fn white(counter: Counter) -> Picture {
        Picture {
            kind: Kind::White,
            low: [255; 3],
            high: [255; 3],
            mean: [255; 3],
            range: 255,
            counter,
        }
    }

    fn a_picture() -> Picture {
        Picture {
            kind: Kind::Picture,
            low: [0; 3],
            high: [255; 3],
            mean: [90; 3],
            range: 255,
            counter: Counter::Seen,
        }
    }

    fn ok_tally() -> Tally {
        let mut t = Tally::default();
        t.add(0);
        t
    }

    #[test]
    fn the_verdict_takes_the_first_row_that_holds() {
        let fine = WindowVerdict::Fine { titles: true };
        let v = |picture: Option<&Picture>, tally: &Tally, shown, window: &WindowVerdict| {
            verdict(picture, tally, shown, window, 2)
        };
        // the window rows come before everything
        let wrong = WindowVerdict::NotTitles {
            class: "PseudoConsoleWindow".into(),
            client: (0, 0),
            titles: 0x2a,
            titles_ready: true,
        };
        let text = v(
            Some(&white(Counter::Seen)),
            &ok_tally(),
            Shown::Advancing,
            &wrong,
        )
        .text;
        assert_eq!(
            text,
            "the swap chain is on a window that is not the title's (class=PseudoConsoleWindow, client 0x0); the title's window 0x2a has no swap chain and shows its own background (window pick)"
        );
        assert_eq!(
            v(
                None,
                &ok_tally(),
                Shown::Unknown,
                &WindowVerdict::State("hidden")
            )
            .text,
            "the swap chain's window is hidden"
        );
        assert_eq!(
            v(None, &ok_tally(), Shown::Unknown, &WindowVerdict::OffScreen).text,
            "the swap chain's window is off the screen"
        );
        let covered = WindowVerdict::Covered {
            hwnd: 7,
            class: "Cover".into(),
            how: "above",
        };
        assert_eq!(
            v(None, &ok_tally(), Shown::Unknown, &covered).text,
            "a window covers the swap chain's window: hwnd=0x7 class=Cover (above)"
        );
        // the answers
        let mut failing = Tally::default();
        failing.add(0x887A_0001u32 as i32);
        assert_eq!(
            v(None, &failing, Shown::Unknown, &fine).text,
            "presents fail: 0x887a0001 (DXGI_ERROR_INVALID_CALL)"
        );
        let mut status = Tally::default();
        status.add(0x087A_0001);
        assert_eq!(
            v(None, &status, Shown::Unknown, &fine).text,
            "presents answer a status: 0x087a0001 (DXGI_STATUS_OCCLUDED)"
        );
        // the picture
        let t = ok_tally();
        assert_eq!(
            v(Some(&white(Counter::NotInFrame)), &t, Shown::Unknown, &fine).text,
            "we present a white frame with our counter gone: the frame is written after our copies"
        );
        assert_eq!(
            v(Some(&white(Counter::Seen)), &t, Shown::Unknown, &fine).text,
            "the title's own picture is white; our counter is in the frame"
        );
        assert_eq!(
            v(Some(&white(Counter::NotDrawn)), &t, Shown::Unknown, &fine).text,
            "we present a white frame (no counter drawn yet)"
        );
        assert_eq!(
            v(Some(&a_picture()), &t, Shown::Stuck, &fine).text,
            "we present a picture to the title's window and every present succeeds, but DXGI counts none as shown"
        );
        assert!(!v(Some(&a_picture()), &t, Shown::Stuck, &fine).fine);
        // nothing wrong
        let last = v(Some(&a_picture()), &t, Shown::Advancing, &fine);
        assert_eq!(
            last.text,
            "nothing wrong seen: a picture goes to the title's shown window, and DXGI counts the presents as shown; 2 changes of the window since the chain was made"
        );
        assert!(last.fine);
        let unknown = v(Some(&a_picture()), &t, Shown::Unknown, &fine);
        assert!(unknown.text.contains("shown window; 2 changes"));
        assert!(
            v(None, &t, Shown::Unknown, &fine)
                .text
                .contains("no picture read yet")
        );
    }

    #[test]
    fn classes_are_named_and_the_titles_is_never_printed() {
        assert_eq!(
            WinClass::of("PseudoConsoleWindow", false),
            WinClass::PseudoConsole
        );
        assert_eq!(WinClass::of("ConsoleWindowClass", false), WinClass::Console);
        assert_eq!(WinClass::of("VictoryBackdrop", false), WinClass::Backdrop);
        assert_eq!(WinClass::of("VIctory", false), WinClass::Ours);
        assert_eq!(WinClass::of("Whatever", false).text(), "Whatever");
        // a window the title made: whatever its class is
        assert_eq!(WinClass::of("Whatever", true).text(), "(the title's)");
        let line = window_line(1, 2, &facts(0x2a), 0x2a, "");
        assert!(line.contains("class=(the title's)"));
        assert!(line.ends_with("children=0/0 <- the swap chain's and the title's"));
        assert!(window_line(2, 2, &console(5), 0x2a, " (new)").ends_with("children=0/0 (new)"));
    }

    #[test]
    fn a_hidden_marked_window_above_the_shown_one_is_not_the_titles() {
        let helper = WindowFacts {
            visible: false,
            client: (0, 0),
            rect: [0, 0, 0, 0],
            ..facts(2)
        };
        let ours = [console(1), helper, facts(3)];
        match window_verdict(1, &ours, &SCREEN) {
            WindowVerdict::NotTitles {
                titles,
                titles_ready,
                ..
            } => {
                assert_eq!(titles, 3);
                assert!(titles_ready);
            }
            other => panic!("{other:?}"),
        }
        // with no shown one the first marked window is named, and is not ready
        let hidden = WindowFacts {
            visible: false,
            ..facts(2)
        };
        match window_verdict(1, &[console(1), hidden], &SCREEN) {
            WindowVerdict::NotTitles {
                titles,
                titles_ready,
                ..
            } => {
                assert_eq!(titles, 2);
                assert!(!titles_ready);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_destroyed_window_with_a_shown_marked_one_is_a_chain_to_move() {
        match window_verdict(9, &[console(1), facts(2)], &SCREEN) {
            WindowVerdict::NotTitles {
                class,
                titles,
                titles_ready,
                ..
            } => {
                assert_eq!(class, "(gone)");
                assert_eq!(titles, 2);
                assert!(titles_ready);
            }
            other => panic!("{other:?}"),
        }
        // a marked window that is not shown does not make the chain movable
        let hidden = WindowFacts {
            visible: false,
            ..facts(2)
        };
        assert_eq!(
            window_verdict(9, &[hidden], &SCREEN),
            WindowVerdict::State("gone")
        );
    }

    #[test]
    fn a_new_answer_is_a_change_and_the_same_one_is_not() {
        let mut watch = Watch::bare(
            Mode::Start,
            Instant::now(),
            HWND(std::ptr::null_mut()),
            "plain",
        );
        watch.answer(0, 1);
        watch.answer(0, 2);
        assert!(watch.last_change.is_none());
        assert!(!watch.answer_changed);
        watch.answer(0x087A_0001, 3);
        assert!(watch.last_change.is_some());
        assert!(watch.answer_changed);
    }

    /// The card's side of the check, with no swap chain: a texture the test fills, read through
    /// `sample_grid`, `sample_row` and `collect` in each format a chain can have.
    #[test]
    fn the_card_side_reads_white_a_picture_and_the_counter() {
        let Some(host) = crate::host::host() else {
            eprintln!("skipping the picture check on the card: no D3D12 device");
            return;
        };
        const SIDE: u32 = 64;
        // the check's own row: y = box_h / 2 with a 64x34 box
        const ROW_Y: u32 = 17;
        let half = |v: u16| {
            let mut px = Vec::new();
            for h in [v, v, v, 0x3c00u16] {
                px.extend_from_slice(&h.to_le_bytes());
            }
            px
        };
        // (format, bytes of a white pixel, bytes of a black one)
        let formats: [(i32, Vec<u8>, Vec<u8>); 4] = [
            (28, vec![255, 255, 255, 255], vec![0, 0, 0, 255]),
            (87, vec![255, 255, 255, 255], vec![0, 0, 0, 255]),
            (
                24,
                0xffff_ffffu32.to_le_bytes().to_vec(),
                0xc000_0000u32.to_le_bytes().to_vec(),
            ),
            (10, half(0x3c00), half(0)),
        ];
        type Black = Box<dyn Fn(u32, u32) -> bool>;
        for (format, white, black) in formats {
            let format = DXGI_FORMAT(format);
            // each fill: which pixels are black, and what the check must read
            let fills: [(&str, Black, Kind, Option<Counter>); 3] = [
                ("all white", Box::new(|_, _| false), Kind::White, None),
                (
                    "half black",
                    Box::new(|x, _| x >= SIDE / 2),
                    Kind::Picture,
                    Some(Counter::NotInFrame),
                ),
                (
                    "white with a black rim",
                    Box::new(|x, y| y == ROW_Y && x < 8),
                    Kind::White,
                    Some(Counter::Seen),
                ),
            ];
            for (name, is_black, want, counter) in fills {
                let texture = filled(host, format, SIDE, &white, &black, &*is_black);
                let mut watch = Watch::bare(
                    Mode::Always,
                    Instant::now(),
                    HWND(std::ptr::null_mut()),
                    "plain",
                );
                let list = host.new_list().unwrap();
                watch.sample_grid(host, &list, &texture, (SIDE, SIDE), format, 1);
                watch.sample_row(&list, &texture, (SIDE, SIDE), format, Some((SIDE, 34)));
                list.close();
                host.execute(&[&list]);
                watch.sent(0);
                assert!(
                    watch.pending.is_some(),
                    "format {} {name}: no check recorded",
                    format.0
                );
                watch.collect();
                let read = watch
                    .picture
                    .unwrap_or_else(|| panic!("format {} {name}: nothing read", format.0));
                assert_eq!(read.kind, want, "format {} {name}", format.0);
                if let Some(counter) = counter {
                    assert_eq!(read.counter, counter, "format {} {name}", format.0);
                }
            }
        }
    }

    /// A `side`-square texture of `format` in the copy-destination state, black where `is_black`.
    fn filled(
        host: &Host,
        format: DXGI_FORMAT,
        side: u32,
        white: &[u8],
        black: &[u8],
        is_black: &dyn Fn(u32, u32) -> bool,
    ) -> ID3D12Resource {
        let pitch = 512u32;
        let (upload, data) = host.upload_buffer_own(u64::from(pitch * side)).unwrap();
        let mut texture: Option<ID3D12Resource> = None;
        // SAFETY: a mapped upload buffer of pitch * side bytes, a valid single-mip texture and an
        // open list, all live; the list has run when `execute` returns.
        unsafe {
            for y in 0..side {
                for x in 0..side {
                    let px = if is_black(x, y) { black } else { white };
                    std::ptr::copy_nonoverlapping(
                        px.as_ptr(),
                        data.add((y * pitch + x * px.len() as u32) as usize),
                        px.len(),
                    );
                }
            }
            host.device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES {
                        Type: D3D12_HEAP_TYPE_DEFAULT,
                        ..Default::default()
                    },
                    D3D12_HEAP_FLAG_NONE,
                    &D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                        Width: u64::from(side),
                        Height: side,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        Format: format,
                        SampleDesc: DXGI_SAMPLE_DESC {
                            Count: 1,
                            Quality: 0,
                        },
                        ..Default::default()
                    },
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut texture,
                )
                .unwrap();
            let texture = texture.unwrap();
            let list = host.new_list().unwrap();
            list.list.CopyTextureRegion(
                &D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&texture),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        SubresourceIndex: 0,
                    },
                },
                0,
                0,
                0,
                &D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&upload),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: 0,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                Format: format,
                                Width: side,
                                Height: side,
                                Depth: 1,
                                RowPitch: pitch,
                            },
                        },
                    },
                },
                None,
            );
            list.close();
            host.execute(&[&list]);
            texture
        }
    }
}
