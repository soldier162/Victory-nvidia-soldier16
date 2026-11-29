//! Where the capture reads title memory from: parts of our own view of the
//! same pages, opened as heaps on the opener thread so the copy queue can
//! copy out of them with no CPU copy (frame-build P6).
//!
//! Where the bytes are: the title's pages, seen through our own view of the
//! title's section (`inplace::beside`, one view of the whole section, never
//! guarded). A part is a stretch of that view cut to 64 KiB lines. Opening it
//! (`inplace::open`, `From::Part`) locks those pages into the PC's memory and
//! a buffer placed over them (`inplace::place`) lets the card's copy engine
//! read them across the bus: one crossing, no memcpy. Nothing is copied to
//! open a part, and no page is committed, protected or freed here.
//!
//! Threads: [`of`] runs on the submitting thread, under one lock and with no
//! call into Windows or the driver. Opening runs on `victory-image-open`
//! ([`opener`]), fed by a channel; it is never started by, nor waited for by,
//! a thread that submits. A part nobody has opened yet answers `None`, and
//! the capture reads that run by memcpy on its own thread instead.
//!
//! While a heap opened from an address stands, the title cannot decommit,
//! release or protect the pages in it (`inplace.rs` header), so a part is
//! only ever made of memory the title keeps committed, and the budget
//! `VICTORY_IMAGE_LOCK_MB` bounds how much of the PC's memory that can pin.

use std::collections::HashMap;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::{ID3D12Device, ID3D12Heap, ID3D12Resource};
use windows_sys::Win32::System::Memory as mem;

use super::{STATS, stat};

/// The lines title memory and our view of it are cut at.
const K64: usize = 64 << 10;

/// Stretches under this many bytes are not worth a heap: the run goes by
/// memcpy and the part is refused.
const SMALLEST_STRETCH: usize = 1 << 20;

/// Asks of a refused part (runs that wanted it) after which the opener is
/// asked again: the title may have committed more of it since.
const ASKS_BEFORE_AGAIN: u32 = 600;

/// The opened stretch of a part: the heap on our pages, the buffer placed over
/// all of it, and the stretch's first and one past its last address (ours,
/// 64 KiB lines).
struct Part {
    /// Kept so the pages stay opened for the run.
    #[allow(dead_code)]
    heap: ID3D12Heap,
    buffer: ID3D12Resource,
    from: usize,
    to: usize,
}

/// What is known of one part of our view.
enum State {
    /// The opener was asked and has not answered.
    Asked,
    /// Open: runs inside `from..to` are copied out of the buffer.
    Open(Part),
    /// Not opened (too little committed, over the budget, or the driver said
    /// no); the number is the asks since.
    Refused(u32),
}

/// By part number (our address divided by [`part_bytes`]).
static PARTS: Mutex<Option<HashMap<usize, State>>> = Mutex::new(None);

/// `VICTORY_IMAGE_PART_MB`: the size of a part in MiB, 16 unless set (1 to
/// 1024). A part is aligned to its size in our address space.
pub(super) fn part_bytes() -> usize {
    static BYTES: OnceLock<usize> = OnceLock::new();
    *BYTES.get_or_init(|| {
        let mb = std::env::var("VICTORY_IMAGE_PART_MB")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .filter(|&mb| mb > 0)
            .unwrap_or(16)
            .min(1024);
        mb << 20
    })
}

/// `VICTORY_IMAGE_PARTS=0`: nothing is opened and every run goes by memcpy on
/// the capture thread (the fallback if the probe says the driver will not have
/// it). On unless that.
fn parts_on() -> bool {
    crate::toggled!("VICTORY_IMAGE_PARTS")
}

/// Bytes of our view held open by heaps, exact. Written by the opener thread
/// only; the budget is checked against it.
static OPENED: AtomicU64 = AtomicU64::new(0);

/// `VICTORY_IMAGE_LOCK_MB`: the most MiB of our view opened at once, 2048
/// unless set. A heap, once open, is kept for the run, so this is also the
/// most of the PC's memory the image pins.
fn lock_bytes() -> u64 {
    static BYTES: OnceLock<u64> = OnceLock::new();
    *BYTES.get_or_init(|| {
        std::env::var("VICTORY_IMAGE_LOCK_MB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(2048)
            .saturating_mul(1 << 20)
    })
}

/// The longest stretch of committed regions that holds `asked`, cut inward to
/// 64 KiB lines. `regions` are (first address, one past the last, committed
/// and read-write) of the part, as `VirtualQuery` gave them; neighbours that
/// touch are one stretch. `None` if `asked` is in no committed region or the
/// stretch, once cut, no longer holds it.
fn stretch(regions: &[(usize, usize, bool)], asked: usize) -> Option<(usize, usize)> {
    let mut sorted: Vec<(usize, usize)> = regions
        .iter()
        .filter(|&&(from, to, committed)| committed && to > from)
        .map(|&(from, to, _)| (from, to))
        .collect();
    sorted.sort_unstable();
    // One pass joins the regions that touch.
    let mut joined: Vec<(usize, usize)> = Vec::with_capacity(sorted.len());
    for (from, to) in sorted {
        match joined.last_mut() {
            Some(last) if from <= last.1 => last.1 = last.1.max(to),
            _ => joined.push((from, to)),
        }
    }
    let &(from, to) = joined
        .iter()
        .find(|&&(from, to)| from <= asked && asked < to)?;
    // Inward: the heap is made of whole 64 KiB lines.
    let from = from.checked_add(K64 - 1)? & !(K64 - 1);
    let to = to & !(K64 - 1);
    (from < to && from <= asked && asked < to).then_some((from, to))
}

/// A run cut where title memory crosses a 64 KiB line or our address crosses a
/// part line: (offset in the run, bytes) of each piece, in order, no piece
/// empty. `title` and `ours` are the run's two addresses of the same bytes.
pub(super) fn cut(title: usize, ours: usize, len: usize, part: usize) -> Vec<(usize, usize)> {
    let mut pieces = Vec::new();
    if len == 0 {
        return pieces;
    }
    let mut at = 0;
    while at < len {
        // Distance to the next line of either address; a part size of 0 is
        // no line.
        let to_title = K64 - (title.wrapping_add(at) & (K64 - 1));
        let to_part = if part == 0 {
            usize::MAX
        } else {
            part - (ours.wrapping_add(at) % part)
        };
        let piece = (len - at).min(to_title).min(to_part);
        pieces.push((at, piece));
        at += piece;
    }
    pieces
}

/// The buffer a run of `len` bytes at our address `ours` can be copied out
/// of, and the offset in it. One lock, one lookup. `None`: the run goes by
/// memcpy (the part was never asked for, is being opened, was refused, or the
/// run is outside what was opened; a part never asked for is asked for now).
///
/// The run must not cross a part line ([`cut`] makes sure). Submitting thread.
pub(super) fn of(ours: usize, len: usize) -> Option<(ID3D12Resource, u64)> {
    if len == 0 || !parts_on() {
        return None;
    }
    let key = ours / part_bytes();
    let mut ask = false;
    let found = {
        let mut guard = PARTS.lock().unwrap_or_else(|e| e.into_inner());
        let map = guard.get_or_insert_with(HashMap::new);
        match map.get_mut(&key) {
            Some(State::Open(part)) => {
                let end = ours.checked_add(len);
                if ours >= part.from && end.is_some_and(|end| end <= part.to) {
                    Some((part.buffer.clone(), (ours - part.from) as u64))
                } else {
                    // Beside an opened part but outside what was opened.
                    STATS[stat::RUNS_BESIDE_PART].fetch_add(1, Relaxed);
                    None
                }
            }
            Some(State::Asked) => None,
            Some(State::Refused(asks)) => {
                *asks += 1;
                if *asks >= ASKS_BEFORE_AGAIN {
                    map.insert(key, State::Asked);
                    ask = true;
                }
                None
            }
            None => {
                map.insert(key, State::Asked);
                ask = true;
                None
            }
        }
    };
    // Outside the lock: a send wakes another thread.
    if ask && !request(key, ours) {
        // Nobody to open it: a state that is asked for good would never be
        // answered, so the part is refused and asked again later.
        let mut guard = PARTS.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .get_or_insert_with(HashMap::new)
            .insert(key, State::Refused(0));
    }
    found
}

/// Sends the opener one part to open, starting it on the first ask. `false`
/// if there is no opener.
fn request(key: usize, ours: usize) -> bool {
    static OPENER: OnceLock<Option<Sender<(usize, usize)>>> = OnceLock::new();
    let sender = OPENER.get_or_init(|| {
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("victory-image-open".into())
            .spawn(move || opener(receiver))
            .inspect_err(|e| tracing::warn!(error = %e, "no thread to open parts of the title's memory for the image: every run goes by memcpy"))
            .ok()
            .map(|_| sender)
    });
    sender
        .as_ref()
        .is_some_and(|sender| sender.send((key, ours)).is_ok())
}

/// The opener thread, `victory-image-open`: opens what [`of`] asks for, one
/// part at a time, and stores the answer. Never on a thread that submits: the
/// walk and the heap's creation are kernel and driver calls.
fn opener(asks: Receiver<(usize, usize)>) {
    for (key, ours) in asks {
        let state = match crate::host::host_made() {
            Some(host) => open_part(&host.device, key, ours),
            None => refuse(),
        };
        PARTS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert_with(HashMap::new)
            .insert(key, state);
    }
}

/// The regions of `[first, last)` that belong to the allocation `asked` is in,
/// as `stretch` takes them: (from, one past the end, committed and
/// read-write). `VirtualQuery` cuts regions at allocation boundaries, and
/// `stretch` joins every pair that touch, so a region of another allocation
/// (another view, title heap memory) beside ours must never count as usable:
/// only ours is opened, and what is beside it is not ours to pin. `None` if
/// `asked` is not in an allocation of type `kind` (`MEM_MAPPED` for our view).
/// The opener thread; reads no page.
fn walk(first: usize, last: usize, asked: usize, kind: u32) -> Option<Vec<(usize, usize, bool)>> {
    // SAFETY: plain data filled in by the query.
    let mut info: mem::MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer of the right size; the query reads nothing
    // of the memory itself.
    let n = unsafe {
        mem::VirtualQuery(
            asked as *const std::ffi::c_void,
            &mut info,
            size_of_val(&info),
        )
    };
    if n == 0 || info.Type != kind {
        return None;
    }
    let base = info.AllocationBase as usize;
    let mut regions: Vec<(usize, usize, bool)> = Vec::new();
    let mut at = first;
    while at < last {
        // SAFETY: plain data filled in by the query.
        let mut info: mem::MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: as above.
        let n = unsafe {
            mem::VirtualQuery(at as *const std::ffi::c_void, &mut info, size_of_val(&info))
        };
        if n == 0 {
            break;
        }
        let end = (info.BaseAddress as usize)
            .saturating_add(info.RegionSize)
            .min(last);
        if end <= at {
            break;
        }
        let usable = info.AllocationBase as usize == base
            && info.Type == kind
            && info.State == mem::MEM_COMMIT
            && info.Protect == mem::PAGE_READWRITE;
        regions.push((at, end, usable));
        at = end;
    }
    Some(regions)
}

/// Walks part `key` of our view with `VirtualQuery`, takes the longest
/// committed stretch around `asked`, checks the budget, opens a heap on it and
/// places a buffer over it. Refused when `asked` is not in a mapped view, the
/// stretch is under 1 MiB (neither logged), would pass the budget, or the
/// driver says no (both logged at info on every ask). Never commits a page itself. The opener thread.
fn open_part(device: &ID3D12Device, key: usize, asked: usize) -> State {
    let size = part_bytes();
    let Some(first) = key.checked_mul(size) else {
        return refuse();
    };
    let last = first.saturating_add(size);
    if asked < first || asked >= last {
        return refuse();
    }
    // The part's regions, as Windows has them, and only those of the
    // allocation `asked` is in, a view of a section like ours.
    let Some(regions) = walk(first, last, asked, mem::MEM_MAPPED) else {
        return refuse();
    };
    let Some((from, to)) = stretch(&regions, asked) else {
        return refuse();
    };
    let bytes = to - from;
    if bytes < SMALLEST_STRETCH {
        return refuse();
    }
    // Exact bytes, kept here: whole MiB per part would undercount the budget.
    let open_now = OPENED.load(Relaxed);
    if open_now.saturating_add(bytes as u64) > lock_bytes() {
        tracing::info!(
            mb = bytes >> 20,
            open_mb = open_now >> 20,
            "a part of the title's memory is not opened for the image: the lock budget (VICTORY_IMAGE_LOCK_MB) is used"
        );
        return refuse();
    }
    let began = std::time::Instant::now();
    let heap = match crate::inplace::open(device, crate::inplace::From::Part(from, bytes)) {
        Ok(heap) => heap,
        Err(e) => {
            tracing::info!(error = %e, from, mb = bytes >> 20, "a part of our view of the title's memory was refused as a heap: its runs go by memcpy");
            return refuse();
        }
    };
    let buffer = match crate::inplace::place(device, &heap, 0, bytes as u64) {
        Ok(buffer) => buffer,
        Err(e) => {
            tracing::info!(error = %e, from, mb = bytes >> 20, "no buffer over a part of the title's memory: its runs go by memcpy");
            return refuse();
        }
    };
    STATS[stat::PARTS_OPEN].fetch_add(1, Relaxed);
    let opened = OPENED.fetch_add(bytes as u64, Relaxed) + bytes as u64;
    STATS[stat::MB_OPEN].store(opened >> 20, Relaxed);
    tracing::info!(
        mb = bytes >> 20,
        ms = began.elapsed().as_millis() as u64,
        "a part of the title's memory is open for the image's captures"
    );
    State::Open(Part {
        heap,
        buffer,
        from,
        to,
    })
}

/// A refusal, counted ([`stat::PARTS_REFUSED`]). The opener thread.
fn refuse() -> State {
    STATS[stat::PARTS_REFUSED].fetch_add(1, Relaxed);
    State::Refused(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A region as `stretch` takes it.
    fn region(from: usize, to: usize, committed: bool) -> (usize, usize, bool) {
        (from, to, committed)
    }

    #[test]
    fn the_stretch_is_the_committed_run_around_the_asked_address() {
        let m = 1 << 20;
        // One region, on 64 KiB lines already.
        assert_eq!(
            stretch(&[region(4 * m, 6 * m, true)], 5 * m),
            Some((4 * m, 6 * m))
        );
        // The asked address is in a hole: no stretch, though others are there.
        let regions = [
            region(0, 2 * m, true),
            region(2 * m, 3 * m, false),
            region(3 * m, 5 * m, true),
        ];
        assert_eq!(stretch(&regions, 2 * m + 4096), None);
        assert_eq!(stretch(&regions, 3 * m), Some((3 * m, 5 * m)));
        assert_eq!(stretch(&regions, 0), Some((0, 2 * m)));
        // Regions that touch are one stretch, however Windows cut them, and
        // however they come.
        let touching = [
            region(5 * m, 6 * m, true),
            region(4 * m, 5 * m, true),
            region(6 * m, 7 * m, true),
        ];
        assert_eq!(stretch(&touching, 4 * m + 1), Some((4 * m, 7 * m)));
        // An address one past the end is not in it.
        assert_eq!(stretch(&[region(4 * m, 6 * m, true)], 6 * m), None);
        assert_eq!(stretch(&[], 0), None);
    }

    #[test]
    fn a_stretch_off_a_64_kib_line_is_cut_inward() {
        let m = 1 << 20;
        let at = 8 * m;
        // Starts 4 KiB into a line, ends 4 KiB into another: both cut inward.
        let regions = [region(at + 4096, at + 4 * m + 4096, true)];
        assert_eq!(stretch(&regions, at + m), Some((at + K64, at + 4 * m)));
        // The cut takes the asked address out: nothing.
        assert_eq!(stretch(&regions, at + 4096), None);
        assert_eq!(stretch(&regions, at + 4 * m + 100), None);
        // Under one line once cut: nothing.
        assert_eq!(
            stretch(&[region(at + 4096, at + K64 + 8192, true)], at + K64),
            None
        );
    }

    #[test]
    fn a_run_is_cut_at_the_lines_of_title_memory_and_of_our_part() {
        let part = 16 << 20;
        // Inside both: one piece.
        assert_eq!(cut(0x1_0000, part + 0x1_0000, 4096, part), vec![(0, 4096)]);
        // Across a 64 KiB line of title memory.
        assert_eq!(
            cut(0x1_f000, part + 0x1000, 0x3000, part),
            vec![(0, 0x1000), (0x1000, 0x2000)]
        );
        // Across a part line of ours (title side aligned so only ours cuts).
        assert_eq!(
            cut(0x4_0000, 2 * part - 0x8000, 0x10000, part),
            vec![(0, 0x8000), (0x8000, 0x8000)]
        );
        // Across both, at different places; the pieces add up and none is empty.
        let pieces = cut(0x2_f000, 3 * part - 0x2000, 0x5000, part);
        assert_eq!(
            pieces,
            vec![(0, 0x1000), (0x1000, 0x1000), (0x2000, 0x3000)]
        );
        assert_eq!(pieces.iter().map(|p| p.1).sum::<usize>(), 0x5000);
        // Nothing, and a part size of 0 (no line of ours).
        assert!(cut(0, 0, 0, part).is_empty());
        assert_eq!(
            cut(0x1000, 0x1000, 0x20000, 0),
            vec![(0, 0xf000), (0xf000, 0x10000), (0x1f000, 0x1000)]
        );
    }

    /// Memory of the test's own is opened through the opener's function and
    /// served by `of` inside the stretch and not outside it.
    #[test]
    fn an_opened_part_serves_runs_inside_its_stretch_only() {
        let Some(host) = crate::host::host() else {
            return;
        };
        const BYTES: usize = 2 << 20;
        let (handle, base) = section_view(BYTES);
        let key = (base + K64) / part_bytes();
        let state = open_part(&host.device, key, base + K64);
        let State::Open(part) = &state else {
            // The adapter does not open parts: the memcpy path serves every run.
            drop_section_view(handle, base);
            eprintln!("the adapter refused a heap on a part: nothing to serve");
            return;
        };
        let (from, to) = (part.from, part.to);
        assert!(from <= base + K64 && base + K64 < to);
        PARTS
            .lock()
            .unwrap()
            .get_or_insert_with(HashMap::new)
            .insert(key, state);
        let inside = of(base + K64, 4096).expect("a run inside the stretch is served");
        assert_eq!(inside.1, (base + K64 - from) as u64);
        // A run that ends past the stretch is not; nor is one before it.
        assert!(of(to - 2048, 4096).is_none());
        if from % part_bytes() != 0 {
            assert!(of(from - 4096, 4096).is_none());
        }
        // The part is released before the memory it is on.
        PARTS
            .lock()
            .unwrap()
            .get_or_insert_with(HashMap::new)
            .remove(&key);
        drop(inside);
        // The heap that locked it is gone.
        drop_section_view(handle, base);
    }

    /// A committed read-write view of a section of the test's own, as ours is:
    /// (section handle, view address).
    fn section_view(bytes: usize) -> (usize, usize) {
        // SAFETY: a section of the test's own and a view of all of it,
        // released by `drop_section_view`.
        unsafe {
            let handle = mem::CreateFileMappingW(
                windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE,
                std::ptr::null(),
                mem::PAGE_READWRITE,
                (bytes as u64 >> 32) as u32,
                bytes as u32,
                std::ptr::null(),
            );
            assert!(!handle.is_null());
            let view = mem::MapViewOfFile(handle, mem::FILE_MAP_WRITE, 0, 0, bytes);
            assert!(!view.Value.is_null());
            (handle as usize, view.Value as usize)
        }
    }

    /// Releases what `section_view` made.
    fn drop_section_view(handle: usize, view: usize) {
        // SAFETY: the view and the section from `section_view`, released once.
        unsafe {
            mem::UnmapViewOfFile(mem::MEMORY_MAPPED_VIEW_ADDRESS {
                Value: view as *mut std::ffi::c_void,
            });
            windows_sys::Win32::Foundation::CloseHandle(handle as *mut std::ffi::c_void);
        }
    }

    /// Two committed allocations that touch: the walk of the first stops at
    /// the boundary, and a part of one kind is not walked as another.
    #[test]
    fn the_walk_stays_inside_the_allocation_asked() {
        const HALF: usize = 2 << 20;
        // Reserve 4 MiB to find a free aligned spot, release it, and take the
        // two halves as separate allocations.
        // SAFETY: private allocations of the test's own, freed at the end.
        let (a, b) = unsafe {
            let whole = mem::VirtualAlloc(
                std::ptr::null(),
                2 * HALF,
                mem::MEM_RESERVE,
                mem::PAGE_READWRITE,
            ) as usize;
            assert_ne!(whole, 0);
            mem::VirtualFree(whole as *mut std::ffi::c_void, 0, mem::MEM_RELEASE);
            let take = |at: usize| {
                mem::VirtualAlloc(
                    at as *const std::ffi::c_void,
                    HALF,
                    mem::MEM_RESERVE | mem::MEM_COMMIT,
                    mem::PAGE_READWRITE,
                ) as usize
            };
            (take(whole), take(whole + HALF))
        };
        if a == 0 || b == 0 {
            // Someone took the address between the release and now.
            eprintln!("the 4 MiB spot was taken: nothing to walk");
        } else {
            let regions = walk(a, a + 2 * HALF, a + K64, mem::MEM_PRIVATE).expect("walked");
            // The second allocation is in the list but not usable, so the
            // stretch ends where the first does.
            assert!(regions.iter().any(|&(from, _, ok)| from >= b && !ok));
            assert_eq!(stretch(&regions, a + K64), Some((a, a + HALF)));
            // Asked as a mapped view, private memory is not walked at all.
            assert!(walk(a, a + 2 * HALF, a + K64, mem::MEM_MAPPED).is_none());
        }
        // SAFETY: the allocations above, released once.
        unsafe {
            for at in [a, b] {
                if at != 0 {
                    mem::VirtualFree(at as *mut std::ffi::c_void, 0, mem::MEM_RELEASE);
                }
            }
        }
    }
}
