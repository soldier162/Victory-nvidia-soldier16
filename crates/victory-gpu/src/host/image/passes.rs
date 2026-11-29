//! The image's compute passes, and the bookkeeping of buffer states for the
//! lists of ours.
//!
//! All three work on raw buffers in the card's memory and no byte of them
//! crosses the bus:
//!
//! - **apply**: `host/send.rs` `SCATTER` (`card.Store(p.x, p.y)` over pairs):
//!   a landed stream's pairs are stored into SEEN, "title memory as the card
//!   last learned it".
//! - **merge by dword**: stage (what a capture read out of title memory) into
//!   LIVE, SEEN and GATHERED, dword by dword, where a declared shader write is
//!   not done with.
//! - **gather**: the dwords whose LIVE differs from GATHERED become
//!   (byte offset, value) pairs in a stream buffer, and GATHERED is brought up
//!   to LIVE. The relay thread fetches the pairs and writes title memory.
//!
//! The rules are those of `Model` in `model.rs`, which the tests hold the
//! passes to dword for dword. The record functions set the pipeline, the root
//! signature, the root constants and views, and dispatch; no barriers inside:
//! the caller owns states ([`States`]).
//!
//! Threads: the pipelines are made by [`ensure`] on the start thread, never on
//! a thread that submits (the title's watchdog: a pipeline made inline can
//! wait in the driver for its shader cache for longer than 30 s). The record
//! functions run on the submitting thread, or on the sender with the
//! submission.

use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

use crate::host::send;
use crate::host::{compile, name, transition};

/// Most thread groups one dispatch may have in one dimension. The caller cuts
/// a pass over more parts than this into several dispatches.
pub(super) const GROUPS_MOST: u32 = 65_535;

/// Merge by dword. One group is one part of at most 4 KiB: 64 threads of 16
/// dwords. Root parameters in order: constants, parts, stage, live, seen,
/// gathered. A part is 12 bytes: offset in the stage, offset in the copy,
/// dwords (1 to 1024).
const MERGE: &str = r#"
#define RS "RootConstants(num32BitConstants=1, b0), SRV(t0), SRV(t1), UAV(u0), UAV(u1), UAV(u2)"
cbuffer Job : register(b0) { uint first; };
ByteAddressBuffer parts : register(t0);
ByteAddressBuffer stage : register(t1);
RWByteAddressBuffer live : register(u0);
RWByteAddressBuffer seen : register(u1);
RWByteAddressBuffer gathered : register(u2);
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint3 thread : SV_GroupThreadID) {
    uint3 p = parts.Load3((first + group.x) * 12u);
    for (uint k = 0; k < 16u; k++) {
        uint i = thread.x * 16u + k;
        if (i >= p.z) return;
        uint s = stage.Load(p.x + i * 4u);
        uint was = seen.Load(p.y + i * 4u);
        if (s != was) {
            seen.Store(p.y + i * 4u, s);
            if (gathered.Load(p.y + i * 4u) == was) {
                live.Store(p.y + i * 4u, s);
                gathered.Store(p.y + i * 4u, s);
            }
        }
    }
}
"#;

/// Gather. Root parameters in order: constants, parts, live, gathered, stream,
/// counts. A part is 8 bytes: offset in the copy, dwords (1 to 1024). A pair
/// that finds no room (`slot >= capacity`) is not stored and its GATHERED is
/// not updated, so a later gather finds exactly those; the count keeps
/// counting.
const GATHER: &str = r#"
#define RS "RootConstants(num32BitConstants=4, b0), SRV(t0), SRV(t1), UAV(u0), UAV(u1), UAV(u2)"
cbuffer Job : register(b0) { uint first; uint capacity; uint count_at; uint stream_at; };
ByteAddressBuffer parts : register(t0);
ByteAddressBuffer live : register(t1);
RWByteAddressBuffer gathered : register(u0);
RWByteAddressBuffer stream : register(u1);
RWByteAddressBuffer counts : register(u2);
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint3 thread : SV_GroupThreadID) {
    uint2 p = parts.Load2((first + group.x) * 8u);
    for (uint k = 0; k < 16u; k++) {
        uint i = thread.x * 16u + k;
        if (i >= p.y) return;
        uint at = p.x + i * 4u;
        uint v = live.Load(at);
        if (v != gathered.Load(at)) {
            uint slot;
            counts.InterlockedAdd(count_at, 1u, slot);
            if (slot < capacity) {
                stream.Store2(stream_at + slot * 8u, uint2(at, v));
                gathered.Store(at, v);
            }
        }
    }
}
"#;

/// The merge and the gather: a root signature and a pipeline each. The apply
/// pass is `send`'s.
pub(super) struct Passes {
    merge: send::Pass,
    gather: send::Pass,
}

static PASSES: OnceLock<Option<Passes>> = OnceLock::new();

/// Compiles `source` as `make_pass` of `send.rs` compiles `SCATTER`: the root
/// signature is inside the code.
fn make(device: &ID3D12Device, source: &str, label: &'static str) -> Option<send::Pass> {
    let code = compile(
        source,
        windows::core::s!("main"),
        windows::core::s!("cs_5_1"),
    )
    .inspect_err(|e| tracing::warn!(error = %e, pass = label, "the image's pass did not compile"))
    .ok()?;
    // SAFETY: the code lives through the calls; the root signature is inside
    // it.
    unsafe {
        let root: ID3D12RootSignature = device
            .CreateRootSignature(0, &code)
            .inspect_err(|e| tracing::warn!(error = %e, pass = label, "no root signature for the image's pass"))
            .ok()?;
        let pso: ID3D12PipelineState = device
            .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE {
                    pShaderBytecode: code.as_ptr().cast(),
                    BytecodeLength: code.len(),
                },
                ..Default::default()
            })
            .inspect_err(
                |e| tracing::warn!(error = %e, pass = label, "no pipeline for the image's pass"),
            )
            .ok()?;
        name(&pso, || format!("victory: the image's {label}"));
        Some(send::Pass { root, pso })
    }
}

/// Makes the two pipelines once (`start()` calls it, and tests with a device),
/// never on a thread that submits. `None` for good if either could not be
/// made: the image stays off.
pub(super) fn ensure(device: &ID3D12Device) -> Option<&'static Passes> {
    PASSES
        .get_or_init(|| {
            let merge = make(device, MERGE, "merge by dword")?;
            let gather = make(device, GATHER, "gather")?;
            Some(Passes { merge, gather })
        })
        .as_ref()
}

/// The passes, `None` until [`ensure`] made them (or if it could not).
pub(super) fn get() -> Option<&'static Passes> {
    PASSES.get().and_then(|made| made.as_ref())
}

/// Stores the pairs of one stretch of a stream into SEEN, with `send`'s
/// pass. `pairs_gpu` is the stream's address, `at` the stretch's first byte in
/// it, `count` its pairs, `seen_gpu` the buffer stored into. The stream is read
/// as a non-pixel shader resource, SEEN as unordered access: the caller's
/// barriers. A stretch of more pairs than one dispatch holds is cut here.
///
/// # Safety
/// `list` is open; the addresses are those of live buffers of the sizes the
/// pairs name, which the list keeps alive until it has run.
pub(super) unsafe fn record_apply(
    pass: &send::Pass,
    list: &ID3D12GraphicsCommandList,
    pairs_gpu: u64,
    at: u32,
    count: u32,
    seen_gpu: u64,
) {
    // The stream is read as raw 8-byte pairs: an offset off the pair grid would
    // read every pair one dword out.
    if at % 8 != 0 {
        tracing::warn!(
            at,
            "an apply of the image at an offset off 8 was not recorded"
        );
        return;
    }
    if count == 0 || pairs_gpu == 0 || seen_gpu == 0 {
        if count != 0 {
            tracing::warn!(
                count,
                "an apply of the image with an address of 0 was not recorded"
            );
        }
        return;
    }
    // Each group is 64 pairs; more than one dispatch holds goes in pieces.
    let per_dispatch = u64::from(GROUPS_MOST) * 64;
    let mut done = 0u64;
    // SAFETY: the caller's.
    unsafe {
        list.SetComputeRootSignature(&pass.root);
        list.SetPipelineState(&pass.pso);
        list.SetComputeRootShaderResourceView(1, pairs_gpu);
        list.SetComputeRootUnorderedAccessView(2, seen_gpu);
        while done < u64::from(count) {
            let now = (u64::from(count) - done).min(per_dispatch);
            // Offsets are bytes into the stream; a stream is far under 4 GiB (a
            // copy's stretch is capped at a million pairs), checked.
            let Some(first) = u64::from(at)
                .checked_add(done * 8)
                .and_then(|b| u32::try_from(b).ok())
            else {
                tracing::warn!(
                    at,
                    count,
                    "an apply of the image runs past 4 GiB of stream and was cut"
                );
                return;
            };
            let constants = [first, now as u32];
            list.SetComputeRoot32BitConstants(0, 2, constants.as_ptr().cast(), 0);
            list.Dispatch((now as u32).div_ceil(64), 1, 1);
            done += now;
        }
    }
}

/// Merges `groups` parts of the parts table, from part `first`, from the stage
/// into LIVE, SEEN and GATHERED. The parts table (12 bytes a part, see
/// `MERGE`) and the stage are read as non-pixel shader resources, the three
/// copies are unordered access. `groups <= GROUPS_MOST`: the caller cuts. Two
/// parts of one dispatch must not overlap (the merge is not atomic across
/// threads).
///
/// # Safety
/// `list` is open; the addresses are those of live buffers that hold what the
/// parts name, kept alive by the list until it has run.
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn record_merge(
    p: &Passes,
    list: &ID3D12GraphicsCommandList,
    parts_gpu: u64,
    first: u32,
    groups: u32,
    stage_gpu: u64,
    live_gpu: u64,
    seen_gpu: u64,
    gathered_gpu: u64,
) {
    if groups == 0 {
        return;
    }
    if groups > GROUPS_MOST || [parts_gpu, stage_gpu, live_gpu, seen_gpu, gathered_gpu].contains(&0)
    {
        tracing::warn!(
            groups,
            "a merge of the image with too many groups or an address of 0 was not recorded"
        );
        return;
    }
    // SAFETY: the caller's.
    unsafe {
        list.SetComputeRootSignature(&p.merge.root);
        list.SetPipelineState(&p.merge.pso);
        list.SetComputeRoot32BitConstants(0, 1, (&raw const first).cast(), 0);
        list.SetComputeRootShaderResourceView(1, parts_gpu);
        list.SetComputeRootShaderResourceView(2, stage_gpu);
        list.SetComputeRootUnorderedAccessView(3, live_gpu);
        list.SetComputeRootUnorderedAccessView(4, seen_gpu);
        list.SetComputeRootUnorderedAccessView(5, gathered_gpu);
        list.Dispatch(groups, 1, 1);
    }
}

/// Gathers `groups` parts of the parts table (8 bytes a part, see `GATHER`)
/// from part `first`: the dwords whose LIVE differs from GATHERED go to the
/// stream from `stream_at` bytes on, up to `capacity` pairs, and
/// `counts[count_at]` counts every one that differed (`count_at` in bytes, a
/// dword a copy of the submission, zeroed before). LIVE and the parts are read
/// as non-pixel shader resources; GATHERED, the stream and the counts are
/// unordered access. `groups <= GROUPS_MOST`: the caller cuts.
///
/// # Safety
/// `list` is open; the addresses are those of live buffers that hold what the
/// parts name, the stream has room for `capacity` pairs at `stream_at`, kept
/// alive by the list until it has run.
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn record_gather(
    p: &Passes,
    list: &ID3D12GraphicsCommandList,
    parts_gpu: u64,
    first: u32,
    groups: u32,
    live_gpu: u64,
    gathered_gpu: u64,
    stream_gpu: u64,
    stream_at: u32,
    capacity: u32,
    counts_gpu: u64,
    count_at: u32,
) {
    if groups == 0 {
        return;
    }
    // Raw buffer access drops the low address bits: a count slot off a dword
    // would take the add into its neighbour, a stream off a pair would store
    // every pair one dword out.
    if count_at % 4 != 0 || stream_at % 8 != 0 {
        tracing::warn!(
            count_at,
            stream_at,
            "a gather of the image with an offset off its grid was not recorded"
        );
        return;
    }
    if groups > GROUPS_MOST
        || [parts_gpu, live_gpu, gathered_gpu, stream_gpu, counts_gpu].contains(&0)
    {
        tracing::warn!(
            groups,
            "a gather of the image with too many groups or an address of 0 was not recorded"
        );
        return;
    }
    let constants = [first, capacity, count_at, stream_at];
    // SAFETY: the caller's.
    unsafe {
        list.SetComputeRootSignature(&p.gather.root);
        list.SetPipelineState(&p.gather.pso);
        list.SetComputeRoot32BitConstants(0, 4, constants.as_ptr().cast(), 0);
        list.SetComputeRootShaderResourceView(1, parts_gpu);
        list.SetComputeRootShaderResourceView(2, live_gpu);
        list.SetComputeRootUnorderedAccessView(3, gathered_gpu);
        list.SetComputeRootUnorderedAccessView(4, stream_gpu);
        list.SetComputeRootUnorderedAccessView(5, counts_gpu);
        list.Dispatch(groups, 1, 1);
    }
}

/// A UAV barrier with no resource, as the first barrier of the compare list in
/// `Host::card_record`: every unordered access of the list so far is done
/// before the next one begins.
pub(super) fn uav_barrier() -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                pResource: std::mem::ManuallyDrop::new(None),
            }),
        },
    }
}

/// What state each buffer a list of ours uses is in, so each change of use is
/// one explicit transition and the first use is none.
///
/// A buffer is in the common state when an `ExecuteCommandLists` call begins
/// (they return to it when one ends), and inside one list its first use
/// promotes it without a barrier. Every later change of use is a
/// `transition(buffer, was, next)`, batched into one `ResourceBarrier` call by
/// [`States::flush`]. A `States` lives for one list.
pub(super) struct States {
    /// The buffer and the state it was last wanted in.
    held: Vec<(ID3D12Resource, D3D12_RESOURCE_STATES)>,
    /// Transitions noted and not recorded yet.
    barriers: Vec<D3D12_RESOURCE_BARRIER>,
}

impl States {
    pub(super) fn new() -> Self {
        States {
            held: Vec::new(),
            barriers: Vec::new(),
        }
    }

    /// Notes that the next commands use `buffer` as `state`: the first time it
    /// is named in this list, nothing (the use promotes it); afterwards one
    /// transition from the state it was last wanted in, none if that is the
    /// same. A UAV-to-UAV hazard is not a transition: the caller records
    /// [`uav_barrier`].
    pub(super) fn want(&mut self, buffer: &ID3D12Resource, state: D3D12_RESOURCE_STATES) {
        // Buffers are told apart by their interface pointer: one object, one pointer.
        match self
            .held
            .iter_mut()
            .find(|(held, _)| held.as_raw() == buffer.as_raw())
        {
            None => self.held.push((buffer.clone(), state)),
            Some((_, was)) if *was == state => {}
            Some((_, was)) => {
                self.barriers.push(transition(buffer, *was, state));
                *was = state;
            }
        }
    }

    /// Records the transitions noted since the last flush, in one call. The
    /// buffers the barriers borrow are held by `self`. Does nothing when there
    /// are none.
    ///
    /// # Safety
    /// `list` is open.
    pub(super) unsafe fn flush(&mut self, list: &ID3D12GraphicsCommandList) {
        if self.barriers.is_empty() {
            return;
        }
        // SAFETY: the caller's; the barriers name buffers `self.held` keeps alive.
        unsafe { crate::barstat::rb(list, &self.barriers) };
        self.barriers.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::super::model::{Model, Ops, scenarios};
    use super::*;
    use crate::host::{Host, host};

    /// Dwords in each of the buffers of a test: a little over 64 KiB. Not 64 KiB itself: a
    /// `uav_buffer` of that size comes from the pool of made-ahead buffers
    /// (`crate::ahead::SIZE`), which tests of the host list's pool count on.
    const DWORDS: usize = 16_640;
    const BYTES: u64 = (DWORDS * 4) as u64;
    /// Bytes of the stream that must stay as they were: the gather starts after them.
    const STREAM_AT: u32 = 4096;
    const STREAM_BYTES: u64 = BYTES;

    /// The device side of a scenario: the model's state, mirrored in buffers on
    /// the card, with every operation run by the passes and the three copies
    /// compared with the model dword for dword after it.
    struct Rig {
        host: &'static Host,
        passes: &'static Passes,
        pass: &'static send::Pass,
        model: Model,
        live: ID3D12Resource,
        seen: ID3D12Resource,
        gathered: ID3D12Resource,
        stage: ID3D12Resource,
        stream: ID3D12Resource,
        counts: ID3D12Resource,
    }

    impl Rig {
        fn new(host: &'static Host) -> Option<Rig> {
            let passes = ensure(&host.device)?;
            let pass = send::pass(host)?;
            let buffer = |size: u64| host.uav_buffer(size);
            Some(Rig {
                host,
                passes,
                pass,
                model: Model {
                    title: vec![0; DWORDS],
                    live: vec![0; DWORDS],
                    seen: vec![0; DWORDS],
                    gathered: vec![0; DWORDS],
                },
                live: buffer(BYTES)?,
                seen: buffer(BYTES)?,
                gathered: buffer(BYTES)?,
                stage: buffer(BYTES)?,
                stream: buffer(STREAM_BYTES)?,
                counts: buffer(256)?,
            })
        }

        /// Runs `record` in a list of its own on the drawing queue and waits.
        fn run(&self, record: impl FnOnce(&ID3D12GraphicsCommandList, &mut States)) {
            let commands = self.host.new_list().expect("a command list");
            let mut states = States::new();
            record(&commands.list, &mut states);
            // SAFETY: the list is open and ours; everything it names lives on
            // `self` until the synchronous submission ends.
            unsafe {
                commands.list.Close().expect("close the list");
                self.host.execute_sync_internal(&commands);
                self.host
                    .device
                    .GetDeviceRemovedReason()
                    .expect("the device remains healthy");
            }
        }

        /// Puts `words` into `buffer` from byte `at`, through upload memory.
        fn write(&self, buffer: &ID3D12Resource, at: u64, words: &[u32]) {
            let bytes = (words.len() * 4) as u64;
            let (upload, data) = self
                .host
                .upload_buffer(bytes.max(4))
                .expect("an upload buffer");
            // SAFETY: the mapping is `bytes` long at least; the copy reads inside it.
            unsafe {
                data.cast::<u32>()
                    .copy_from_nonoverlapping(words.as_ptr(), words.len())
            };
            self.run(|list, states| {
                states.want(buffer, D3D12_RESOURCE_STATE_COPY_DEST);
                states.want(&upload, D3D12_RESOURCE_STATE_COPY_SOURCE);
                // SAFETY: the list is open; both buffers are big enough.
                unsafe {
                    states.flush(list);
                    list.CopyBufferRegion(buffer, at, &upload, 0, bytes);
                }
            });
        }

        /// The first `bytes` of `buffer`, read back.
        fn read(&self, buffer: &ID3D12Resource, bytes: u64) -> Vec<u32> {
            let back = self
                .host
                .read_back_buffer(bytes)
                .expect("a read-back buffer");
            self.run(|list, states| {
                states.want(buffer, D3D12_RESOURCE_STATE_COPY_SOURCE);
                states.want(&back, D3D12_RESOURCE_STATE_COPY_DEST);
                // SAFETY: the list is open; both buffers are big enough.
                unsafe {
                    states.flush(list);
                    list.CopyBufferRegion(&back, 0, buffer, 0, bytes);
                }
            });
            let mut words = vec![0u32; (bytes / 4) as usize];
            // SAFETY: the copy is done; the mapping is read inside its size.
            unsafe {
                let mut mapped = std::ptr::null_mut();
                back.Map(
                    0,
                    Some(&D3D12_RANGE {
                        Begin: 0,
                        End: bytes as usize,
                    }),
                    Some(&mut mapped),
                )
                .expect("map");
                words
                    .as_mut_ptr()
                    .copy_from_nonoverlapping(mapped.cast::<u32>(), words.len());
                back.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
            }
            words
        }

        /// The three copies against the model's.
        fn check(&self, what: &str) {
            for (name, buffer, model) in [
                ("live", &self.live, &self.model.live),
                ("seen", &self.seen, &self.model.seen),
                ("gathered", &self.gathered, &self.model.gathered),
            ] {
                let device = self.read(buffer, BYTES);
                if let Some(at) = (0..DWORDS).find(|&i| device[i] != model[i]) {
                    panic!(
                        "{what}: {name}[{at}] is {:#x} on the card, {:#x} in the model",
                        device[at], model[at]
                    );
                }
            }
        }

        /// The parts of `[at, at + n)` dwords, cut at 1,024 dwords, with the
        /// stage kept at the same offsets as the copy.
        fn parts(at: usize, n: usize, with_stage: bool) -> Vec<u32> {
            let mut words = Vec::new();
            let mut done = 0;
            while done < n {
                let now = (n - done).min(1024);
                let offset = ((at + done) * 4) as u32;
                if with_stage {
                    words.extend([offset, offset, now as u32]);
                } else {
                    words.extend([offset, now as u32]);
                }
                done += now;
            }
            words
        }
    }

    impl Ops for Rig {
        fn model(&self) -> &Model {
            &self.model
        }
        fn title_write(&mut self, x: usize, v: u32) {
            // Title memory is not on the card.
            self.model.title[x] = v;
        }
        fn shader_write(&mut self, x: usize, v: u32) {
            self.model.live[x] = v;
            self.write(&self.live, (x * 4) as u64, &[v]);
        }
        fn merge_whole(&mut self, at: usize, n: usize) {
            // The whole merge is copies: the stage into the three.
            let stage = self.model.stage(at, n);
            self.model.merge_whole(at, &stage);
            for buffer in [&self.live, &self.seen, &self.gathered] {
                self.write(buffer, (at * 4) as u64, &stage);
            }
            self.check("merge_whole");
        }
        fn merge_words(&mut self, at: usize, n: usize) {
            let stage = self.model.stage(at, n);
            self.model.merge_words(at, &stage);
            self.write(&self.stage, (at * 4) as u64, &stage);
            let parts = Rig::parts(at, n, true);
            let (upload, data) = self
                .host
                .upload_buffer((parts.len() * 4) as u64)
                .expect("an upload buffer");
            // SAFETY: the mapping holds the parts.
            unsafe {
                data.cast::<u32>()
                    .copy_from_nonoverlapping(parts.as_ptr(), parts.len())
            };
            let groups = (parts.len() / 3) as u32;
            self.run(|list, states| {
                states.want(&self.stage, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
                for buffer in [&self.live, &self.seen, &self.gathered] {
                    states.want(buffer, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
                }
                // SAFETY: the list is open; the buffers are live and big enough.
                unsafe {
                    states.flush(list);
                    record_merge(
                        self.passes,
                        list,
                        upload.GetGPUVirtualAddress(),
                        0,
                        groups,
                        self.stage.GetGPUVirtualAddress(),
                        self.live.GetGPUVirtualAddress(),
                        self.seen.GetGPUVirtualAddress(),
                        self.gathered.GetGPUVirtualAddress(),
                    );
                }
            });
            self.check("merge_words");
        }
        fn gather(&mut self, at: usize, n: usize, capacity: usize) -> (Vec<[u32; 2]>, u32) {
            // Which dwords differ is the model's to say. Which of them the card stores when there is no
            // room for all is up to the order its threads run in, so the pairs are checked against the
            // set, and the model takes what the card stored.
            let changed: Vec<usize> = (at..at + n)
                .filter(|&x| self.model.live[x] != self.model.gathered[x])
                .collect();
            // Fill the stream with a pattern, so the part before `STREAM_AT` can be checked and the
            // pairs beyond the count are told from what was written.
            let pattern: Vec<u32> = (0..STREAM_BYTES as usize / 4)
                .map(|i| 0xa5a5_0000 | i as u32)
                .collect();
            self.write(&self.stream, 0, &pattern);
            self.write(&self.counts, 0, &[0u32; 64]);
            let parts = Rig::parts(at, n, false);
            let (upload, data) = self
                .host
                .upload_buffer((parts.len() * 4) as u64)
                .expect("an upload buffer");
            // SAFETY: the mapping holds the parts.
            unsafe {
                data.cast::<u32>()
                    .copy_from_nonoverlapping(parts.as_ptr(), parts.len())
            };
            let groups = (parts.len() / 2) as u32;
            self.run(|list, states| {
                states.want(&self.live, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
                for buffer in [&self.gathered, &self.stream, &self.counts] {
                    states.want(buffer, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
                }
                // SAFETY: the list is open; the buffers are live and big enough.
                unsafe {
                    states.flush(list);
                    record_gather(
                        self.passes,
                        list,
                        upload.GetGPUVirtualAddress(),
                        0,
                        groups,
                        self.live.GetGPUVirtualAddress(),
                        self.gathered.GetGPUVirtualAddress(),
                        self.stream.GetGPUVirtualAddress(),
                        STREAM_AT,
                        capacity as u32,
                        self.counts.GetGPUVirtualAddress(),
                        0,
                    );
                }
            });
            let count = self.read(&self.counts, 256)[0];
            assert_eq!(count as usize, changed.len(), "gather: count");
            let kept = changed.len().min(capacity);
            let stream = self.read(&self.stream, STREAM_BYTES);
            let first = (STREAM_AT / 4) as usize;
            assert_eq!(
                &stream[..first],
                &pattern[..first],
                "gather: the stream before stream_at"
            );
            let pairs: Vec<[u32; 2]> = (0..kept)
                .map(|i| [stream[first + i * 2], stream[first + i * 2 + 1]])
                .collect();
            let mut seen_at = std::collections::HashSet::new();
            for &[offset, value] in &pairs {
                let x = (offset / 4) as usize;
                assert!(
                    changed.contains(&x),
                    "gather: a pair for dword {x}, which did not differ"
                );
                assert!(seen_at.insert(x), "gather: dword {x} twice");
                assert_eq!(value, self.model.live[x], "gather: the value of dword {x}");
                // The model's gathered follows what the card stored.
                self.model.gathered[x] = value;
            }
            let after = first + kept * 2;
            assert_eq!(
                &stream[after..],
                &pattern[after..],
                "gather: the stream after the pairs"
            );
            self.check("gather");
            (pairs, count)
        }
        fn land(&mut self, pairs: &[[u32; 2]]) {
            self.model.land(pairs);
        }
        fn apply(&mut self, pairs: &[[u32; 2]]) {
            self.model.apply(pairs);
            if pairs.is_empty() {
                return;
            }
            let words: Vec<u32> = pairs.iter().flatten().copied().collect();
            let (upload, data) = self
                .host
                .upload_buffer((words.len() * 4) as u64)
                .expect("an upload buffer");
            // SAFETY: the mapping holds the pairs.
            unsafe {
                data.cast::<u32>()
                    .copy_from_nonoverlapping(words.as_ptr(), words.len())
            };
            self.run(|list, states| {
                states.want(&upload, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
                states.want(&self.seen, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
                // SAFETY: the list is open; the buffers are live and big enough.
                unsafe {
                    states.flush(list);
                    record_apply(
                        self.pass,
                        list,
                        upload.GetGPUVirtualAddress(),
                        0,
                        pairs.len() as u32,
                        self.seen.GetGPUVirtualAddress(),
                    );
                }
            });
            self.check("apply");
        }
        fn make_twins(&mut self) {
            self.model.seen = self.model.live.clone();
            self.model.gathered = self.model.live.clone();
            self.run(|list, states| {
                states.want(&self.live, D3D12_RESOURCE_STATE_COPY_SOURCE);
                states.want(&self.seen, D3D12_RESOURCE_STATE_COPY_DEST);
                states.want(&self.gathered, D3D12_RESOURCE_STATE_COPY_DEST);
                // SAFETY: the list is open; the buffers are the same size.
                unsafe {
                    states.flush(list);
                    list.CopyBufferRegion(&self.seen, 0, &self.live, 0, BYTES);
                    list.CopyBufferRegion(&self.gathered, 0, &self.live, 0, BYTES);
                }
            });
            self.check("make_twins");
        }
    }

    /// Sequences 2 to 8 and 10 of `model.rs`, run through the passes on four
    /// buffers of 64 KiB, compared with `Model` dword for dword after every
    /// step.
    #[test]
    fn the_passes_do_what_the_model_does() {
        let Some(host) = host() else { return };
        for (number, name, scenario) in scenarios() {
            // 1 is copies, not a pass; 9 pins what is given up and has nothing of the passes in it.
            if matches!(number, 1 | 9) {
                continue;
            }
            let Some(mut rig) = Rig::new(host) else {
                return;
            };
            scenario(&mut rig);
            rig.check(name);
        }
    }

    /// One merge of 70,000 groups, cut in two dispatches: every dword is merged.
    #[test]
    fn a_merge_of_seventy_thousand_groups_is_cut_in_two() {
        let Some(host) = host() else { return };
        let Some(rig) = Rig::new(host) else { return };
        // 70,000 parts of one dword each, each at a dword of its own (parts of one dispatch must not
        // overlap), so the buffers of this test are bigger than the rig's.
        let dwords = 70_000usize;
        let bytes = (dwords * 4) as u64;
        let (Some(stage), Some(live), Some(seen), Some(gathered)) = (
            host.uav_buffer(bytes),
            host.uav_buffer(bytes),
            host.uav_buffer(bytes),
            host.uav_buffer(bytes),
        ) else {
            return;
        };
        let title: Vec<u32> = (0..dwords as u32)
            .map(|i| i.wrapping_mul(2_654_435_761) | 1)
            .collect();
        rig.write(&stage, 0, &title);
        let parts: Vec<u32> = (0..dwords as u32).flat_map(|i| [i * 4, i * 4, 1]).collect();
        let (upload, data) = host
            .upload_buffer((parts.len() * 4) as u64)
            .expect("an upload buffer");
        // SAFETY: the mapping holds the parts.
        unsafe {
            data.cast::<u32>()
                .copy_from_nonoverlapping(parts.as_ptr(), parts.len())
        };
        rig.run(|list, states| {
            states.want(&stage, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
            for buffer in [&live, &seen, &gathered] {
                states.want(buffer, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
            }
            // SAFETY: the list is open; the buffers are live and hold the parts' offsets.
            unsafe {
                states.flush(list);
                let mut first = 0u32;
                while (first as usize) < dwords {
                    let groups = (dwords as u32 - first).min(GROUPS_MOST);
                    record_merge(
                        rig.passes,
                        list,
                        upload.GetGPUVirtualAddress(),
                        first,
                        groups,
                        stage.GetGPUVirtualAddress(),
                        live.GetGPUVirtualAddress(),
                        seen.GetGPUVirtualAddress(),
                        gathered.GetGPUVirtualAddress(),
                    );
                    first += groups;
                }
            }
        });
        // Seen was zero and every title word is odd: every dword differs, is merged into all three.
        for (name, buffer) in [("live", &live), ("seen", &seen), ("gathered", &gathered)] {
            let words = rig.read(buffer, bytes);
            assert!(
                words == title,
                "{name} of the 70,000-group merge differs from the stage"
            );
        }
    }

    /// The pairs of an apply beyond one dispatch are stored too.
    #[test]
    fn an_apply_of_more_pairs_than_one_dispatch_holds_stores_them_all() {
        let Some(host) = host() else { return };
        let Some(pass) = send::pass(host) else { return };
        let Some(rig) = Rig::new(host) else { return };
        // 65,535 * 64 = 4,194,240 pairs make one dispatch: one more makes two.
        let pairs = 65_535usize * 64 + 100;
        let Some(target) = host.uav_buffer((pairs * 4) as u64) else {
            return;
        };
        let list: Vec<u32> = (0..pairs as u32)
            .flat_map(|i| [i * 4, i ^ 0x5a5a_5a5a])
            .collect();
        let (upload, data) = host
            .upload_buffer((list.len() * 4) as u64)
            .expect("an upload buffer");
        // SAFETY: the mapping holds the pairs.
        unsafe {
            data.cast::<u32>()
                .copy_from_nonoverlapping(list.as_ptr(), list.len())
        };
        rig.run(|commands, states| {
            states.want(&upload, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
            states.want(&target, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
            // SAFETY: the list is open; the buffers are live and big enough.
            unsafe {
                states.flush(commands);
                record_apply(
                    pass,
                    commands,
                    upload.GetGPUVirtualAddress(),
                    0,
                    pairs as u32,
                    target.GetGPUVirtualAddress(),
                );
            }
        });
        let words = rig.read(&target, (pairs * 4) as u64);
        assert!(
            words
                .iter()
                .enumerate()
                .all(|(i, &w)| w == (i as u32 ^ 0x5a5a_5a5a)),
            "a pair was not stored"
        );
    }

    /// `States` notes the first use without a barrier and later changes with one.
    #[test]
    fn states_promote_the_first_use_and_transition_later_ones() {
        let Some(host) = host() else { return };
        let Some(buffer) = host.uav_buffer(256) else {
            return;
        };
        let mut states = States::new();
        states.want(&buffer, D3D12_RESOURCE_STATE_COPY_DEST);
        assert!(states.barriers.is_empty());
        states.want(&buffer, D3D12_RESOURCE_STATE_COPY_DEST);
        assert!(states.barriers.is_empty());
        states.want(&buffer, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        assert_eq!(states.barriers.len(), 1);
        assert_eq!(states.held.len(), 1);
        assert_eq!(uav_barrier().Type, D3D12_RESOURCE_BARRIER_TYPE_UAV);
    }
}
