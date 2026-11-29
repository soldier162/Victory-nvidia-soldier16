//! The twin: a second pipeline state of our code for a program of the title's,
//! and the seam where a dispatch records it in place of the title's.
//!
//! What a recognised program (`Shader::ours_entry`) whose entry has code of its
//! own ([`super::Entry::program`]) and whose slots resolved for its container
//! gets, with `VICTORY_OURS=1`:
//!
//! * One more root parameter on its root signature ([`with_places`]): 16 root
//!   constants at `b0, space2`, the places block of [`super::places`]. The
//!   title's translated code ignores it and ours reads it. It is appended
//!   after every parameter the translation defines, so no index the layer
//!   already uses moves. The pipeline of the title's program then has a root
//!   signature of another layout, so its pipeline-library name is new once, one
//!   more driver compile of it on a worker (see the design notes); with the
//!   master unset nothing is added and the signature is today's.
//! * A pipeline state of our DXIL over that same root signature, made on a
//!   worker ([`submit`]) after the title's own, waiting for the code
//!   ([`super::code`]), never delaying the title's pipeline and never made on
//!   a thread that records. Until it exists, and for good if it cannot be
//!   made, the title's program runs, which is always correct.
//!
//! At the dispatch ([`Twin::set`]) the title's pipeline state has been set by
//! `bind` with every root argument; ours sets its own pipeline state and the
//! places, then the caller dispatches, directly or through `ExecuteIndirect`.
//! Every view, root constant and root view that `bind` set stands and is the
//! title's own host copy on the card, so the twin adds no copy and no hop: the
//! only bytes that move are the 64 of the places block, into the command list.
//!
//! Threads: [`Seam`] and the pipeline's twin cell are read on the thread that
//! records the dispatch (one atomic load, no lock); [`submit`] returns at once
//! from any thread; the pipeline state is made on the thread
//! `victory-ours-twin`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use windows::Win32::Graphics::Direct3D12::*;

use super::check;
use super::code::{self, Program, State};
use super::places::{DWORDS, Miss};
use super::{COUNT, entry};

/// The register space of the places block (`cbuffer Places : register(b0, space2)` of our code's header). The translated programs use space 0 for the title's user data and samplers and space 1 for its root views.
pub(crate) const PLACES_SPACE: u32 = 2;

/// Dwords a root signature may hold (the D3D12 limit); a root constant costs one, a root view two, a descriptor table one.
pub(crate) const ROOT_LIMIT: u32 = 64;

/// What `params` cost of a root signature's 64 dwords.
fn root_dwords(params: &[D3D12_ROOT_PARAMETER1]) -> u32 {
    params
        .iter()
        .map(|p| match p.ParameterType {
            // SAFETY: the union member read is the one the type says is set.
            D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS => unsafe {
                p.Anonymous.Constants.Num32BitValues
            },
            D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE => 1,
            _ => 2,
        })
        .fold(0u32, u32::saturating_add)
}

/// The root parameter of the places block, visible to every stage.
pub(crate) fn places_parameter() -> D3D12_ROOT_PARAMETER1 {
    D3D12_ROOT_PARAMETER1 {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
        Anonymous: D3D12_ROOT_PARAMETER1_0 {
            Constants: D3D12_ROOT_CONSTANTS {
                ShaderRegister: 0,
                RegisterSpace: PLACES_SPACE,
                Num32BitValues: DWORDS as u32,
            },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    }
}

/// Appends the places parameter to `params`, and says its index; None, with `params` untouched, when the 64 dwords have no room for 16 more. Called while a host pipeline's root signature is put together, on the thread that makes the pipeline.
pub(crate) fn with_places(params: &mut Vec<D3D12_ROOT_PARAMETER1>) -> Option<u32> {
    if root_dwords(params).saturating_add(DWORDS as u32) > ROOT_LIMIT {
        return None;
    }
    let index = u32::try_from(params.len()).ok()?;
    params.push(places_parameter());
    Some(index)
}

/// Our pipeline state for one pipeline of the title's.
pub(crate) struct Twin {
    pub(crate) pso: ID3D12PipelineState,
    /// How the card meter and the frame listing name it (`ours <entry>`).
    pub(crate) name: String,
}

impl Twin {
    /// Sets our pipeline state and the places block on `list`, whose compute root signature is the title's with the places parameter at `param`. The caller dispatches. On the thread that records `list`, after `bind` set the title's roots; nothing else of the list's state changes, so everything `bind` set stands for ours.
    pub(crate) fn set(&self, list: &ID3D12GraphicsCommandList, param: u32, places: &[u32; DWORDS]) {
        // SAFETY: an open list whose root signature has 16 constants at `param` (the one `with_places` appended); `places` is 16 dwords that live through the call, which copies them.
        unsafe {
            list.SetPipelineState(&self.pso);
            list.SetComputeRoot32BitConstants(param, DWORDS as u32, places.as_ptr().cast(), 0);
        }
    }
}

/// The twin of one host pipeline, made on the worker: unset until then, `Some(None)` when it could not be made.
pub(crate) type Cell = Arc<OnceLock<Option<Twin>>>;

/// What a host pipeline of a recognised program keeps for its twin. Kept on the pipeline (`HostPipeline::ours`) by the thread that made it.
pub(crate) struct Seam {
    /// The registry index of the entry whose code the twin runs.
    pub(crate) entry: u8,
    /// The index of the places parameter in the pipeline's root signature.
    pub(crate) param: u32,
    pub(crate) twin: Cell,
    /// The root signature's bytes, which name the twin in the pipeline library.
    root_blob: Arc<[u8]>,
    /// The root signature has static samplers, so the twin skips the library as the title's pipeline does (`library::with_static_samplers`).
    static_samplers: bool,
    /// The pipeline states of check mode's passes ([`super::check`]) over this root signature, each made on the worker the first time check mode asks for it.
    passes: Mutex<HashMap<check::Pass, Cell>>,
}

impl Seam {
    pub(crate) fn new(entry: u8, param: u32, root_blob: Arc<[u8]>, static_samplers: bool) -> Seam {
        Seam {
            entry,
            param,
            twin: Arc::new(OnceLock::new()),
            root_blob,
            static_samplers,
            passes: Mutex::new(HashMap::new()),
        }
    }

    /// Hands the twin to the worker: `root` is the pipeline's root signature, `label` names the pipeline in logs. Returns at once; any thread.
    pub(crate) fn queue(&self, root: &ID3D12RootSignature, label: &str) {
        let Some(program) = entry(self.entry).and_then(|e| e.program) else {
            let _ = self.twin.set(None);
            return;
        };
        submit(Job {
            entry: self.entry,
            program,
            root: root.clone(),
            root_blob: self.root_blob.clone(),
            static_samplers: self.static_samplers,
            cell: self.twin.clone(),
            label: label.to_owned(),
            name: format!("ours {}", entry(self.entry).map_or("?", |e| e.name())),
            counted: true,
        });
    }

    /// The cell of the pipeline state of check pass `pass` over `root` (the pipeline's root signature, `label` names the pipeline in logs): made on the worker the first time it is asked for, the same cell afterwards, so a pass is not ready at its first ask and the dispatch skips its check. Takes the lock of this pipeline's pass table for a lookup and, the first time, a send; any thread that records a dispatch.
    pub(crate) fn pass(&self, pass: check::Pass, root: &ID3D12RootSignature, label: &str) -> Cell {
        let mut passes = self.passes.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cell) = passes.get(&pass) {
            return cell.clone();
        }
        let cell: Cell = Arc::new(OnceLock::new());
        passes.insert(pass, cell.clone());
        drop(passes);
        let program = check::program(pass);
        submit(Job {
            entry: self.entry,
            program,
            root: root.clone(),
            root_blob: self.root_blob.clone(),
            static_samplers: self.static_samplers,
            cell: cell.clone(),
            label: label.to_owned(),
            name: format!(
                "ours {} check {}",
                entry(self.entry).map_or("?", |e| e.name()),
                program.name
            ),
            counted: false,
        });
        cell
    }
}

/// How the twin of a dispatch stands.
pub(crate) enum Choice<'a> {
    /// Made: record it.
    Made(&'a Twin),
    /// Not made yet (the compile or the pipeline is still on the worker).
    NotReady,
    /// Will not be made this run.
    Refused,
}

/// What `cell` holds, as the dispatch needs it: one load.
pub(crate) fn choice(cell: &OnceLock<Option<Twin>>) -> Choice<'_> {
    match cell.get() {
        Some(Some(twin)) => Choice::Made(twin),
        Some(None) => Choice::Refused,
        None => Choice::NotReady,
    }
}

/// What a dispatch of an entry that is switched on comes to, as far as the seam can tell: what it records, or why the title's program runs.
pub(crate) type Verdict<'a> = Result<(&'a Twin, [u32; 3], [u32; DWORDS]), Miss>;

/// The decisions of the seam, in their order, over what the dispatch knows: indirect executions joined (`merged`, which only an indirect dispatch minds), the group letting the entry run (`grouped`), the twin's cell, the entry's conversion of the group counts (`regroup`) for a dispatch with the title's counts `groups` (`direct`: they are known), and the places (`places`, asked for last, only when everything before it allows). Pure: counting and telling the group's state are the caller's, on the thread that records the dispatch. A miss that is about the contract ([`Miss::contract`]) is the only one that calls for the group to be held.
pub(crate) fn decide<'a>(
    merged: bool,
    grouped: bool,
    twin: &'a OnceLock<Option<Twin>>,
    regroup: Option<fn([u32; 3]) -> Option<[u32; 3]>>,
    direct: bool,
    groups: [u32; 3],
    places: impl FnOnce() -> Result<[u32; DWORDS], Miss>,
) -> Verdict<'a> {
    if merged && !direct {
        return Err(Miss::Merged);
    }
    if !grouped {
        return Err(Miss::Group);
    }
    let twin = match choice(twin) {
        Choice::Made(twin) => twin,
        Choice::NotReady => return Err(Miss::TwinNotReady),
        Choice::Refused => return Err(Miss::TwinRefused),
    };
    // ours dispatches the title's own group counts unless the entry converts them, which it can for a direct dispatch only
    let ours_groups = match (regroup, direct) {
        (None, _) => groups,
        (Some(regroup), true) => match regroup(groups) {
            Some(converted) if !converted.contains(&0) => converted,
            _ => return Err(Miss::Groups),
        },
        (Some(_), false) => return Err(Miss::Groups),
    };
    Ok((twin, ours_groups, places()?))
}

/// One twin for the worker to make.
struct Job {
    entry: u8,
    program: &'static Program,
    root: ID3D12RootSignature,
    root_blob: Arc<[u8]>,
    static_samplers: bool,
    cell: Cell,
    label: String,
    /// What the pipeline is called for the card meter: `ours <entry>`, or `ours <entry> check <pass>`.
    name: String,
    /// Whether it is the entry's own twin, which the line counts (a check pass is not).
    counted: bool,
}

/// How long the worker waits for a program's code before it gives the pipeline up: far over a compile and a cold shader cache.
const CODE_WAIT: Duration = Duration::from_secs(300);

/// How often the worker asks the driver again for a pipeline the memory guard put off, one second apart.
const MEMORY_RETRIES: u32 = 60;

/// Why a twin was not made, for the entry's line.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Failed {
    /// The root signature had no room for the places (the title's program of this variant keeps its own signature).
    NoRoom,
    /// Our code did not compile, or not in time.
    Code,
    /// The driver refused the pipeline state.
    Driver,
}

impl Failed {
    const ALL: [Failed; 3] = [Failed::NoRoom, Failed::Code, Failed::Driver];

    fn text(self) -> &'static str {
        match self {
            Failed::NoRoom => "no room in the root signature",
            Failed::Code => "code not compiled",
            Failed::Driver => "pipeline refused",
        }
    }
}

/// Twins made, by entry.
static MADE: [AtomicU64; COUNT] = [const { AtomicU64::new(0) }; COUNT];
/// Twins not made, by entry and reason.
static FAILED: [[AtomicU64; Failed::ALL.len()]; COUNT] =
    [const { [const { AtomicU64::new(0) }; Failed::ALL.len()] }; COUNT];
/// Dispatches that ran ours in place, by entry.
static PLACED: [AtomicU64; COUNT] = [const { AtomicU64::new(0) }; COUNT];

fn note_failed(index: u8, why: Failed) {
    if let Some(n) = FAILED
        .get(usize::from(index))
        .and_then(|r| r.get(why as usize))
    {
        n.fetch_add(1, Relaxed);
    }
}

/// A variant whose root signature had no room for the places was left without a twin: counted and logged (once per pipeline the maker keeps). Called from the thread that makes the pipeline.
pub(crate) fn note_no_room(index: u8, label: &str) {
    note_failed(index, Failed::NoRoom);
    tracing::info!(
        "our program {}: {label} has no twin, its root signature has no room for the {DWORDS} dwords of places; the title's program runs",
        entry(index).map_or("?", |e| e.name())
    );
}

/// A dispatch of entry `index` ran ours in place (counted for the line). Any thread that records a dispatch.
pub(crate) fn note_placed(index: u8) {
    if let Some(n) = PLACED.get(usize::from(index)) {
        n.fetch_add(1, Relaxed);
    }
}

/// The part of an entry's line about its twins: made, not made with the reasons, and dispatches in place. Empty until something is counted.
pub(crate) fn summary(index: usize) -> String {
    let (Some(made), Some(failed), Some(placed)) =
        (MADE.get(index), FAILED.get(index), PLACED.get(index))
    else {
        return String::new();
    };
    let (made, placed) = (made.load(Relaxed), placed.load(Relaxed));
    let failed: Vec<String> = failed
        .iter()
        .enumerate()
        .filter_map(|(i, n)| {
            let n = n.load(Relaxed);
            (n > 0).then(|| format!("{n} {}", Failed::ALL[i].text()))
        })
        .collect();
    if made == 0 && failed.is_empty() && placed == 0 {
        return String::new();
    }
    let mut text = format!("{made} twins made");
    if !failed.is_empty() {
        text += &format!(", not made: {}", failed.join(", "));
    }
    text + &format!(", {placed} dispatches in place")
}

/// The queue to the worker, made with it by the first submit; None when no thread could be started.
static QUEUE: OnceLock<Option<Mutex<Sender<Job>>>> = OnceLock::new();

/// Asks for a twin to be made, once, and returns at once; any thread. The program's compile starts now ([`code::submit`]), as early as its inputs are known, so it is under way while the pipeline of the title's is still being made. With the master unset the twin is none and nothing starts.
fn submit(job: Job) {
    if !super::enabled() {
        let _ = job.cell.set(None);
        return;
    }
    code::submit(job.program);
    let queue = QUEUE.get_or_init(|| {
        let (sender, receiver) = channel::<Job>();
        match std::thread::Builder::new()
            .name("victory-ours-twin".into())
            .spawn(move || work(receiver))
        {
            Ok(_) => Some(Mutex::new(sender)),
            Err(e) => {
                tracing::warn!(error = %e, "ours: no thread for making the twin pipelines; the title's programs run");
                None
            }
        }
    });
    let (index, cell, counted) = (job.entry, job.cell.clone(), job.counted);
    // a sender is not `Sync` on every toolchain: held under a lock for the one send
    let sent = queue.as_ref().is_some_and(|q| {
        q.lock()
            .unwrap_or_else(|e| e.into_inner())
            .send(job)
            .is_ok()
    });
    if !sent {
        if counted {
            note_failed(index, Failed::Code);
        }
        let _ = cell.set(None);
    }
}

/// The worker's loop, on the thread `victory-ours-twin`: one twin after another, each once its code is there.
fn work(receiver: Receiver<Job>) {
    for job in receiver {
        let name = entry(job.entry).map_or("?", |e| e.name());
        let made = make(&job);
        match made {
            Ok(twin) => {
                if let Some(n) = MADE.get(usize::from(job.entry)).filter(|_| job.counted) {
                    n.fetch_add(1, Relaxed);
                }
                tracing::info!(
                    "our program {name}: {} made for {}",
                    if job.counted {
                        "twin"
                    } else {
                        twin.name.as_str()
                    },
                    job.label
                );
                let _ = job.cell.set(Some(twin));
            }
            Err((why, text)) => {
                if job.counted {
                    note_failed(job.entry, why);
                }
                tracing::warn!(
                    "our program {name}: no {} for {}: {text}; the title's program runs",
                    if job.counted {
                        "twin"
                    } else {
                        job.name.as_str()
                    },
                    job.label
                );
                let _ = job.cell.set(None);
            }
        }
    }
}

/// The twin of `job`: waits for the code, then makes the pipeline state; a pipeline the memory guard put off is asked for again a second later, a bounded number of times.
fn make(job: &Job) -> Result<Twin, (Failed, String)> {
    let code = match code::wait(job.program, CODE_WAIT) {
        State::Ready(code) => code,
        State::Failed(why) => return Err((Failed::Code, why)),
        State::Compiling => {
            return Err((
                Failed::Code,
                "its code was still compiling after five minutes".to_owned(),
            ));
        }
        State::Absent => return Err((Failed::Code, "its code was never submitted".to_owned())),
    };
    let mut tries = 0;
    loop {
        match crate::pipeline::host::twin_pipeline(
            &job.root,
            &job.root_blob,
            job.static_samplers,
            &code,
            &job.label,
        ) {
            Ok(pso) => {
                return Ok(Twin {
                    pso,
                    name: job.name.clone(),
                });
            }
            Err(e) => {
                // put off for the PC's memory: not refused, asked for again later
                if crate::memguard::take_deferred() && tries < MEMORY_RETRIES {
                    tries += 1;
                    std::thread::sleep(Duration::from_secs(1));
                    continue;
                }
                return Err((Failed::Driver, format!("{e}")));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
    use windows::Win32::Graphics::Direct3D::ID3DBlob;
    use windows::Win32::Graphics::Direct3D12::D3D_ROOT_SIGNATURE_VERSION_1_1;
    use windows::Win32::Graphics::Dxgi::Common::*;
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
    use windows::core::Interface;

    /// The title's stand-in program, written for this test and nothing of the title's: reads a raw buffer through the heap index in its first user-data dword and writes another through the second, four words, adding one. Its user data is `b0, space0` as a translated program's is.
    const TITLE_SOURCE: &str = "\
cbuffer User : register(b0, space0) { uint4 user; };
[numthreads(4, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    ByteAddressBuffer source = ResourceDescriptorHeap[user.x];
    RWByteAddressBuffer target = ResourceDescriptorHeap[user.y];
    target.Store(id.x * 4, source.Load(id.x * 4) + 1u);
}
";

    /// Our twin of it, with other arithmetic (twice the word plus a word of the entry's own), reading and writing through the places block.
    const TWIN_SOURCE: &str = "\
[numthreads(4, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    RWRAW(1).Store(id.x * 4, RAW(0).Load(id.x * 4) * 2u + WORD(0));
}
";

    /// The words the title's stand-in reads.
    const INPUT: [u32; 4] = [10, 20, 30, 40];

    fn compiled(name: &'static str, source: &'static str) -> Option<Vec<u8>> {
        let program = Program {
            name,
            source,
            entry: "main",
            defines: &[],
            half: false,
        };
        match code::compile_for_test(&program) {
            Ok(code) => Some(code),
            Err(why) => {
                eprintln!("no DXC compiler here ({why}): not run");
                None
            }
        }
    }

    /// A device, a queue and what one run needs, on the software adapter only (never the card).
    struct Rig {
        device: ID3D12Device,
        queue: ID3D12CommandQueue,
        allocator: ID3D12CommandAllocator,
        list: ID3D12GraphicsCommandList,
        fence: ID3D12Fence,
        event: HANDLE,
        submitted: u64,
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            // SAFETY: our own event.
            unsafe {
                let _ = CloseHandle(self.event);
            }
        }
    }

    impl Rig {
        fn new() -> Option<Rig> {
            // SAFETY: plain object creation on a device of our own.
            unsafe {
                let adapter = crate::host::warp_adapter().ok()?;
                let mut device: Option<ID3D12Device> = None;
                D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device).ok()?;
                let device = device?;
                let mut model = D3D12_FEATURE_DATA_SHADER_MODEL {
                    HighestShaderModel: D3D_SHADER_MODEL_6_6,
                };
                device
                    .CheckFeatureSupport(
                        D3D12_FEATURE_SHADER_MODEL,
                        (&raw mut model).cast(),
                        size_of_val(&model) as u32,
                    )
                    .ok()?;
                if model.HighestShaderModel.0 < D3D_SHADER_MODEL_6_6.0 {
                    eprintln!("the software adapter has no shader model 6.6: not run");
                    return None;
                }
                let queue: ID3D12CommandQueue = device
                    .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                        Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                        ..Default::default()
                    })
                    .ok()?;
                let allocator: ID3D12CommandAllocator = device
                    .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                    .ok()?;
                let list: ID3D12GraphicsCommandList = device
                    .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)
                    .ok()?;
                let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).ok()?;
                let event = CreateEventW(None, false, false, None).ok()?;
                Some(Rig {
                    device,
                    queue,
                    allocator,
                    list,
                    fence,
                    event,
                    submitted: 0,
                })
            }
        }

        /// Records with `record` and waits for the card (the software adapter).
        fn run(&mut self, record: impl FnOnce(&ID3D12GraphicsCommandList)) {
            record(&self.list);
            self.submitted += 1;
            // SAFETY: our list, queue and fence; the allocator is reset only after the card finished.
            unsafe {
                self.list.Close().unwrap();
                let run: ID3D12CommandList = self.list.cast().unwrap();
                self.queue.ExecuteCommandLists(&[Some(run)]);
                self.queue.Signal(&self.fence, self.submitted).unwrap();
                self.fence
                    .SetEventOnCompletion(self.submitted, self.event)
                    .unwrap();
                assert_eq!(
                    WaitForSingleObject(self.event, 60_000),
                    WAIT_OBJECT_0,
                    "the software adapter did not finish"
                );
                let removed = self.device.GetDeviceRemovedReason();
                assert!(removed.is_ok(), "device lost: {removed:?}");
                self.allocator.Reset().unwrap();
                self.list.Reset(&self.allocator, None).unwrap();
            }
        }

        fn buffer(
            &self,
            kind: D3D12_HEAP_TYPE,
            flags: D3D12_RESOURCE_FLAGS,
            state: D3D12_RESOURCE_STATES,
            bytes: u64,
        ) -> ID3D12Resource {
            let heap = D3D12_HEAP_PROPERTIES {
                Type: kind,
                ..Default::default()
            };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: bytes.max(1),
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: flags,
                ..Default::default()
            };
            let mut out: Option<ID3D12Resource> = None;
            // SAFETY: plain buffer creation.
            unsafe {
                self.device
                    .CreateCommittedResource(
                        &heap,
                        D3D12_HEAP_FLAG_NONE,
                        &desc,
                        state,
                        None,
                        &mut out,
                    )
                    .unwrap()
            };
            out.unwrap()
        }
    }

    /// The title's root signature as a translated program defines it: four user-data dwords at `b0, space0`; with the places at index 1 when `with` says so. Directly indexed heaps, as every host pipeline's.
    fn root(device: &ID3D12Device, with: bool) -> ID3D12RootSignature {
        let mut params = vec![D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Constants: D3D12_ROOT_CONSTANTS {
                    ShaderRegister: 0,
                    RegisterSpace: 0,
                    Num32BitValues: 4,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        }];
        if with {
            assert_eq!(with_places(&mut params), Some(1));
        }
        let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
            Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
            Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
                Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                    NumParameters: params.len() as u32,
                    pParameters: params.as_ptr(),
                    Flags: D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED
                        | D3D12_ROOT_SIGNATURE_FLAG_SAMPLER_HEAP_DIRECTLY_INDEXED,
                    ..Default::default()
                },
            },
        };
        // SAFETY: the description points at `params`, which lives through the call.
        unsafe {
            let mut blob: Option<ID3DBlob> = None;
            D3D12SerializeVersionedRootSignature(&desc, &mut blob, None).unwrap();
            let blob = blob.unwrap();
            let bytes = std::slice::from_raw_parts(
                blob.GetBufferPointer().cast::<u8>(),
                blob.GetBufferSize(),
            );
            device.CreateRootSignature(0, bytes).unwrap()
        }
    }

    fn pipeline(
        device: &ID3D12Device,
        root: &ID3D12RootSignature,
        code: &[u8],
    ) -> ID3D12PipelineState {
        let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            // SAFETY: a borrowed pointer the description never releases.
            pRootSignature: unsafe { std::mem::transmute_copy(root) },
            CS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: code.as_ptr().cast(),
                BytecodeLength: code.len(),
            },
            ..Default::default()
        };
        // SAFETY: the description points at live data.
        unsafe { device.CreateComputePipelineState(&desc).unwrap() }
    }

    /// What the test records: the title's program or ours, directly or through an indirect dispatch, over one input and one output buffer.
    struct Scene {
        /// Held so that the view at heap index 2 points at a live buffer.
        _input: ID3D12Resource,
        heap: ID3D12DescriptorHeap,
        output: ID3D12Resource,
        readback: ID3D12Resource,
        arguments: ID3D12Resource,
        signature: ID3D12CommandSignature,
    }

    fn scene(rig: &Rig) -> Scene {
        let input = rig.buffer(
            D3D12_HEAP_TYPE_UPLOAD,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_GENERIC_READ,
            16,
        );
        let output = rig.buffer(
            D3D12_HEAP_TYPE_DEFAULT,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            16,
        );
        let readback = rig.buffer(
            D3D12_HEAP_TYPE_READBACK,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_COPY_DEST,
            16,
        );
        let arguments = rig.buffer(
            D3D12_HEAP_TYPE_UPLOAD,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_GENERIC_READ,
            16,
        );
        // SAFETY: CPU-visible buffers of 16 bytes of our own; the heap and views are made on our device and point at them.
        unsafe {
            let mut at = std::ptr::null_mut();
            input.Map(0, None, Some(&mut at)).unwrap();
            std::ptr::copy_nonoverlapping(INPUT.as_ptr(), at.cast::<u32>(), 4);
            input.Unmap(0, None);
            // the indirect arguments: one group of the program's four threads
            arguments.Map(0, None, Some(&mut at)).unwrap();
            std::ptr::copy_nonoverlapping([1u32, 1, 1].as_ptr(), at.cast::<u32>(), 3);
            arguments.Unmap(0, None);
            let heap: ID3D12DescriptorHeap = rig
                .device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 4,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .unwrap();
            let step = rig
                .device
                .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
                as usize;
            let start = heap.GetCPUDescriptorHandleForHeapStart();
            // heap index 2: the input as a raw view; heap index 3: the output as a raw view
            let mut srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                Shader4ComponentMapping: 0x1688,
                ..Default::default()
            };
            srv.Anonymous.Buffer = D3D12_BUFFER_SRV {
                FirstElement: 0,
                NumElements: 4,
                StructureByteStride: 0,
                Flags: D3D12_BUFFER_SRV_FLAG_RAW,
            };
            rig.device.CreateShaderResourceView(
                &input,
                Some(&srv),
                D3D12_CPU_DESCRIPTOR_HANDLE {
                    ptr: start.ptr + 2 * step,
                },
            );
            let mut uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                ..Default::default()
            };
            uav.Anonymous.Buffer = D3D12_BUFFER_UAV {
                FirstElement: 0,
                NumElements: 4,
                StructureByteStride: 0,
                CounterOffsetInBytes: 0,
                Flags: D3D12_BUFFER_UAV_FLAG_RAW,
            };
            rig.device.CreateUnorderedAccessView(
                &output,
                None,
                Some(&uav),
                D3D12_CPU_DESCRIPTOR_HANDLE {
                    ptr: start.ptr + 3 * step,
                },
            );
            let argument = D3D12_INDIRECT_ARGUMENT_DESC {
                Type: D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH,
                ..Default::default()
            };
            let mut signature: Option<ID3D12CommandSignature> = None;
            rig.device
                .CreateCommandSignature(
                    &D3D12_COMMAND_SIGNATURE_DESC {
                        ByteStride: 12,
                        NumArgumentDescs: 1,
                        pArgumentDescs: &argument,
                        NodeMask: 0,
                    },
                    None,
                    &mut signature,
                )
                .unwrap();
            Scene {
                _input: input,
                heap,
                output,
                readback,
                arguments,
                signature: signature.unwrap(),
            }
        }
    }

    /// Records one dispatch of the title's pipeline `title` (whose root signature is `root`), then, for ours, the seam: the twin and the places. `indirect` dispatches through the command signature. Returns the four words the card wrote.
    fn dispatch(
        rig: &mut Rig,
        scene: &Scene,
        root: &ID3D12RootSignature,
        title: &ID3D12PipelineState,
        ours: Option<(&Twin, [u32; DWORDS])>,
        indirect: bool,
    ) -> [u32; 4] {
        // SAFETY: an open list; the heap, the root signature and the pipelines live through the run.
        rig.run(|list| unsafe {
            list.SetDescriptorHeaps(&[Some(scene.heap.clone())]);
            list.SetComputeRootSignature(root);
            list.SetPipelineState(title);
            // the title's user data: the heap indices of its two views
            list.SetComputeRoot32BitConstants(0, 4, [2u32, 3, 0, 0].as_ptr().cast(), 0);
            if let Some((twin, places)) = &ours {
                twin.set(list, 1, places);
            }
            if indirect {
                list.ExecuteIndirect(&scene.signature, 1, &scene.arguments, 0, None, 0);
            } else {
                list.Dispatch(1, 1, 1);
            }
            let barrier = D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                        pResource: std::mem::transmute_copy(&scene.output),
                        Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                        StateBefore: D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                        StateAfter: D3D12_RESOURCE_STATE_COPY_SOURCE,
                    }),
                },
            };
            list.ResourceBarrier(&[barrier]);
            list.CopyBufferRegion(&scene.readback, 0, &scene.output, 0, 16);
            let back = D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                        pResource: std::mem::transmute_copy(&scene.output),
                        Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                        StateBefore: D3D12_RESOURCE_STATE_COPY_SOURCE,
                        StateAfter: D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    }),
                },
            };
            list.ResourceBarrier(&[back]);
        });
        let mut words = [0u32; 4];
        // SAFETY: the read-back buffer holds the 16 bytes the list copied.
        unsafe {
            let mut at = std::ptr::null_mut();
            scene.readback.Map(0, None, Some(&mut at)).unwrap();
            std::ptr::copy_nonoverlapping(at.cast::<u32>(), words.as_mut_ptr(), 4);
            scene.readback.Unmap(0, None);
        }
        words
    }

    /// The places block of the stand-in's slots: the input at heap index 2, the output at 3, and one word of the entry's own.
    fn places(word: u32) -> [u32; DWORDS] {
        let mut block = [0u32; DWORDS];
        block[super::super::places::place_dword(0)] = 2;
        block[super::super::places::place_dword(1)] = 3;
        block[super::super::places::word_dword(0)] = word;
        block
    }

    /// The title's program alone, ours in place, and the title's again where ours is refused, each leave the bytes their arithmetic gives, for a direct dispatch and for an indirect one, on the software adapter. Ours follows the title's pipeline state on the same list and root signature, as the seam records it.
    #[test]
    fn the_titles_ours_and_a_refused_dispatch_each_give_their_bytes() {
        let (Some(title_code), Some(twin_code)) = (
            compiled("twin test title", TITLE_SOURCE),
            compiled("twin test ours", TWIN_SOURCE),
        ) else {
            return;
        };
        let Some(mut rig) = Rig::new() else {
            eprintln!("no software adapter: not run");
            return;
        };
        let root = root(&rig.device, true);
        let title = pipeline(&rig.device, &root, &title_code);
        let made: OnceLock<Option<Twin>> = OnceLock::new();
        let _ = made.set(Some(Twin {
            pso: pipeline(&rig.device, &root, &twin_code),
            name: "ours test".to_owned(),
        }));
        let refused_cell: OnceLock<Option<Twin>> = OnceLock::new();
        let _ = refused_cell.set(None);
        let scene = scene(&rig);
        let theirs = [11u32, 21, 31, 41];
        let ours = INPUT.map(|w| w * 2 + 5);
        for indirect in [false, true] {
            assert_eq!(
                dispatch(&mut rig, &scene, &root, &title, None, indirect),
                theirs,
                "the title's, indirect {indirect}"
            );
            let (decided, groups, block) =
                decide(false, true, &made, None, !indirect, [1, 1, 1], || {
                    Ok(places(5))
                })
                .expect("everything allows ours");
            assert_eq!(groups, [1, 1, 1]);
            assert_eq!(
                dispatch(
                    &mut rig,
                    &scene,
                    &root,
                    &title,
                    Some((decided, block)),
                    indirect
                ),
                ours,
                "ours in place, indirect {indirect}"
            );
            // refused: the seam's decision says a miss and hands back nothing of ours, so the title's program runs and writes again
            let refused = decide(
                false,
                true,
                &refused_cell,
                None,
                !indirect,
                [1, 1, 1],
                || Ok(places(5)),
            )
            .ok()
            .map(|(twin, _, block)| (twin, block));
            assert!(refused.is_none());
            assert_eq!(
                dispatch(&mut rig, &scene, &root, &title, refused, indirect),
                theirs,
                "refused, indirect {indirect}"
            );
        }
    }

    /// A pipeline of the title's that takes the places parameter too runs the title's program unchanged when its dispatch records no twin: the extra parameter is ignored by the translated code.
    #[test]
    fn the_titles_program_ignores_the_places_parameter() {
        let Some(title_code) = compiled("twin test title", TITLE_SOURCE) else {
            return;
        };
        let Some(mut rig) = Rig::new() else {
            eprintln!("no software adapter: not run");
            return;
        };
        let (plain, grown) = (root(&rig.device, false), root(&rig.device, true));
        let scene = scene(&rig);
        let theirs = [11u32, 21, 31, 41];
        let on_plain = pipeline(&rig.device, &plain, &title_code);
        let on_grown = pipeline(&rig.device, &grown, &title_code);
        assert_eq!(
            dispatch(&mut rig, &scene, &plain, &on_plain, None, false),
            theirs
        );
        // the grown signature's places parameter is never set here: the program does not read it
        assert_eq!(
            dispatch(&mut rig, &scene, &grown, &on_grown, None, false),
            theirs
        );
    }

    #[test]
    fn the_places_parameter_is_sixteen_constants_at_space_two_after_the_others() {
        let constants = |n| D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Constants: D3D12_ROOT_CONSTANTS {
                    ShaderRegister: 0,
                    RegisterSpace: 0,
                    Num32BitValues: n,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        };
        let mut params = vec![constants(4)];
        assert_eq!(with_places(&mut params), Some(1));
        assert_eq!(params.len(), 2);
        // the parameters before it are not moved
        // SAFETY: the union members read are the ones the types say are set.
        unsafe {
            assert_eq!(params[0].Anonymous.Constants.Num32BitValues, 4);
            let ours = params[1].Anonymous.Constants;
            assert_eq!(
                (ours.ShaderRegister, ours.RegisterSpace, ours.Num32BitValues),
                (0, PLACES_SPACE, 16)
            );
        }
        assert_eq!(
            params[1].ParameterType,
            D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS
        );
        assert_eq!(params[1].ShaderVisibility, D3D12_SHADER_VISIBILITY_ALL);
    }

    #[test]
    fn a_root_signature_with_no_room_for_sixteen_more_dwords_gets_no_places() {
        let constants = |n| D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Constants: D3D12_ROOT_CONSTANTS {
                    ShaderRegister: 0,
                    RegisterSpace: 0,
                    Num32BitValues: n,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        };
        let view = |kind| D3D12_ROOT_PARAMETER1 {
            ParameterType: kind,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                    ShaderRegister: 0,
                    RegisterSpace: 1,
                    Flags: D3D12_ROOT_DESCRIPTOR_FLAG_NONE,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        };
        // 48 dwords leave exactly sixteen
        let mut exact = vec![
            constants(40),
            view(D3D12_ROOT_PARAMETER_TYPE_SRV),
            view(D3D12_ROOT_PARAMETER_TYPE_UAV),
            view(D3D12_ROOT_PARAMETER_TYPE_CBV),
        ];
        assert_eq!(root_dwords(&exact), 46);
        exact[0] = constants(42);
        assert_eq!(root_dwords(&exact), 48);
        assert_eq!(with_places(&mut exact), Some(4));
        assert_eq!(root_dwords(&exact), ROOT_LIMIT);
        // one dword more and there is no room: the list is left as it was
        let mut full = vec![
            constants(43),
            view(D3D12_ROOT_PARAMETER_TYPE_SRV),
            view(D3D12_ROOT_PARAMETER_TYPE_UAV),
            view(D3D12_ROOT_PARAMETER_TYPE_CBV),
        ];
        assert_eq!(with_places(&mut full), None);
        assert_eq!(full.len(), 4);
        // a table costs one dword; an empty list has room
        let mut table = vec![D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            ..Default::default()
        }];
        assert_eq!(root_dwords(&table), 1);
        assert_eq!(with_places(&mut table), Some(1));
        assert_eq!(with_places(&mut Vec::new()), Some(0));
        // a count past what a list can hold cannot overflow the sum
        let huge = vec![constants(u32::MAX), constants(u32::MAX)];
        assert_eq!(root_dwords(&huge), u32::MAX);
        assert_eq!(with_places(&mut huge.clone()), None);
    }

    #[test]
    fn a_twin_cell_says_not_ready_made_or_refused() {
        let cell: OnceLock<Option<Twin>> = OnceLock::new();
        assert!(matches!(choice(&cell), Choice::NotReady));
        let _ = cell.set(None);
        assert!(matches!(choice(&cell), Choice::Refused));
    }

    #[test]
    fn the_line_counts_twins_and_dispatches() {
        // an entry past the registry counts nothing and prints nothing
        assert_eq!(summary(usize::MAX), "");
        note_placed(200);
        note_failed(200, Failed::NoRoom);
        // the test registry's one entry: nothing counted yet
        assert_eq!(summary(0), "");
        note_placed(0);
        note_placed(0);
        note_failed(0, Failed::Driver);
        let text = summary(0);
        assert!(text.contains("0 twins made"), "{text}");
        assert!(text.contains("1 pipeline refused"), "{text}");
        assert!(text.contains("2 dispatches in place"), "{text}");
    }

    /// A seam whose entry has no code of its own (the test registry's) is refused at once: the title's program runs.
    #[test]
    fn a_seam_whose_entry_has_no_code_is_refused() {
        if super::super::enabled() {
            return;
        }
        let Some(rig) = Rig::new() else {
            eprintln!("no software adapter: not run");
            return;
        };
        let root = root(&rig.device, true);
        let seam = Seam::new(0, 1, Arc::from(&b"blob"[..]), false);
        seam.queue(&root, "test");
        assert!(matches!(choice(&seam.twin), Choice::Refused));
    }

    /// A job whose program is there is still not made with the master unset: the master gate of `submit` refuses it, nothing is compiled and no worker is started.
    #[test]
    fn with_the_master_unset_a_job_with_code_starts_nothing() {
        static PROGRAM: Program = Program {
            name: "twin gate test",
            source: TWIN_SOURCE,
            entry: "main",
            defines: &[],
            half: false,
        };
        if super::super::enabled() {
            return;
        }
        let Some(rig) = Rig::new() else {
            eprintln!("no software adapter: not run");
            return;
        };
        let cell: Cell = Arc::new(OnceLock::new());
        submit(Job {
            entry: 0,
            program: &PROGRAM,
            root: root(&rig.device, true),
            root_blob: Arc::from(&b"blob"[..]),
            static_samplers: false,
            cell: cell.clone(),
            label: "test".to_owned(),
            name: "ours test".to_owned(),
            counted: true,
        });
        assert!(matches!(choice(&cell), Choice::Refused));
        assert!(
            QUEUE.get().is_none(),
            "a worker was started with the master unset"
        );
        assert_eq!(
            code::state(&PROGRAM),
            State::Absent,
            "its compile was started"
        );
    }

    const GROUPS: [u32; 3] = [4, 2, 1];

    fn halve(groups: [u32; 3]) -> Option<[u32; 3]> {
        Some([groups[0] / 2, groups[1], groups[2]])
    }

    fn cell_of(twin: Option<Option<Twin>>) -> OnceLock<Option<Twin>> {
        let cell = OnceLock::new();
        if let Some(twin) = twin {
            let _ = cell.set(twin);
        }
        cell
    }

    /// Every refusal of the seam's decision that needs no made twin, in its order, and which misses call for the group to be held (the contract's, and only those). The places are asked for only after everything before them allows.
    #[test]
    fn the_decision_names_the_first_refusal_and_asks_for_the_places_last() {
        let asked = std::cell::Cell::new(0);
        let places = || {
            asked.set(asked.get() + 1);
            Ok([7u32; DWORDS])
        };
        let not_ready = cell_of(None);
        let refused = cell_of(Some(None));
        // joined indirect executions come first, even over a group that is not in place; a direct dispatch does not mind them
        assert_eq!(
            decide(true, false, &not_ready, None, false, GROUPS, places).err(),
            Some(Miss::Merged)
        );
        assert_eq!(
            decide(true, true, &not_ready, None, true, GROUPS, places).err(),
            Some(Miss::TwinNotReady)
        );
        // then the group, then the twin
        assert_eq!(
            decide(false, false, &refused, None, true, GROUPS, places).err(),
            Some(Miss::Group)
        );
        assert_eq!(
            decide(false, true, &not_ready, None, true, GROUPS, places).err(),
            Some(Miss::TwinNotReady)
        );
        assert_eq!(
            decide(false, true, &refused, None, true, GROUPS, places).err(),
            Some(Miss::TwinRefused)
        );
        // a miss of the places never gets to speak before the twin does
        assert_eq!(
            decide(false, true, &refused, None, true, GROUPS, || Err(
                Miss::Size
            ))
            .err(),
            Some(Miss::TwinRefused)
        );
        assert_eq!(
            asked.get(),
            0,
            "the places were asked for before everything allowed ours"
        );
        // which misses hold a group out: about the contract, and only those
        let holds: Vec<Miss> = [
            Miss::Merged,
            Miss::Group,
            Miss::TwinNotReady,
            Miss::TwinRefused,
            Miss::Groups,
            Miss::Size,
            Miss::Unresolved,
            Miss::NoView,
        ]
        .into_iter()
        .filter(|m| m.contract())
        .collect();
        assert_eq!(
            holds,
            [Miss::Groups, Miss::Size, Miss::Unresolved, Miss::NoView]
        );
    }

    /// The rows that need a twin that is made (needs a device): the conversion of the group counts, and what the places say. A conversion that refuses or gives a zero, or an indirect dispatch of an entry that converts, is a miss of the groups, found before the places are asked for; counts pass through for an entry that does not convert.
    #[test]
    fn the_decision_converts_the_groups_and_passes_the_places_misses() {
        let (Some(code), Some(rig)) = (compiled("twin test ours", TWIN_SOURCE), Rig::new()) else {
            return;
        };
        let root = root(&rig.device, true);
        let made = cell_of(Some(Some(Twin {
            pso: pipeline(&rig.device, &root, &code),
            name: "ours test".to_owned(),
        })));
        let block = [3u32; DWORDS];
        let go = |regroup: Option<fn([u32; 3]) -> Option<[u32; 3]>>,
                  direct: bool,
                  places: Result<[u32; DWORDS], Miss>| {
            decide(false, true, &made, regroup, direct, GROUPS, || places)
                .map(|(_, groups, block)| (groups, block))
        };
        assert_eq!(go(None, true, Ok(block)), Ok((GROUPS, block)));
        assert_eq!(go(None, false, Ok(block)), Ok((GROUPS, block)));
        assert_eq!(go(Some(halve), true, Ok(block)), Ok(([2, 2, 1], block)));
        // not convertible: an indirect dispatch, counts the conversion refuses, counts that convert to none
        assert_eq!(go(Some(halve), false, Ok(block)), Err(Miss::Groups));
        assert_eq!(go(Some(|_| None), true, Ok(block)), Err(Miss::Groups));
        assert_eq!(
            go(Some(|_| Some([0, 1, 1])), true, Ok(block)),
            Err(Miss::Groups)
        );
        // the places' miss is the dispatch's, and is asked for after the groups
        assert_eq!(go(None, true, Err(Miss::Format)), Err(Miss::Format));
        assert_eq!(
            go(Some(|_| None), true, Err(Miss::Format)),
            Err(Miss::Groups)
        );
    }
}
