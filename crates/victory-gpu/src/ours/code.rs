//! Our own HLSL for the programs that stand in for the title's: compiled by
//! DXC as `cs_6_6`, kept in the content-addressed cache the translated
//! shaders use, and made on a worker, never on a thread that records.
//!
//! Where the bytes are. The source is a `&'static str` in the executable; the
//! compiler's output is a few kilobytes of DXIL in PC memory, kept in the
//! cache folder on disk and in [`Book`] for the run. Nothing here touches the
//! card or the title's memory: the twin pipeline that uses the code (a later
//! step) is made from [`dxil`]'s bytes on a worker too.
//!
//! Threads. [`submit`] and [`state`] are one short lock and may be called from
//! any thread, a recording thread included; they never compile. The compile
//! (loading `dxcompiler.dll`, the compiler's own run, the cache's file
//! reads and writes) happens on the worker named `victory-ours`, started by
//! the first [`submit`], one program after another.
//!
//! With `VICTORY_OURS` unset ([`super::enabled`]) [`submit`] returns at once:
//! no worker, no compiler loaded, nothing in the book.
//!
//! A program that cannot be compiled (no compiler on this PC, the compiler
//! refusing the source) is [`State::Failed`] for the run, with one log line,
//! and the title's own program runs in its place, which is always correct.
//!
//! The compiler is found as every other use of DXC here finds it
//! (`hlsl::dxc_library`: `VICTORY_DXC`, beside the SDK's `dxil.dll`, beside the
//! executable, System32); `scripts/get-dxc.ps1` puts Microsoft's copy beside
//! the executable.

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use victory_pipeline::{Cache, CacheKey, Converter};

/// The shader model of every program of ours. It is the one the translated
/// programs use, which is what lets ours index the title's descriptor heap
/// directly (`ResourceDescriptorHeap[]`) beside them.
pub(crate) const TARGET: &str = "cs_6_6";

/// The HLSL version of the source (`-HV`): 2021 has the templates and the
/// bit-field operators our programs use.
const HLSL_VERSION: &str = "2021";

/// The optimisation level (`-O3`) every program of ours is compiled at. It is
/// part of the request, so changing it changes every key.
const OPTIMISATION: &str = "-O3";

/// What every program's source starts with: the places of one dispatch.
///
/// The twin's pipeline has one root parameter of ours, 16 root constants at
/// `b0, space2` (the translated programs use `b0, space0` for the title's user
/// data and `space1` for its root views, so space 2 is free). Dwords 0 to 11
/// are the heap indices of the program's slots, dwords 12 to 15 are words of
/// the entry's own. A constant buffer packs an array so that each element
/// starts a new 16-byte register, so the sixteen dwords are four `uint4`
/// and the macros pick a dword out of them: a plain `uint place[12]` would
/// read dword 4k for place k.
///
/// A view is read as the kind the translated program reads it (raw, structured,
/// typed), because the host view at that heap index was made for that. The
/// views are fetched by functions (`RAW(k)`, `RWRAW(k)`, `TEX2D<T>(k)`,
/// `RWTEX2D<T>(k)`) and not by a cast written inline over the heap: DXC 1.8
/// (the SDK's copy and the package's) stops with an internal error on
/// `((RWByteAddressBuffer)ResourceDescriptorHeap[i]).Store(..)`.
pub(crate) const HEADER: &str = "\
cbuffer Places : register(b0, space2) { uint4 placed[4]; };
#define PLACE(k) (placed[(k) >> 2][(k) & 3])
#define WORD(k) (placed[3][(k) & 3])
ByteAddressBuffer RAW(uint k) { return ResourceDescriptorHeap[PLACE(k)]; }
RWByteAddressBuffer RWRAW(uint k) { return ResourceDescriptorHeap[PLACE(k)]; }
template<typename T> Texture2D<T> TEX2D(uint k) { return ResourceDescriptorHeap[PLACE(k)]; }
template<typename T> RWTexture2D<T> RWTEX2D(uint k) { return ResourceDescriptorHeap[PLACE(k)]; }
";

/// One program of ours, as the registry holds it: all constants, so an entry
/// is a `static`.
pub(crate) struct Program {
    /// Names the program in logs and in the book; unique in the registry. Not
    /// part of the cache key.
    pub(crate) name: &'static str,
    /// The HLSL after [`HEADER`].
    pub(crate) source: &'static str,
    /// The function that is the program's entry point.
    pub(crate) entry: &'static str,
    /// `-D name=value` for the compiler, in order.
    pub(crate) defines: &'static [(&'static str, &'static str)],
    /// Passes `-enable-16bit-types`, for a program that asks for it (the
    /// exactness of 16-bit sums is why it is not on for all).
    pub(crate) half: bool,
}

/// Everything the compiler is given and the compiler itself: the cache key's
/// input, and what the worker compiles from. Owned, so it can be encoded.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Request {
    /// [`HEADER`] and the program's source.
    source: String,
    entry: String,
    target: String,
    half: bool,
    defines: Vec<(String, String)>,
    /// The HLSL version (`-HV`), [`HLSL_VERSION`].
    language: String,
    /// The optimisation level, [`OPTIMISATION`].
    optimisation: String,
    /// The compiler DLL's version (`hlsl::DxcInfo::version`).
    compiler: String,
}

/// Whether `name` can follow `-D`: an identifier.
fn is_define_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

impl Request {
    /// The request for `program` under the compiler `compiler`; an error in a
    /// sentence when the program's text cannot be handed to a compiler (an
    /// empty entry or source, a define that is not an identifier, a NUL
    /// anywhere: DXC takes C strings).
    fn of(program: &Program, compiler: &str) -> Result<Request, String> {
        if program.source.trim().is_empty() {
            return Err("its source is empty".to_owned());
        }
        if program.entry.is_empty() {
            return Err("it names no entry point".to_owned());
        }
        for (name, value) in program.defines {
            if !is_define_name(name) {
                return Err(format!("define {name:?} is not an identifier"));
            }
            if value.contains('\0') {
                return Err(format!("the value of define {name} holds a NUL"));
            }
        }
        let texts = [program.source, program.entry, compiler];
        if texts.iter().any(|t| t.contains('\0')) {
            return Err("its source, entry point or the compiler's version holds a NUL".to_owned());
        }
        Ok(Request {
            source: format!("{HEADER}{}", program.source),
            entry: program.entry.to_owned(),
            target: TARGET.to_owned(),
            half: program.half,
            defines: program
                .defines
                .iter()
                .map(|(n, v)| ((*n).to_owned(), (*v).to_owned()))
                .collect(),
            language: HLSL_VERSION.to_owned(),
            optimisation: OPTIMISATION.to_owned(),
            compiler: compiler.to_owned(),
        })
    }

    /// The arguments after `-T` and `-E`, one word each: `-HV`, the 16-bit
    /// flag and the defines (the optimisation level is passed beside them).
    fn arguments(&self) -> Vec<String> {
        let mut out = vec!["-HV".to_owned(), self.language.clone()];
        if self.half {
            out.push("-enable-16bit-types".to_owned());
        }
        for (name, value) in &self.defines {
            out.push("-D".to_owned());
            out.push(format!("{name}={value}"));
        }
        out
    }

    /// The request as bytes, each text with its length first so that no two
    /// requests share an encoding. This is what the cache hashes: the header
    /// and source, the entry point, the target, the compiler's version, the
    /// HLSL version, the optimisation level, the 16-bit flag and the defines
    /// (every argument is made from these), and nothing else.
    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.source.len() + 128);
        fn text(out: &mut Vec<u8>, t: &str) {
            out.extend_from_slice(&(t.len() as u32).to_le_bytes());
            out.extend_from_slice(t.as_bytes());
        }
        text(&mut out, &self.source);
        text(&mut out, &self.entry);
        text(&mut out, &self.target);
        text(&mut out, &self.compiler);
        text(&mut out, &self.language);
        text(&mut out, &self.optimisation);
        out.push(u8::from(self.half));
        out.extend_from_slice(&(self.defines.len() as u32).to_le_bytes());
        for (name, value) in &self.defines {
            text(&mut out, name);
            text(&mut out, value);
        }
        out
    }

    /// The request [`Request::encode`] made, or None for any other bytes
    /// (the cache hands the converter whatever it was keyed with).
    fn decode(bytes: &[u8]) -> Option<Request> {
        /// A reader over the bytes: each take moves it on, None past the end.
        struct Reader<'a>(&'a [u8]);
        impl<'a> Reader<'a> {
            fn take(&mut self, n: usize) -> Option<&'a [u8]> {
                let (part, rest) = (self.0.get(..n)?, self.0.get(n..)?);
                self.0 = rest;
                Some(part)
            }
            fn word(&mut self) -> Option<usize> {
                Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?) as usize)
            }
            fn text(&mut self) -> Option<String> {
                let n = self.word()?;
                String::from_utf8(self.take(n)?.to_vec()).ok()
            }
        }
        let mut r = Reader(bytes);
        let source = r.text()?;
        let entry = r.text()?;
        let target = r.text()?;
        let compiler = r.text()?;
        let language = r.text()?;
        let optimisation = r.text()?;
        let half = match r.take(1)? {
            [0] => false,
            [1] => true,
            _ => return None,
        };
        let count = r.word()?;
        // a define takes at least eight bytes: a count that cannot fit is garbled
        if count > bytes.len() / 8 {
            return None;
        }
        let mut defines = Vec::with_capacity(count);
        for _ in 0..count {
            let name = r.text()?;
            let value = r.text()?;
            defines.push((name, value));
        }
        r.0.is_empty().then_some(Request {
            source,
            entry,
            target,
            half,
            defines,
            language,
            optimisation,
            compiler,
        })
    }
}

/// Seals compiled `code`, a DXBC container, with the container hash D3D12
/// checks when the compiler left it unsigned (a `dxcompiler.dll` found without
/// its `dxil.dll` writes zeros there). The translated shaders carry the same
/// hash (`victory_shader::emit::container_hash`). Code that is signed already
/// is left as the signer made it. An error in a sentence for anything that is
/// not a container of the size it says.
fn seal(mut code: Vec<u8>) -> Result<Vec<u8>, String> {
    if code.len() < 32 || &code[..4] != b"DXBC" {
        return Err("the compiler's output is not a shader container".to_owned());
    }
    // the container's own size field, at offset 24
    let size = u32::from_le_bytes([code[24], code[25], code[26], code[27]]) as usize;
    if size != code.len() {
        return Err(format!(
            "the container says {size} bytes and the compiler gave {}",
            code.len()
        ));
    }
    if code[4..20].iter().all(|b| *b == 0) {
        let hash = victory_shader::emit::container_hash(&code[20..]);
        code[4..20].copy_from_slice(&hash);
    }
    Ok(code)
}

/// Whether bytes read back from the cache are a container worth giving to a
/// pipeline: the magic, the size it says and the container hash over the rest
/// (`victory_shader::emit::container_hash`), which is what both [`seal`] and
/// the SDK's signer write and what D3D12 checks. A file whose body was
/// damaged with its length intact fails here, so it is compiled again and
/// written over instead of being served for ever.
fn container_ok(code: &[u8]) -> bool {
    code.len() >= 32
        && &code[..4] == b"DXBC"
        && u32::from_le_bytes([code[24], code[25], code[26], code[27]]) as usize == code.len()
        && code[4..20] == victory_shader::emit::container_hash(&code[20..])
}

/// Compiles `request` by DXC and seals the result. `name` labels the
/// compiler's messages. A worker's call.
fn compile(name: &str, request: &Request) -> Result<Vec<u8>, String> {
    let words = request.arguments();
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let code = crate::hlsl::dxc_compile_with(
        name,
        &request.source,
        &request.entry,
        &request.target,
        &request.optimisation,
        &words,
    )
    .map_err(|e| format!("the compiler refused it: {e}"))?;
    seal(code)
}

/// What compiles a request: DXC, or a stand-in in the tests. Borrowed for as
/// long as the call, so a stand-in may count its runs in a local.
type Compile<'a> = dyn Fn(&Request) -> Result<Vec<u8>, String> + Send + Sync + 'a;

/// The cache entry's converter: the encoded [`Request`] in, the sealed DXIL
/// out. `compile` is passed in so that the cache's behaviour is the same for
/// the tests' stand-in as for DXC.
struct Dxil<'a> {
    compile: &'a Compile<'a>,
    produced: Mutex<Option<Vec<u8>>>,
}

impl Converter for Dxil<'_> {
    fn id(&self) -> &'static str {
        "ours.dxil"
    }
    fn version(&self) -> u32 {
        // the request holds everything the output depends on: the source, the
        // arguments and the compiler's version
        1
    }
    fn convert(&self, input: &[u8]) -> anyhow::Result<Vec<u8>> {
        let request = Request::decode(input)
            .ok_or_else(|| anyhow::anyhow!("the cache's input is not a request of ours"))?;
        let code = (self.compile)(&request).map_err(anyhow::Error::msg)?;
        *self.produced.lock().unwrap_or_else(|e| e.into_inner()) = Some(code.clone());
        Ok(code)
    }
}

/// The key `request`'s code is kept under.
fn key_of(request: &Request) -> CacheKey {
    let never = |_: &Request| Err::<Vec<u8>, String>(String::new());
    CacheKey::new(
        &Dxil {
            compile: &never,
            produced: Mutex::new(None),
        },
        &request.encode(),
    )
}

/// The sealed DXIL for `request` and whether it came from `cache`. An entry
/// that is missing, unreadable or not a container (a write cut short, a file
/// of another kind) is compiled again and written over; a cache that cannot
/// be written still gives the code just compiled. With no cache folder open
/// (`cache` None) the code is compiled and kept nowhere.
fn load<'a>(
    cache: Option<&Cache>,
    request: &Request,
    compile: &'a Compile<'a>,
) -> Result<(Vec<u8>, bool), String> {
    let Some(cache) = cache else {
        let code = compile(request)?;
        return if container_ok(&code) {
            Ok((code, false))
        } else {
            Err("the code compiled is not a container".to_owned())
        };
    };
    let converter = Dxil {
        compile,
        produced: Mutex::new(None),
    };
    let input = request.encode();
    let key = key_of(request);
    let path = cache.path_for(&key);
    if let Some(code) = std::fs::read(&path).ok().filter(|c| container_ok(c)) {
        return Ok((code, true));
    }
    let published = cache.convert_and_store(&key, &converter, &input);
    let produced = converter
        .produced
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    match produced {
        Some(code) if container_ok(&code) => {
            if let Err(error) = published {
                tracing::debug!(path = %path.display(), %error, "ours: code compiled, cache write failed");
            }
            Ok((code, false))
        }
        Some(_) => Err("the code compiled is not a container".to_owned()),
        None => Err(published
            .err()
            .map_or_else(|| "nothing was compiled".to_owned(), |e| format!("{e:#}"))),
    }
}

/// Where a program's code stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum State {
    /// Never submitted (or the master is off).
    Absent,
    /// Submitted; the worker has not finished it.
    Compiling,
    /// The sealed DXIL.
    Ready(Arc<[u8]>),
    /// Why it will not be made this run.
    Failed(String),
}

/// What the worker has done with each submitted program, by name.
#[derive(Default)]
struct Book {
    states: Mutex<HashMap<&'static str, State>>,
    /// Signalled by every [`Book::settle`], for the twin worker that waits for a program's code ([`wait`]).
    settled: Condvar,
}

impl Book {
    /// Marks `name` compiling; false when it is in the book already (in any
    /// state), so that a program is compiled once however often it is asked.
    fn begin(&self, name: &'static str) -> bool {
        let mut states = self.states.lock().unwrap_or_else(|e| e.into_inner());
        if states.contains_key(name) {
            return false;
        }
        states.insert(name, State::Compiling);
        true
    }

    fn settle(&self, name: &'static str, state: State) {
        self.states
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(name, state);
        self.settled.notify_all();
    }

    /// `name`'s state once it is no longer compiling, waiting at most `within` for that; the state it has then (still [`State::Compiling`] when the time ran out). A name never submitted is [`State::Absent`] at once.
    fn settled(&self, name: &str, within: Duration) -> State {
        let deadline = Instant::now() + within;
        let mut states = self.states.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            let state = states.get(name).cloned().unwrap_or(State::Absent);
            let left = deadline.saturating_duration_since(Instant::now());
            if state != State::Compiling || left.is_zero() {
                return state;
            }
            states = self
                .settled
                .wait_timeout(states, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    fn state(&self, name: &str) -> State {
        self.states
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(name)
            .cloned()
            .unwrap_or(State::Absent)
    }
}

static BOOK: OnceLock<Book> = OnceLock::new();

fn book() -> &'static Book {
    BOOK.get_or_init(Book::default)
}

/// The queue to the worker, made with it by the first submit; `None` when no
/// thread could be started.
static QUEUE: OnceLock<Option<Sender<&'static Program>>> = OnceLock::new();

/// Asks for `program` to be compiled, once, and returns at once; any thread.
/// Nothing at all with the master off. Poll [`state`] for the answer.
pub(crate) fn submit(program: &'static Program) {
    if !super::enabled() {
        return;
    }
    if !book().begin(program.name) {
        return;
    }
    let queue = QUEUE.get_or_init(|| {
        let (sender, receiver) = channel::<&'static Program>();
        let spawned = std::thread::Builder::new().name("victory-ours".into()).spawn(move || work(receiver));
        match spawned {
            Ok(_) => Some(sender),
            Err(e) => {
                tracing::warn!(error = %e, "ours: no thread for compiling our programs; the title's run");
                None
            }
        }
    });
    let sent = queue.as_ref().is_some_and(|q| q.send(program).is_ok());
    if !sent {
        book().settle(
            program.name,
            State::Failed("the worker that compiles our programs is not running".to_owned()),
        );
    }
}

/// Where `program`'s code stands; any thread, one short lock.
pub(crate) fn state(program: &Program) -> State {
    book().state(program.name)
}

/// Where `program`'s code stands once the worker is done with it, waiting at most `within`. For the thread that makes the twin pipeline (`ours::twin`), which has nothing else to do until the code is there; never for a thread that records.
pub(crate) fn wait(program: &Program, within: Duration) -> State {
    book().settled(program.name, within)
}

/// `program` compiled now, on the calling thread, by the compiler found here, for the tests of the twin, which have no worker and no master switch; the error in a sentence when there is no compiler.
#[cfg(test)]
pub(crate) fn compile_for_test(program: &Program) -> Result<Vec<u8>, String> {
    let info = crate::hlsl::dxc_info().map_err(|e| format!("{e}"))?;
    let request = Request::of(program, &info.version)?;
    compile(program.name, &request)
}

/// The sealed DXIL of `program` when it is ready.
pub(crate) fn dxil(program: &Program) -> Option<Arc<[u8]>> {
    match state(program) {
        State::Ready(code) => Some(code),
        _ => None,
    }
}

/// The worker's loop, on the thread `victory-ours`. It looks for the compiler
/// first (loading a DLL, which is why it is not done on the thread that
/// submits), says which it found, and then compiles what is sent until the
/// senders are gone. With no compiler every program is failed, in a sentence,
/// and none is retried this run.
fn work(receiver: Receiver<&'static Program>) {
    let compiler = match crate::hlsl::dxc_info() {
        Ok(info) => {
            tracing::info!(path = %info.path, version = %info.version, "ours: compiling our programs with DXC (VICTORY_OURS=1)");
            Ok(info)
        }
        Err(e) => {
            let why = format!(
                "no DXC compiler found ({e}); VICTORY_DXC names dxcompiler.dll or its folder, scripts/get-dxc.ps1 fetches it"
            );
            tracing::warn!(
                "ours: {why}: none of our programs is compiled this run and the title's own run"
            );
            Err(why)
        }
    };
    for program in receiver {
        let state = match &compiler {
            Ok(info) => match build(program, &info.version) {
                Ok(code) => State::Ready(code.into()),
                Err(why) => {
                    tracing::warn!(
                        "ours: {} was not compiled: {why}; the title's program runs",
                        program.name
                    );
                    State::Failed(why)
                }
            },
            Err(why) => State::Failed(why.clone()),
        };
        book().settle(program.name, state);
    }
}

/// `program`'s code under the compiler `version`, from the cache or compiled,
/// with the time it took logged. The worker's call.
fn build(program: &'static Program, version: &str) -> Result<Vec<u8>, String> {
    let request = Request::of(program, version)?;
    let began = Instant::now();
    let (code, cached) = load(crate::shader_cache::store(), &request, &|r| {
        compile(program.name, r)
    })?;
    tracing::info!(
        "ours: {} {} in {:.1} ms ({} bytes of {TARGET}, off the title's threads)",
        program.name,
        if cached {
            "read from the cache"
        } else {
            "compiled"
        },
        began.elapsed().as_secs_f64() * 1e3,
        code.len()
    );
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    use windows::Win32::Graphics::Direct3D12::*;

    /// Three lines of HLSL after the header: reads a raw buffer through the
    /// first place, adds a define and a word of the entry's own, writes the
    /// second place.
    const THREE_LINES: &str = "\
[numthreads(1, 1, 1)]
void main() {
    RWRAW(1).Store(0, RAW(0).Load(0) + OURS_ADD + WORD(0));
    RWTEX2D<float4>(2)[uint2(0, 0)] = TEX2D<float4>(3).Load(int3(0, 0, 0));
}
";

    const ADD_SEVEN: &[(&str, &str)] = &[("OURS_ADD", "7")];

    fn program(source: &'static str, defines: &'static [(&'static str, &'static str)]) -> Program {
        Program {
            name: "test program",
            source,
            entry: "main",
            defines,
            half: false,
        }
    }

    /// A container with no parts: the magic, an empty hash, the version, the
    /// size it really has, no parts, then `tag` as the one payload byte. Made
    /// by hand here, on the PC, for the cache and the seal; nothing of the
    /// title's.
    fn container(tag: u8) -> Vec<u8> {
        let mut out = b"DXBC".to_vec();
        out.extend([0u8; 16]);
        out.extend(1u16.to_le_bytes());
        out.extend(0u16.to_le_bytes());
        out.extend(33u32.to_le_bytes());
        out.extend(0u32.to_le_bytes());
        out.push(tag);
        out
    }

    fn base() -> Request {
        Request::of(&program(THREE_LINES, ADD_SEVEN), "1.8, 100 bytes").unwrap()
    }

    #[test]
    fn the_key_changes_with_what_the_compiler_is_given_and_with_nothing_else() {
        let same = key_of(&base());
        // built again, and cloned: the same key
        assert_eq!(same, key_of(&base()));
        assert_eq!(same, key_of(&base().clone()));
        // the program's name labels logs and is not in the key
        let named = Program {
            name: "another name",
            ..program(THREE_LINES, ADD_SEVEN)
        };
        assert_eq!(
            same,
            key_of(&Request::of(&named, "1.8, 100 bytes").unwrap())
        );
        // the source, a define's value, a define added, the target, the compiler's version, the entry point, the 16-bit flag
        const OTHER: &str = "[numthreads(2, 1, 1)]\nvoid main() { RWRAW(1).Store(0, OURS_ADD); }\n";
        const EIGHT: &[(&str, &str)] = &[("OURS_ADD", "8")];
        const TWO: &[(&str, &str)] = &[("OURS_ADD", "7"), ("OURS_MORE", "1")];
        let changed = [
            key_of(&Request::of(&program(OTHER, ADD_SEVEN), "1.8, 100 bytes").unwrap()),
            key_of(&Request::of(&program(THREE_LINES, EIGHT), "1.8, 100 bytes").unwrap()),
            key_of(&Request::of(&program(THREE_LINES, TWO), "1.8, 100 bytes").unwrap()),
            key_of(&Request {
                target: "cs_6_5".to_owned(),
                ..base()
            }),
            key_of(&Request::of(&program(THREE_LINES, ADD_SEVEN), "1.8, 101 bytes").unwrap()),
            key_of(&Request {
                entry: "other".to_owned(),
                ..base()
            }),
            key_of(&Request {
                half: true,
                ..base()
            }),
            key_of(&Request {
                language: "2018".to_owned(),
                ..base()
            }),
            key_of(&Request {
                optimisation: "-O1".to_owned(),
                ..base()
            }),
        ];
        for (i, key) in changed.iter().enumerate() {
            assert_ne!(*key, same, "change {i} did not change the key");
            for later in &changed[i + 1..] {
                assert_ne!(key, later);
            }
        }
    }

    #[test]
    fn a_request_reads_back_as_it_was_encoded_and_nothing_else_does() {
        let r = base();
        assert_eq!(Request::decode(&r.encode()), Some(r.clone()));
        let both = Request {
            half: true,
            ..Request::of(&program(THREE_LINES, &[("A", "1"), ("B", "")]), "v").unwrap()
        };
        assert_eq!(Request::decode(&both.encode()), Some(both));
        // every cut of the encoding, and the encoding with a byte more, is refused
        let bytes = r.encode();
        for n in 0..bytes.len() {
            assert_eq!(Request::decode(&bytes[..n]), None, "{n} bytes");
        }
        let mut longer = bytes.clone();
        longer.push(0);
        assert_eq!(Request::decode(&longer), None);
        // a flag that is neither 0 nor 1, and a count of defines that cannot fit: the flag is
        // the byte before the count, which is followed by the one define (two texts)
        let flag = bytes.len() - ("OURS_ADD".len() + "7".len() + 2 * 4) - 4 - 1;
        let mut bad = bytes.clone();
        bad[flag] = 2;
        assert_eq!(Request::decode(&bad), None);
        let mut huge = bytes.clone();
        huge[flag + 1..flag + 5].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(Request::decode(&huge), None);
        assert_eq!(Request::decode(b""), None);
        assert_eq!(Request::decode(&[0xff; 64]), None);
    }

    #[test]
    fn a_program_the_compiler_cannot_be_given_is_refused_in_a_sentence() {
        let refused = |p: Program| Request::of(&p, "v").unwrap_err();
        assert!(refused(program("", &[])).contains("empty"));
        assert!(refused(program("  \n", &[])).contains("empty"));
        assert!(
            refused(Program {
                entry: "",
                ..program(THREE_LINES, &[])
            })
            .contains("entry")
        );
        assert!(refused(program(THREE_LINES, &[("1BAD", "1")])).contains("identifier"));
        assert!(refused(program(THREE_LINES, &[("", "1")])).contains("identifier"));
        assert!(refused(program(THREE_LINES, &[("A B", "1")])).contains("identifier"));
        assert!(refused(program(THREE_LINES, &[("A", "x\0y")])).contains("NUL"));
        assert!(refused(program("void main() {}\0", &[])).contains("NUL"));
        assert!(Request::of(&program(THREE_LINES, &[]), "a\0b").is_err());
    }

    #[test]
    fn the_arguments_are_the_language_version_the_flag_and_the_defines() {
        assert_eq!(base().arguments(), ["-HV", "2021", "-D", "OURS_ADD=7"]);
        let half = Request {
            half: true,
            ..base()
        };
        assert_eq!(
            half.arguments(),
            ["-HV", "2021", "-enable-16bit-types", "-D", "OURS_ADD=7"]
        );
        assert!(
            base()
                .source
                .starts_with("cbuffer Places : register(b0, space2)")
        );
    }

    #[test]
    fn code_the_compiler_left_unsigned_is_sealed_with_the_container_hash() {
        let code = seal(container(9)).unwrap();
        assert_ne!(code[4..20], [0u8; 16]);
        assert_eq!(
            code[4..20],
            victory_shader::emit::container_hash(&code[20..])
        );
        assert!(container_ok(&code));
        // signed already: left as the signer made it
        let mut signed = container(9);
        signed[4..20].copy_from_slice(&[0xab; 16]);
        assert_eq!(seal(signed.clone()).unwrap(), signed);
        // not containers: refused in a sentence, whatever the bytes
        assert!(seal(Vec::new()).is_err());
        assert!(seal(b"DXBC".to_vec()).is_err());
        assert!(seal(vec![0; 64]).is_err());
        let mut wrong_size = container(9);
        wrong_size[24] = 34;
        assert!(seal(wrong_size).is_err());
        // an unsigned or cut container is not worth a pipeline
        assert!(!container_ok(&container(9)));
        assert!(!container_ok(&code[..code.len() - 1]));
        assert!(!container_ok(b""));
    }

    /// A cache folder outside the repository, and a counter for a stand-in
    /// compiler's runs.
    fn rig() -> (tempfile::TempDir, Cache, AtomicUsize) {
        let dir = tempfile::tempdir().unwrap();
        let cache = Cache::open(dir.path()).unwrap();
        (dir, cache, AtomicUsize::new(0))
    }

    #[test]
    fn code_is_compiled_once_and_an_entry_that_does_not_read_back_is_compiled_again() {
        let (_dir, cache, runs) = rig();
        let compile = |r: &Request| {
            runs.fetch_add(1, SeqCst);
            seal(container(r.source.len() as u8))
        };
        let request = base();
        let (first, cached) = load(Some(&cache), &request, &compile).unwrap();
        assert!(!cached);
        assert_eq!(runs.load(SeqCst), 1);
        // the second ask is served from the file
        let (second, cached) = load(Some(&cache), &request, &compile).unwrap();
        assert!(cached);
        assert_eq!(second, first);
        assert_eq!(runs.load(SeqCst), 1);
        let path = cache.path_for(&key_of(&request));
        assert_eq!(std::fs::read(&path).unwrap(), first);
        // another request is another entry
        let other = Request {
            entry: "other".to_owned(),
            ..base()
        };
        assert!(!load(Some(&cache), &other, &compile).unwrap().1);
        assert_eq!(runs.load(SeqCst), 2);
        // a file that is not a container, one cut short, an empty one, one with a body byte
        // flipped and its length intact: each compiles again and is written over
        let mut flipped = first.clone();
        *flipped.last_mut().unwrap() ^= 1;
        for (n, spoiled) in [
            b"not a container".to_vec(),
            first[..first.len() - 3].to_vec(),
            Vec::new(),
            flipped,
        ]
        .into_iter()
        .enumerate()
        {
            std::fs::write(&path, spoiled).unwrap();
            let (again, cached) = load(Some(&cache), &request, &compile).unwrap();
            assert!(!cached, "spoiled entry {n}");
            assert_eq!(again, first);
            assert_eq!(runs.load(SeqCst), 3 + n);
            assert_eq!(std::fs::read(&path).unwrap(), first);
        }
        // a missing file too
        std::fs::remove_file(&path).unwrap();
        assert!(!load(Some(&cache), &request, &compile).unwrap().1);
        assert_eq!(runs.load(SeqCst), 7);
    }

    #[test]
    fn a_compile_that_fails_or_gives_no_container_leaves_nothing_in_the_cache() {
        let (_dir, cache, _) = rig();
        let request = base();
        let refuses = |_: &Request| Err::<Vec<u8>, String>("it did not compile".to_owned());
        let why = load(Some(&cache), &request, &refuses).unwrap_err();
        assert!(why.contains("it did not compile"), "{why}");
        assert!(!cache.path_for(&key_of(&request)).exists());
        // output that is not a container is refused, with or without a cache folder
        let junk = |_: &Request| Ok::<Vec<u8>, String>(b"junk".to_vec());
        assert!(load(Some(&cache), &request, &junk).is_err());
        assert!(load(None, &request, &junk).is_err());
        // no folder open: compiled each time, kept nowhere
        let (code, cached) = load(None, &request, &|_: &Request| seal(container(1))).unwrap();
        assert!(!cached);
        assert!(container_ok(&code));
        assert!(load(None, &request, &refuses).is_err());
    }

    #[test]
    fn the_book_hands_a_program_to_the_worker_once() {
        let book = Book::default();
        assert_eq!(book.state("p"), State::Absent);
        assert!(book.begin("p"));
        assert_eq!(book.state("p"), State::Compiling);
        // asked again while compiling, ready or failed: not queued again
        assert!(!book.begin("p"));
        book.settle("p", State::Ready(Arc::from(&b"code"[..])));
        assert!(!book.begin("p"));
        assert_eq!(book.state("p"), State::Ready(Arc::from(&b"code"[..])));
        book.settle("q", State::Failed("no compiler".to_owned()));
        assert!(!book.begin("q"));
        assert_eq!(book.state("q"), State::Failed("no compiler".to_owned()));
        assert_eq!(book.state("r"), State::Absent);
    }

    /// With the master unset nothing starts: no worker, no compiler, no book
    /// entry (the tests run without `VICTORY_OURS`).
    #[test]
    fn with_the_master_unset_nothing_is_compiled_or_started() {
        if super::super::enabled() {
            return;
        }
        static P: Program = Program {
            name: "unset master",
            source: "void main() {}",
            entry: "main",
            defines: &[],
            half: false,
        };
        submit(&P);
        assert_eq!(state(&P), State::Absent);
        assert!(dxil(&P).is_none());
        assert!(
            QUEUE.get().is_none(),
            "a worker was started with the master unset"
        );
    }

    fn compiler_here() -> bool {
        match crate::hlsl::dxc_info() {
            Ok(info) => {
                eprintln!("DXC: {} {}", info.path, info.version);
                true
            }
            Err(e) => {
                eprintln!("no DXC compiler here ({e}): not run");
                false
            }
        }
    }

    /// The compiler's version is something the key can change with.
    #[test]
    fn the_compiler_says_which_it_is() {
        let Ok(info) = crate::hlsl::dxc_info() else {
            eprintln!("no DXC compiler here: not run");
            return;
        };
        assert!(
            info.path.to_ascii_lowercase().ends_with("dxcompiler.dll"),
            "{}",
            info.path
        );
        assert!(
            info.version
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_digit()),
            "{}",
            info.version
        );
        assert!(!info.version.contains('\0'));
    }

    /// The header and a three-line shader compile as `cs_6_6` into signed DXIL
    /// that is the same through the cache, and each define and the 16-bit flag
    /// reach the compiler.
    #[test]
    fn the_header_and_three_lines_compile_as_shader_model_six_six() {
        if !compiler_here() {
            return;
        }
        let info = crate::hlsl::dxc_info().unwrap();
        let request = Request::of(&program(THREE_LINES, ADD_SEVEN), &info.version).unwrap();
        let code = compile("three lines", &request).unwrap();
        assert!(crate::hlsl::is_dxil(&code), "not DXIL");
        assert!(container_ok(&code));
        // signed by `dxil.dll` or sealed by us, the hash is the one the translated shaders carry
        assert_eq!(
            code[4..20],
            victory_shader::emit::container_hash(&code[20..])
        );
        // the same request compiles to the same container: the cache may serve either
        assert_eq!(compile("three lines", &request).unwrap(), code);
        // the define is in the code: another value is other code
        let eight =
            Request::of(&program(THREE_LINES, &[("OURS_ADD", "8")]), &info.version).unwrap();
        assert_ne!(compile("three lines", &eight).unwrap(), code);
        // a missing define is the compiler's refusal, as an error and not a panic
        let none = Request::of(&program(THREE_LINES, &[]), &info.version).unwrap();
        assert!(compile("three lines", &none).is_err());
        // through the cache: compiled, then served
        let (_dir, cache, runs) = rig();
        let counted = |r: &Request| {
            runs.fetch_add(1, SeqCst);
            compile("three lines", r)
        };
        assert_eq!(
            load(Some(&cache), &request, &counted).unwrap(),
            (code.clone(), false)
        );
        assert_eq!(
            load(Some(&cache), &request, &counted).unwrap(),
            (code, true)
        );
        assert_eq!(runs.load(SeqCst), 1);
        // 16-bit types are on only for a program that asks
        const HALF: &str = "[numthreads(1, 1, 1)]\nvoid main() { float16_t h = (float16_t)WORD(0); RWRAW(1).Store(0, (uint)(h + h)); }\n";
        let plain = Request::of(&program(HALF, &[]), &info.version).unwrap();
        assert!(
            compile("half", &plain).is_err(),
            "float16_t compiled without -enable-16bit-types"
        );
        let asked = Request {
            half: true,
            ..plain
        };
        let code = compile("half", &asked).unwrap();
        assert!(crate::hlsl::is_dxil(&code));
    }

    /// A pipeline state is made from our code on the software adapter, with a
    /// directly indexed root signature that has the places' 16 root constants
    /// at `b0, space2`: the signature a twin has beside the title's own
    /// parameters. This is also what settles that the code, signed by whoever
    /// signed it, is accepted by Direct3D 12.
    #[test]
    fn a_pipeline_state_is_made_from_our_code_on_the_software_adapter() {
        use windows::Win32::Graphics::Direct3D::{D3D_FEATURE_LEVEL_12_0, ID3DBlob};
        if !compiler_here() {
            return;
        }
        let info = crate::hlsl::dxc_info().unwrap();
        let request = Request::of(&program(THREE_LINES, ADD_SEVEN), &info.version).unwrap();
        let code = compile("three lines", &request).unwrap();
        // SAFETY: plain object creation on a device of our own, the software adapter only; every pointer handed to a call lives through it.
        unsafe {
            let Ok(adapter) = crate::host::warp_adapter() else {
                eprintln!("no software adapter: not run");
                return;
            };
            let mut device: Option<ID3D12Device> = None;
            if D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device).is_err() {
                eprintln!("no software device: not run");
                return;
            }
            let Some(device) = device else { return };
            let mut model = D3D12_FEATURE_DATA_SHADER_MODEL {
                HighestShaderModel: D3D_SHADER_MODEL_6_6,
            };
            let asked = device.CheckFeatureSupport(
                D3D12_FEATURE_SHADER_MODEL,
                (&raw mut model).cast(),
                size_of_val(&model) as u32,
            );
            if asked.is_err() || model.HighestShaderModel.0 < D3D_SHADER_MODEL_6_6.0 {
                eprintln!("the software adapter has no shader model 6.6: not run");
                return;
            }
            let params = [D3D12_ROOT_PARAMETER1 {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER1_0 {
                    Constants: D3D12_ROOT_CONSTANTS {
                        ShaderRegister: 0,
                        RegisterSpace: 2,
                        Num32BitValues: 16,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            }];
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
            let mut blob: Option<ID3DBlob> = None;
            D3D12SerializeVersionedRootSignature(&desc, &mut blob, None).unwrap();
            let blob = blob.unwrap();
            let bytes = std::slice::from_raw_parts(
                blob.GetBufferPointer().cast::<u8>(),
                blob.GetBufferSize(),
            );
            let root: ID3D12RootSignature = device.CreateRootSignature(0, bytes).unwrap();
            let pipeline = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                // borrows the reference for the call, as the tree does elsewhere
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE {
                    pShaderBytecode: code.as_ptr().cast(),
                    BytecodeLength: code.len(),
                },
                ..Default::default()
            };
            let made = device.CreateComputePipelineState::<ID3D12PipelineState>(&pipeline);
            assert!(
                made.is_ok(),
                "the pipeline state was refused: {:?}",
                made.err()
            );
        }
    }

    /// A name nobody submitted is absent at once; one that is compiling and settled by another thread wakes the waiter with the state it was settled to.
    #[test]
    fn a_waiter_wakes_when_another_thread_settles_a_compiling_name() {
        let book = Arc::new(Book::default());
        assert_eq!(
            book.settled("nobody", Duration::from_secs(30)),
            State::Absent
        );
        assert!(book.begin("program"));
        let settler = {
            let book = book.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(50));
                book.settle("program", State::Failed("no compiler".to_owned()));
            })
        };
        // far longer than the settle takes: the wake, not the timeout, ends the wait
        let began = Instant::now();
        let state = book.settled("program", Duration::from_secs(60));
        settler.join().unwrap();
        assert_eq!(state, State::Failed("no compiler".to_owned()));
        assert!(began.elapsed() < Duration::from_secs(30));
        // settled already: returned at once
        assert_eq!(
            book.settled("program", Duration::ZERO),
            State::Failed("no compiler".to_owned())
        );
    }

    /// A name that stays compiling is reported as compiling when the time runs out, and the wait does not outlast it by much.
    #[test]
    fn a_wait_for_a_name_that_never_settles_times_out_compiling() {
        let book = Book::default();
        assert!(book.begin("slow"));
        let began = Instant::now();
        assert_eq!(
            book.settled("slow", Duration::from_millis(60)),
            State::Compiling
        );
        let took = began.elapsed();
        assert!(took >= Duration::from_millis(50), "{took:?}");
        assert!(took < Duration::from_secs(30), "{took:?}");
        // no time at all: the state as it is, without waiting
        assert_eq!(book.settled("slow", Duration::ZERO), State::Compiling);
    }
}
