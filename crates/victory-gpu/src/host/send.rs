//! What goes up to copies in the card's memory goes up as it was when its
//! submission was prepared (`VICTORY_SEND_OWN`, on by default; `0`: as
//! before).
//!
//! The sends were copies out of the copies' CPU sides, which the card makes
//! when it comes to the submission. By then later submissions are prepared
//! (two frames of them with `VICTORY_RELAY`), and their refreshes have
//! written the same CPU sides: the earlier submission's shaders then read a
//! later one's bytes. For what the title's CPU writes that is as on the
//! console (it does not write what the card still reads). But the title's
//! own buffer copies are commands in its lists, and those are done by us
//! when a submission is prepared: "a value to a buffer, a draw that reads
//! it" in one submission and the same with another value in the next is
//! ordinary, and both draws read the second value.
//!
//! So each submission's bytes are taken out of the CPU sides into memory of
//! the submission's own when they are taken from the dirty lists, and the
//! card copies them from there. Runs of a few words, which a refresh that
//! sends only what changed makes many of, go as pairs of offset and value,
//! stored by one dispatch per copy; the others as a copy each.

use super::*;
use crate::shadow::Shadow;

pub(super) fn own() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SEND_OWN").is_none_or(|v| v != "0"))
}

/// Runs up to this many bytes go as pairs.
const SHORT: usize = 256;

/// Whether a run of `len` bytes at offset `at` of a copy goes as pairs.
fn short(at: usize, len: usize) -> bool {
    len <= SHORT && at % 4 == 0 && len % 4 == 0
}

/// Whether a run of `len` bytes at offset `at` of a copy in the card's memory
/// is no copy command of its own, but pairs of one dispatch.
pub(crate) fn goes_as_words(at: usize, len: usize) -> bool {
    own() && short(at, len)
}

/// Whether the title's bytes that go in under flights' writes
/// (`Shadow::merge_under_writes`) go in by whole words
/// (`VICTORY_UNDER_WORDS=0`: by the bytes that changed, as before).
///
/// By bytes nearly every run (a float's three low bytes) was a copy command
/// of its own, and a submission with more than 4,096 of them stood until the
/// flights had landed: 4 to 14 ms of a steady frame (session play-1125-0203:
/// "more changed runs than a submission sends up"), for some 20 KB. Whole
/// words are pairs of one dispatch, and are not counted.
///
/// A word is taken to be the title's or the shaders', not shared: where the
/// title changed a byte of a word of which a flight's shader writes another
/// byte, that byte is as it was before the flight. The landing rests on the
/// same ([`crate::shadow::exact_back`]).
pub(crate) fn words_under() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| own() && std::env::var_os("VICTORY_UNDER_WORDS").is_none_or(|v| v != "0"))
}

const SCATTER: &str = r#"
#define RS "RootConstants(num32BitConstants=2, b0), SRV(t0), UAV(u0)"
cbuffer Part : register(b0) { uint at; uint count; };
ByteAddressBuffer pairs : register(t0);
RWByteAddressBuffer card : register(u0);
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= count) return;
    uint2 p = pairs.Load2(at + id.x * 8u);
    card.Store(p.x, p.y);
}
"#;

struct Pass {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

fn pass(host: &Host) -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| {
        let code = compile(SCATTER, windows::core::s!("main"), windows::core::s!("cs_5_1")).ok()?;
        // SAFETY: the code lives through the calls; the root signature is
        // inside it.
        unsafe {
            let root: ID3D12RootSignature = host.device.CreateRootSignature(0, &code).ok()?;
            let pso: ID3D12PipelineState = host
                .device
                .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: code.as_ptr().cast(),
                        BytecodeLength: code.len(),
                    },
                    ..Default::default()
                })
                .ok()?;
            name(&pso, || "victory: changed words sent to the card".into());
            Some(Pass { root, pso })
        }
    })
    .as_ref()
}

/// Memory a submission's sends come from, mapped.
pub(super) struct Memory {
    buffer: ID3D12Resource,
    data: usize,
    size: u64,
    /// Backed by `D3D12_HEAP_TYPE_UPLOAD` write-combined memory (`!on_card()`).
    wc_upload: bool,
}

// SAFETY: a D3D12 object (free-threaded) and its mapping, with one owner.
unsafe impl Send for Memory {}

/// What submissions that have run gave back.
static SPARE: Mutex<Vec<Memory>> = Mutex::new(Vec::new());

/// At most this much is kept (of the card's memory, with [`on_card`]).
fn kept() -> u64 {
    if on_card() {
        256 << 20
    } else if crate::residency::limited_host_ram() {
        128 << 20
    } else {
        256 << 20
    }
}

/// Whether the memory lies in the card's memory, written by the CPU through
/// the bus (`VICTORY_SEND_BAR=1`): the copies on the card's drawing queue, which
/// nothing overlaps, then cross no bus. In a captured frame they took 5.4 ms of
/// the card's 30 (342 copies), and take 0.4 this way; but filling it takes the
/// submitting thread 8-9 ms a frame instead of 3 (73-93 MB, run card-3 against
/// card-1), so it is a loss while the card waits for that thread: off by
/// default.
fn on_card() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SEND_BAR").is_some_and(|v| v == "1"))
}

fn memory(host: &Host, size: u64) -> Option<Memory> {
    {
        let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
        let fit = spare.iter().enumerate().filter(|(_, m)| m.size >= size).min_by_key(|(_, m)| m.size).map(|(i, _)| i);
        if let Some(i) = fit {
            return Some(spare.swap_remove(i));
        }
    }
    // By doubles, so that the next of about this size finds it: what
    // submissions send differs from frame to frame.
    let size = size.max(8 << 20).next_power_of_two();
    let mapped = if on_card() { host.mapped_card_buffer(size, false) } else { None };
    let wc_upload = mapped.is_none();
    let (buffer, data) = match mapped {
        Some(made) => made,
        None => host.upload_buffer(size)?,
    };
    name(&buffer, || "bytes a submission sends up".into());
    Some(Memory {
        buffer,
        data: data as usize,
        size,
        wc_upload,
    })
}

/// The submission has run.
pub(super) fn give_back(memory: Memory) {
    let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
    spare.push(memory);
    spare.sort_by_key(|m| std::cmp::Reverse(m.size));
    while spare.iter().map(|m| m.size).sum::<u64>() > kept() {
        spare.remove(0);
    }
}

/// Since the last frame-rate line: bytes copied, runs copied, words stored,
/// microseconds of taking them out of the CPU sides.
pub(super) static STATS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// One copy's sends: ranges copied (offset in the copy, in the memory,
/// bytes), and its pairs (where in the memory, how many).
struct Copy {
    runs: Vec<(usize, u64, usize)>,
    pairs: (u64, u32),
}

/// Where a submission's bytes are taken to.
pub(super) struct Own {
    memory: Memory,
    copies: Vec<Copy>,
}

/// Runs whose pairs are one piece of work.
const RUNS_AT_A_TIME: usize = 512;

/// Bytes of copy runs given to one thread at a time.
const MOVE_SLICE: usize = 128 << 10;

#[derive(Clone, Copy)]
struct MoveSlice {
    src: usize,
    dst: usize,
    len: usize,
}

#[derive(Default)]
struct TakeScratch {
    raw_moves: Vec<(usize, u64, usize)>,
    shorts: Vec<(usize, usize)>,
    work: Vec<(usize, std::ops::Range<usize>, u64)>,
    chunks: Vec<(std::ops::Range<usize>, u64)>,
    slices: Vec<MoveSlice>,
    move_jobs: Vec<std::ops::Range<usize>>,
}

impl TakeScratch {
    fn clear(&mut self) {
        self.raw_moves.clear();
        self.shorts.clear();
        self.work.clear();
        self.chunks.clear();
        self.slices.clear();
        self.move_jobs.clear();
    }
}

static TAKE_SCRATCH: Mutex<Vec<TakeScratch>> = Mutex::new(Vec::new());

struct ScratchGuard(Option<TakeScratch>);

impl ScratchGuard {
    fn acquire() -> Self {
        let scratch = TAKE_SCRATCH.lock().unwrap_or_else(|e| e.into_inner()).pop().unwrap_or_default();
        Self(Some(scratch))
    }
}

impl Drop for ScratchGuard {
    fn drop(&mut self) {
        if let Some(mut s) = self.0.take() {
            s.clear();
            let mut pool = TAKE_SCRATCH.lock().unwrap_or_else(|e| e.into_inner());
            if pool.len() < 4 {
                pool.push(s);
            }
        }
    }
}

#[cfg(target_arch = "x86_64")]
fn has_avx2() -> bool {
    static AVX2: OnceLock<bool> = OnceLock::new();
    *AVX2.get_or_init(|| std::arch::is_x86_feature_detected!("avx2"))
}

/// Non-temporal AVX2 copy into `D3D12_HEAP_TYPE_UPLOAD` write-combined memory
/// without issuing `_mm_sfence` (the caller fences once at the end of its job).
///
/// # Safety
/// AVX2 must be supported; `[src, src + len)` and `[dst, dst + len)` must be
/// valid, non-overlapping ranges.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn stream_copy_avx2_nofence(src: *const u8, dst: *mut u8, len: usize) {
    use std::arch::x86_64::*;
    if len < 64 {
        // SAFETY: valid non-overlapping ranges of `len` bytes.
        unsafe { std::ptr::copy_nonoverlapping(src, dst, len) };
        return;
    }
    let misalign = (dst as usize) & 31;
    let head = if misalign == 0 { 0 } else { 32 - misalign };
    if head > 0 {
        // SAFETY: `head <= 31 < len`, valid non-overlapping ranges.
        unsafe { std::ptr::copy_nonoverlapping(src, dst, head) };
    }
    // SAFETY: `head < len`, and `(dst as usize + head) & 31 == 0`.
    let (mut s, mut d) = unsafe { (src.add(head), dst.add(head)) };
    let mut rem = len - head;
    debug_assert_eq!((d as usize) & 31, 0);
    while rem >= 128 {
        // SAFETY: `rem >= 128`, `s` is readable for 128 bytes, `d` is 32-byte
        // aligned and writable for 128 bytes.
        unsafe {
            let v0 = _mm256_loadu_si256(s.cast());
            let v1 = _mm256_loadu_si256(s.add(32).cast());
            let v2 = _mm256_loadu_si256(s.add(64).cast());
            let v3 = _mm256_loadu_si256(s.add(96).cast());
            _mm256_stream_si256(d.cast(), v0);
            _mm256_stream_si256(d.add(32).cast(), v1);
            _mm256_stream_si256(d.add(64).cast(), v2);
            _mm256_stream_si256(d.add(96).cast(), v3);
            s = s.add(128);
            d = d.add(128);
        }
        rem -= 128;
    }
    while rem >= 32 {
        // SAFETY: `rem >= 32`, `s` is readable for 32 bytes, `d` is 32-byte
        // aligned and writable for 32 bytes.
        unsafe {
            let v = _mm256_loadu_si256(s.cast());
            _mm256_stream_si256(d.cast(), v);
            s = s.add(32);
            d = d.add(32);
        }
        rem -= 32;
    }
    if rem > 0 {
        // SAFETY: remaining `1..=31` tail bytes within `[src, src + len)` and `[dst, dst + len)`.
        unsafe { std::ptr::copy_nonoverlapping(s, d, rem) };
    }
}

/// Non-temporal AVX2 scatter-pair writer into `D3D12_HEAP_TYPE_UPLOAD` WC
/// memory, ending with `_mm_sfence()`.
///
/// # Safety
/// AVX2 must be supported; every `(a, b)` in `ranges` (`a < b`, 4-byte step)
/// must lie in the mapping at `from`, and `to` must have room for all pairs.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn stream_pairs_avx2(from: usize, ranges: &[(usize, usize)], mut to: *mut [u32; 2]) {
    use std::arch::x86_64::*;
    if !(to as usize).is_multiple_of(8) {
        for &(a, b) in ranges {
            for offset in (a..b).step_by(4) {
                // SAFETY: caller guarantees `from + offset` and `to` are valid.
                unsafe {
                    let word = ((from + offset) as *const u32).read_unaligned();
                    to.write_unaligned([offset as u32, word]);
                    to = to.add(1);
                }
            }
        }
        return;
    }
    let mut staged = [[0u32; 2]; 4];
    let mut n_staged = 0usize;
    let step_vec = _mm_setr_epi32(0, 4, 8, 12);
    for &(a, b) in ranges {
        let mut offset = a;
        if n_staged == 0 && (to as usize).is_multiple_of(32) {
            while offset + 16 <= b {
                // SAFETY: `from + offset` has at least 16 readable bytes; `to` is 32-byte aligned
                // and has room for 4 `[offset, word]` pairs (32 bytes).
                unsafe {
                    let vals = _mm_loadu_si128((from + offset) as *const __m128i);
                    let offs = _mm_add_epi32(_mm_set1_epi32(offset as i32), step_vec);
                    let lo = _mm_unpacklo_epi32(offs, vals);
                    let hi = _mm_unpackhi_epi32(offs, vals);
                    let packed = _mm256_set_m128i(hi, lo);
                    _mm256_stream_si256(to.cast(), packed);
                    to = to.add(4);
                }
                offset += 16;
            }
        }
        while offset < b {
            // SAFETY: `from + offset` lies within the copy's CPU mapping.
            let word = unsafe { ((from + offset) as *const u32).read_unaligned() };
            let pair = [offset as u32, word];
            offset += 4;
            if n_staged == 0 && !(to as usize).is_multiple_of(32) {
                // SAFETY: `to` is 8-byte aligned and valid for this pair; advances to 32-byte boundary.
                unsafe {
                    to.write(pair);
                    to = to.add(1);
                }
                continue;
            }
            staged[n_staged] = pair;
            n_staged += 1;
            if n_staged == 4 {
                debug_assert_eq!((to as usize) & 31, 0);
                // SAFETY: `to` is 32-byte aligned and valid for 4 pairs (32 bytes).
                unsafe {
                    let v = _mm256_loadu_si256(staged.as_ptr().cast());
                    _mm256_stream_si256(to.cast(), v);
                    to = to.add(4);
                }
                n_staged = 0;
            }
        }
    }
    for item in &staged[..n_staged] {
        // SAFETY: `to` is 8-byte aligned and valid for the remaining `1..=3` pairs.
        unsafe {
            to.write(*item);
            to = to.add(1);
        }
    }
    _mm_sfence();
}

/// Takes what `dirty` sends up out of the CPU sides.
pub(super) fn take(host: &Host, dirty: &[(std::sync::Arc<Shadow>, Vec<(usize, usize)>)]) -> Option<Own> {
    let began = std::time::Instant::now();
    pass(host)?;
    let mut guard = ScratchGuard::acquire();
    let TakeScratch {
        raw_moves,
        shorts,
        work,
        chunks,
        slices,
        move_jobs,
    } = guard.0.as_mut()?;
    // Runs of whole words of the copy: only those are pairs. (A byte beside
    // them in a word may be the card's.)
    let mut at = 0u64;
    let mut copies = Vec::with_capacity(dirty.len());
    let mut move_bytes = 0usize;
    let mut total_words = 0u64;
    for (shadow, ranges) in dirty {
        let from = shadow.card_data() as usize;
        let mut runs = Vec::new();
        let mut words = 0usize;
        let mut chunk_start = shorts.len();
        let mut chunk_words = 0usize;
        let mut rel_pair_off = 0u64;
        chunks.clear();
        for &(a, b) in ranges {
            if a >= b {
                continue;
            }
            let len = b - a;
            if !short(a, len) {
                runs.push((a, at, len));
                raw_moves.push((from + a, at, len));
                move_bytes += len;
                at += (len as u64).next_multiple_of(32);
            } else {
                let w = len / 4;
                shorts.push((a, b));
                chunk_words += w;
                words += w;
                if shorts.len() - chunk_start >= RUNS_AT_A_TIME {
                    chunks.push((chunk_start..shorts.len(), rel_pair_off));
                    rel_pair_off += (chunk_words * 8) as u64;
                    chunk_start = shorts.len();
                    chunk_words = 0;
                }
            }
        }
        if chunk_words > 0 {
            chunks.push((chunk_start..shorts.len(), rel_pair_off));
        }
        for (range_idx, rel_off) in chunks.drain(..) {
            work.push((from, range_idx, at + rel_off));
        }
        copies.push(Copy { runs, pairs: (at, words as u32) });
        total_words += words as u64;
        at += (words as u64 * 8).next_multiple_of(32);
    }
    if at == 0 {
        return None;
    }
    let memory = memory(host, at)?;
    let base = memory.data;
    let needed_slices = raw_moves.len() + move_bytes / MOVE_SLICE;
    if slices.capacity() < needed_slices {
        slices.reserve(needed_slices - slices.len());
    }
    if move_bytes > 0 && move_bytes < MOVE_SLICE {
        for &(src, rel_dst, len) in &*raw_moves {
            slices.push(MoveSlice { src, dst: base + rel_dst as usize, len });
        }
        move_jobs.push(0..slices.len());
    } else if move_bytes >= MOVE_SLICE {
        let mut job_start = 0usize;
        let mut job_bytes = 0usize;
        for &(src, rel_dst, len) in &*raw_moves {
            let mut off = 0usize;
            while off < len {
                let rem = len - off;
                let room = MOVE_SLICE.saturating_sub(job_bytes);
                let take_len = if rem <= room {
                    rem
                } else {
                    (room.max(64) & !63).min(rem)
                };
                slices.push(MoveSlice {
                    src: src + off,
                    dst: base + rel_dst as usize + off,
                    len: take_len,
                });
                off += take_len;
                job_bytes += take_len;
                if job_bytes >= MOVE_SLICE || off < len {
                    move_jobs.push(job_start..slices.len());
                    job_start = slices.len();
                    job_bytes = 0;
                }
            }
        }
        if job_start < slices.len() {
            move_jobs.push(job_start..slices.len());
        }
    }
    #[cfg(target_arch = "x86_64")]
    let stream_wc = memory.wc_upload && !on_card() && has_avx2();
    let move_count = move_jobs.len();
    let raw_moves_len = raw_moves.len() as u64;
    let one = |i: usize| {
        if i < move_count {
            #[cfg(target_arch = "x86_64")]
            if stream_wc {
                for s in &slices[move_jobs[i].clone()] {
                    // SAFETY: AVX2 checked above; disjoint mapped source and WC destination ranges.
                    unsafe { stream_copy_avx2_nofence(s.src as *const u8, s.dst as *mut u8, s.len) };
                }
                // SAFETY: SSE/AVX2 fence flushing WC streaming stores before GPU submission.
                unsafe { std::arch::x86_64::_mm_sfence() };
                return;
            }
            for s in &slices[move_jobs[i].clone()] {
                // SAFETY: disjoint ranges of the copies' CPU sides and the
                // submission's own memory.
                unsafe { std::ptr::copy_nonoverlapping(s.src as *const u8, s.dst as *mut u8, s.len) };
            }
            return;
        }
        let (from, ref range_idx, rel_to) = work[i - move_count];
        let mut to = (base + rel_to as usize) as *mut [u32; 2];
        #[cfg(target_arch = "x86_64")]
        if stream_wc {
            // SAFETY: AVX2 checked above; `from` and `to` cover disjoint mapped ranges.
            unsafe { stream_pairs_avx2(from, &shorts[range_idx.clone()], to) };
            return;
        }
        for &(a, b) in &shorts[range_idx.clone()] {
            for offset in (a..b).step_by(4) {
                // SAFETY: inside the copy's mapping (its CPU side, which
                // the thread that asked, and waits, alone writes in these
                // ranges) and inside the memory, which has room for every
                // pair, a piece of work's behind the last one's.
                unsafe {
                    let word = ((from + offset) as *const u32).read_unaligned();
                    to.write([offset as u32, word]);
                    to = to.add(1);
                }
            }
        }
    };
    let total_jobs = move_count + work.len();
    if total_jobs <= 1 || (move_bytes < (32 << 10) && total_words < 1024) {
        (0..total_jobs).for_each(&one);
    } else {
        crate::shadow::wide_each_ref(total_jobs, &one);
    }
    STATS[0].fetch_add(move_bytes as u64, Ordering::Relaxed);
    STATS[1].fetch_add(raw_moves_len, Ordering::Relaxed);
    STATS[2].fetch_add(total_words, Ordering::Relaxed);
    STATS[3].fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
    Some(Own { memory, copies })
}

impl Own {
    /// Records the sends into `list`; the copies that `looked` says are in
    /// `COPY_DEST`, the others in the common state. Those with a "before" are
    /// left readable by compute shaders. Returns the resulting resource state
    /// of each `dirty` entry (`None` if untouched).
    ///
    /// # Safety
    /// An open list of ours, whose compute state is set anew behind this.
    pub(super) unsafe fn record(
        &self,
        host: &Host,
        list: &ID3D12GraphicsCommandList,
        dirty: &[(std::sync::Arc<Shadow>, Vec<(usize, usize)>)],
        looked: impl Fn(&Shadow) -> bool,
    ) -> Vec<Option<D3D12_RESOURCE_STATES>> {
        let read = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
        let write = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        let dest = D3D12_RESOURCE_STATE_COPY_DEST;
        let (mut first, mut last) = (Vec::new(), Vec::new());
        let mut states = Vec::with_capacity(dirty.len());
        for ((shadow, _), copy) in dirty.iter().zip(&self.copies) {
            for &(a, from, n) in &copy.runs {
                // SAFETY: the caller's; live buffers, ranges inside them.
                unsafe { list.CopyBufferRegion(&shadow.buffer, a as u64, &self.memory.buffer, from, n as u64) };
            }
            let mut state = (looked(shadow) || !copy.runs.is_empty()).then_some(dest);
            if copy.pairs.1 > 0 {
                if let Some(was) = state {
                    first.push(transition(&shadow.buffer, was, write));
                }
                state = Some(write);
            }
            let hashed = shadow.card_sides().is_some_and(|(_, before, _)| before.is_some());
            if let Some(was) = state
                && hashed
                && (!copy.runs.is_empty() || copy.pairs.1 > 0)
            {
                last.push(transition(&shadow.buffer, was, read));
                state = Some(read);
            }
            states.push(state);
        }
        // SAFETY: the caller's; live objects.
        unsafe {
            if !first.is_empty() {
                list.ResourceBarrier(&first);
            }
            if let Some(pass) = pass(host)
                && self.copies.iter().any(|c| c.pairs.1 > 0)
            {
                list.SetComputeRootSignature(&pass.root);
                list.SetPipelineState(&pass.pso);
                list.SetComputeRootShaderResourceView(1, self.memory.buffer.GetGPUVirtualAddress());
                let mut last_uav = 0u64;
                for ((shadow, _), copy) in dirty.iter().zip(&self.copies).filter(|(_, c)| c.pairs.1 > 0) {
                    let uav = shadow.buffer.GetGPUVirtualAddress();
                    if uav != last_uav {
                        list.SetComputeRootUnorderedAccessView(2, uav);
                        last_uav = uav;
                    }
                    const MOST: u32 = 64 * D3D12_CS_DISPATCH_MAX_THREAD_GROUPS_PER_DIMENSION;
                    let (at, words) = copy.pairs;
                    let mut done = 0;
                    while done < words {
                        let n = (words - done).min(MOST);
                        let constants = [at as u32 + done * 8, n];
                        list.SetComputeRoot32BitConstants(0, 2, constants.as_ptr().cast(), 0);
                        list.Dispatch(n.div_ceil(64), 1, 1);
                        done += n;
                    }
                }
            }
            if !last.is_empty() {
                list.ResourceBarrier(&last);
            }
        }
        states
    }

    /// The memory, to be kept until the submission has run.
    pub(super) fn memory(self) -> Memory {
        self.memory
    }
}

#[cfg(all(test, target_arch = "x86_64"))]
mod stream_tests {
    use super::{has_avx2, stream_copy_avx2_nofence, stream_pairs_avx2};

    #[test]
    fn avx2_stream_copy_handles_every_alignment_and_length() {
        if !has_avx2() {
            return;
        }
        let src: Vec<u8> = (0..1024).map(|i| (i * 37 + 11) as u8).collect();
        let mut dst = vec![0u8; 1152];
        for dst_off in 0..64 {
            for src_off in [0usize, 1, 7, 15, 31, 33] {
                for len in [0usize, 1, 15, 31, 32, 33, 63, 64, 65, 127, 128, 129, 255, 513] {
                    dst.fill(0xAA);
                    // SAFETY: AVX2 checked above; `src` and `dst` slices are valid and disjoint.
                    unsafe {
                        stream_copy_avx2_nofence(src.as_ptr().add(src_off), dst.as_mut_ptr().add(dst_off), len);
                        std::arch::x86_64::_mm_sfence();
                    }
                    assert_eq!(&dst[..dst_off], &vec![0xAA; dst_off][..]);
                    assert_eq!(&dst[dst_off..dst_off + len], &src[src_off..src_off + len]);
                    assert!(dst[dst_off + len..].iter().all(|&b| b == 0xAA));
                }
            }
        }
    }

    #[test]
    fn avx2_stream_pairs_handles_unaligned_head_body_and_tail() {
        if !has_avx2() {
            return;
        }
        let words: Vec<u32> = (0..128).map(|i| 0xDEAD_0000 | i).collect();
        #[repr(align(32))]
        struct Aligned([[u32; 2]; 140]);
        let mut out = Aligned([[0u32; 2]; 140]);
        let ranges = [(0usize, 12usize), (20, 64), (80, 108)];
        let expected: Vec<[u32; 2]> = ranges
            .iter()
            .flat_map(|&(a, b)| (a..b).step_by(4).map(|off| [off as u32, words[off / 4]]))
            .collect();
        for start_slot in 0..8 {
            out.0.fill([u32::MAX; 2]);
            // SAFETY: AVX2 checked above; `words` and `out` are valid and disjoint.
            unsafe {
                stream_pairs_avx2(words.as_ptr() as usize, &ranges, out.0.as_mut_ptr().add(start_slot));
            }
            assert_eq!(&out.0[start_slot..start_slot + expected.len()], &expected[..]);
            assert!(out.0[..start_slot].iter().all(|&p| p == [u32::MAX; 2]));
            assert!(out.0[start_slot + expected.len()..].iter().all(|&p| p == [u32::MAX; 2]));
        }
    }
}

