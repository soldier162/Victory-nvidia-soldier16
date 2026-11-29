//! The probe asked for by `VICTORY_IMAGE_PROBE=1`: whether the driver takes a
//! heap opened on our view of title memory, run on the start thread
//! (frame-build P6).
//!
//! It runs once, on the image's copy queue, on memory of its own: nothing of
//! the title's is opened, read or written. Three sources of 64 MiB each hold
//! the same dwords (`i * 0x9e3779b9`):
//!
//! 1. private memory (`VirtualAlloc`, committed), opened as a heap with
//!    `From::Part`;
//! 2. a section made the way the title's page pool is (`SEC_RESERVE`), a view
//!    of it, its pages committed with `VirtualAlloc(MEM_COMMIT)`, the view
//!    opened with `From::Part`;
//! 3. upload memory after a memcpy of the same bytes (the figure of the
//!    fallback, `VICTORY_IMAGE_PARTS=0`; the memcpy is timed apart).
//!
//! From each, 200 rounds of 700 `CopyBufferRegion` of 54 KiB (37.8 MiB a
//! round) into a buffer in the card's memory, timed from
//! `ExecuteCommandLists` to the fence. After the first round 64 KiB of the
//! card's buffer are fetched back and compared with the dwords written.
//! Where the bytes are: sources 1 and 2 are read by the card across the bus
//! with no CPU copy; source 3 is a CPU copy and then the same crossing.
//!
//! The answer decides `VICTORY_IMAGE_PARTS`: over 5 ms at the median, a
//! removed device, or source 2 not opening means every later run sets
//! `VICTORY_IMAGE_PARTS=0`. Threads: the start thread, once; nothing here is
//! called by a thread that submits.

use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;
use windows_sys::Win32::System::Memory as mem;

use super::queue::{self, CopyQueue};
use crate::host::Host;

/// The size and the work of one probe.
#[derive(Clone, Copy)]
struct Shape {
    /// Bytes of each source.
    bytes: usize,
    /// Rounds timed.
    rounds: usize,
    /// Copies in a round.
    copies: usize,
    /// Bytes of each copy.
    chunk: u64,
}

impl Shape {
    /// What the probe is asked for: 200 rounds of 700 copies of 54 KiB out of
    /// 64 MiB.
    const PROBE: Shape = Shape {
        bytes: 64 << 20,
        rounds: 200,
        copies: 700,
        chunk: 54 << 10,
    };

    /// Whether the copies lie inside the source, and are not empty.
    fn fits(&self) -> bool {
        let total = (self.copies as u64).checked_mul(self.chunk);
        self.rounds > 0
            && self.copies > 0
            && self.chunk > 0
            && total.is_some_and(|total| total <= self.bytes as u64)
            && self.bytes.is_multiple_of(64 << 10)
    }
}

/// What one source gave.
#[derive(Debug)]
struct Report {
    name: &'static str,
    /// Whether the source could be read by the card at all.
    opened: bool,
    /// Milliseconds to open the heap and place the buffer (0 for upload
    /// memory).
    open_ms: f64,
    /// Milliseconds of the memcpy that made the source (upload memory only).
    fill_ms: f64,
    /// The process's working set in MiB before and after the opening.
    working_set_mb: (u64, u64),
    median_ms: f64,
    worst_ms: f64,
    gbps: f64,
    /// Of the first 65,536 bytes fetched back from the card's buffer, how
    /// many are the bytes the source holds.
    equal: usize,
    /// How many were compared.
    compared: usize,
    /// Why it did not open or run, or the device's removal reason.
    note: Option<String>,
}

impl Report {
    fn new(name: &'static str) -> Report {
        Report {
            name,
            opened: false,
            open_ms: 0.0,
            fill_ms: 0.0,
            working_set_mb: (0, 0),
            median_ms: 0.0,
            worst_ms: 0.0,
            gbps: 0.0,
            equal: 0,
            compared: 0,
            note: None,
        }
    }

    fn line(&self) -> String {
        let mut text = format!("{}: opened {}", self.name, self.opened);
        if self.opened {
            text.push_str(&format!(
                ", open {:.2} ms, working set {} -> {} MiB, fill {:.1} ms, round median {:.2} ms worst {:.2} ms, {:.1} GB/s, {} of {} bytes equal",
                self.open_ms, self.working_set_mb.0, self.working_set_mb.1, self.fill_ms, self.median_ms, self.worst_ms, self.gbps, self.equal, self.compared
            ));
        }
        if let Some(note) = &self.note {
            text.push_str(&format!(" ({note})"));
        }
        text
    }
}

/// Memory of the probe's own, released when dropped. Dropped after the heap
/// and buffer made on it (a heap opened on pages keeps them from being
/// freed).
enum Own {
    /// A private `VirtualAlloc` allocation, by its address.
    Private(usize),
    /// A view of a section, by the section's handle and the view's address.
    Section { handle: usize, view: usize },
}

impl Own {
    fn address(&self) -> usize {
        match self {
            Own::Private(at) => *at,
            Own::Section { view, .. } => *view,
        }
    }
}

impl Drop for Own {
    fn drop(&mut self) {
        // SAFETY: memory this probe made and nothing else holds: the heaps
        // and buffers on it are dropped first (the caller's order).
        unsafe {
            match self {
                Own::Private(at) => {
                    mem::VirtualFree(*at as *mut std::ffi::c_void, 0, mem::MEM_RELEASE);
                }
                Own::Section { handle, view } => {
                    mem::UnmapViewOfFile(mem::MEMORY_MAPPED_VIEW_ADDRESS {
                        Value: *view as *mut std::ffi::c_void,
                    });
                    windows_sys::Win32::Foundation::CloseHandle(*handle as _);
                }
            }
        }
    }
}

/// Committed private memory of `bytes`, if the system gives it.
fn private_memory(bytes: usize) -> Option<Own> {
    // SAFETY: a plain allocation of our own.
    let at = unsafe {
        mem::VirtualAlloc(
            std::ptr::null(),
            bytes,
            mem::MEM_RESERVE | mem::MEM_COMMIT,
            mem::PAGE_READWRITE,
        )
    };
    (!at.is_null()).then_some(Own::Private(at as usize))
}

/// A view of a section made reserved, as the title's page pool is, with the
/// view's pages committed.
fn section_memory(bytes: usize) -> Option<Own> {
    // SAFETY: a section of our own and a view of all of it; each failure
    // releases what was made before it.
    unsafe {
        let handle = mem::CreateFileMappingW(
            windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE,
            std::ptr::null(),
            mem::PAGE_READWRITE | mem::SEC_RESERVE,
            (bytes as u64 >> 32) as u32,
            bytes as u32,
            std::ptr::null(),
        );
        if handle.is_null() {
            return None;
        }
        let view = mem::MapViewOfFile(handle, mem::FILE_MAP_WRITE, 0, 0, bytes);
        if view.Value.is_null() {
            windows_sys::Win32::Foundation::CloseHandle(handle);
            return None;
        }
        let own = Own::Section {
            handle: handle as usize,
            view: view.Value as usize,
        };
        // The pages are reserved until someone commits them.
        let committed = mem::VirtualAlloc(view.Value, bytes, mem::MEM_COMMIT, mem::PAGE_READWRITE);
        // A failed commit drops `own`, which releases the view and the section.
        if committed.is_null() { None } else { Some(own) }
    }
}

/// The dword `i` of every source.
fn dword(i: usize) -> u32 {
    (i as u32).wrapping_mul(0x9e37_79b9)
}

/// Writes the dwords into `bytes` bytes of committed memory at `at`.
fn fill(at: usize, bytes: usize) {
    // SAFETY: committed read-write memory of `bytes` bytes that only this
    // thread touches; the address is 64 KiB aligned.
    let words = unsafe { std::slice::from_raw_parts_mut(at as *mut u32, bytes / 4) };
    for (i, word) in words.iter_mut().enumerate() {
        *word = dword(i);
    }
}

/// The process's working set in MiB.
fn working_set_mb() -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    let mut counters = PROCESS_MEMORY_COUNTERS {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    // SAFETY: our own process and a sized structure.
    unsafe {
        K32GetProcessMemoryInfo(
            windows_sys::Win32::System::Threading::GetCurrentProcess(),
            &mut counters,
            counters.cb,
        )
    };
    counters.WorkingSetSize as u64 >> 20
}

/// What the probe is for, logged: one line a source. On the start thread.
pub(super) fn run(host: &Host, copy: &CopyQueue) {
    tracing::info!(
        "image probe: three sources of 64 MiB, 200 rounds of 700 copies of 54 KiB on the image's copy queue (VICTORY_IMAGE_PROBE)"
    );
    for report in measure(host, copy, Shape::PROBE) {
        tracing::info!("image probe, {}", report.line());
    }
}

/// The three sources, one after the other, so each is released before the
/// next is made.
fn measure(host: &Host, copy: &CopyQueue, shape: Shape) -> Vec<Report> {
    let mut reports = Vec::new();
    if !shape.fits() {
        let mut report = Report::new("probe");
        report.note = Some("the shape of the probe does not fit its source".into());
        return vec![report];
    }
    let device = &host.device;

    // 1. Private memory, opened.
    let mut report = Report::new("private memory opened as a heap");
    let private = private_memory(shape.bytes);
    match &private {
        Some(own) => {
            fill(own.address(), shape.bytes);
            opened_source(host, copy, shape, own.address(), &mut report);
        }
        None => report.note = Some("no memory".into()),
    }
    reports.push(report);

    // 2. A view of a section made reserved, its pages committed, opened.
    let mut report = Report::new("a view of a reserved section opened as a heap");
    match section_memory(shape.bytes) {
        Some(own) => {
            fill(own.address(), shape.bytes);
            opened_source(host, copy, shape, own.address(), &mut report);
        }
        None => report.note = Some("no section".into()),
    }
    reports.push(report);

    // 3. Upload memory after a memcpy of the same bytes.
    let mut report = Report::new("upload memory after a memcpy");
    match host.upload_buffer_own(shape.bytes as u64) {
        Some((buffer, at)) => {
            let at = at as usize;
            let began = Instant::now();
            match &private {
                // SAFETY: two committed ranges of `bytes` bytes that do not overlap.
                Some(own) => unsafe {
                    std::ptr::copy_nonoverlapping(
                        own.address() as *const u8,
                        at as *mut u8,
                        shape.bytes,
                    )
                },
                None => fill(at, shape.bytes),
            }
            report.fill_ms = began.elapsed().as_secs_f64() * 1000.0;
            report.opened = true;
            rounds(host, copy, shape, &buffer, &mut report);
        }
        None => report.note = Some("no upload memory".into()),
    }
    reports.push(report);
    // The private memory outlives the upload copy of it, and everything made
    // on it is gone by now.
    drop(private);
    // SAFETY: a plain query on a live device.
    if let Err(e) = unsafe { device.GetDeviceRemovedReason() } {
        for report in reports.iter_mut() {
            report.note = Some(format!("device removed: {e}"));
        }
    }
    reports
}

/// Opens `[at, at + shape.bytes)` as a heap, places a buffer over it and
/// times the copies out of it; the heap and the buffer are released before
/// this returns, so the caller can free the memory.
fn opened_source(host: &Host, copy: &CopyQueue, shape: Shape, at: usize, report: &mut Report) {
    let before = working_set_mb();
    let began = Instant::now();
    let heap = match crate::inplace::open(&host.device, crate::inplace::From::Part(at, shape.bytes))
    {
        Ok(heap) => heap,
        Err(e) => {
            report.note = Some(format!(
                "refused {:#010x} ({})",
                e.code().0,
                e.message().trim()
            ));
            return;
        }
    };
    let buffer = match crate::inplace::place(&host.device, &heap, 0, shape.bytes as u64) {
        Ok(buffer) => buffer,
        Err(e) => {
            report.note = Some(format!(
                "opened, but no buffer could be placed: {:#010x} ({})",
                e.code().0,
                e.message().trim()
            ));
            return;
        }
    };
    report.open_ms = began.elapsed().as_secs_f64() * 1000.0;
    report.working_set_mb = (before, working_set_mb());
    report.opened = true;
    rounds(host, copy, shape, &buffer, report);
    // Buffer first, then the heap it is placed in.
    drop(buffer);
    drop(heap);
}

/// The timed rounds: `shape.copies` copies of `shape.chunk` bytes out of
/// `source` into a buffer in the card's memory, on the image's copy queue,
/// each round timed from the execute to the fence; then 64 KiB of the
/// buffer fetched back and compared with the dwords every source holds.
fn rounds(
    host: &Host,
    copy: &CopyQueue,
    shape: Shape,
    source: &ID3D12Resource,
    report: &mut Report,
) {
    let total = shape.copies as u64 * shape.chunk;
    let Some(card) = host.uav_buffer(total) else {
        report.note = Some("no buffer on the card to copy into".into());
        return;
    };
    // A fence of the probe's own: the image's `captured` is the captures'.
    // SAFETY: plain creation.
    let fence: ID3D12Fence = match unsafe { host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE) } {
        Ok(fence) => fence,
        Err(e) => {
            report.note = Some(format!("no fence: {e}"));
            return;
        }
    };
    let Some((allocator, list)) = queue::copy_list(&host.device) else {
        report.note = Some("no copy list".into());
        return;
    };
    // SAFETY: our list and allocator, closed and idle; the buffers are live
    // and the copies lie inside both (`Shape::fits`, the source's size).
    let recorded = unsafe {
        (|| -> windows::core::Result<()> {
            allocator.Reset()?;
            list.Reset(&allocator, None)?;
            for k in 0..shape.copies as u64 {
                list.CopyBufferRegion(&card, k * shape.chunk, source, k * shape.chunk, shape.chunk);
            }
            list.Close()
        })()
    };
    if let Err(e) = recorded {
        report.note = Some(format!("the copy list could not be recorded: {e}"));
        return;
    }
    let mut times: Vec<f64> = Vec::with_capacity(shape.rounds);
    for round in 0..shape.rounds {
        let value = round as u64 + 1;
        let began = Instant::now();
        // SAFETY: the list is closed and its last execution has completed
        // (the fence was waited for); the queue and fence are live.
        let sent = unsafe {
            match list.cast::<ID3D12CommandList>() {
                Ok(list) => {
                    crate::host::before_send(&copy.queue);
                    copy.queue.ExecuteCommandLists(&[Some(list)]);
                    copy.queue.Signal(&fence, value)
                }
                Err(e) => Err(e),
            }
        };
        if let Err(e) = sent {
            report.note = Some(format!("round {round} could not be sent: {e}"));
            report.opened = false;
            break;
        }
        queue::wait(&fence, value);
        times.push(began.elapsed().as_secs_f64() * 1000.0);
        if round == 0 {
            verify(host, &card, shape, report);
        }
    }
    if times.is_empty() {
        return;
    }
    let mut sorted = times.clone();
    sorted.sort_by(|a, b| a.total_cmp(b));
    report.median_ms = sorted[sorted.len() / 2];
    report.worst_ms = sorted[sorted.len() - 1];
    if report.median_ms > 0.0 {
        report.gbps = total as f64 / (report.median_ms / 1000.0) / 1e9;
    }
}

/// Fetches the first 64 KiB (or what was copied, if less) of `card` and
/// counts how many bytes are the dwords every source holds.
fn verify(host: &Host, card: &ID3D12Resource, shape: Shape, report: &mut Report) {
    let n = ((shape.copies as u64 * shape.chunk).min(64 << 10)) as usize;
    let mut rig = match crate::inplace::Rig::new(&host.device) {
        Ok(rig) => rig,
        Err(e) => {
            report.note = Some(format!("no queue to read back with: {e}"));
            return;
        }
    };
    match rig.fetch(card, 0, n) {
        Ok(got) => {
            report.compared = got.len();
            report.equal = got
                .iter()
                .enumerate()
                .filter(|&(i, &byte)| dword(i / 4).to_le_bytes()[i % 4] == byte)
                .count();
        }
        Err(e) => report.note = Some(format!("the card's buffer could not be read back: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::host;

    #[test]
    fn the_probes_shape_fits_its_source_and_a_bad_one_does_not() {
        assert!(Shape::PROBE.fits());
        assert!(
            !Shape {
                copies: 2000,
                ..Shape::PROBE
            }
            .fits()
        );
        assert!(
            !Shape {
                rounds: 0,
                ..Shape::PROBE
            }
            .fits()
        );
        assert!(
            !Shape {
                chunk: 0,
                ..Shape::PROBE
            }
            .fits()
        );
        assert!(
            !Shape {
                bytes: 100_000,
                ..Shape::PROBE
            }
            .fits()
        );
    }

    /// A small probe: what the card read out of each source that opened is
    /// the source's bytes, and the device is still there.
    #[test]
    fn a_small_probe_reads_back_what_each_source_holds() {
        let Some(host) = host() else { return };
        let Some(copy) = queue::ensure(&host.device) else {
            return;
        };
        let shape = Shape {
            bytes: 4 << 20,
            rounds: 3,
            copies: 20,
            chunk: 54 << 10,
        };
        let reports = measure(host, copy, shape);
        assert_eq!(reports.len(), 3);
        for report in &reports {
            eprintln!("{}", report.line());
            if report.opened {
                assert_eq!(report.compared, 64 << 10, "{}", report.name);
                assert_eq!(report.equal, report.compared, "{}", report.name);
                assert!(report.median_ms > 0.0 && report.worst_ms >= report.median_ms);
            }
        }
        // Upload memory needs no opening: that source always reads.
        assert!(reports[2].opened || reports[2].note.is_some());
    }
}
