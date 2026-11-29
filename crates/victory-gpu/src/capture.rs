//! Presented frames written to PNG files, to see what reaches the screen:
//! with `VICTORY_CAPTURE=<folder>`, every frame whose number is a power of
//! two (the frames the log reports) is saved as `frame-<n>.png`, at half
//! size. Only in builds with diagnostics.

use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

/// The folder frames go to, if capturing.
pub(crate) fn folder() -> Option<&'static PathBuf> {
    static FOLDER: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    FOLDER
        .get_or_init(|| std::env::var_os("VICTORY_CAPTURE").map(PathBuf::from))
        .as_ref()
}

/// A queued present may ask about an earlier frame after the next request arrives.
#[derive(Default)]
struct RequestedFrames {
    frames: Mutex<BTreeSet<u64>>,
    latest: AtomicU64,
}

impl RequestedFrames {
    fn consume(&self, marker: &Path, presented: u64) -> io::Result<Option<u64>> {
        match std::fs::remove_file(marker) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        }
        // Commands for presented + 1 may already be recording.
        let frame = presented + 2;
        self.frames.lock().unwrap_or_else(|e| e.into_inner()).insert(frame);
        self.latest.fetch_max(frame, Ordering::Release);
        Ok(Some(frame))
    }

    fn contains(&self, frame: u64) -> bool {
        let latest = self.latest.load(Ordering::Acquire);
        if latest == 0 || frame > latest {
            return false;
        }
        frame == latest || self.frames.lock().unwrap_or_else(|e| e.into_inner()).contains(&frame)
    }
}

static REQUESTS: RequestedFrames = RequestedFrames {
    frames: Mutex::new(BTreeSet::new()),
    latest: AtomicU64::new(0),
};

pub(crate) fn poll_request(presented: u64) {
    static MARKER: OnceLock<Option<PathBuf>> = OnceLock::new();
    let marker = MARKER.get_or_init(|| {
        if crate::switch::on("VICTORY_CAPTURE_ON_REQUEST") {
            folder().map(|dir| dir.join("next-frame.request"))
        } else {
            None
        }
    });
    let Some(marker) = marker else { return };
    static NEXT_POLL: Mutex<Option<Instant>> = Mutex::new(None);
    let mut next = NEXT_POLL.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    if next.is_some_and(|due| now < due) {
        return;
    }
    *next = Some(now + Duration::from_millis(250));
    match REQUESTS.consume(marker, presented) {
        Ok(Some(frame)) => tracing::info!(frame, "capturing the requested frame"),
        Ok(None) => {}
        Err(error) => tracing::warn!(path = ?marker, %error, "capture request could not be consumed"),
    }
}

/// Frames listed in `VICTORY_CAPTURE_FRAMES` (comma-separated): saved
/// too, and their draws traced at debug level.
pub(crate) fn listed(n: u64) -> bool {
    if REQUESTS.contains(n) {
        return true;
    }
    static LIST: std::sync::OnceLock<Vec<u64>> = std::sync::OnceLock::new();
    let named = LIST
        .get_or_init(|| {
            let list = std::env::var("VICTORY_CAPTURE_FRAMES").unwrap_or_default();
            list.split(',')
                .filter_map(|f| f.trim().parse().ok())
                .collect()
        })
        .contains(&n);
    // `VICTORY_CAPTURE_WORLD`: also the 2nd and the 6th frame after the first
    // one that ran 500 draws or more (a title's first 3D frames: their
    // numbers depend on how long the menus were shown), and the 30th and
    // the 80th (the title opens with a cutscene made in the
    // engine: later shots of it, in case the first is dark by design).
    //
    // `VICTORY_CAPTURE_WORLD_ALSO` (comma-separated): more frames counted
    // from that first one (the title's blue patches show from
    // about the 118th frame on, when the window's model has arrived and
    // the reflections hold values: none of the four above has them).
    static ALSO: std::sync::OnceLock<Vec<u64>> = std::sync::OnceLock::new();
    let also = ALSO.get_or_init(|| {
        let list = std::env::var("VICTORY_CAPTURE_WORLD_ALSO").unwrap_or_default();
        list.split(',')
            .filter_map(|f| f.trim().parse().ok())
            .collect()
    });
    let first = WORLD.load(std::sync::atomic::Ordering::Relaxed);
    let after = n.wrapping_sub(first);
    named
        || n == F9_FRAME.load(std::sync::atomic::Ordering::Relaxed)
        || first != u64::MAX && ([2, 6, 30, 80].contains(&after) || also.contains(&after) || by_time(n))
}

/// The frame F9 asked for (with a capture folder): treated as listed.
static F9_FRAME: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(u64::MAX);

/// At the present of `frame`, with a capture folder: F9 pressed (our window in front) asks for
/// frame + 2, the first one recorded wholly after the press.
fn poll_f9(frame: u64) {
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_F9};
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    static DOWN: AtomicBool = AtomicBool::new(false);
    if folder().is_none() {
        return;
    }
    // SAFETY: a plain query.
    let down = unsafe { GetAsyncKeyState(i32::from(VK_F9)) } < 0;
    if DOWN.swap(down, Relaxed) || !down {
        return;
    }
    let mut process = 0;
    // SAFETY: plain queries; room for the answer.
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), &mut process) };
    if process == std::process::id() {
        F9_FRAME.store(frame + 2, Relaxed);
        tracing::info!(frame = frame + 2, "F9: this frame and its targets are captured");
    }
}

/// With a capture folder, for the frames [`listed`]: `what` is added to
/// the frame's `frame-<n>-ops.txt`, one line per draw, dispatch, copy or
/// drop in the order recorded (the title records on several threads, so
/// lines of different lists interleave; each names its list). The file
/// says which pass writes which target, to find the pass whose output
/// stays empty.
#[cfg(feature = "diagnostics")]
pub(crate) fn op(list: usize, what: impl FnOnce() -> String) {
    use std::io::Write;
    let frame = crate::queue::presented() + 1;
    if !listed(frame) {
        // Before the world: the last lines are kept, and written out when
        // it starts (`before-world-ops.txt`): what the title drew just
        // before (the title shows a title card there, whose text
        // did not show).
        if world_on() && WORLD.load(std::sync::atomic::Ordering::Relaxed) == u64::MAX {
            // At most 300 lines of a frame: the world's first frame alone
            // (thousands of operations, recorded before it is known to be
            // the world's) pushed everything before it out.
            static IN_FRAME: std::sync::Mutex<(u64, u32)> = std::sync::Mutex::new((0, 0));
            {
                let mut in_frame = IN_FRAME.lock().unwrap_or_else(|e| e.into_inner());
                if in_frame.0 != frame {
                    *in_frame = (frame, 0);
                }
                in_frame.1 += 1;
                if in_frame.1 > 300 {
                    return;
                }
            }
            let what = what();
            let mut ring = RING.lock().unwrap_or_else(|e| e.into_inner());
            if ring.len() >= RING_LINES {
                ring.pop_front();
            }
            ring.push_back(format!("frame {frame} list {list:#x} {what}"));
        }
        return;
    }
    let Some(folder) = folder() else {
        return;
    };
    static FILE: std::sync::Mutex<Option<(u64, u64, std::fs::File)>> = std::sync::Mutex::new(None);
    let what = what();
    let mut file = FILE.lock().unwrap_or_else(|e| e.into_inner());
    if file.as_ref().is_none_or(|f| f.0 != frame) {
        let Ok(made) = std::fs::File::create(folder.join(format!("frame-{frame}-ops.txt"))) else {
            return;
        };
        *file = Some((frame, 0, made));
    }
    if let Some((_, n, f)) = file.as_mut() {
        *n += 1;
        let _ = writeln!(f, "{n} list {list:#x} {what}");
    }
}

/// The last lines of [`op`] before the world.
#[cfg(feature = "diagnostics")]
static RING: std::sync::Mutex<std::collections::VecDeque<String>> =
    std::sync::Mutex::new(std::collections::VecDeque::new());
#[cfg(feature = "diagnostics")]
const RING_LINES: usize = 6000;

/// Whether `VICTORY_CAPTURE_WORLD` is set.
fn world_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_CAPTURE_WORLD").is_some())
}

/// The first frame that ran 500 draws or more (`VICTORY_CAPTURE_WORLD`).
static WORLD: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(u64::MAX);
/// When that frame was presented.
static WORLD_AT: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

/// `VICTORY_CAPTURE_WORLD_SECONDS=<from>,<to>[,<every>]` (with
/// `VICTORY_CAPTURE_WORLD`): also every `every`th frame (1) presented from
/// `from` to `to` seconds after the first frame of 500 draws or more. A
/// cutscene's shot comes at the same time in every run, not at the same
/// frame (the frame count follows the frame rate): the phone in the
/// prologue's cafe, 332 to 334 s after it in runs f-pb and f-m2, at frames
/// 27845 and 25174.
fn by_time(n: u64) -> bool {
    static SPEC: std::sync::OnceLock<Option<(f64, f64, u64)>> = std::sync::OnceLock::new();
    let spec = *SPEC.get_or_init(|| parse_seconds(&std::env::var("VICTORY_CAPTURE_WORLD_SECONDS").ok()?));
    let (Some(spec), Some(at)) = (spec, WORLD_AT.get()) else {
        return false;
    };
    in_window(at.elapsed().as_secs_f64(), n, spec)
}

fn parse_seconds(v: &str) -> Option<(f64, f64, u64)> {
    let mut it = v.split(',');
    let from = it.next()?.trim().parse().ok()?;
    let to = it.next()?.trim().parse().ok()?;
    let every = it.next().and_then(|e| e.trim().parse().ok()).unwrap_or(1u64).max(1);
    Some((from, to, every))
}

fn in_window(seconds: f64, n: u64, (from, to, every): (f64, f64, u64)) -> bool {
    (from..=to).contains(&seconds) && n.is_multiple_of(every)
}

/// At the present of `frame`: the draws run on the host so far.
pub(crate) fn frame_drew(frame: u64, drawn: u64) {
    use std::sync::atomic::Ordering::Relaxed;
    poll_f9(frame);
    static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let before = LAST.swap(drawn, Relaxed);
    if world_on()
        && drawn.saturating_sub(before) >= 500
        && WORLD.compare_exchange(u64::MAX, frame, Relaxed, Relaxed).is_ok()
    {
        let _ = WORLD_AT.set(std::time::Instant::now());
        tracing::info!(frame, "the first frame of 500 draws or more: frames {} and {} are captured", frame + 2, frame + 6);
        #[cfg(feature = "diagnostics")]
        if let Some(folder) = folder() {
            let lines: Vec<String> = std::mem::take(&mut *RING.lock().unwrap_or_else(|e| e.into_inner())).into();
            let _ = std::fs::write(folder.join("before-world-ops.txt"), lines.join("
"));
        }
    }
}

/// Whether frame `n` is saved.
pub(crate) fn wanted(n: u64) -> bool {
    let Some(folder) = folder() else {
        return false;
    };
    // Before the world, with `VICTORY_CAPTURE_WORLD`: every 16th frame too
    // (small pictures of menus, loading screens and title cards).
    let before_world = world_on() && n.is_multiple_of(16) && WORLD.load(std::sync::atomic::Ordering::Relaxed) == u64::MAX;
    // In the world: every 8th frame's picture, a timeline of the opening
    // cutscene (its shots do not fall on the same frame numbers from run to
    // run, so single frames cannot be compared between runs).
    let first = WORLD.load(std::sync::atomic::Ordering::Relaxed);
    let in_world = world_on() && first != u64::MAX && n > first && (n - first).is_multiple_of(8);
    n.is_power_of_two() || listed(n) || before_world || in_world || asked(folder, n)
}

/// A file named `now` in the capture folder asks for the next frame (and
/// is removed), so a tool (`scripts\bench.ps1`) can look at the screen of a
/// title running in the background whenever it wants. The frame asked for
/// stays wanted for every check of it.
fn asked(folder: &std::path::Path, n: u64) -> bool {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static ASKED: AtomicU64 = AtomicU64::new(u64::MAX);
    if ASKED.load(Relaxed) == n {
        return true;
    }
    let now = folder.join("now");
    if now.exists() && std::fs::remove_file(&now).is_ok() {
        ASKED.store(n, Relaxed);
        return true;
    }
    false
}

/// Saves 8-bit RGBA or BGRA rows (`pitch` bytes apart) as frame `n`.
pub(crate) fn save(n: u64, width: u32, height: u32, pitch: usize, bgra: bool, rows: &[u8]) {
    save_as(&format!("frame-{n}"), width, height, pitch, bgra, rows);
}

/// Saves 8-bit RGBA or BGRA rows as `<name>.png`, at half size.
fn save_as(name: &str, width: u32, height: u32, pitch: usize, bgra: bool, rows: &[u8]) {
    let Some(folder) = folder() else { return };
    let (w, h) = ((width / 2).max(1), (height / 2).max(1));
    // Filter byte 0 per row, then RGB of every other pixel of every other row.
    let mut raw = Vec::with_capacity((w as usize * 3 + 1) * h as usize);
    for y in 0..h as usize {
        raw.push(0);
        let row = &rows[(2 * y).min(height as usize - 1) * pitch..];
        for x in 0..w as usize {
            let p = &row[(2 * x).min(width as usize - 1) * 4..][..3];
            if bgra {
                raw.extend([p[2], p[1], p[0]]);
            } else {
                raw.extend_from_slice(p);
            }
        }
    }
    let png = encode(w, h, &raw);
    let path = folder.join(format!("{name}.png"));
    match std::fs::write(&path, png) {
        Ok(()) => tracing::info!(path = %path.display(), "frame saved"),
        Err(e) => tracing::warn!(error = %e, path = %path.display(), "frame not saved"),
    }
}

/// A PNG of `width * height` pixels of 8-bit RGB.
pub(crate) fn png(width: u32, height: u32, rgb: &[u8]) -> Vec<u8> {
    let row = width as usize * 3;
    let mut raw = Vec::with_capacity((row + 1) * height as usize);
    for line in rgb.chunks_exact(row.max(1)) {
        raw.push(0);
        raw.extend_from_slice(line);
    }
    encode(width, height, &raw)
}

/// A PNG of rows of RGB, each behind its filter byte ([`crate::screenshot`]
/// writes them).
fn encode(w: u32, h: u32, raw: &[u8]) -> Vec<u8> {
    crate::screenshot::encode_png(w, h, raw)
}

/// Records a copy of `texture` (in the copy-source state) into a
/// readback buffer.
pub(crate) fn read_back(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList,
    texture: &ID3D12Resource,
) -> Option<(ID3D12Resource, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)> {
    read_back_of(device, list, texture, 0)
}

/// As [`read_back`], of subresource `sub` (the stencil plane of a
/// one-level, one-slice depth-stencil texture is subresource 1).
fn read_back_of(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList,
    texture: &ID3D12Resource,
    sub: u32,
) -> Option<(ID3D12Resource, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)> {
    crate::screenshot::read_back(device, list, texture, sub)
}

/// Saves a frame read back by [`read_back`]: 8-bit color as it is, and
/// 10:10:10:2 color (the HDR10 swap chain's buffers, or the title's own
/// 10-bit plane) brought to 8-bit first ([`ten_bit_rows`]). `pq` is the
/// caller's word for what was read: PQ on Rec.2020 (a frame composed for
/// the HDR10 output, or a title plane read as `hdr::Space::Pq2020`), else
/// plain 10-bit codes. The caller knows it; the format alone does not say.
pub(crate) fn save_read_back(
    frame: u64,
    buffer: &ID3D12Resource,
    footprint: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    pq: bool,
) {
    let f = footprint.Footprint;
    // (BGRA order, 10:10:10:2 words)
    let (bgra, ten_bit) = match f.Format {
        DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB => (false, false),
        DXGI_FORMAT_B8G8R8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB => (true, false),
        DXGI_FORMAT_R10G10B10A2_TYPELESS | DXGI_FORMAT_R10G10B10A2_UNORM | DXGI_FORMAT_R10G10B10A2_UINT => {
            (false, true)
        }
        other => {
            tracing::warn!(format = other.0, "frame not saved: not 8-bit or 10:10:10:2 color");
            return;
        }
    };
    let (width, height, pitch) = (f.Width as usize, f.Height as usize, f.RowPitch as usize);
    // a footprint that cannot hold its own rows would read past the mapping
    if width == 0 || height == 0 || pitch < width * 4 {
        tracing::warn!(width, height, pitch, "frame not saved: an empty or short footprint");
        return;
    }
    // What the read-back buffer holds (`read_back_of` sizes it by the
    // footprint's total): every row at its pitch but the last, which ends
    // with its own pixels, not the padding after them. A slice of
    // `pitch * height` would run past the buffer by that padding whenever
    // the pitch is wider than a row (3440 pixels of 10:10:10:2 are 13760
    // bytes on a 13824-byte pitch).
    let len = pitch * (height - 1) + width * 4;
    let mut data = std::ptr::null_mut();
    // SAFETY: the copy finished (every submission is waited for); the
    // mapping spans the footprint's rows, the last without its padding.
    unsafe {
        if buffer.Map(0, None, Some(&mut data)).is_err() {
            return;
        }
        if data.is_null() {
            buffer.Unmap(0, None);
            return;
        }
        let rows = std::slice::from_raw_parts(data.cast::<u8>(), len);
        if ten_bit {
            // The PNG writer takes 8-bit rows, so a 10-bit frame is turned
            // into a buffer of ours first. Diagnostics only, and the bytes
            // were read back already: this is the one pass over them.
            let eight = ten_bit_rows(rows, width, height, pitch, pq);
            save(frame, f.Width, f.Height, width * 4, false, &eight);
        } else {
            save(frame, f.Width, f.Height, pitch, bgra, rows);
        }
        buffer.Unmap(0, None);
    }
}

/// The 1024 codes of a 10-bit PQ channel as absolute nits (SMPTE ST 2084,
/// `hdr::pq_decode`), worked out once: a saved frame then costs a lookup
/// per channel in place of two powers.
fn pq_nits() -> &'static [f32; 1024] {
    static NITS: std::sync::OnceLock<[f32; 1024]> = std::sync::OnceLock::new();
    NITS.get_or_init(|| std::array::from_fn(|code| crate::hdr::pq_decode(code as f64 / 1023.0) as f32))
}

/// One 10:10:10:2 word (red in the low bits, as the card stores it) as
/// 8-bit RGBA. Not `pq`: the top eight bits of each channel. `pq`: the
/// way the composer brings an HDR picture down to an SDR output, so a
/// saved HDR10 frame looks as that output would show it: the code's nits
/// (`nits`, [`pq_nits`]), Rec.2020 to Rec.709 (`hdr::P2020_TO_P709`),
/// divided by `paper` (the paper white lands on SDR white), the SDR
/// shoulder (`hdr::sdr_shoulder`) and the 2.2 curve. Colours outside
/// Rec.709 come out of the matrix with a negative channel, which is cut
/// at 0.
fn ten_bit_rgba(word: u32, pq: bool, nits: &[f32; 1024], paper: f64) -> [u8; 4] {
    let codes = [word & 0x3ff, word >> 10 & 0x3ff, word >> 20 & 0x3ff];
    if !pq {
        let [r, g, b] = codes.map(|c| (c >> 2) as u8);
        return [r, g, b, 255];
    }
    // a white that is not a positive number would make every pixel NaN: the default reference white then
    let paper = if paper.is_finite() && paper > 0.0 { paper } else { 203.0 };
    let light = codes.map(|c| f64::from(nits[c as usize]) / paper);
    let m = &crate::hdr::P2020_TO_P709;
    let [r, g, b] = [0, 1, 2].map(|row| {
        let v = m[row][0] * light[0] + m[row][1] * light[1] + m[row][2] * light[2];
        let shown = crate::hdr::sdr_shoulder(v.max(0.0)).powf(1.0 / 2.2);
        // (the card's UNORM writes round to the nearest code)
        (shown * 255.0).round().clamp(0.0, 255.0) as u8
    });
    [r, g, b, 255]
}

/// `height` rows of 10:10:10:2 words, `pitch` bytes apart, as tightly
/// packed 8-bit RGBA rows ([`ten_bit_rgba`]). The rows are split into
/// bands, one thread each: a 5120x1440 frame is 7.4 million pixels with an
/// exponential and a power per channel. The caller checked that `pitch`
/// holds `width` words; a short `rows` leaves the rest black.
fn ten_bit_rows(rows: &[u8], width: usize, height: usize, pitch: usize, pq: bool) -> Vec<u8> {
    let row_out = width * 4;
    let mut out = vec![0u8; row_out * height];
    if row_out == 0 || height == 0 {
        return out;
    }
    let nits = pq_nits();
    let paper = f64::from(crate::hdr::paper_white_nits());
    // one band per core, at least 64 rows each (fewer rows are not worth a thread)
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    let band_rows = height.div_ceil(threads).max(64);
    std::thread::scope(|scope| {
        for (band, part) in out.chunks_mut(band_rows * row_out).enumerate() {
            scope.spawn(move || {
                for (i, line) in part.chunks_exact_mut(row_out).enumerate() {
                    let y = band * band_rows + i;
                    // a short mapping leaves the rest of the picture black, never a read past it
                    let Some(src) = rows.get(y * pitch..y * pitch + row_out) else {
                        return;
                    };
                    for (pixel, word) in line.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
                        let word = u32::from_le_bytes([word[0], word[1], word[2], word[3]]);
                        pixel.copy_from_slice(&ten_bit_rgba(word, pq, nits, paper));
                    }
                }
            });
        }
    });
    out
}

/// Saved frames go ahead with their present (`VICTORY_CAPTURE_AHEAD=1`, off
/// until it wins an A/B; unset: the present thread sends a list of its own,
/// waits for the card and writes the PNG, a drain every saved frame). A
/// thread of ours writes the picture once the present's submission finished.
pub(crate) fn ahead() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_CAPTURE_AHEAD").is_some_and(|v| v == "1"))
}

/// Saves frame `frame`, read back into `buffer`, once submission `flown` has
/// finished (0: it has).
pub(crate) fn save_after(
    frame: u64,
    buffer: ID3D12Resource,
    footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    flown: u64,
    pq: bool,
) {
    type Job = (u64, ID3D12Resource, D3D12_PLACED_SUBRESOURCE_FOOTPRINT, u64, bool);
    static THREAD: std::sync::OnceLock<Option<std::sync::mpsc::Sender<Job>>> = std::sync::OnceLock::new();
    let to = THREAD.get_or_init(|| {
        let (to, from) = std::sync::mpsc::channel::<Job>();
        let saver = move || {
            while let Ok((frame, buffer, footprint, flown, pq)) = from.recv() {
                while crate::host::submissions().1 < flown {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                save_read_back(frame, &buffer, &footprint, pq);
            }
        };
        std::thread::Builder::new().name("frame saver".into()).spawn(saver).ok().map(|_| to)
    });
    match to {
        Some(to) => {
            let _ = to.send((frame, buffer, footprint, flown, pq));
        }
        None => {
            while crate::host::submissions().1 < flown {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            save_read_back(frame, &buffer, &footprint, pq);
        }
    }
}

/// With `VICTORY_DUMP_TARGETS` set: title textures the frames listed in
/// `VICTORY_CAPTURE_FRAMES` render to or write, in first-use order, saved
/// at that frame's present as `frame-<n>-<i>-<resource>-<w>x<h>-f<format>.png`
/// (what each holds at the end of the frame; formats normalized to show
/// structure: floats scaled by their largest value, depth by its range).
/// The host copies are held: the title may release a target before the
/// frame is presented.
static TARGETS: std::sync::Mutex<Vec<(usize, std::sync::Arc<crate::resource::HostTexture>)>> =
    std::sync::Mutex::new(Vec::new());

fn dump_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| folder().is_some() && crate::switch::on("VICTORY_DUMP_TARGETS"))
}

/// Notes a title texture the frame being built renders to or writes.
pub(crate) fn note_target(resource: crate::object::This) {
    if resource.is_null() || !dump_on() || !listed(crate::queue::presented() + 1) {
        return;
    }
    let mut targets = TARGETS.lock().unwrap_or_else(|e| e.into_inner());
    if !targets.iter().any(|&(r, _)| r == resource as usize)
        && let Some(copy) = crate::resource::host_copy(resource)
    {
        targets.push((resource as usize, copy));
    }
}

/// A texture of ours the frame hands to NVIDIA (Ray Reconstruction's
/// three guides), kept by name for the same frames as [`TARGETS`] and
/// saved after the title's as `frame-<n>-rr-<name>-<w>x<h>-f<format>.png`.
/// Held here: the guide pass may put a set of another size in its place
/// before the frame is presented.
struct Own {
    name: &'static str,
    texture: ID3D12Resource,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Own {}

static OWN: std::sync::Mutex<Vec<Own>> = std::sync::Mutex::new(Vec::new());

/// The state our textures are in at every submission boundary, and so at
/// the dump: the guide pass records the move back to it in the list that
/// writes them, and Streamline leaves tagged inputs in the state they were
/// given in.
const OWN_STATE: u32 = 0x40;

/// Notes a texture of ours the frame being built gives NVIDIA, once per
/// name (the first recording of the frame is the one kept).
pub(crate) fn note_own(name: &'static str, texture: &ID3D12Resource) {
    if !dump_on() || !listed(crate::queue::presented() + 1) {
        return;
    }
    let mut own = OWN.lock().unwrap_or_else(|e| e.into_inner());
    if !own.iter().any(|o| o.name == name) {
        own.push(Own { name, texture: texture.clone() });
    }
}

/// At the present of frame `frame`: saves the noted targets, then ours.
pub(crate) fn dump_targets(frame: u64) {
    use std::sync::atomic::Ordering::Relaxed;
    let targets = std::mem::take(&mut *TARGETS.lock().unwrap_or_else(|e| e.into_inner()));
    // taken with the title's, so a frame without a host does not leave ours for the next
    let own = std::mem::take(&mut *OWN.lock().unwrap_or_else(|e| e.into_inner()));
    let Some(host) = crate::host::host() else { return };
    for (i, (resource, copy)) in targets.iter().enumerate() {
        let texture = &copy.texture;
        // SAFETY: a live resource.
        let d = unsafe { texture.GetDesc() };
        if d.SampleDesc.Count > 1 || d.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D {
            continue;
        }
        // Every submission has run; the dump's list moves it there and back.
        let state = copy.state.load(Relaxed);
        dump_one(host, texture, state, frame, i, *resource as crate::object::This, &d, None);
    }
    for (i, o) in own.iter().enumerate() {
        // SAFETY: a live resource (held by the entry).
        let d = unsafe { o.texture.GetDesc() };
        if d.SampleDesc.Count > 1 || d.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D {
            continue;
        }
        dump_one(host, &o.texture, OWN_STATE, frame, i, std::ptr::null(), &d, Some(o.name));
    }
}

/// Reads one texture back and saves it. `own` names a texture of ours
/// (its files are named by it, and pictured by [`own_pictures`]); `None` is
/// a title target, named by `i` and `resource`.
#[allow(clippy::too_many_arguments)]
fn dump_one(
    host: &crate::host::Host,
    texture: &ID3D12Resource,
    state: u32,
    frame: u64,
    i: usize,
    resource: crate::object::This,
    d: &D3D12_RESOURCE_DESC,
    own: Option<&'static str>,
) {
    let Ok(list) = host.new_list() else { return };
    let state = D3D12_RESOURCE_STATES(crate::host::legal_state(texture, state) as i32);
    let copy = D3D12_RESOURCE_STATE_COPY_SOURCE;
    // SAFETY: an open list of ours and a live texture.
    let read = unsafe {
        if state != copy {
            crate::barstat::rb(&list.list, &[crate::host::transition(texture, state, copy)]);
        }
        let read = read_back(&host.device, &list.list, texture);
        // The stencil plane of a depth-stencil target, which the title's
        // lighting reads (material class in the low bits; 0x08 "inside a
        // room", which the lamps of a room are multiplied by): the plane
        // after the depth plane of a one-level, one-slice texture.
        let stencil = (matches!(d.Format.0, 19..=22 | 44..=47)
            && d.MipLevels == 1
            && d.DepthOrArraySize == 1)
            .then(|| read_back_of(&host.device, &list.list, texture, 1))
            .flatten();
        if state != copy {
            crate::barstat::rb(&list.list, &[crate::host::transition(texture, copy, state)]);
        }
        (read, stencil)
    };
    let (read, stencil) = read;
    list.close();
    host.execute(&[&list]);
    if let Some((buffer, footprint)) = stencil {
        stencil_values(&buffer, &footprint, frame, resource);
    }
    let Some((buffer, footprint)) = read else { return };
    let f = footprint.Footprint;
    let mut data = std::ptr::null_mut();
    // SAFETY: the copy finished; the mapping spans the footprint's rows.
    unsafe {
        if buffer.Map(0, None, Some(&mut data)).is_err() {
            return;
        }
        let pitch = f.RowPitch as usize;
        let rows = std::slice::from_raw_parts(data.cast::<u8>(), pitch * f.Height as usize);
        // A 24-bit depth plane comes back as 32-bit words: which depth values
        // (low 24 bits) and which top bytes it holds, the most common first.
        if matches!(d.Format.0, 44..=47) {
            let mut depths = std::collections::HashMap::<u32, u32>::new();
            let mut tops = std::collections::HashMap::<u32, u32>::new();
            for y in 0..f.Height as usize {
                for x in 0..f.Width as usize {
                    let at = y * pitch + x * 4;
                    let w = u32::from_le_bytes(rows[at..at + 4].try_into().unwrap_or([0; 4]));
                    *depths.entry(w & 0xff_ffff).or_default() += 1;
                    *tops.entry(w >> 24).or_default() += 1;
                }
            }
            let most = |m: std::collections::HashMap<u32, u32>| {
                let mut v: Vec<(u32, u32)> = m.into_iter().collect();
                v.sort_by_key(|e| std::cmp::Reverse(e.1));
                (v.len(), v.into_iter().take(12).collect::<Vec<_>>())
            };
            tracing::info!(?resource, depths = ?most(depths), top_bytes = ?most(tops), "24-bit depth plane values (value, texels)");
        }
        let (format, width, height) = (f.Format.0 as u32, f.Width as usize, f.Height as usize);
        let name = format!(
            "frame-{frame}-{i:02}-{resource:?}-{}x{}-f{}",
            d.Width, d.Height, d.Format.0
        );
        // `VICTORY_DUMP_RAW=1`: the rows as read back too (`<name>-pitch<p>.raw`), for the values the
        // PNG's normalization hides; targets up to 1500 texels wide (the title's, not ours).
        if own.is_none()
            && f.Width <= 1500
            && std::env::var_os("VICTORY_DUMP_RAW").is_some_and(|v| v == "1")
            && let Some(folder) = folder()
        {
            let _ = std::fs::write(folder.join(format!("{name}-pitch{pitch}.raw")), rows);
        }
        if let Some(own) = own {
            // Ours: pictured for what each holds, with a line of its values.
            let name = format!("frame-{frame}-rr-{own}-{}x{}-f{}", d.Width, d.Height, d.Format.0);
            match own_pictures(own, format, width, height, pitch, rows, frame) {
                Some(pictures) => {
                    for (suffix, rgba) in pictures {
                        save_as(&format!("{name}{suffix}"), f.Width, f.Height, width * 4, false, &rgba);
                    }
                }
                None => tracing::info!(format, texture = own, "texture of ours not dumped: format"),
            }
        } else if let Some(rgba) = to_rgba(format, width, height, pitch, rows) {
            save_as(&name, f.Width, f.Height, width * 4, false, &rgba);
            // The alpha of 8-bit colour, motion vectors with their sign.
            if let Some((suffix, rgba)) = extra_picture(format, width, height, pitch, rows) {
                save_as(&format!("{name}{suffix}"), f.Width, f.Height, width * 4, false, &rgba);
            }
        } else {
            tracing::info!(format = f.Format.0, ?resource, "target not dumped: format");
        }
        buffer.Unmap(0, None);
    }
}

/// Logs which values a stencil plane read back by [`read_back_of`] holds
/// (the most common first), how many texels have each of its bits, and the
/// box of the texels with bit 3 (0x08).
fn stencil_values(
    buffer: &ID3D12Resource,
    footprint: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    frame: u64,
    resource: crate::object::This,
) {
    let f = footprint.Footprint;
    let (w, h, pitch) = (f.Width as usize, f.Height as usize, f.RowPitch as usize);
    let mut data = std::ptr::null_mut();
    // SAFETY: the copy finished; the mapping spans the footprint's rows of
    // one byte a texel, the last row without its padding.
    unsafe {
        if h == 0 || w == 0 || buffer.Map(0, None, Some(&mut data)).is_err() {
            return;
        }
        let rows = std::slice::from_raw_parts(data.cast::<u8>(), pitch * (h - 1) + w);
        let mut values = [0u32; 256];
        let mut bits = [0u32; 8];
        // Left, top, right, bottom of the texels with bit 3.
        let mut inside = [u32::MAX, u32::MAX, 0, 0];
        for y in 0..h {
            for (x, &v) in rows[y * pitch..y * pitch + w].iter().enumerate() {
                values[usize::from(v)] += 1;
                for (bit, count) in bits.iter_mut().enumerate() {
                    *count += u32::from(v >> bit & 1);
                }
                if v & 8 != 0 {
                    inside = [
                        inside[0].min(x as u32),
                        inside[1].min(y as u32),
                        inside[2].max(x as u32),
                        inside[3].max(y as u32),
                    ];
                }
            }
        }
        let mut most: Vec<(usize, u32)> = values
            .iter()
            .copied()
            .enumerate()
            .filter(|v| v.1 != 0)
            .collect();
        most.sort_by_key(|v| std::cmp::Reverse(v.1));
        most.truncate(16);
        tracing::info!(
            frame,
            ?resource,
            width = w,
            height = h,
            values = ?most,
            texels_with_bit = ?bits,
            bit3_box = ?inside,
            "stencil plane values (value, texels)"
        );
        buffer.Unmap(0, None);
    }
}

/// A value in [0, 1] as a byte, rounded (NaN as 0, values outside cut).
fn unit_byte(v: f32) -> u8 {
    if v.is_nan() {
        return 0;
    }
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// A linear value through the sRGB curve, as a byte: only for viewing (the
/// texture's data stays linear; the picture is encoded so a viewer shows
/// dark colours as they would look, not crushed to black).
fn srgb_byte(linear: f32) -> u8 {
    if linear.is_nan() {
        return 0;
    }
    let c = linear.clamp(0.0, 1.0);
    unit_byte(if c <= 0.003_130_8 { c * 12.92 } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 })
}

/// The sky's defaults the guide pass writes in our two albedo textures
/// (NVIDIA's guide, 3.4.1 to 3.4.4: albedo 0.5, specular albedo 0), so
/// their statistics are of surfaces; a surface of exactly that colour is
/// counted with the sky.
fn sky_default(name: &str) -> [f32; 3] {
    if name == "albedo" { [0.5; 3] } else { [0.0; 3] }
}

/// What the dump of the normal-roughness guide counts: texels with a zero
/// normal (the sky), with a length within 0.02 of 1, with any other length,
/// and with a value that is not a number; the roughness (w) of the texels
/// with a normal.
#[derive(Debug, Default, PartialEq)]
struct NormalCounts {
    sky: usize,
    unit: usize,
    other: usize,
    non_finite: usize,
    rough_low: f32,
    rough_sum: f64,
    rough_high: f32,
}

/// RGBA16F rows of our normal-roughness guide as two pictures: the normal
/// as colour (n * 0.5 + 0.5, cut to [0, 1]; the sky's zero normal black,
/// apart from any normal), and the roughness as grey (0 to 1, unscaled).
fn normal_pictures(w: usize, h: usize, pitch: usize, rows: &[u8]) -> (Vec<u8>, Vec<u8>, NormalCounts) {
    let (mut rgb, mut alpha) = (Vec::with_capacity(w * h * 4), Vec::with_capacity(w * h * 4));
    let mut counts = NormalCounts { rough_low: f32::MAX, rough_high: f32::MIN, ..Default::default() };
    for y in 0..h {
        for x in 0..w {
            // a short read leaves the rest black, never a read past it
            let Some(b) = rows.get(y * pitch + x * 8..y * pitch + x * 8 + 8) else {
                rgb.extend([0, 0, 0, 255]);
                alpha.extend([0, 0, 0, 255]);
                continue;
            };
            let t = [0, 1, 2, 3].map(|i| half(u16::from_le_bytes([b[2 * i], b[2 * i + 1]])));
            let rough = unit_byte(t[3]);
            alpha.extend([rough, rough, rough, 255]);
            if t.iter().any(|c| !c.is_finite()) {
                counts.non_finite += 1;
                rgb.extend([0, 0, 0, 255]);
                continue;
            }
            let length = (t[0] * t[0] + t[1] * t[1] + t[2] * t[2]).sqrt();
            if length == 0.0 {
                counts.sky += 1;
                rgb.extend([0, 0, 0, 255]);
                continue;
            }
            if (length - 1.0).abs() <= 0.02 {
                counts.unit += 1;
            } else {
                counts.other += 1;
            }
            counts.rough_low = counts.rough_low.min(t[3]);
            counts.rough_high = counts.rough_high.max(t[3]);
            counts.rough_sum += f64::from(t[3]);
            rgb.extend([unit_byte(t[0] * 0.5 + 0.5), unit_byte(t[1] * 0.5 + 0.5), unit_byte(t[2] * 0.5 + 0.5), 255]);
        }
    }
    (rgb, alpha, counts)
}

/// What the dump of an albedo guide counts: texels at the sky's default,
/// texels with a value that is not a number, and per channel the lowest,
/// the sum and the highest of the others (`counted` of them).
#[derive(Debug, Default, PartialEq)]
struct ColourCounts {
    sky_default: usize,
    non_finite: usize,
    counted: usize,
    low: [f32; 3],
    sum: [f64; 3],
    high: [f32; 3],
}

/// R11G11B10F rows of one of our albedo guides as a picture through the
/// sRGB curve ([`srgb_byte`]), with its counts (`sky`: the default the
/// guide pass writes there, [`sky_default`]).
fn colour_picture(w: usize, h: usize, pitch: usize, rows: &[u8], sky: [f32; 3]) -> (Vec<u8>, ColourCounts) {
    let mut rgb = Vec::with_capacity(w * h * 4);
    let mut counts = ColourCounts { low: [f32::MAX; 3], high: [f32::MIN; 3], ..Default::default() };
    for y in 0..h {
        for x in 0..w {
            let Some(b) = rows.get(y * pitch + x * 4..y * pitch + x * 4 + 4) else {
                rgb.extend([0, 0, 0, 255]);
                continue;
            };
            let v = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            let c = [small_float(v & 0x7ff, 6), small_float(v >> 11 & 0x7ff, 6), small_float(v >> 22, 5)];
            rgb.extend([srgb_byte(c[0]), srgb_byte(c[1]), srgb_byte(c[2]), 255]);
            if c.iter().any(|c| !c.is_finite()) {
                counts.non_finite += 1;
            } else if c == sky {
                counts.sky_default += 1;
            } else {
                counts.counted += 1;
                for k in 0..3 {
                    counts.low[k] = counts.low[k].min(c[k]);
                    counts.high[k] = counts.high[k].max(c[k]);
                    counts.sum[k] += f64::from(c[k]);
                }
            }
        }
    }
    (rgb, counts)
}

/// Our texture `name` of `format`, read back as `rows`, as the pictures to
/// save (each with the suffix after the file's name), with one line of its
/// values in the log. `None` for a format none of ours has.
fn own_pictures(
    name: &str,
    format: u32,
    w: usize,
    h: usize,
    pitch: usize,
    rows: &[u8],
    frame: u64,
) -> Option<Vec<(&'static str, Vec<u8>)>> {
    match format {
        // R16G16B16A16_FLOAT: the normal and the roughness
        10 => {
            let (rgb, alpha, c) = normal_pictures(w, h, pitch, rows);
            let surface = c.unit + c.other;
            let unit_percent_of_surface = c.unit as f64 * 100.0 / surface.max(1) as f64;
            let (low, high) = if surface > 0 { (c.rough_low, c.rough_high) } else { (0.0, 0.0) };
            tracing::info!(
                frame,
                texture = name,
                width = w,
                height = h,
                sky = c.sky,
                unit = c.unit,
                other = c.other,
                non_finite = c.non_finite,
                unit_percent_of_surface,
                roughness_low = low,
                roughness_mean = c.rough_sum / surface.max(1) as f64,
                roughness_high = high,
                "Ray Reconstruction guide values (sky: a zero normal; unit: a length within 0.02 of 1; roughness of the texels with a normal)"
            );
            Some(vec![("", rgb), ("-alpha", alpha)])
        }
        // R11G11B10_FLOAT: an albedo
        26 => {
            let (rgb, c) = colour_picture(w, h, pitch, rows, sky_default(name));
            let n = c.counted.max(1) as f64;
            let (low, high) = if c.counted > 0 { (c.low, c.high) } else { ([0.0; 3], [0.0; 3]) };
            tracing::info!(
                frame,
                texture = name,
                width = w,
                height = h,
                sky_default = c.sky_default,
                non_finite = c.non_finite,
                counted = c.counted,
                low = ?low,
                mean = ?c.sum.map(|s| s / n),
                high = ?high,
                "Ray Reconstruction guide values (linear; per channel over the texels not at the sky's default)"
            );
            Some(vec![("", rgb)])
        }
        _ => None,
    }
}

/// A second picture of a title target beside [`to_rgba`]'s, with the
/// suffix after the file's name: of 8-bit colour (27..=32) the alpha byte
/// as grey (`-alpha`: a material's fourth part lives there); of two half
/// floats (33..=34, the motion vectors) each value over the largest
/// magnitude of either channel, at mid-grey for 0 (`-signed`: the plain
/// picture cuts negatives to black; one scale for both keeps a direction's
/// proportions), blue at mid-grey. `None` for other formats.
fn extra_picture(format: u32, w: usize, h: usize, pitch: usize, rows: &[u8]) -> Option<(&'static str, Vec<u8>)> {
    let texel = |x: usize, y: usize, n: usize| rows.get(y * pitch + x * n..y * pitch + x * n + n);
    let mut out = Vec::with_capacity(w * h * 4);
    match format {
        27..=32 => {
            for y in 0..h {
                for x in 0..w {
                    let a = texel(x, y, 4).map_or(0, |p| p[3]);
                    out.extend([a, a, a, 255]);
                }
            }
            Some(("-alpha", out))
        }
        33..=34 => {
            let pair = |x: usize, y: usize| {
                texel(x, y, 4).map_or([0.0; 2], |b| [half(u16::from_le_bytes([b[0], b[1]])), half(u16::from_le_bytes([b[2], b[3]]))])
            };
            // the largest finite magnitude of either channel
            let mut largest = 0.0f32;
            for y in 0..h {
                for x in 0..w {
                    for v in pair(x, y) {
                        if v.is_finite() {
                            largest = largest.max(v.abs());
                        }
                    }
                }
            }
            tracing::info!(format, largest, "target values as signed: the largest magnitude of either channel is the picture's full scale");
            let scale = largest.max(1e-20);
            for y in 0..h {
                for x in 0..w {
                    let [r, g] = pair(x, y).map(|v| unit_byte(v / scale * 0.5 + 0.5));
                    out.extend([r, g, 128, 255]);
                }
            }
            Some(("-signed", out))
        }
        _ => None,
    }
}

fn half(h: u16) -> f32 {
    let (sign, exp, man) = ((h >> 15) as u32, ((h >> 10) & 0x1f) as i32, (h & 0x3ff) as f32);
    let v = match exp {
        0 => man * 2f32.powi(-24),
        31 => f32::INFINITY,
        e => (1.0 + man / 1024.0) * 2f32.powi(e - 15),
    };
    if sign == 1 { -v } else { v }
}

/// A float packed in `bits` with a 5-bit exponent and `man` mantissa bits
/// (the 11- and 10-bit floats of R11G11B10).
fn small_float(bits: u32, man: u32) -> f32 {
    let (exp, m) = ((bits >> man) & 0x1f, (bits & ((1 << man) - 1)) as f32);
    match exp {
        0 => m / (1 << man) as f32 * 2f32.powi(-14),
        31 => f32::INFINITY,
        e => (1.0 + m / (1 << man) as f32) * 2f32.powi(e as i32 - 15),
    }
}

/// Rows of a host format as 8-bit RGBA: 8-bit color as is, everything else
/// as channel values scaled so the largest finite one is white (single
/// channels: lowest black, highest white, as grey). `None` for formats not
/// handled.
fn to_rgba(format: u32, w: usize, h: usize, pitch: usize, rows: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(w * h * 4);
    let px = |x: usize, y: usize, n: usize| &rows[y * pitch + x * n..][..n];
    let u16_at = |b: &[u8], i: usize| u16::from_le_bytes([b[2 * i], b[2 * i + 1]]);
    let i16_at = |b: &[u8], i: usize| i16::from_le_bytes([b[2 * i], b[2 * i + 1]]);
    let u32_at = |b: &[u8], i: usize| u32::from_le_bytes(b[4 * i..4 * i + 4].try_into().unwrap_or([0; 4]));
    // Channel values as floats, then scaled.
    type Decode = Box<dyn Fn(&[u8]) -> [f32; 3]>;
    let (n, decode): (usize, Decode) = match format {
        27..=32 => {
            for y in 0..h {
                for x in 0..w {
                    let p = px(x, y, 4);
                    out.extend([p[0], p[1], p[2], 255]);
                }
            }
            return Some(out);
        }
        // B8G8R8A8 and B8G8R8X8 (89 is R10G10B10_XR_BIAS_A2, below).
        87 | 88 | 90..=93 => {
            for y in 0..h {
                for x in 0..w {
                    let p = px(x, y, 4);
                    out.extend([p[2], p[1], p[0], 255]);
                }
            }
            return Some(out);
        }
        23..=25 | 89 => (4, Box::new(move |b| {
            let v = u32_at(b, 0);
            [(v & 0x3ff) as f32, (v >> 10 & 0x3ff) as f32, (v >> 20 & 0x3ff) as f32]
        })),
        26 => (4, Box::new(move |b| {
            let v = u32_at(b, 0);
            [small_float(v & 0x7ff, 6), small_float(v >> 11 & 0x7ff, 6), small_float(v >> 22, 5)]
        })),
        9..=10 => (8, Box::new(move |b| [half(u16_at(b, 0)), half(u16_at(b, 1)), half(u16_at(b, 2))])),
        11 | 12 => (8, Box::new(move |b| [0, 1, 2].map(|i| f32::from(u16_at(b, i))))),
        13 | 14 => (8, Box::new(move |b| [0, 1, 2].map(|i| f32::from(i16_at(b, i))))),
        33..=34 => (4, Box::new(move |b| [half(u16_at(b, 0)), half(u16_at(b, 1)), 0.0])),
        1..=2 => (16, Box::new(move |b| {
            [0, 1, 2].map(|i| f32::from_bits(u32_at(b, i)))
        })),
        15..=16 => (8, Box::new(move |b| [f32::from_bits(u32_at(b, 0)), f32::from_bits(u32_at(b, 1)), 0.0])),
        35 | 36 => (4, Box::new(move |b| [f32::from(u16_at(b, 0)), f32::from(u16_at(b, 1)), 0.0])),
        37 | 38 => (4, Box::new(move |b| [f32::from(i16_at(b, 0)), f32::from(i16_at(b, 1)), 0.0])),
        48..=52 => (2, Box::new(move |b| [f32::from(b[0]), f32::from(b[1]), 0.0])),
        // Single channels (and depth planes): shown as grey.
        39..=43 => (4, Box::new(move |b| [f32::from_bits(u32_at(b, 0)); 3])),
        19..=22 => (8, Box::new(move |b| [f32::from_bits(u32_at(b, 0)); 3])),
        44..=47 => (4, Box::new(move |b| [(u32_at(b, 0) & 0xff_ffff) as f32; 3])),
        53..=54 => (2, Box::new(move |b| [half(u16_at(b, 0)); 3])),
        55..=59 => (2, Box::new(move |b| [f32::from(u16_at(b, 0)); 3])),
        60..=65 => (1, Box::new(move |b| [f32::from(b[0]); 3])),
        _ => return None,
    };
    let values: Vec<[f32; 3]> = (0..h)
        .flat_map(|y| (0..w).map(move |x| (x, y)))
        .map(|(x, y)| decode(px(x, y, n)))
        .collect();
    let grey = matches!(format, 19..=22 | 39..=47 | 53..=65);
    let finite = values.iter().flatten().copied().filter(|v| v.is_finite());
    let (low, high) = if grey {
        finite.fold((f32::MAX, f32::MIN), |(l, h), v| (l.min(v), h.max(v)))
    } else {
        (0.0, finite.fold(0.0f32, f32::max))
    };
    let range = (high - low).max(1e-20);
    // How much of the target holds anything: a lit scene and one bright
    // lamp on black have the same highest value.
    let above = values.iter().filter(|v| v.iter().any(|c| c.is_finite() && *c > low)).count();
    let nonzero_percent = above as f32 * 100.0 / values.len().max(1) as f32;
    tracing::info!(format, low, high, nonzero_percent, "target values");
    // Small float colour targets (the 1x1 luminance and exposure targets):
    // every texel's four channels as numbers. The picture has no alpha and
    // eight bits a channel.
    if matches!(format, 1..=2 | 9..=10) && w * h <= 16 {
        for y in 0..h {
            for x in 0..w {
                let b = px(x, y, n);
                let texel: [f32; 4] = if n == 16 {
                    [0, 1, 2, 3].map(|i| f32::from_bits(u32_at(b, i)))
                } else {
                    [0, 1, 2, 3].map(|i| half(u16_at(b, i)))
                };
                tracing::info!(format, x, y, ?texel, "target texel");
            }
        }
    }
    // R32_UINT targets hold packed light (the title reads them back as
    // R9G9B9E5): as floats their low, high and share above the lowest say
    // nothing. How many texels hold any bit, and the highest channel value
    // of the packed reading.
    if format == 42 {
        let (mut set, mut packed_high) = (0usize, 0f32);
        for y in 0..h {
            for x in 0..w {
                let v = u32_at(px(x, y, 4), 0);
                set += usize::from(v != 0);
                let scale = 2f32.powi((v >> 27) as i32 - 24);
                for k in 0..3 {
                    packed_high = packed_high.max((v >> (9 * k) & 0x1ff) as f32 * scale);
                }
            }
        }
        let nonzero_bits_percent = set as f32 * 100.0 / (w * h).max(1) as f32;
        tracing::info!(format, nonzero_bits_percent, packed_high, "target values as packed light");
        // The same words as plain numbers, by class. Tables of indices and
        // masks say nothing as floats or as packed light: in the title's
        // shadow-mask table 0 is a block in full shadow, a word up to 255
        // one value for the block, above that a block of the atlas, and all
        // ones a texel never written.
        let mut classes = [0usize; 6];
        let mut highest_below_ones = 0u32;
        for y in 0..h {
            for x in 0..w {
                let v = u32_at(px(x, y, 4), 0);
                classes[match v {
                    0 => 0,
                    1..=15 => 1,
                    16..=255 => 2,
                    256..=0x00ff_ffff => 3,
                    u32::MAX => 5,
                    _ => 4,
                }] += 1;
                if v != u32::MAX {
                    highest_below_ones = highest_below_ones.max(v);
                }
            }
        }
        tracing::info!(
            format,
            width = w,
            height = h,
            zero = classes[0],
            one_to_15 = classes[1],
            to_255 = classes[2],
            to_24_bits = classes[3],
            larger = classes[4],
            all_ones = classes[5],
            highest_below_ones,
            "target values as words"
        );
    }
    // Float colours (scene light) go through a cube root: scaled linearly,
    // a night scene under one lamp of 50 units came out all black.
    let curved = matches!(format, 1..=2 | 9..=10 | 26);
    for v in values {
        let c = v.map(|c| {
            let t = ((c - low) / range).clamp(0.0, 1.0);
            ((if curved { t.cbrt() } else { t }) * 255.0) as u8
        });
        out.extend([c[0], c[1], c[2], 255]);
    }
    Some(out)
}

/// Pixels per side of the grid [`probe`] reads.
const GRID: u32 = 4;
/// Bytes between the grid's pixels in the readback buffer (placement
/// alignment).
const SLOT: u64 = 512;

/// Records copies of a grid of pixels of `texture` (8-bit or 10:10:10:2
/// color, in the copy-source state) into a readback buffer, to tell black
/// frames. Returns the buffer with the texture's format, which [`black`]
/// reads the pixels by.
pub(crate) fn probe(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList,
    texture: &ID3D12Resource,
) -> Option<(ID3D12Resource, DXGI_FORMAT)> {
    // SAFETY: a live resource.
    let d = unsafe { texture.GetDesc() };
    // (23..=25: the 10-bit plane a title rendering HDR presents, copied untouched to an HDR10 output)
    if !matches!(d.Format.0, 23..=25 | 27..=29 | 87 | 90 | 91) {
        return None;
    }
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: SLOT * u64::from(GRID * GRID),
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
    // SAFETY: plain creation; an open list; locations naming live resources.
    unsafe {
        device
            .CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut buffer,
            )
            .ok()?;
        let buffer = buffer?;
        for i in 0..GRID * GRID {
            let (x, y) = (
                (2 * (i % GRID) + 1) * d.Width as u32 / (2 * GRID),
                (2 * (i / GRID) + 1) * d.Height / (2 * GRID),
            );
            let to = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&buffer),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: SLOT * u64::from(i),
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: d.Format,
                            Width: 1,
                            Height: 1,
                            Depth: 1,
                            RowPitch: 256,
                        },
                    },
                },
            };
            let from = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(texture),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    SubresourceIndex: 0,
                },
            };
            let pixel = D3D12_BOX {
                left: x,
                top: y,
                front: 0,
                right: x + 1,
                bottom: y + 1,
                back: 1,
            };
            list.CopyTextureRegion(&to, 0, 0, 0, &from, Some(&pixel));
        }
        Some((buffer, d.Format))
    }
}

/// Whether every pixel [`probe`] read is (near) black. `format` is what
/// `probe` returned with the buffer; `pq` is the caller's word that a
/// 10-bit plane is PQ (`hdr::Space::Pq2020`), unused for 8-bit ones.
pub(crate) fn black(buffer: &ID3D12Resource, format: DXGI_FORMAT, pq: bool) -> bool {
    let mut data = std::ptr::null_mut();
    // SAFETY: the copies finished (every submission is waited for).
    unsafe {
        if buffer.Map(0, None, Some(&mut data)).is_err() {
            return false;
        }
        if data.is_null() {
            buffer.Unmap(0, None);
            return false;
        }
        let bytes =
            std::slice::from_raw_parts(data.cast::<u8>(), (SLOT * u64::from(GRID * GRID)) as usize);
        let (level, black) = level_of(bytes, format, pq);
        buffer.Unmap(0, None);
        let mut levels = LEVELS.lock().unwrap_or_else(|e| e.into_inner());
        if levels.len() == 12 {
            levels.pop_front();
        }
        levels.push_back(level);
        black
    }
}

/// The brightest channel of the grid [`probe`] read (`bytes`, one pixel
/// every `SLOT` bytes), as kept in `LEVELS` (8 bits: a 10-bit code's top
/// eight), and whether that is black. 8-bit: below 8. A 10-bit PQ plane:
/// below code 64, 0.1 nit, the light 8 of 255 is at a 203-nit white. A
/// 10-bit plane that is not PQ: below 32, the 8-bit threshold in 10 bits.
fn level_of(bytes: &[u8], format: DXGI_FORMAT, pq: bool) -> (u8, bool) {
    if matches!(format.0, 23..=25) {
        let code = bytes
            .chunks(SLOT as usize)
            .filter_map(|pixel| pixel.get(..4))
            .map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]]))
            .flat_map(|w| [w & 0x3ff, w >> 10 & 0x3ff, w >> 20 & 0x3ff])
            .max()
            .unwrap_or(0);
        return ((code >> 2) as u8, code < if pq { 64 } else { 32 });
    }
    let level = bytes
        .chunks(SLOT as usize)
        .flat_map(|pixel| pixel.iter().take(3).copied())
        .max()
        .unwrap_or(0);
    (level, level < 8)
}

/// The brightest probed channel of the last frames, oldest first: a fade
/// darkens over several, a glitch drops at once.
static LEVELS: std::sync::Mutex<std::collections::VecDeque<u8>> =
    std::sync::Mutex::new(std::collections::VecDeque::new());

pub(crate) fn recent_levels() -> Vec<u8> {
    let levels = LEVELS.lock().unwrap_or_else(|e| e.into_inner());
    levels.iter().copied().collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn each_capture_marker_selects_one_frame_and_queued_frames_stay_selected() {
        let requests = super::RequestedFrames::default();
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let marker = std::env::temp_dir().join(format!("victory-capture-{}-{stamp}.request", std::process::id()));
        assert_eq!(requests.consume(&marker, 39).unwrap(), None);
        assert!(!requests.contains(0));
        std::fs::File::create_new(&marker).unwrap();
        assert_eq!(requests.consume(&marker, 40).unwrap(), Some(42));
        assert_eq!(requests.consume(&marker, 41).unwrap(), None);
        std::fs::File::create_new(&marker).unwrap();
        assert_eq!(requests.consume(&marker, 43).unwrap(), Some(45));
        assert!(requests.contains(42));
        assert!(requests.contains(45));
        assert!(!requests.contains(43));
        assert!(!requests.contains(46));
    }

    #[test]
    fn signed_normal_targets_keep_negative_channels_dark() {
        // Two synthetic normals on separate rows, including inter-row padding.
        let words = [
            -16384i16, 8192, 16384, 32767, 0, 0, 0, 0, 32767, -32768, 0, 32767,
        ];
        let rows: Vec<u8> = words.into_iter().flat_map(i16::to_le_bytes).collect();
        for format in [13, 14] {
            // RGBA16_SNORM and RGBA16_SINT
            assert_eq!(
                super::to_rgba(format, 1, 2, 16, &rows),
                Some(vec![0, 63, 127, 255, 255, 0, 0, 255])
            );
        }
        for format in [37, 38] {
            // RG16_SNORM and RG16_SINT
            assert_eq!(
                super::to_rgba(format, 1, 2, 16, &rows),
                Some(vec![0, 63, 0, 255, 255, 0, 0, 255])
            );
        }
    }

    #[test]
    #[ignore = "requires a D3D12 device with an RGBA16_SNORM render target"]
    fn signed_normal_readback_matches_the_captured_image() {
        use super::*;
        use windows::Win32::Foundation::RECT;

        let host = crate::host::host().expect("D3D12 device");
        let list = host.new_list().unwrap();
        let format = DXGI_FORMAT_R16G16B16A16_SNORM;
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 2,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..Default::default()
        };
        let target = D3D12_RESOURCE_STATE_RENDER_TARGET;
        // SAFETY: all objects outlive synchronous execution. The single row contains 16 bytes.
        unsafe {
            let mut tex = None;
            host.device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES {
                        Type: D3D12_HEAP_TYPE_DEFAULT,
                        ..Default::default()
                    },
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    target,
                    None,
                    &mut tex,
                )
                .unwrap();
            let tex = tex.unwrap();
            let rtv = host.rtv(Some(&tex), None);
            list.list
                .ClearRenderTargetView(rtv, &[-0.5, 0.25, 0.5, 1.0], None);
            list.list.ClearRenderTargetView(
                rtv,
                &[1.0, -1.0, 0.0, 1.0],
                Some(&[RECT {
                    left: 1,
                    top: 0,
                    right: 2,
                    bottom: 1,
                }]),
            );
            list.list.ResourceBarrier(&[crate::host::transition(
                &tex,
                target,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            let (buffer, fp) = read_back(&host.device, &list.list, &tex).unwrap();
            list.close();
            host.execute(&[&list]);
            host.device.GetDeviceRemovedReason().unwrap();
            let mut ptr = std::ptr::null_mut();
            buffer.Map(0, None, Some(&mut ptr)).unwrap();
            let bytes = std::slice::from_raw_parts(ptr.cast::<u8>().add(fp.Offset as usize), 16);
            let rgba = to_rgba(
                fp.Footprint.Format.0 as u32,
                2,
                1,
                fp.Footprint.RowPitch as usize,
                bytes,
            )
            .unwrap();
            buffer.Unmap(0, Some(&D3D12_RANGE::default()));
            eprintln!("Signed normal RGBA readback: {rgba:?}");
            assert!(
                rgba.iter()
                    .zip([0, 63, 127, 255, 255, 0, 0, 255])
                    .all(|(v, e)| v.abs_diff(e) <= 1)
            );
        }
    }

    /// A time window lists every `every`th frame inside it, and none outside.
    #[test]
    fn frames_are_listed_by_their_time_after_the_world() {
        let spec = super::parse_seconds("328, 338, 40").unwrap();
        assert_eq!(spec, (328.0, 338.0, 40));
        assert!(super::in_window(330.0, 27840, spec));
        assert!(!super::in_window(330.0, 27845, spec));
        assert!(!super::in_window(339.0, 27840, spec));
        assert_eq!(super::parse_seconds("1,2"), Some((1.0, 2.0, 1)));
        assert_eq!(super::parse_seconds("x"), None);
    }

    /// R16G16B16A16_UNORM is integers, not half floats; 89 is 10:10:10:2,
    /// not B8G8R8A8.
    #[test]
    fn unorm16_and_xr_bias_targets_decode_as_their_formats() {
        // Red 0x8000 (a half-float -0), green 0x4000, blue 0.
        let unorm16 = [0x00, 0x80, 0x00, 0x40, 0, 0, 0xff, 0xff];
        assert_eq!(super::to_rgba(11, 1, 1, 8, &unorm16), Some(vec![255, 127, 0, 255]));
        // Red 0x3ff, green 0x1ff, blue 0, alpha 3.
        let xr = (0x3ffu32 | 0x1ff << 10 | 3 << 30).to_le_bytes();
        assert_eq!(super::to_rgba(89, 1, 1, 4, &xr), Some(vec![255, 127, 0, 255]));
        // B8G8R8A8 still swaps to RGBA.
        assert_eq!(super::to_rgba(87, 1, 1, 4, &[1, 2, 3, 4]), Some(vec![3, 2, 1, 255]));
    }

    /// A 10:10:10:2 word with the same code in red, green and blue.
    fn grey(code: u32) -> u32 {
        code | code << 10 | code << 20 | 3 << 30
    }

    /// A saved HDR10 frame: PQ code 0 is black, the code of a 203-nit paper
    /// white (594) is SDR white after the shoulder (244, as the composer's
    /// way down gives it), the full code is full white; grey stays grey
    /// through the Rec.2020 to Rec.709 matrix.
    #[test]
    fn ten_bit_pq_words_become_what_the_sdr_output_shows() {
        let nits = super::pq_nits();
        assert_eq!(super::ten_bit_rgba(grey(0), true, nits, 203.0), [0, 0, 0, 255]);
        assert_eq!(super::ten_bit_rgba(grey(594), true, nits, 203.0), [244, 244, 244, 255]);
        assert_eq!(super::ten_bit_rgba(grey(1023), true, nits, 203.0), [255, 255, 255, 255]);
        // a pure Rec.2020 green is outside Rec.709: red and blue are cut at 0, not wrapped
        let green = super::ten_bit_rgba(594 << 10, true, nits, 203.0);
        assert_eq!((green[0], green[2]), (0, 0));
        assert!(green[1] > 244);
        // a white that is no number falls back to 203 nits, never NaN pixels
        assert_eq!(super::ten_bit_rgba(grey(594), true, nits, f64::NAN), [244, 244, 244, 255]);
        assert_eq!(super::ten_bit_rgba(grey(594), true, nits, -1.0), [244, 244, 244, 255]);
    }

    /// A 10-bit frame that is not PQ keeps the top eight bits of each channel.
    #[test]
    fn ten_bit_words_that_are_not_pq_keep_their_top_bits() {
        let nits = super::pq_nits();
        let word = 0x3ff | 0x200 << 10 | 0x003 << 20;
        assert_eq!(super::ten_bit_rgba(word, false, nits, 203.0), [255, 128, 0, 255]);
        // the rows: pitch padding is skipped and the output is packed
        let mut rows = vec![0u8; 2 * 12];
        rows[..4].copy_from_slice(&word.to_le_bytes());
        rows[12..16].copy_from_slice(&grey(1023).to_le_bytes());
        let out = super::ten_bit_rows(&rows, 2, 2, 12, false);
        assert_eq!(out.len(), 16);
        assert_eq!(&out[..4], &[255, 128, 0, 255]);
        assert_eq!(&out[4..8], &[0, 0, 0, 255]);
        assert_eq!(&out[8..12], &[255, 255, 255, 255]);
    }

    /// The black-frame probe on 10-bit words: PQ below code 64 (0.1 nit) is
    /// black and 64 is not; a 10-bit plane that is not PQ is black below 32;
    /// 8-bit is black below 8 as before.
    #[test]
    fn black_frames_are_told_on_ten_bit_planes() {
        use windows::Win32::Graphics::Dxgi::Common::*;
        let slot = super::SLOT as usize;
        let grid = (super::GRID * super::GRID) as usize;
        // the whole grid dark, one pixel at `word`
        let bytes_with = |word: u32| {
            let mut bytes = vec![0u8; slot * grid];
            bytes[slot * 5..slot * 5 + 4].copy_from_slice(&word.to_le_bytes());
            bytes
        };
        let ten = DXGI_FORMAT_R10G10B10A2_UNORM;
        assert_eq!(super::level_of(&bytes_with(63 << 20), ten, true), (15, true));
        assert_eq!(super::level_of(&bytes_with(64 << 10), ten, true), (16, false));
        assert_eq!(super::level_of(&bytes_with(31), ten, false), (7, true));
        assert_eq!(super::level_of(&bytes_with(32), ten, false), (8, false));
        // alpha alone is no light
        assert!(super::level_of(&bytes_with(3 << 30), ten, true).1);
        // 8-bit: below 8, whatever `pq` says
        let eight = DXGI_FORMAT_R8G8B8A8_UNORM;
        assert_eq!(super::level_of(&bytes_with(7), eight, true), (7, true));
        assert_eq!(super::level_of(&bytes_with(8 << 8), eight, false), (8, false));
    }

    /// Half floats as little-endian bytes.
    fn halves(values: &[u16]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    /// The pictures the guide dumps add, on 2x1 buffers: motion vectors with
    /// their sign, the alpha of 8-bit colour, our normals and roughness, and
    /// our albedos through the sRGB curve, with what each counts.
    #[test]
    fn signed_alpha_and_srgb_pictures_map_their_values() {
        // RG16F: (0.5, -1) and (0.25, 0); the largest magnitude, 1, is full scale
        let motion = halves(&[0x3800, 0xbc00, 0x3400, 0x0000]);
        let (suffix, rgba) = super::extra_picture(34, 2, 1, 8, &motion).expect("a signed picture");
        assert_eq!(suffix, "-signed");
        assert_eq!(rgba, vec![191, 0, 128, 255, 159, 128, 128, 255]);
        // 8-bit colour: the alpha byte as grey
        let (suffix, rgba) = super::extra_picture(28, 2, 1, 8, &[1, 2, 3, 4, 5, 6, 7, 200]).expect("an alpha picture");
        assert_eq!(suffix, "-alpha");
        assert_eq!(rgba, vec![4, 4, 4, 255, 200, 200, 200, 255]);
        // other formats have none
        assert!(super::extra_picture(10, 2, 1, 16, &[0; 16]).is_none());

        // RGBA16F: the sky's zero normal is black; +x with roughness 0.5
        let normals = halves(&[0, 0, 0, 0, 0x3c00, 0, 0, 0x3800]);
        let (rgb, alpha, counts) = super::normal_pictures(2, 1, 16, &normals);
        assert_eq!(rgb, vec![0, 0, 0, 255, 255, 128, 128, 255]);
        assert_eq!(alpha, vec![0, 0, 0, 255, 128, 128, 128, 255]);
        assert_eq!((counts.sky, counts.unit, counts.other, counts.non_finite), (1, 1, 0, 0));
        assert_eq!((counts.rough_low, counts.rough_sum, counts.rough_high), (0.5, 0.5, 0.5));
        // a half-length normal is not unit; an infinity is not finite
        let odd = halves(&[0x3800, 0, 0, 0, 0x7c00, 0, 0, 0]);
        let (_, _, counts) = super::normal_pictures(2, 1, 16, &odd);
        assert_eq!((counts.unit, counts.other, counts.non_finite), (0, 1, 1));

        // R11G11B10F: (1, 0, 0.5) and (2, 2, 2), through the sRGB curve
        let word = |r: u32, g: u32, b: u32| r | g << 11 | b << 22;
        let mut colours = word(0x3c0, 0, 0x1c0).to_le_bytes().to_vec();
        colours.extend(word(0x400, 0x400, 0x200).to_le_bytes());
        let (rgb, counts) = super::colour_picture(2, 1, 8, &colours, [0.0; 3]);
        assert_eq!(rgb, vec![255, 0, 188, 255, 255, 255, 255, 255]);
        assert_eq!((counts.counted, counts.sky_default, counts.non_finite), (2, 0, 0));
        assert_eq!(counts.sum, [3.0, 2.0, 2.5]);
        // the sky's grey albedo is not counted with the surfaces
        let mut sky = word(0x380, 0x380, 0x1c0).to_le_bytes().to_vec();
        sky.extend(word(0x3c0, 0x3c0, 0x1e0).to_le_bytes());
        let (_, counts) = super::colour_picture(2, 1, 8, &sky, super::sky_default("albedo"));
        assert_eq!((counts.counted, counts.sky_default), (1, 1));
        assert_eq!((counts.low, counts.high), ([1.0; 3], [1.0; 3]));
        // the curve: black, the linear toe and white
        assert_eq!([super::srgb_byte(0.0), super::srgb_byte(0.002), super::srgb_byte(1.0)], [0, 7, 255]);
    }
}
