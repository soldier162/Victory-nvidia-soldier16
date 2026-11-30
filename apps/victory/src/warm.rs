//! `victory warm`: host pipelines made ahead of a run (`known_pipelines`), in
//! processes of their own: a compiler that crashes or hangs costs one pipeline.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use victory_hle::known_pipelines as known;

use crate::precompile;

/// Pipelines a process makes before another takes its place: the compiler's
/// and the translations' memory goes with it.
const AT_ONCE: usize = 40;
/// A pipeline that takes longer is taken for one the compiler hangs on.
const LONGEST: Duration = Duration::from_secs(180);

/// How often the watchdog of a child looks at the clock and at the stop flag.
const WATCH_TICK: Duration = Duration::from_millis(500);
/// What a child's compiler is expected to take at most (the figure the
/// compiler memory guard starts from is 1 GB each, big programs take several):
/// `VICTORY_WARM_COMMIT_CAP=1` starts no more processes than the PC's free
/// commit holds at this much each.
const COMMIT_PER_CHILD: u64 = 5 << 29;

/// `VICTORY_WARM_LIBRARY=1` (default: off): the children of a warm open the host
/// pipeline library (`host-pipelines.bin`) read only, so that a pipeline it holds
/// is loaded in milliseconds and counted done without a compile (a new program
/// folder starts with a cold driver cache, but the library is named by what is in
/// a pipeline, not by program); one it lacks is compiled as before. The library
/// step also stores the compute pipelines of the files. Read once.
fn library_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_WARM_LIBRARY").is_some_and(|v| v == "1"))
}

/// `VICTORY_WARM_COMMIT_CAP=1` (default: off): the number of processes is kept
/// to what the PC's free commit holds at [`COMMIT_PER_CHILD`] each, so that the
/// driver's compiler is not left without memory (a child it ends is named bad
/// by the parent, see `warm-bad.txt`). Read once.
fn commit_cap_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_WARM_COMMIT_CAP").is_some_and(|v| v == "1"))
}

/// What one process may hold at most, in bytes: [`COMMIT_PER_CHILD`] for a chunk's process (40
/// pipelines), and with lanes ([`lanes_on`]) that much plus [`child_bound`], as a fed process ends
/// only once its memory has grown by the bound past what it held after its first list.
fn commit_per_child() -> u64 {
    if lanes_on() {
        COMMIT_PER_CHILD.saturating_add(child_bound())
    } else {
        COMMIT_PER_CHILD
    }
}

/// `jobs` processes, but no more than `free` bytes of commit hold at `per_child` each (at least
/// one: the warm must go on). `free` is `None` when Windows did not say: `jobs` as asked.
fn commit_cap(jobs: usize, free: Option<u64>, per_child: u64) -> usize {
    let Some(free) = free else { return jobs.max(1) };
    let room = usize::try_from(free / per_child.max(1)).unwrap_or(usize::MAX);
    jobs.min(room).max(1)
}

/// The sizes of the chunks `count` pipelines go to `jobs` processes in, in the
/// order they are taken: a chunk is `AT_ONCE` pipelines (the process's memory
/// goes with it), but never more than half of one process's even share of what
/// is left, so that the last chunks are small and the processes end together
/// and not one 40 pipelines after the others. `jobs` of 0 counts as 1.
fn chunk_sizes(count: usize, jobs: usize) -> Vec<usize> {
    let share = 2 * jobs.max(1);
    let mut sizes = Vec::new();
    let mut left = count;
    while left > 0 {
        // (at least one and never past what is left: the loop ends)
        let size = left.div_ceil(share).clamp(1, AT_ONCE).min(left);
        sizes.push(size);
        left -= size;
    }
    sizes
}

/// Puts the pipelines into chunks of `sizes`, tier by tier (the tiers are in
/// the order they are made: first those a run loads with, then the others).
/// Of a tier `(slow, rest)`, the slow ones (those that took a second or more
/// when a run made them) are dealt one chunk after another round and round, so
/// that no chunk gets them all (one process stuck on twenty of them is the tail
/// of a cold warm), and the rest follow in their order into whatever room is
/// left. A tier fills the chunks in order: nothing of a later tier is in a
/// chunk before an earlier tier's last. `sizes` must hold room for them all
/// (what [`chunk_sizes`] makes); what does not fit is put in a chunk of its own
/// at the end, so that none is lost.
fn deal(sizes: &[usize], tiers: &[(Vec<usize>, Vec<usize>)]) -> Vec<Vec<usize>> {
    let mut chunks: Vec<Vec<usize>> = sizes.iter().map(|&s| Vec::with_capacity(s)).collect();
    // (overflow chunks past `sizes` have no room)
    let room = |chunks: &[Vec<usize>], k: usize| sizes.get(k).map_or(0, |s| s.saturating_sub(chunks[k].len()));
    for (slow, rest) in tiers {
        let total = slow.len() + rest.len();
        // the chunks this tier fills: those with room, as many as hold it
        let mut open: Vec<usize> = Vec::new();
        let mut held = 0;
        for k in 0..chunks.len() {
            if held >= total {
                break;
            }
            if room(&chunks, k) > 0 {
                held += room(&chunks, k);
                open.push(k);
            }
        }
        // slow ones: round and round the open chunks
        let mut turn = 0;
        let mut left = Vec::new();
        for &n in slow {
            let placed = (0..open.len()).map(|d| open[(turn + d) % open.len()]).find(|&k| room(&chunks, k) > 0);
            match placed {
                Some(k) => {
                    chunks[k].push(n);
                    turn = open.iter().position(|&o| o == k).map_or(0, |at| at + 1);
                }
                None => left.push(n),
            }
        }
        // the rest, in order, where there is room
        let mut at = 0;
        for &n in rest.iter().chain(&left) {
            while at < open.len() && room(&chunks, open[at]) == 0 {
                at += 1;
            }
            match open.get(at) {
                Some(&k) => chunks[k].push(n),
                None => chunks.push(vec![n]),
            }
        }
    }
    chunks.retain(|c| !c.is_empty());
    chunks
}

/// As the runs count one that takes long.
const SLOW_MS: f64 = 1000.0;
/// The span the pipelines' rate (and with it the ETA) is measured over: one
/// takes a millisecond, the next a minute, so it is longer than the shaders'.
const PIPELINE_WINDOW: f64 = 30.0;
/// The library is written out at most this often while pipelines are stored,
/// so that a stop (or a closed window) keeps what was stored. By time, not by
/// count: each save writes the whole library (more than a GB once the runs
/// have filled it) and holds every store off while it does.
const KEEP_EVERY: Duration = Duration::from_secs(60);
/// The status Windows gives a process ended by Ctrl+C, Ctrl+Break or a
/// closed console (`STATUS_CONTROL_C_EXIT`).
const CONTROL_C_EXIT: i32 = 0xC000_013A_u32 as i32;
/// Processes in a row that end before they begin a pipeline after which a
/// worker stops: they did not start for want of something the system has
/// (0xc0000142, the PC out of resources), and no pipeline is to blame.
const STARTS: u32 = 5;

/// The `pipelines` folder beside the shader cache, where the runs write the
/// pipelines down.
pub(crate) fn folder() -> Result<PathBuf> {
    let cfg = victory_core::Config::load()?;
    Ok(cfg.cache_subdir("shaders")?.with_file_name("pipelines"))
}

/// Which of the known pipelines [`run`] makes.
pub(crate) enum Which<'a> {
    /// Every one the title ever created.
    Every,
    /// Those earlier runs made while they loaded (the early list): `--used`.
    Used,
    /// Those with these keys ([`drawn_with`]: what earlier runs drew with).
    Keys(&'a HashSet<String>),
}

/// What a [`run`] came to.
#[derive(Default)]
pub(crate) struct Made {
    /// Pipelines known (written down by the runs).
    pub(crate) known: usize,
    /// Of those, the ones [`Which`] asked for.
    pub(crate) asked: usize,
    /// Of those, the ones made before (under this fingerprint).
    pub(crate) before: usize,
    /// Made now, with a host pipeline.
    pub(crate) made: usize,
    /// Made now, but the host has no pipeline for them.
    pub(crate) refused: usize,
    /// Ended the process that made them (named in `warm-bad.txt`).
    pub(crate) crashed: usize,
    /// A stop was asked for before the end.
    pub(crate) stopped: bool,
    pub(crate) seconds: f64,
}

/// The keys of the pipelines earlier runs drew with: the early list (those
/// made while a run loads) and the slow list (those that took a second or
/// more), read as the runs write them.
pub(crate) fn drawn_with(dir: &Path) -> HashSet<String> {
    let read = |file: &str| std::fs::read_to_string(dir.join(file)).unwrap_or_default();
    let (early, slow) = (read("early-pipelines.txt"), read("slow-pipelines.txt"));
    // the early list a key a line; the slow list `key ms`, with empty lines between
    let early = early.lines().filter(|l| !l.is_empty());
    let slow = slow.lines().filter_map(|l| l.split(' ').next()).filter(|k| !k.is_empty());
    early.chain(slow).map(str::to_owned).collect()
}

/// What a [`run`] notes of the pipelines it found slow to make: the same lines as the slow list
/// (`slow-pipelines.txt`), in a file of its own. The slow list means "a run drew with it and it
/// took long" ([`drawn_with`] makes the default set from it); a warm makes pipelines no run has
/// asked for, and its notes in that list made them "drawn" for every later warm.
const WARM_TIMES: &str = "warm-times.txt";

/// Opens the file a [`run`] notes its slow pipelines in, to append to.
fn times_out(dir: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(WARM_TIMES))
}

/// The longest time, in ms, each key took when a run or a warm made it: the slow list and a warm's
/// own notes ([`WARM_TIMES`]) together. Lines are `<key> <ms>` with empty lines between; a line
/// without a time, or with an empty key, is passed over.
fn slow_times(dir: &Path) -> HashMap<String, u64> {
    let mut times = HashMap::new();
    for file in ["slow-pipelines.txt", WARM_TIMES] {
        read_times(&dir.join(file), &mut times);
    }
    times
}

/// Takes the `<key> <ms>` lines of one file into `times`, keeping the longest time of each key.
fn read_times(file: &Path, times: &mut HashMap<String, u64>) {
    let text = std::fs::read_to_string(file).unwrap_or_default();
    for line in text.lines() {
        let mut words = line.split(' ');
        let (Some(key), Some(ms)) = (
            words.next(),
            words.next().and_then(|ms| ms.parse::<f64>().ok()),
        ) else {
            continue;
        };
        if key.is_empty() {
            continue;
        }
        let known: &mut u64 = times.entry(key.to_owned()).or_insert(0);
        *known = (*known).max(ms as u64);
    }
}

/// Writes the warm's notes ([`WARM_TIMES`]) back with one line for each key, its longest time, so
/// that the file does not grow with every warm. Written to a temporary file and renamed over, so a
/// stop in the middle leaves the old notes. Only the parent writes the file, and only once the
/// workers are gone (their writer closed).
fn compact_times(dir: &Path) -> std::io::Result<()> {
    let mut times = HashMap::new();
    read_times(&dir.join(WARM_TIMES), &mut times);
    if times.is_empty() {
        return Ok(());
    }
    let mut lines: Vec<(&String, &u64)> = times.iter().collect();
    lines.sort();
    let mut text = String::new();
    for (key, ms) in lines {
        text.push_str(&format!("
{key} {ms}
"));
    }
    let temporary = dir.join(format!("{WARM_TIMES}.tmp"));
    std::fs::write(&temporary, text)?;
    std::fs::rename(&temporary, dir.join(WARM_TIMES))
}

/// What the pipelines made here are made for (`known::fingerprint`'s translator
/// and driver, this program's path and the card), as 16 hex digits, and the
/// card's name. The driver keeps what is made here by program path and card:
/// made by another copy of this program, or on the other card of a PC with
/// two, a pipeline is not made for this one (v2026.11.27.8 made them all on an
/// RTX 5060 Ti while the runs played on the RTX 5070 beside it: black parts in
/// the picture where the 5070 had not made a pipeline yet).
fn fingerprint() -> (String, String) {
    let program = std::env::current_exe().map(|p| p.to_string_lossy().to_lowercase()).unwrap_or_default();
    let card = victory_shader::emit::host::hardware_adapter().map(|(_, name, _)| name).unwrap_or_default();
    let mut h = blake3::Hasher::new();
    h.update(known::fingerprint().as_bytes());
    h.update(program.as_bytes());
    h.update(card.as_bytes());
    (h.finalize().to_hex()[..16].to_owned(), card)
}

/// The keys `warm-bad.txt` (`text`) holds against `fingerprint`: a pipeline
/// that ended a process stays out until the translator, the driver, this
/// program's path or the card changes, then it is tried again. Lines are
/// `<key> fp=<fingerprint> <why>` (the key first, as the older readers of the
/// journal take it), `<fingerprint> <key>` from builds that put it first, or
/// `<key> <why>` without one from builds before: those stay out whatever
/// the fingerprint. From TaynanGT's Vice-Tay#316, adapting BlueCatsz's
/// Belobug#294.
fn bad_keys<'a>(text: &'a str, fingerprint: &str) -> HashSet<&'a str> {
    let hex = |word: &str, len| word.len() == len && word.bytes().all(|b| b.is_ascii_hexdigit());
    text.lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let first = words.next()?;
            let second = words.next();
            let (key, recorded) = match second {
                Some(key) if hex(first, 16) && hex(key, 32) => (key, Some(first)),
                _ => (first, second.and_then(|word| word.strip_prefix("fp=")).filter(|fp| hex(fp, 16))),
            };
            (hex(key, 32) && recorded.is_none_or(|fp| fp.eq_ignore_ascii_case(fingerprint))).then_some(key)
        })
        .collect()
}

fn used_list_has_pipelines(list: &str) -> bool {
    list.lines().any(|line| !line.trim().is_empty())
}

/// Whether an earlier run left pipelines for `preload` to select by default.
/// A missing list is normal before the first run; other read errors are not
/// silently turned into an expensive all-pipeline warm-up.
pub fn used_pipelines_recorded() -> Result<bool> {
    let file = folder()?.join("early-pipelines.txt");
    match std::fs::read_to_string(&file) {
        Ok(list) => Ok(used_list_has_pipelines(&list)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e).with_context(|| format!("reading {}", file.display())),
    }
}

pub(crate) fn run(jobs: Option<usize>, limit: Option<usize>, again: bool, which: Which<'_>, these: Option<String>) -> Result<Made> {
    // `VICTORY_WARM_SHARED` applies to `--used` alone (upstream's `used` flag).
    let used = matches!(which, Which::Used);
    let dir = folder()?;
    if let Some(these) = these {
        // (a process of its own: it ends in there)
        make(&dir, &these)?;
        return Ok(Made::default());
    }
    let began = Instant::now();
    // (A first preload on a PC no run has written pipelines down on yet: none known.)
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    victory_hle::known_pipelines::use_translations(dir.with_file_name("shaders"));
    // The driver keeps what is made here by program path and card: made by
    // another copy of this program, or on the other card of a PC with two, a
    // pipeline is not made for this one (v2026.11.27.8 made them all on an RTX
    // 5060 Ti while the runs played on the RTX 5070 beside it: black parts in
    // the picture where the 5070 had not made a pipeline yet).
    //
    // `VICTORY_WARM_SHARED=1` (with `--used`): the pipelines are also stored in the host
    // pipeline library (`fill_library`), which is named by what is in a pipeline and not
    // by program, so the mark is made without the program's path and any copy of this
    // program with the same translator, driver, card and samplers takes it as done.
    let shared = shared_on() && used;
    let (fingerprint, card) = fingerprint();
    let fingerprint = if shared { mark_fingerprint(&known::fingerprint(), "", &card, true) } else { fingerprint };
    if shared_on() && !used {
        println!("VICTORY_WARM_SHARED applies to `warm --used` only: this warm keeps the driver's cache, as before");
    }
    let done_file = dir.join("warm-done.txt");
    let bad_file = dir.join("warm-bad.txt");
    let keys = known::keys(&dir);
    let listed = std::fs::read_to_string(&done_file).unwrap_or_default();
    // A shared mark means "stored in the library": without the library's file it is not trusted.
    let library_dir = library_folder(&dir, std::env::var_os("VICTORY_LIBRARY_DIR"));
    let library_there = !shared || library_dir.join(LIBRARY_FILE).is_file();
    if !library_there {
        println!("VICTORY_WARM_SHARED: no {LIBRARY_FILE} in {}, earlier marks do not count", library_dir.display());
    }
    let mut done: HashSet<&str> = HashSet::new();
    for line in listed.lines() {
        if let Some((of, key)) = line.split_once(' ')
            && of == fingerprint
            && library_there
        {
            done.insert(key);
        }
    }
    // `--again` and `VICTORY_WARM_BAD=0`: those that ended a process are tried again too.
    let listed_bad = if again || std::env::var_os("VICTORY_WARM_BAD").is_some_and(|v| v == "0") {
        String::new()
    } else {
        std::fs::read_to_string(&bad_file).unwrap_or_default()
    };
    let bad = bad_keys(&listed_bad, &fingerprint);
    let early = std::fs::read_to_string(dir.join("early-pipelines.txt")).unwrap_or_default();
    let early: HashSet<&str> = early.lines().collect();
    // Whether the pipeline with `key` is one asked for.
    let wanted = |key: &str| match &which {
        Which::Every => true,
        Which::Used => early.contains(key),
        Which::Keys(these) => these.contains(key),
    };
    let asked = keys.iter().filter(|k| wanted(k.as_str())).count();
    let before = keys.iter().filter(|k| wanted(k.as_str()) && done.contains(k.as_str())).count();
    // Those earlier runs drew with first, the others in no order (by key).
    let mut all: Vec<usize> = (0..keys.len())
        .filter(|&n| {
            let key = keys[n].as_str();
            (again || !done.contains(key)) && !bad.contains(key) && wanted(key)
        })
        .collect();
    all.sort_by_key(|&n| (!early.contains(keys[n].as_str()), &keys[n]));
    all.truncate(limit.unwrap_or(usize::MAX));
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    let jobs = jobs.unwrap_or(cores * 2 / 3).max(1);
    // `VICTORY_WARM_COMMIT_CAP=1`: no more processes than the free commit holds
    let jobs = if commit_cap_on() {
        let per_child = commit_per_child();
        let capped = commit_cap(jobs, known::free_commit(), per_child);
        if capped < jobs {
            println!("VICTORY_WARM_COMMIT_CAP: {capped} processes, not {jobs}: the free commit holds {capped} at {} MB each", per_child >> 20);
        }
        capped
    } else {
        jobs
    };
    println!(
        "{} pipelines known, {} made before ({fingerprint}, on {card}), {} bad; {} to make, {jobs} processes",
        keys.len(),
        done.len(),
        bad.len(),
        all.len()
    );
    // Chunks that shrink towards the end, the slow pipelines of each tier spread over
    // them (`chunk_sizes`, `deal`): the processes end together.
    let slow_ms = slow_times(&dir);
    let tiers: Vec<(Vec<usize>, Vec<usize>)> = [true, false]
        .iter()
        .map(|&early_tier| {
            let tier = all.iter().copied().filter(|&n| early.contains(keys[n].as_str()) == early_tier);
            tier.partition(|&n| slow_ms.contains_key(keys[n].as_str()))
        })
        .collect();
    // `VICTORY_WARM_LANES=1`: no chunks; the processes live through the lists of `plan` instead
    // (the chunk workers below are started for none, the lane workers for each process).
    let lanes = lanes_on();
    let chunks = if lanes {
        Vec::new()
    } else {
        deal(&chunk_sizes(all.len(), jobs), &tiers)
    };
    // (the next chunk, or with lanes the next list)
    let next = AtomicUsize::new(0);
    let state = Mutex::new((Vec::<f64>::new(), 0usize, 0usize));
    // Pipelines a child only loaded from the library.
    let loaded_count = AtomicUsize::new(0);
    let done_out = Mutex::new(std::fs::OpenOptions::new().create(true).append(true).open(&done_file)?);
    // (Read back by the runs: these are made beside the others, not before.)
    let made = Mutex::new(Vec::<usize>::new());
    let slow_out = Mutex::new(times_out(&dir)?);
    let bad_out = Mutex::new(std::fs::OpenOptions::new().create(true).append(true).open(&bad_file)?);
    // Set when a process was ended by a stop: no more are started.
    let halted = AtomicBool::new(false);
    // The lists of `VICTORY_WARM_LANES=1`, and what each pipeline adds to the line when it is made
    // (one, or its share of its list's cost: the line follows the work, not the count).
    let weighed = if lanes {
        known::weighed(&dir)
    } else {
        Vec::new()
    };
    let batches = if lanes {
        plan(
            &all,
            |n| early.contains(keys[n].as_str()),
            |n| weighed.get(n).copied().unwrap_or_default(),
            |n| slow_ms.get(keys[n].as_str()).copied().unwrap_or(0),
            jobs,
        )
    } else {
        Vec::new()
    };
    let weights: HashMap<usize, u64> = batches
        .iter()
        .flat_map(|b| b.pipelines.iter().copied().zip(b.costs.iter().copied()))
        .collect();
    let weight_of = |n: usize| weights.get(&n).copied().unwrap_or(1);
    // One a pipeline, made or ending its process: the line reaches the total.
    let progress = if lanes {
        let total = batches.iter().flat_map(|b| b.costs.iter()).sum();
        precompile::Progress::new("Pipelines", all.len(), total, PIPELINE_WINDOW).by_weight()
    } else {
        precompile::Progress::new("Pipelines", all.len(), all.len() as u64, PIPELINE_WINDOW)
    };
    // What a process says of a pipeline it made, for the chunks' and the lanes' alike.
    let note = |n: usize, ms: f64, why: Option<String>, loaded: bool| {
        // Loaded from the library, nothing compiled: it is not
        // marked (a mark says the driver's cache or the library
        // holds it, which a compaction can undo; the next warm loads
        // it again in milliseconds), is no slow pipeline, and is
        // left out of the times.
        if loaded {
            loaded_count.fetch_add(1, Ordering::Relaxed);
            progress.add(weight_of(n));
            return;
        }
        if ms >= SLOW_MS {
            let _ = writeln!(lock(&slow_out), "\n{} {ms:.0}", keys[n]);
        }
        let mut state = lock(&state);
        state.0.push(ms);
        state.1 += usize::from(why.is_some());
        drop(state);
        // One with no host pipeline was left out (a
        // pipeline the run's switches leave out, such as
        // the ray-tracing resolve without the structure
        // builder) or refused: not done, so that a warm
        // with other switches still makes it (upstream
        // 5ed66db7). Shared: marked once the library has
        // it (`fill_library`). Which has none and why is
        // told here, the count at the end.
        match &why {
            None if shared => lock(&made).push(n),
            None => {
                let _ = writeln!(lock(&done_out), "{fingerprint} {}", keys[n]);
            }
            Some(why) => {
                precompile::between(&format!(
                    "pipeline {n} {}: no host pipeline: {why}",
                    keys[n]
                ));
            }
        }
        progress.add(weight_of(n));
    };
    if lanes {
        println!(
            "VICTORY_WARM_LANES: {} lists for {jobs} processes that live through them",
            batches.len()
        );
    }
    // The biggest memory a process of the lanes told of (MB), for the line at the end.
    let peak_mb = AtomicU64::new(0);
    progress.watch(|| {
        std::thread::scope(|s| {
            for _ in 0..jobs.min(chunks.len()) {
                s.spawn(|| {
                    'chunks: loop {
                        // a stop takes no new chunk; what is made is in the done list
                        if precompile::stopped() || halted.load(Ordering::Relaxed) {
                            break;
                        }
                        let Some(chunk) = chunks.get(next.fetch_add(1, Ordering::Relaxed)) else { break };
                        let mut rest = chunk.as_slice();
                        let mut failed_starts = 0;
                        while !rest.is_empty() {
                            let (made, ended, at) = child(rest, &note);
                            rest = &rest[made.min(rest.len())..];
                            // Ended by a stop: the pipeline it was at is not to
                            // blame and is not named; the rest wait for the next run.
                            if matches!(ended, Some(Ended::Stopped)) {
                                halted.store(true, Ordering::Relaxed);
                                break;
                            }
                            let why = match &ended {
                                Some(Ended::Bad(why)) => why.as_str(),
                                _ => "",
                            };
                            match after(rest, ended.is_some(), at) {
                                After::Done => break,
                                After::Blame(i) => {
                                    // The one it was at (a pipeline with no entry is
                                    // passed over without a line, so it need not be
                                    // the first of what is left).
                                    let n = rest[i];
                                    precompile::between(&format!("pipeline {n} {}: {why}", keys[n]));
                                    let _ = writeln!(lock(&bad_out), "{} fp={fingerprint} {why}", keys[n]);
                                    lock(&state).2 += 1;
                                    progress.add(1);
                                    rest = &rest[i + 1..];
                                    failed_starts = 0;
                                }
                                After::Again => {
                                    // It ended before it began a pipeline: no pipeline
                                    // is to blame. (Each of these was once noted as a
                                    // bad pipeline and the next process started at
                                    // once: with the PC out of resources, hundreds of
                                    // pipelines in a few seconds, left out of every
                                    // preload after.)
                                    failed_starts = failed_in_a_row(failed_starts, made);
                                    if failed_starts == 0 {
                                        // it made pipelines and ended between two: no
                                        // failed start, the rest goes on at once
                                        continue;
                                    }
                                    if failed_starts >= STARTS {
                                        // (`halted` stays unset: it would make the run
                                        // count as stopped and skip `into_library`.)
                                        precompile::between(&format!(
                                            "a process to make pipelines ended {STARTS} times before it began one ({why}): this worker stops; the next preload goes on with what is left"
                                        ));
                                        break 'chunks;
                                    }
                                    precompile::between(&format!(
                                        "a process to make pipelines ended before it began one ({why}); again in {} s",
                                        pause(failed_starts).as_secs()
                                    ));
                                    sleep_unless_stopped(pause(failed_starts));
                                    // A stop during the pause starts no new process.
                                    if precompile::stopped() {
                                        halted.store(true, Ordering::Relaxed);
                                        break;
                                    }
                                }
                            }
                        }
                    }
                });
            }
            // `VICTORY_WARM_LANES=1`: each process lives through many lists (`feed`), each worker
            // taking the next list when its process has made one; no chunks then, no lists without it
            for _ in 0..jobs.min(batches.len()) {
                s.spawn(|| {
                    // what is left of a list whose process ended in it
                    let mut pending: Vec<usize> = Vec::new();
                    let mut failed_starts = 0;
                    let take = || {
                        if precompile::stopped() || halted.load(Ordering::Relaxed) {
                            return None;
                        }
                        batches.get(next.fetch_add(1, Ordering::Relaxed)).map(|b| b.pipelines.clone())
                    };
                    loop {
                        // a stop takes no new list; what is made is in the done list
                        if precompile::stopped() || halted.load(Ordering::Relaxed) {
                            break;
                        }
                        if pending.is_empty() {
                            match take() {
                                Some(list) => pending = list,
                                None => break,
                            }
                        }
                        let fed = feed(std::mem::take(&mut pending), take, &note);
                        peak_mb.fetch_max(fed.peak_mb, Ordering::Relaxed);
                        pending = fed.rest;
                        // Ended by a stop: the pipeline it was at is not to blame.
                        if matches!(fed.ended, Some(Ended::Stopped)) {
                            halted.store(true, Ordering::Relaxed);
                            break;
                        }
                        let why = match &fed.ended {
                            Some(Ended::Bad(why)) => why.as_str(),
                            _ => "",
                        };
                        match after(&pending, fed.ended.is_some(), fed.at) {
                            // it ended well (its input closed, or it said `full`), or nothing is left
                            After::Done => failed_starts = 0,
                            After::Blame(i) => {
                                // The one it was at: the rest of the list goes to a new process.
                                let n = pending[i];
                                precompile::between(&format!("pipeline {n} {}: {why}", keys[n]));
                                let _ = writeln!(lock(&bad_out), "{} fp={fingerprint} {why}", keys[n]);
                                lock(&state).2 += 1;
                                progress.add(weight_of(n));
                                pending.drain(..=i);
                                failed_starts = 0;
                            }
                            After::Again => {
                                // It ended before it began a pipeline: no pipeline is to blame
                                // (as with the chunks' processes above).
                                failed_starts = failed_in_a_row(failed_starts, fed.made);
                                if failed_starts == 0 {
                                    continue;
                                }
                                if failed_starts >= STARTS {
                                    precompile::between(&format!(
                                        "a process to make pipelines ended {STARTS} times before it began one ({why}): this worker stops; the next preload goes on with what is left"
                                    ));
                                    break;
                                }
                                precompile::between(&format!(
                                    "a process to make pipelines ended before it began one ({why}); again in {} s",
                                    pause(failed_starts).as_secs()
                                ));
                                sleep_unless_stopped(pause(failed_starts));
                                if precompile::stopped() {
                                    halted.store(true, Ordering::Relaxed);
                                    break;
                                }
                            }
                        }
                    }
                });
            }
        });
    });
    // The workers are gone: the notes of this warm are all in, and this process is their one writer.
    drop(slow_out);
    if let Err(e) = compact_times(&dir) {
        println!("{WARM_TIMES} not compacted: {e}");
    }
    let (mut times, refused, crashed) = state.into_inner().unwrap_or_else(|e| e.into_inner());
    times.sort_by(f64::total_cmp);
    let at = |q: f64| times.get((times.len() as f64 * q) as usize).copied().unwrap_or(0.0);
    println!(
        "{} made in {:.0} s ({refused} have no host pipeline, {crashed} ended their process); ms each: median {:.1}, p90 {:.1}, p99 {:.1}, most {:.0}, sum {:.0} s",
        times.len(),
        began.elapsed().as_secs_f64(),
        at(0.5),
        at(0.9),
        at(0.99),
        times.last().copied().unwrap_or(0.0),
        times.iter().sum::<f64>() / 1e3
    );
    let loaded = loaded_count.load(Ordering::Relaxed);
    if loaded > 0 {
        println!("{loaded} loaded from the pipeline library (not made, not marked)");
    }
    if lanes {
        println!(
            "VICTORY_WARM_LANES: the processes held at most {} MB of their own after a list",
            peak_mb.load(Ordering::Relaxed)
        );
    }
    // Only after the workers are gone: this process is the library's one writer.
    if shared {
        let mut made = made.into_inner().unwrap_or_else(|e| e.into_inner());
        made.sort_unstable();
        if !made.is_empty() {
            fill_library(&dir, &keys, &fingerprint, &made, &done_out)?;
        }
    }
    Ok(Made {
        known: keys.len(),
        asked,
        before,
        // (`times` holds those without a host pipeline too)
        made: times.len().saturating_sub(refused),
        refused,
        crashed,
        stopped: precompile::stopped() || halted.into_inner(),
        seconds: began.elapsed().as_secs_f64(),
    })
}

/// The library's file in the pipelines folder (`pipeline/library.rs`).
const LIBRARY_FILE: &str = "host-pipelines.bin";

/// The folder that holds the library's file: `VICTORY_LIBRARY_DIR` when it names one (a
/// library shared by several cache folders, as proposed upstream in #1583), else the
/// pipelines folder. The done marks stay in the pipelines folder either way.
fn library_folder(pipelines: &Path, shared_dir: Option<std::ffi::OsString>) -> PathBuf {
    match shared_dir {
        Some(d) if !d.is_empty() => PathBuf::from(d),
        _ => pipelines.to_path_buf(),
    }
}

/// `VICTORY_WARM_SHARED=1`: `warm --used` stores what it makes in the host pipeline library
/// (`host-pipelines.bin`) and marks it done without the program's path (default: off).
fn shared_on() -> bool {
    std::env::var_os("VICTORY_WARM_SHARED").is_some_and(|v| v == "1")
}

/// What a warm's done marks are made under. `shared`: the translator, driver and samplers
/// (`base`) and the card, not the program; the word keeps these marks apart from the ones
/// that mean only "the driver's cache has it". Otherwise as it always was, with the
/// program (lowercased path), since the driver keeps what it makes by program and card.
fn mark_fingerprint(base: &str, program: &str, card: &str, shared: bool) -> String {
    let mut h = blake3::Hasher::new();
    h.update(base.as_bytes());
    if shared {
        h.update(b"shared-library");
    } else {
        h.update(program.as_bytes());
    }
    h.update(card.as_bytes());
    h.finalize().to_hex()[..16].to_owned()
}

/// Makes the host pipelines of `made` (the workers' driver cache has them) in this process,
/// so that each is stored in the game's host pipeline library, and saves it. Each is marked
/// done after a save that has it, so an interrupted pass keeps its marks true.
fn fill_library(dir: &Path, keys: &[String], fingerprint: &str, made: &[usize], done_out: &Mutex<std::fs::File>) -> Result<()> {
    /// Threads making at once (`VICTORY_WARM_LIBRARY_THREADS`, 1 to 16).
    const THREADS: usize = 8;
    /// Saved (and marked) again after this many pipelines (each save is the whole file).
    const SAVE_EVERY: usize = 1000;
    let began = Instant::now();
    let cfg = victory_core::Config::load()?;
    known::use_library(cfg.cache_subdir("shaders")?);
    let threads = std::env::var("VICTORY_WARM_LIBRARY_THREADS")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(THREADS)
        .clamp(1, 16);
    let (count, stored) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let pending = Mutex::new(Vec::<usize>::new());
    let flush = || {
        // Taken before the save: everything in the list was stored before it was put there.
        let taken = std::mem::take(&mut *lock(&pending));
        known::keep_library();
        let mut out = lock(done_out);
        for n in taken {
            let _ = writeln!(out, "{fingerprint} {}", keys[n]);
        }
    };
    println!("host pipeline library: making {} pipelines on {threads} threads", made.len());
    std::thread::scope(|s| {
        for t in 0..threads {
            let these: Vec<usize> = made.iter().copied().skip(t).step_by(threads).collect();
            let (count, stored, pending, flush) = (&count, &stored, &pending, &flush);
            s.spawn(move || {
                let mut last = None;
                known::make(dir, &these, |n, came| match came {
                    // Before a pipeline: on unless a stop was asked for.
                    None => {
                        last = Some(n);
                        !precompile::stopped()
                    }
                    Some((_, why)) => {
                        if why.is_none() && last == Some(n) {
                            victory_hle::modules::d3d12x::note_stored_pipeline(&keys[n]);
                            stored.fetch_add(1, Ordering::Relaxed);
                            lock(pending).push(n);
                        }
                        let c = count.fetch_add(1, Ordering::Relaxed) + 1;
                        if c.is_multiple_of(250) {
                            println!("{c} of {} in the library, {:.0} s", made.len(), began.elapsed().as_secs_f64());
                        }
                        if c.is_multiple_of(SAVE_EVERY) {
                            flush();
                        }
                        true
                    }
                });
            });
        }
    });
    flush();
    println!(
        "host pipeline library: {} of {} stored and marked, {:.0} s",
        stored.load(Ordering::Relaxed),
        made.len(),
        began.elapsed().as_secs_f64()
    );
    Ok(())
}

fn library_workers(jobs: Option<usize>, pipelines: usize) -> usize {
    let requested = jobs.unwrap_or_else(|| std::thread::available_parallelism().map_or(4, |n| n.get()) * 2 / 3);
    requested.max(1).min(pipelines)
}

/// `victory preload`'s last step: the pipelines a run makes while it loads
/// (the early list) and those that take a second or more, made again in this
/// process and stored in the host pipeline library the runs load at their
/// start. `run` made them in processes of their own first, so the driver has
/// them and they come quickly; those that ended a process are left out. Not
/// all the known ones: one process holding the compiler's memory for 88,000
/// pipelines is what `AT_ONCE` keeps `run` from. A stop ends it between
/// pipelines, and what was stored is written out once a `KEEP_EVERY` and at
/// the end, so a stop keeps it. How many were stored, of how many asked.
///
/// The library's save writes the slow list back from its first reading:
/// nothing in this process may read that list (through the library) before
/// `run` has ended, or the lines `run` added would be written over.
pub(crate) fn into_library(
    jobs: Option<usize>,
    computes: &HashSet<String>,
    every_pipeline: bool,
) -> Result<(usize, usize)> {
    const LIBRARY_CAP_BYTES: u64 = 3_200 << 20;
    let dir = folder()?;
    let cfg = victory_core::Config::load()?;
    known::use_library(cfg.cache_subdir("shaders")?);
    let keys = known::keys(&dir);
    let read = |file: &str| std::fs::read_to_string(dir.join(file)).unwrap_or_default();
    let (bad, early, listed_done) = (read("warm-bad.txt"), read("early-pipelines.txt"), read("warm-done.txt"));
    let fp = fingerprint().0;
    // As `run` took them: one that ended a process for another translator,
    // driver or card was tried again there.
    let bad = bad_keys(&bad, &fp);
    let done_in_warm: HashSet<&str> = listed_done
        .lines()
        .filter_map(|line| line.split_once(' ').and_then(|(of, key)| (of == fp).then_some(key)))
        .collect();
    let early: HashSet<&str> = early.lines().collect();
    let drawn = drawn_with(&dir);
    // `VICTORY_WARM_LIBRARY=1`: the compute pipelines of the files (`computes`, those
    // `run` was asked for) go in too: a child made or quarantined each, so none is
    // compiled cold here, where a compiler crash would end the whole warm.
    // `VICTORY_WARM_LIBRARY_ALL=1` (or `--every-pipeline`): every pipeline `run` already
    // compiled into the driver cache (`warm-done.txt`) goes into `host-pipelines.bin` up to
    // `LIBRARY_CAP_BYTES` (3.2 GiB), without cold-compiling unquarantined entries in one process.
    let all_warmed = every_pipeline
        || std::env::var_os("VICTORY_WARM_LIBRARY_ALL").is_some_and(|v| v == "1");
    let no_keys = HashSet::new();
    let compute = if library_on() { computes } else { &no_keys };
    let mut all: Vec<usize> = (0..keys.len())
        .filter(|&n| {
            let key = keys[n].as_str();
            !bad.contains(key)
                && ((all_warmed && done_in_warm.contains(key)) || drawn.contains(key) || compute.contains(key))
        })
        .collect();
    all.sort_by_key(|&n| {
        let key = keys[n].as_str();
        (!early.contains(key), !(drawn.contains(key) || compute.contains(key)), &keys[n])
    });
    let threads = library_workers(jobs, all.len());
    println!(
        "into the pipeline library: {} pipelines ({}), {threads} threads",
        all.len(),
        if all_warmed { "all warmed up to 3.2 GiB" } else { "loading and slow ones" }
    );
    let disk_bytes = |d: &Path| {
        std::fs::metadata(d.join("host-pipelines.bin"))
            .map_or(0, |m| m.len())
            .max(std::fs::metadata(d.join("host-pipelines.next")).map_or(0, |m| m.len()))
    };
    let began = Instant::now();
    let made = AtomicUsize::new(0);
    let capped = AtomicBool::new(disk_bytes(&dir) > LIBRARY_CAP_BYTES);
    // (The threads pull pipelines one at a time off `next`, in this order: early ones
    // first, and no thread is left with a chunk of slow ones at the end.)
    let next = AtomicUsize::new(0);
    // When the library was last written out, in milliseconds since `began`.
    let kept = AtomicU64::new(0);
    // One save at a time: the library is written through one fixed temporary file.
    let saving = AtomicBool::new(false);
    let progress = precompile::Progress::new("Library", all.len(), all.len() as u64, PIPELINE_WINDOW);
    progress.watch(|| {
        std::thread::scope(|s| {
            for _ in 0..threads {
                let (made, capped, kept, saving, progress, dir, began, all, next, keys) =
                    (&made, &capped, &kept, &saving, &progress, &dir, &began, &all, &next, &keys);
                s.spawn(move || {
                    // pipelines are pulled off one index, not dealt by thread number
                    // beforehand: a thread with slow ones does not keep the others
                    // waiting at the end; the book's index is read once a thread
                    if !precompile::stopped() && !capped.load(Ordering::Relaxed) {
                        known::make_pulled(dir, all, next, |n, came| {
                            // before a pipeline: on unless a stop was asked for or 3.2 GiB reached
                            let Some((_, why)) = came else {
                                return !precompile::stopped() && !capped.load(Ordering::Relaxed);
                            };
                            let done_now = if why.is_none() {
                                victory_hle::modules::d3d12x::note_stored_pipeline(&keys[n]);
                                made.fetch_add(1, Ordering::Relaxed) + 1
                            } else {
                                made.load(Ordering::Relaxed)
                            };
                            progress.add(1);
                            // what is stored so far written out once a minute (or every 1,000
                            // pipelines once 15,000 are stored so the 3.2 GiB cap is checked),
                            // by whichever thread gets there
                            let since = |at: u64| (began.elapsed().as_millis() as u64).saturating_sub(at);
                            let check_cap = done_now >= 15_000 && done_now.is_multiple_of(1000);
                            if (check_cap || since(kept.load(Ordering::Relaxed)) >= KEEP_EVERY.as_millis() as u64)
                                && !saving.swap(true, Ordering::AcqRel)
                            {
                                known::keep_library();
                                if disk_bytes(dir) > LIBRARY_CAP_BYTES {
                                    capped.store(true, Ordering::Release);
                                }
                                // the minute counts from the end of the save, which can take a while
                                kept.store(began.elapsed().as_millis() as u64, Ordering::Relaxed);
                                saving.store(false, Ordering::Release);
                            }
                            !capped.load(Ordering::Relaxed)
                        });
                    }
                });
            }
        });
    });
    known::keep_library();
    let made = made.into_inner();
    println!("{} of {} in the pipeline library in {:.0} s", made, all.len(), began.elapsed().as_secs_f64());
    Ok((made, all.len()))
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// How a process that made pipelines ended, when not well.
#[derive(Debug, PartialEq)]
enum Ended {
    /// By a stop (Ctrl+C, a closed console, or a stop this program asked
    /// for): the pipeline it was at is not to blame.
    Stopped,
    /// It crashed, or hung, at the pipeline it was at; why.
    Bad(String),
}

/// How a process ended, from its exit status (`None`: not told), whether the
/// watchdog ended it for hanging and whether a stop was asked for: `None`
/// when it ended well.
fn ended(code: Option<i32>, hung: bool, stopped: bool) -> Option<Ended> {
    if code == Some(0) {
        return None;
    }
    // A stop first: a process it ended is no sign of a bad pipeline.
    if stopped || code == Some(CONTROL_C_EXIT) {
        return Some(Ended::Stopped);
    }
    if hung {
        return Some(Ended::Bad(format!("hung for {} s", LONGEST.as_secs())));
    }
    // (as Windows' exit codes are written: an NTSTATUS in hex)
    Some(Ended::Bad(match code {
        Some(c) if c < 0 => format!("exit code: {:#x}", c as u32),
        Some(c) => format!("exit code: {c}"),
        None => "no exit status".to_owned(),
    }))
}

/// What a worker does after a process of its own ended with `rest` left,
/// `ended` badly or not, and `at` the pipeline it had begun and not made.
#[derive(Debug, PartialEq)]
enum After {
    /// Nothing left, or it ended well.
    Done,
    /// The pipeline at this place in `rest` ended it: noted as bad, and the
    /// rest goes on after it.
    Blame(usize),
    /// It ended before it began one: no pipeline is noted, and it is tried
    /// again after a pause.
    Again,
}

/// What follows a process that ended (`ended`) with `rest` left and `at` the
/// pipeline it had begun and not made.
fn after(rest: &[usize], ended: bool, at: Option<usize>) -> After {
    if !ended || rest.is_empty() {
        return After::Done;
    }
    match at {
        Some(n) => After::Blame(rest.iter().position(|&m| m == n).unwrap_or(0)),
        None => After::Again,
    }
}

/// Processes in a row that ended without a pipeline made, after one that made
/// `made` and ended between pipelines ([`After::Again`]): one that made
/// progress is no failed start, and the count begins again.
fn failed_in_a_row(before: u32, made: usize) -> u32 {
    if made > 0 { 0 } else { before + 1 }
}

/// The pause before the `tries`th start again: 2, 4, 8 ... seconds, at most 30.
fn pause(tries: u32) -> Duration {
    Duration::from_secs((1u64 << tries.clamp(1, 5)).min(30))
}

/// Sleeps `time` in slices of 500 ms, ending early when a stop is asked for.
fn sleep_unless_stopped(time: Duration) {
    let end = Instant::now() + time;
    while !precompile::stopped() {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        std::thread::sleep(left.min(Duration::from_millis(500)));
    }
}

/// Why a child's watchdog ended.
#[derive(Debug, PartialEq)]
enum Watched {
    /// The child's output ended (the channel was written to or closed).
    Over,
    /// A stop was asked for; the child was ended.
    Stopped,
    /// The child said nothing for `longest`; it was ended.
    Hung,
}

/// The watchdog of a child: every `tick` it looks at the stop flag and at when
/// the child last spoke (`heard`), and ends the child with `kill` for a stop (a
/// stop must not wait on a pipeline that takes minutes) or for silence longer
/// than `longest`. It waits on `done`, not asleep: the child's output ending
/// (the sender sent or dropped) ends it at once, with nothing killed.
fn watch(
    done: &Receiver<()>,
    tick: Duration,
    heard: &Mutex<Instant>,
    longest: Duration,
    stopped: impl Fn() -> bool,
    kill: impl Fn(),
) -> Watched {
    loop {
        match done.recv_timeout(tick) {
            Err(RecvTimeoutError::Timeout) => {}
            // a message or a closed channel: nothing more to watch
            Ok(()) | Err(RecvTimeoutError::Disconnected) => return Watched::Over,
        }
        // Ctrl+C reached the child too, but not every child is at a pipeline
        if stopped() {
            kill();
            return Watched::Stopped;
        }
        if lock(heard).elapsed() > longest {
            kill();
            return Watched::Hung;
        }
    }
}

/// The pipeline a child tells it has begun: `at <n>`. `None` for any other line.
fn parse_at(line: &str) -> Option<usize> {
    line.strip_prefix("at ")?.parse().ok()
}

/// What a child tells of one pipeline: `made <n> <ms> 1` after it compiled it
/// to a host pipeline, `made <n> <ms> 0 <why>` when there is none, or
/// `loaded <n> <ms>` (with `VICTORY_WARM_LIBRARY=1`) after the library had it.
/// The number, the milliseconds, why there is no host pipeline (`None`: there
/// is one) and whether it was loaded (nothing compiled); `None` for any other
/// line.
fn parse_line(line: &str) -> Option<(usize, f64, Option<String>, bool)> {
    let mut words = line.split(' ');
    match words.next()? {
        "made" => {
            let (n, ms, there) = (words.next()?, words.next()?, words.next()?);
            // (The rest of the line of one with no host pipeline: why.)
            let why = (there != "1").then(|| words.collect::<Vec<_>>().join(" "));
            Some((n.parse().ok()?, ms.parse().ok()?, why, false))
        }
        // from the library: there is one, and no compiler ran
        "loaded" => {
            let (n, ms) = (words.next()?, words.next()?);
            Some((n.parse().ok()?, ms.parse().ok()?, None, true))
        }
        _ => None,
    }
}

/// Has a process make `these`; how many it made, and how it ended if not well.
/// `each` is told each one made, its milliseconds, why it got no host pipeline
/// (`None`: it did) and whether it was only loaded from the library. The third
/// is the pipeline it had begun and not made (none: it ended between them, or
/// before it began any).
fn child(these: &[usize], mut each: impl FnMut(usize, f64, Option<String>, bool)) -> (usize, Option<Ended>, Option<usize>) {
    let list: Vec<String> = these.iter().map(usize::to_string).collect();
    let spawned = std::env::current_exe().and_then(|exe| {
        use std::os::windows::process::CommandExt;
        const IDLE_PRIORITY_CLASS: u32 = 0x40;
        Command::new(exe)
            .args(["warm", "--these", &list.join(",")])
            // The parent prunes the shader cache, once: twenty workers that each
            // walked and deleted in the same folder would fight it and each other.
            .env_remove("VICTORY_SHADER_CACHE_DAYS")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            // Normal priority unless idle was asked for (`precompile::idle_asked`).
            .creation_flags(if precompile::idle_asked() { IDLE_PRIORITY_CLASS } else { 0 })
            .spawn()
    });
    // A process that could not be started made none: it is a failed start,
    // tried again, not a chunk taken as made.
    let mut process = match spawned {
        Ok(process) => process,
        Err(_) if precompile::stopped() => return (0, Some(Ended::Stopped), None),
        Err(e) => return (0, Some(Ended::Bad(format!("not started: {e}"))), None),
    };
    let Some(out) = process.stdout.take() else {
        let _ = process.kill();
        let _ = process.wait();
        return (0, Some(Ended::Bad("no output from the process".to_owned())), None);
    };
    let process = Mutex::new(process);
    let heard = Mutex::new(Instant::now());
    let hung = AtomicBool::new(false);
    let mut made = 0;
    // The pipeline the process has begun ("at" line) and not yet made.
    let mut at = None;
    // The watchdog waits on this channel, so that the end of the child's output
    // wakes it at once (a sleep of its own held `child` up to its tick, and a
    // default warm ends hundreds of children).
    let (over, done) = std::sync::mpsc::channel::<()>();
    std::thread::scope(|s| {
        let (hung, heard, process) = (&hung, &heard, &process);
        let watcher = s.spawn(move || {
            let watched = watch(
                &done,
                WATCH_TICK,
                heard,
                LONGEST,
                precompile::stopped,
                || {
                    let _ = lock(process).kill();
                },
            );
            hung.store(watched == Watched::Hung, Ordering::Relaxed);
        });
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            *lock(heard) = Instant::now();
            if let Some(n) = parse_at(&line) {
                at = Some(n);
            } else if let Some((n, ms, why, loaded)) = parse_line(&line) {
                made += 1;
                at = None;
                each(n, ms, why, loaded);
            }
        }
        // (the sender goes: the watchdog is woken and ends)
        drop(over);
        let _ = watcher.join();
    });
    let status = lock(&process).wait();
    let code = status.ok().and_then(|s| s.code());
    match ended(code, hung.load(Ordering::Relaxed), precompile::stopped()) {
        None => (these.len(), None, None),
        end => (made, end, at),
    }
}

/// `VICTORY_WARM_LANES=1` (default: off): a warm's processes are not started a chunk at a time. Each
/// of the `jobs` processes lives through many lists, handed to it over its input as it comes free
/// ([`feed`]), and ends when the lists are out or its own memory has grown past [`child_bound`]; a
/// process that crashes or hangs still costs the one pipeline it was at. The lists are whole
/// shader groups, the costliest first ([`plan`]). A process starts in 1.2 to 2.2 s (its device,
/// the index of the book) and a default warm began 378 of them: with the driver's cache warm the
/// starts were the whole run (4,000 pipelines at 21 processes: 22 s in chunks of 40, 5 s in lanes).
/// With a cold cache the PC is saturated by the compiles either way and the gain is a few percent.
/// Read once.
fn lanes_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_WARM_LANES").is_some_and(|v| v == "1"))
}

/// What a millisecond of the driver's compiler is taken to be worth in bytes of containers, where a
/// run noted the time of a slow pipeline (measured on samples of the title's book, cold: the
/// compiler took 17 to 20 ms a KB of the code handed to it, about three times the containers' bytes).
const BYTES_A_MS: u64 = 17;
/// What one pipeline costs beside its shaders' compile, in the same bytes: a pipeline whose code the
/// driver has takes about a millisecond.
const PIPELINE_COST: u64 = 17;
/// A list holds no more pipelines than this once it holds more than one shader group.
const FED_AT_ONCE: usize = 256;

/// A list of pipelines a fed process is handed at once, and what each is taken to cost (the
/// shaders' compile is on the first of each shader group).
#[derive(Debug, PartialEq)]
struct Batch {
    pipelines: Vec<usize>,
    costs: Vec<u64>,
}

/// The pipelines that differ in their graphics state alone, or a pipeline of which the book does
/// not say what it is made of (it is its own group: none is taken to share code it may not share).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Group {
    Shaders(u64),
    Alone(usize),
}

/// The lists `all` is handed out in, in the order they are taken. `early` says whether a pipeline is
/// one a run loads with, `weighed` gives its shaders and their bytes, `noted_ms` the longest time a
/// run noted for it (0: none). Pure.
///
/// - Every number of `all` is in exactly one list, once.
/// - Every list of the early ones comes before any list of the others.
/// - The pipelines of one tier with the same shaders are in one list, next to each other: the driver
///   compiles their code once in that process and makes the others from it (measured: 0.9 ms for
///   another state of a code the process has, against 129 ms for the first).
/// - Inside a tier the shader groups come by falling cost (the containers' bytes, or the time a run
///   noted when that is the larger), so that the long compiles are begun first and the last lists
///   are the cheap ones.
/// - A list is closed when it holds a `1 / (8 * jobs)` share of its tier's cost or [`FED_AT_ONCE`]
///   pipelines; a shader group is never cut.
fn plan(
    all: &[usize],
    early: impl Fn(usize) -> bool,
    weighed: impl Fn(usize) -> known::Weighed,
    noted_ms: impl Fn(usize) -> u64,
    jobs: usize,
) -> Vec<Batch> {
    let group_of = |n: usize| {
        let weighed = weighed(n);
        if weighed == known::Weighed::default() {
            Group::Alone(n)
        } else {
            Group::Shaders(weighed.shaders)
        }
    };
    let mut batches = Vec::new();
    // the shader groups whose code an earlier tier compiles
    let mut compiled: HashSet<Group> = HashSet::new();
    for tier in [true, false] {
        // the groups of the tier, in the order their first pipeline comes in `all`
        let mut order: Vec<Group> = Vec::new();
        let mut groups: HashMap<Group, Vec<usize>> = HashMap::new();
        for &n in all.iter().filter(|&&n| early(n) == tier) {
            let group = groups.entry(group_of(n)).or_default();
            if group.is_empty() {
                order.push(group_of(n));
            }
            group.push(n);
        }
        // (group, the cost of its code, its pipelines)
        let mut costed: Vec<(Group, u64, Vec<usize>)> = order
            .into_iter()
            .map(|group| {
                let pipelines = groups.remove(&group).unwrap_or_default();
                let noted = pipelines.iter().map(|&n| noted_ms(n)).max().unwrap_or(0);
                let bytes = pipelines.first().map_or(0, |&n| weighed(n).bytes);
                let code = if compiled.contains(&group) {
                    0
                } else {
                    bytes.max(noted * BYTES_A_MS)
                };
                (group, code, pipelines)
            })
            .collect();
        let cost = |g: &(Group, u64, Vec<usize>)| g.1 + PIPELINE_COST * g.2.len() as u64;
        // (ties by the group, so that the plan is the same every time)
        costed.sort_by_key(|g| (std::cmp::Reverse(cost(g)), g.0));
        let total: u64 = costed.iter().map(cost).sum();
        let share = (total / (8 * jobs.max(1) as u64)).max(1);
        let mut open = Batch {
            pipelines: Vec::new(),
            costs: Vec::new(),
        };
        let mut held = 0;
        for group in costed {
            if !open.pipelines.is_empty()
                && (held >= share || open.pipelines.len() + group.2.len() > FED_AT_ONCE)
            {
                batches.push(std::mem::replace(
                    &mut open,
                    Batch {
                        pipelines: Vec::new(),
                        costs: Vec::new(),
                    },
                ));
                held = 0;
            }
            held += cost(&group);
            compiled.insert(group.0);
            for (i, &n) in group.2.iter().enumerate() {
                open.pipelines.push(n);
                open.costs
                    .push(PIPELINE_COST + if i == 0 { group.1 } else { 0 });
            }
        }
        if !open.pipelines.is_empty() {
            batches.push(open);
        }
    }
    batches
}

/// What one line of a fed process says.
#[derive(Debug, PartialEq)]
enum Said {
    /// `at <n>`: it has begun a pipeline.
    At(usize),
    /// `made` or `loaded`: the number, the milliseconds, why there is no host pipeline, whether it
    /// was loaded ([`parse_line`]).
    Made(usize, f64, Option<String>, bool),
    /// `done <MB>` or `done <MB> full`: the list is made; the process's private memory in MB (when it
    /// said it) and whether it has grown past its bound and takes no more.
    Done { mb: Option<u64>, full: bool },
    /// Anything else.
    Other,
}

/// How a line of a fed process is read.
fn parse_said(line: &str) -> Said {
    if let Some(n) = parse_at(line) {
        return Said::At(n);
    }
    if let Some((n, ms, why, loaded)) = parse_line(line) {
        return Said::Made(n, ms, why, loaded);
    }
    let mut words = line.split(' ');
    if words.next() == Some("done") {
        let mb = words.next().and_then(|mb| mb.parse().ok());
        return Said::Done {
            mb,
            full: words.next() == Some("full"),
        };
    }
    Said::Other
}

/// The list a fed process is handed after one it made: none when it said `full` (it ends after
/// that list, and `next` is not asked: a list taken for it would be lost), else the next one.
fn next_list(full: bool, next: impl FnOnce() -> Option<Vec<usize>>) -> Option<Vec<usize>> {
    if full { None } else { next() }
}

/// How a fed process ended, from its exit status, the watchdog, a stop and what of its lists is
/// left (`rest`). One that exited well (code 0) with part of a list unmade did not take the list
/// (its input did not reach it): that is bad, or the worker would start the same list again as if
/// all were well.
fn fed_end(code: Option<i32>, hung: bool, stopped: bool, rest: &[usize]) -> Option<Ended> {
    let ended = ended(code, hung, stopped);
    if ended.is_none() && !rest.is_empty() {
        return Some(Ended::Bad("ended before its list was made".to_owned()));
    }
    ended
}

/// What the parent knows of the list a fed process is at, from the lines it has said: which of the
/// list it made, where it is, and so what is left if it ends in it.
struct Listening {
    list: Vec<usize>,
    /// The numbers of `list` a line said made (counted by number: one the book does not hold gets
    /// no line, and is neither made nor left).
    seen: HashSet<usize>,
    /// The pipeline begun and not made.
    at: Option<usize>,
    /// How many pipelines it made in all.
    made: usize,
}

impl Listening {
    fn new(list: Vec<usize>) -> Self {
        Self {
            list,
            seen: HashSet::new(),
            at: None,
            made: 0,
        }
    }

    /// Takes what a line says. A `done` ends the list: nothing of it is left.
    fn hear(&mut self, said: &Said) {
        match said {
            Said::At(n) => self.at = Some(*n),
            Said::Made(n, ..) => {
                self.made += 1;
                self.seen.insert(*n);
                self.at = None;
            }
            Said::Done { .. } => {
                self.list.clear();
                self.seen.clear();
                self.at = None;
            }
            Said::Other => {}
        }
    }

    /// The next list the process was handed.
    fn give(&mut self, list: Vec<usize>) {
        self.list = list;
        self.seen.clear();
    }

    /// What of the list was not made, in its order.
    fn rest(&self) -> Vec<usize> {
        self.list
            .iter()
            .copied()
            .filter(|n| !self.seen.contains(n))
            .collect()
    }
}

/// What a fed process came to.
struct Fed {
    /// What it had not made of the list it ended in (empty: it ended between lists).
    rest: Vec<usize>,
    /// How it ended, if not well.
    ended: Option<Ended>,
    /// The pipeline it had begun and not made.
    at: Option<usize>,
    /// How many pipelines it made in all.
    made: usize,
    /// The most private memory it told of after a list, in MB.
    peak_mb: u64,
}

/// Starts a process that makes `list`, then every list `next` gives while it lives (`None`: no more;
/// its input is closed and it ends), and tells `each` as [`child`] does. The process says `done`
/// after each list (`done <MB> full` when its memory has grown past its bound: it is handed no more
/// and ends), which is when the next list is taken: lists are pulled by whichever process comes
/// free. Ended with part of a list unmade (a crash, a hang, a stop) it leaves that part in
/// [`Fed::rest`] and the pipeline it was at in [`Fed::at`], for the worker to blame and go on.
fn feed(
    list: Vec<usize>,
    mut next: impl FnMut() -> Option<Vec<usize>>,
    mut each: impl FnMut(usize, f64, Option<String>, bool),
) -> Fed {
    let spawned = std::env::current_exe().and_then(|exe| {
        use std::os::windows::process::CommandExt;
        const IDLE_PRIORITY_CLASS: u32 = 0x40;
        Command::new(exe)
            .args(["warm", "--these", "-"])
            // (as `child` has it: the parent prunes the shader cache, once)
            .env_remove("VICTORY_SHADER_CACHE_DAYS")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(IDLE_PRIORITY_CLASS)
            .spawn()
    });
    let failed = |rest: Vec<usize>, ended: Ended| Fed {
        rest,
        ended: Some(ended),
        at: None,
        made: 0,
        peak_mb: 0,
    };
    let mut process = match spawned {
        Ok(process) => process,
        Err(_) if precompile::stopped() => return failed(list, Ended::Stopped),
        Err(e) => return failed(list, Ended::Bad(format!("not started: {e}"))),
    };
    let (Some(out), Some(input)) = (process.stdout.take(), process.stdin.take()) else {
        let _ = process.kill();
        let _ = process.wait();
        return failed(list, Ended::Bad("no output from the process".to_owned()));
    };
    let mut input = Some(input);
    // Hands the process a list as one line of numbers.
    let send = |input: &mut Option<std::process::ChildStdin>, list: &[usize]| {
        let Some(to) = input.as_mut() else { return };
        let line: Vec<String> = list.iter().map(usize::to_string).collect();
        // (a process that no longer takes one ended: its output ends and says how)
        let _ = writeln!(to, "{}", line.join(",")).and_then(|()| to.flush());
    };
    let process = Mutex::new(process);
    let heard = Mutex::new(Instant::now());
    let hung = AtomicBool::new(false);
    let mut peak_mb = 0;
    let mut turn = Listening::new(list);
    // The watchdog waits on this channel, as `child`'s does: the end of the output wakes it at once.
    let (over, done) = std::sync::mpsc::channel::<()>();
    std::thread::scope(|s| {
        let (hung, heard, process) = (&hung, &heard, &process);
        let watcher = s.spawn(move || {
            let watched = watch(
                &done,
                WATCH_TICK,
                heard,
                LONGEST,
                precompile::stopped,
                || {
                    let _ = lock(process).kill();
                },
            );
            hung.store(watched == Watched::Hung, Ordering::Relaxed);
        });
        send(&mut input, &turn.list);
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            *lock(heard) = Instant::now();
            let said = parse_said(&line);
            turn.hear(&said);
            match said {
                Said::Made(n, ms, why, loaded) => each(n, ms, why, loaded),
                Said::Done { mb, full } => {
                    peak_mb = peak_mb.max(mb.unwrap_or(0));
                    // `full`: no more lists, it ends after this one
                    match next_list(full, &mut next) {
                        Some(more) => {
                            send(&mut input, &more);
                            turn.give(more);
                        }
                        // its input closed: it ends
                        None => input = None,
                    }
                }
                Said::At(_) | Said::Other => {}
            }
        }
        // (the sender goes: the watchdog is woken and ends)
        drop(over);
        let _ = watcher.join();
    });
    drop(input);
    let status = lock(&process).wait();
    let code = status.ok().and_then(|s| s.code());
    let rest = turn.rest();
    let ended = fed_end(code, hung.load(Ordering::Relaxed), precompile::stopped(), &rest);
    Fed {
        rest,
        ended,
        at: turn.at,
        made: turn.made,
        peak_mb,
    }
}

/// How far a fed process's own memory may grow past what it held after its first list before it is
/// handed no more and ends (the compiler's and the translations' memory goes with it), in bytes:
/// `VICTORY_WARM_CHILD_MB`, 3,072 MB unless it says otherwise. Measured only up to about 215
/// pipelines a process (2.65 GB at the peak, against 2.28 GB for one of 40, 1.6 GB of both being the
/// ray tracing structures' memory): the `done <MB>` lines are the figures to watch on a long run.
fn child_bound() -> u64 {
    std::env::var("VICTORY_WARM_CHILD_MB")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(3072)
        << 20
}

/// What a fed process does ([`feed`]): the lists of its input, one a line, each made and answered
/// with `done <MB>` (`done <MB> full` when its memory has grown past [`child_bound`] since its
/// first list: it ends then). Ends with its input.
fn make_lists(dir: &Path, library: bool) -> ! {
    let bound = child_bound();
    let mut handed = 0usize;
    // what it held after the first list: the device and what the host began with it
    let mut base = None;
    let mut out = std::io::stdout();
    let mut before = known::library_counts();
    known::make_fed(
        dir,
        || {
            if handed > 0 {
                let private = known::private_commit();
                let full = private.saturating_sub(*base.get_or_insert(private)) > bound;
                let told = if full {
                    writeln!(std::io::stdout(), "done {} full", private >> 20)
                } else {
                    writeln!(std::io::stdout(), "done {}", private >> 20)
                };
                if told.and_then(|()| std::io::stdout().flush()).is_err() {
                    // Whoever asked is gone.
                    std::process::exit(1);
                }
                if full {
                    return None;
                }
            }
            let mut line = String::new();
            match std::io::stdin().read_line(&mut line) {
                Ok(0) | Err(_) => None,
                Ok(_) => {
                    handed += 1;
                    Some(
                        line.trim()
                            .split(',')
                            .filter_map(|n| n.parse().ok())
                            .collect(),
                    )
                }
            }
        },
        |n, came| {
            if tell(&mut out, n, came, library, &mut before).is_err() {
                // Whoever asked is gone.
                std::process::exit(1);
            }
            true
        },
    );
    let _ = out.flush();
    std::process::exit(0)
}

/// Says to `out` what a process tells of a pipeline: `at <n>` before it (`came` is `None`; the
/// library's counts are taken then, into `before`), and after it `made` or, with the library open
/// (`library`) and the pipeline loaded from it with nothing compiled, `loaded` ([`parse_line`]).
fn tell(
    out: &mut impl Write,
    n: usize,
    came: Option<(f64, Option<String>)>,
    library: bool,
    before: &mut (u64, u64),
) -> std::io::Result<()> {
    let told = match came {
        None => {
            *before = known::library_counts();
            writeln!(out, "at {n}")
        }
        Some((ms, why)) => {
            let after = known::library_counts();
            // loaded from the library and nothing compiled for it
            if library && why.is_none() && after.0 > before.0 && after.1 == before.1 {
                writeln!(out, "loaded {n} {ms:.2}")
            } else {
                match why {
                    None => writeln!(out, "made {n} {ms:.2} 1"),
                    // (one line: the parent reads the reason to its end)
                    Some(why) => {
                        writeln!(out, "made {n} {ms:.2} 0 {}", why.replace(['\r', '\n'], " "))
                    }
                }
            }
        }
    };
    told.and_then(|()| out.flush())
}

/// What such a process does. `these` is a list of numbers, or `-` for a process that is fed lists
/// over its input ([`feed`], `VICTORY_WARM_LANES=1`).
fn make(dir: &Path, these: &str) -> Result<()> {
    // `-`: the lists come over the input, one a line
    let fed = these == "-";
    let these: Vec<usize> = if fed {
        Vec::new()
    } else {
        these
            .split(',')
            .map(|n| n.parse().context("--these"))
            .collect::<Result<_>>()?
    };
    // `VICTORY_WARM_NO_RT_MEMORY=1` (default: off): this process makes no ray tracing structures'
    // memory with its device (about 1.6 GB of commit a process, which it never uses: it builds no
    // structure). Set before the device exists; what the translator notes of the card is as ever.
    if std::env::var_os("VICTORY_WARM_NO_RT_MEMORY").is_some_and(|v| v == "1") {
        known::without_rt_memory();
    }
    let cfg = victory_core::Config::load()?;
    // `VICTORY_WARM_LIBRARY=1`: the library is opened to load from, and a pipeline
    // it had is told as `loaded` (the parent counts it done and no compile ran)
    let library = library_on();
    if library {
        known::use_library_read_only(cfg.cache_subdir("shaders")?);
    } else {
        victory_hle::known_pipelines::use_translations(cfg.cache_subdir("shaders")?);
    }
    if fed {
        make_lists(dir, library);
    }
    let mut out = std::io::stdout();
    let mut before = known::library_counts();
    known::make(dir, &these, |n, came| {
        if tell(&mut out, n, came, library, &mut before).is_err() {
            // Whoever asked is gone.
            std::process::exit(1);
        }
        // (a stop reaches this process as Ctrl+C, or its parent ends it)
        true
    });
    // Without what a run's end does (nothing to save, the host's threads).
    let _ = out.flush();
    std::process::exit(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only a process that crashed or hung names its pipeline as bad: one
    /// ended by Ctrl+C, a closed console or a stop does not.
    #[test]
    fn a_stop_is_no_crash() {
        assert_eq!(ended(Some(0), false, false), None);
        // well, even with a stop asked for meanwhile
        assert_eq!(ended(Some(0), false, true), None);
        // what Windows gives a process Ctrl+C ended
        assert_eq!(ended(Some(0xC000_013A_u32 as i32), false, false), Some(Ended::Stopped));
        // ended by this program for a stop (a kill gives 1)
        assert_eq!(ended(Some(1), false, true), Some(Ended::Stopped));
        assert_eq!(ended(Some(1), true, true), Some(Ended::Stopped));
        // the watchdog's kill for a hang
        assert_eq!(ended(Some(1), true, false), Some(Ended::Bad(format!("hung for {} s", LONGEST.as_secs()))));
        // a crash, a kill by someone else, a plain failure
        assert_eq!(ended(Some(0xC000_0005_u32 as i32), false, false), Some(Ended::Bad("exit code: 0xc0000005".to_owned())));
        assert_eq!(ended(Some(1), false, false), Some(Ended::Bad("exit code: 1".to_owned())));
        assert_eq!(ended(None, false, false), Some(Ended::Bad("no exit status".to_owned())));
    }

    /// The pipelines earlier runs drew with: both lists, as the runs write them.
    #[test]
    fn drawn_with_reads_both_lists() {
        let dir = std::env::temp_dir().join(format!("victory-drawn-with-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a folder");
        std::fs::write(dir.join("early-pipelines.txt"), "aa\nbb\n\n").expect("the early list");
        std::fs::write(dir.join("slow-pipelines.txt"), "\ncc 1200\nbb 3000\n\ndd 1000").expect("the slow list");
        let drawn = drawn_with(&dir);
        let mut keys: Vec<&str> = drawn.iter().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["aa", "bb", "cc", "dd"]);
        // no lists: none
        let _ = std::fs::remove_dir_all(&dir);
        assert!(drawn_with(&dir).is_empty());
    }

    /// A pipeline that ended a process stays out under the fingerprint it did
    /// so under, and is tried again under another; lines without one stay out
    /// whatever the fingerprint, and those with the fingerprint first are read.
    #[test]
    fn the_quarantine_follows_the_fingerprint_and_keeps_older_lines() {
        let [current, stale, legacy, first] = ['1', '2', '3', '4'].map(|c| c.to_string().repeat(32));
        let fp = "1234567890abcdef";
        let other = "ffffffffffffffff";
        let listed = format!(
            "# not a key\n\n{current} fp={fp} timed out\n{stale} fp={other} ended the process\n{legacy} timed out\n{fp} {first}\n"
        );
        assert_eq!(bad_keys(&listed, fp), HashSet::from([current.as_str(), legacy.as_str(), first.as_str()]));
        assert_eq!(bad_keys(&listed, other), HashSet::from([stale.as_str(), legacy.as_str()]));
        // A fingerprint is compared without case; a word that is not one is a reason.
        assert!(bad_keys(&format!("{current} fp=1234567890ABCDEF x"), fp).contains(current.as_str()));
        assert!(bad_keys(&format!("{current} fp=nothex x"), other).contains(current.as_str()));
    }

    #[test]
    fn library_workers_each_have_a_pipeline() {
        assert_eq!(library_workers(Some(64), 0), 0);
        assert_eq!(library_workers(Some(64), 3), 3);
        assert_eq!(library_workers(Some(2), 9), 2);
        assert_eq!(library_workers(Some(0), 1), 1);
    }

    #[test]
    fn used_list_ignores_empty_lines() {
        assert!(!super::used_list_has_pipelines(""));
        assert!(!super::used_list_has_pipelines("  \n\t\n"));
        assert!(super::used_list_has_pipelines("0123456789abcdef\n"));
        assert!(super::used_list_has_pipelines("\n  \n0123456789abcdef"));
    }

    use std::path::Path;

    #[test]
    fn library_folder_follows_a_shared_folder_when_named() {
        let here = Path::new("pipelines");
        assert_eq!(library_folder(here, None), here);
        assert_eq!(library_folder(here, Some("".into())), here);
        assert_eq!(library_folder(here, Some("shared".into())), Path::new("shared"));
    }

    #[test]
    fn shared_mark_ignores_the_program() {
        let a = mark_fingerprint("base", r"e:\a\target\diag\victory.exe", "card", true);
        let b = mark_fingerprint("base", r"e:\b\target\diag\victory.exe", "card", true);
        assert_eq!(a, b);
    }

    #[test]
    fn shared_mark_follows_translator_driver_and_card() {
        let a = mark_fingerprint("base", "p", "card", true);
        assert_ne!(a, mark_fingerprint("base2", "p", "card", true), "translator, driver, samplers");
        assert_ne!(a, mark_fingerprint("base", "p", "card2", true), "card");
    }

    #[test]
    fn default_mark_keeps_the_program_and_its_old_value() {
        let a = mark_fingerprint("base", r"e:\a\victory.exe", "card", false);
        assert_ne!(a, mark_fingerprint("base", r"e:\b\victory.exe", "card", false));
        // The value as it was made before VICTORY_WARM_SHARED existed.
        let mut h = blake3::Hasher::new();
        h.update(b"base");
        h.update(r"e:\a\victory.exe".as_bytes());
        h.update(b"card");
        assert_eq!(a, h.finalize().to_hex()[..16].to_owned());
    }

    #[test]
    fn shared_and_default_marks_differ() {
        assert_ne!(mark_fingerprint("base", "p", "card", true), mark_fingerprint("base", "p", "card", false));
    }

    /// The plan covers every pipeline once, no chunk is past the rule (at most
    /// `AT_ONCE`, at most a half share of what is left, at least one), and the
    /// chunks at the end are the small ones.
    #[test]
    fn the_chunk_plan_follows_its_rule() {
        for (count, jobs) in [(0, 4), (1, 4), (7, 0), (39, 1), (4461, 21), (4461, 32), (100_000, 21), (50, 100)] {
            let sizes = chunk_sizes(count, jobs);
            assert_eq!(sizes.iter().sum::<usize>(), count, "{count} on {jobs}");
            let mut left = count;
            for &size in &sizes {
                assert!(size >= 1 && size <= AT_ONCE.min(left.div_ceil(2 * jobs.max(1))), "{size} of {left} on {jobs}");
                left -= size;
            }
            // never a big chunk after a small one
            assert!(sizes.windows(2).all(|w| w[0] >= w[1]), "{sizes:?}");
        }
        // a full tail: the chunks go down to one pipeline
        let sizes = chunk_sizes(4461, 21);
        assert_eq!(sizes[0], AT_ONCE);
        assert_eq!(sizes.last(), Some(&1));
    }

    /// Every index lands in exactly one chunk, the first tier before the
    /// second, no chunk is over its size, and the slow ones of a tier differ by
    /// at most one from chunk to chunk.
    #[test]
    fn the_slow_ones_are_dealt_across_the_chunks() {
        let sizes = chunk_sizes(1000, 8);
        // tier one: 0..300 with 30 slow ones in a run; tier two: 300..1000 with 14
        let tiers = vec![
            ((0..30).collect::<Vec<_>>(), (30..300).collect::<Vec<_>>()),
            ((300..314).collect::<Vec<_>>(), (314..1000).collect::<Vec<_>>()),
        ];
        let chunks = deal(&sizes, &tiers);
        let mut seen: Vec<usize> = chunks.iter().flatten().copied().collect();
        seen.sort_unstable();
        assert_eq!(seen, (0..1000).collect::<Vec<_>>());
        for (chunk, size) in chunks.iter().zip(&sizes) {
            assert!(chunk.len() <= *size);
        }
        // in the order the chunks are taken, no first-tier index follows a second-tier one
        let flat: Vec<usize> = chunks.iter().flatten().copied().collect();
        let first_late = flat.iter().position(|&n| n >= 300).unwrap();
        assert!(flat[first_late..].iter().all(|&n| n >= 300), "a first-tier index after a second-tier one");
        // the slow ones of tier one (0..30) are spread over the chunks that hold the tier
        let per: Vec<usize> = chunks.iter().map(|c| c.iter().filter(|&&n| n < 30).count()).collect();
        let tier_chunks = chunks.iter().filter(|c| c.iter().any(|&n| n < 300)).count();
        let spread = &per[..tier_chunks];
        assert!(spread.iter().max().unwrap() - spread.iter().min().unwrap() <= 1, "{spread:?}");
        assert_eq!(per.iter().sum::<usize>(), 30);
    }

    /// Nothing is lost when the sizes hold no room, or no tier is given.
    #[test]
    fn dealing_loses_nothing_without_room() {
        assert!(deal(&[], &[]).is_empty());
        let chunks = deal(&[], &[(vec![1, 2], vec![3])]);
        let mut seen: Vec<usize> = chunks.concat();
        seen.sort_unstable();
        assert_eq!(seen, [1, 2, 3]);
        assert_eq!(deal(&[2, 2], &[(vec![], vec![5, 6, 7])]), [vec![5, 6], vec![7]]);
        // an overflow chunk of one tier is no room for the next
        let chunks = deal(&[], &[(vec![1], vec![]), (vec![2], vec![])]);
        let mut seen: Vec<usize> = chunks.concat();
        seen.sort_unstable();
        assert_eq!(seen, [1, 2]);
    }

    /// The watchdog returns at once when the child's output ends, however long
    /// its tick, and does not end the child it watches.
    #[test]
    fn the_watchdog_wakes_when_the_output_ends() {
        let (over, done) = std::sync::mpsc::channel::<()>();
        let heard = Mutex::new(Instant::now());
        let killed = AtomicBool::new(false);
        let (watched, woke) = std::thread::scope(|s| {
            let (heard, killed) = (&heard, &killed);
            let watcher = s.spawn(move || {
                let watched = watch(&done, Duration::from_secs(30), heard, LONGEST, || false, || killed.store(true, Ordering::Relaxed));
                (watched, Instant::now())
            });
            // let it settle into its wait, then close the channel
            std::thread::sleep(Duration::from_millis(50));
            let closed = Instant::now();
            drop(over);
            let (watched, ended) = watcher.join().unwrap();
            (watched, ended.duration_since(closed))
        });
        assert_eq!(watched, Watched::Over);
        assert!(woke < Duration::from_millis(250), "woke after {woke:?}");
        assert!(!killed.load(Ordering::Relaxed));
    }

    /// A stop and a silence past the limit end the child, a stop first.
    #[test]
    fn the_watchdog_ends_a_child_for_a_stop_or_for_silence() {
        let (over, done) = std::sync::mpsc::channel::<()>();
        let tick = Duration::from_millis(5);
        let kills = AtomicUsize::new(0);
        let kill = || {
            kills.fetch_add(1, Ordering::Relaxed);
        };
        // silent for longer than the limit
        let old = Mutex::new(Instant::now() - Duration::from_secs(10));
        assert_eq!(watch(&done, tick, &old, Duration::from_secs(5), || false, kill), Watched::Hung);
        // a stop wins over silence
        assert_eq!(watch(&done, tick, &old, Duration::from_secs(5), || true, kill), Watched::Stopped);
        assert_eq!(kills.load(Ordering::Relaxed), 2);
        // a child that spoke just now is left alone until its output ends
        let fresh = Mutex::new(Instant::now());
        drop(over);
        assert_eq!(watch(&done, tick, &fresh, Duration::from_secs(5), || false, kill), Watched::Over);
        assert_eq!(kills.load(Ordering::Relaxed), 2);
    }

    /// A process that ended at a pipeline it had begun blames that one, where
    /// it lies in what is left (pipelines with no entry are passed over
    /// without a line, so it need not be the first).
    #[test]
    fn the_pipeline_a_process_ended_in_is_blamed() {
        assert_eq!(after(&[7, 8, 9], true, Some(7)), After::Blame(0));
        assert_eq!(after(&[7, 8, 9], true, Some(9)), After::Blame(2));
        assert_eq!(after(&[7, 8, 9], false, None), After::Done);
        assert_eq!(after(&[], true, Some(7)), After::Done);
        // a child's "at" line, and nothing else, says where it was
        assert_eq!(parse_at("at 12"), Some(12));
        for bad in ["", "at", "at x", "at 1 2", "made 1 2.0 1", "attic 3"] {
            assert_eq!(parse_at(bad), None, "{bad:?}");
        }
    }

    /// One that ended before it began a pipeline (0xc0000142 with the PC out
    /// of resources) blames none and is tried again after a pause.
    #[test]
    fn a_process_that_never_began_blames_no_pipeline() {
        assert_eq!(after(&[7, 8, 9], true, None), After::Again);
        assert_eq!(pause(1), Duration::from_secs(2));
        assert_eq!(pause(2), Duration::from_secs(4));
        assert_eq!(pause(4), Duration::from_secs(16));
        assert_eq!(pause(9), Duration::from_secs(30));
    }

    /// Only processes that made no pipeline count toward stopping a worker:
    /// five that each made one and ended between two never stop it, and one
    /// with progress after four empty ones starts the count again.
    #[test]
    fn a_process_that_made_pipelines_is_no_failed_start() {
        let run = |made: &[usize]| made.iter().fold(0, |n, &m| failed_in_a_row(n, m));
        assert_eq!(run(&[1, 1, 1, 1, 1]), 0);
        assert_eq!(run(&[0, 0, 0, 0, 1]), 0);
        assert_eq!(run(&[0, 0, 0, 0, 0]), STARTS);
        assert_eq!(run(&[0, 0, 1, 0, 0]), 2);
    }

    /// The lines a child writes: `made` as it was, `loaded` from the library, and
    /// nothing else (the `at` line, noise, torn lines).
    #[test]
    fn made_and_loaded_lines_parse() {
        assert_eq!(parse_line("made 12 3.50 1"), Some((12, 3.5, None, false)));
        assert_eq!(parse_line("made 12 1500.25 0"), Some((12, 1500.25, Some(String::new()), false)));
        // the reason is the rest of the line
        assert_eq!(
            parse_line("made 12 4.00 0 compute 0123 does not translate: no form"),
            Some((12, 4.0, Some("compute 0123 does not translate: no form".to_owned()), false))
        );
        assert_eq!(parse_line("loaded 7 0.84"), Some((7, 0.84, None, true)));
        for bad in ["", "at 4", "made", "made 1", "made 1 2.0", "made x 2.0 1", "made 1 y 1", "loaded", "loaded 3", "loaded z 1.0", "loaded3 1 1"] {
            assert_eq!(parse_line(bad), None, "{bad:?}");
        }
    }

    /// The memory cap: one process for each `COMMIT_PER_CHILD` of free commit,
    /// never fewer than one, and the asked number when Windows does not say.
    #[test]
    fn the_commit_cap_is_a_pure_count() {
        assert_eq!(commit_cap(21, None, COMMIT_PER_CHILD), 21);
        assert_eq!(commit_cap(0, None, COMMIT_PER_CHILD), 1);
        assert_eq!(commit_cap(21, Some(0), COMMIT_PER_CHILD), 1);
        assert_eq!(commit_cap(21, Some(COMMIT_PER_CHILD - 1), COMMIT_PER_CHILD), 1);
        assert_eq!(commit_cap(21, Some(COMMIT_PER_CHILD * 8 + 5), COMMIT_PER_CHILD), 8);
        assert_eq!(commit_cap(4, Some(COMMIT_PER_CHILD * 100), COMMIT_PER_CHILD), 4);
        assert_eq!(commit_cap(21, Some(u64::MAX), COMMIT_PER_CHILD), 21);
        // a bigger figure per process (lanes) leaves room for fewer
        assert_eq!(commit_cap(21, Some(COMMIT_PER_CHILD * 8), COMMIT_PER_CHILD * 2), 4);
        // (a figure of 0 does not divide by 0)
        assert_eq!(commit_cap(3, Some(10), 0), 3);
    }

    /// The times of the slow list and of a warm's own notes: the longest of a key over both files,
    /// key first, anything after it, lines without a time and empty lines passed over.
    #[test]
    fn the_slow_times_are_the_longest_of_each_key_in_both_files() {
        let dir = std::env::temp_dir().join(format!("victory-slow-times-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a folder");
        std::fs::write(
            dir.join("slow-pipelines.txt"),
            "\naa 1200\n\nbb 3000\naa 4100.5\ncc\n x\n",
        )
        .expect("the slow list");
        std::fs::write(dir.join(WARM_TIMES), "\nbb 9000\n\ndd 1000\ncc 1500\n")
            .expect("the warm's notes");
        let times = slow_times(&dir);
        assert_eq!(times.len(), 4);
        assert_eq!(times["aa"], 4100);
        // the warm's note is the longer
        assert_eq!(times["bb"], 9000);
        // only in the warm's notes, and "cc" without a time in the other
        assert_eq!(times["dd"], 1000);
        assert_eq!(times["cc"], 1500);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(slow_times(&dir).is_empty());
    }

    /// What a warm notes as slow is not what a run drew with: a key only in the warm's notes is not
    /// in the default set, one the slow list has still is, and the warm's writer opens its own file
    /// and appends, never touching the slow list.
    #[test]
    fn a_warms_slow_notes_do_not_make_a_pipeline_drawn() {
        let dir = std::env::temp_dir().join(format!("victory-warm-times-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a folder");
        std::fs::write(dir.join("early-pipelines.txt"), "aa\n").expect("the early list");
        let slow = "\ncc 1200\n";
        std::fs::write(dir.join("slow-pipelines.txt"), slow).expect("the slow list");
        // what `run` does with a slow pipeline: one line to its writer
        let out = Mutex::new(times_out(&dir).expect("the warm's file"));
        writeln!(lock(&out), "\nee 5000").expect("a line");
        writeln!(lock(&out), "\ncc 7000").expect("a line");
        drop(out);
        let drawn = drawn_with(&dir);
        let mut keys: Vec<&str> = drawn.iter().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["aa", "cc"]);
        // the slow list is as it was; the warm's lines are in its own file
        assert_eq!(
            std::fs::read_to_string(dir.join("slow-pipelines.txt")).unwrap(),
            slow
        );
        assert_eq!(
            std::fs::read_to_string(dir.join(WARM_TIMES)).unwrap(),
            "\nee 5000\n\ncc 7000\n"
        );
        // and the dealing still hears of them (`slow_times` takes both)
        assert_eq!(slow_times(&dir)["ee"], 5000);
        assert_eq!(slow_times(&dir)["cc"], 7000);
        // opened again it appends
        writeln!(times_out(&dir).expect("the warm's file"), "\nff 1000").expect("a line");
        assert!(
            std::fs::read_to_string(dir.join(WARM_TIMES))
                .unwrap()
                .ends_with("\nff 1000\n")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The warm's notes are written back with one line for each key, its longest time; a file with
    /// nothing in it is left alone, and the slow list is never read into it.
    #[test]
    fn the_warms_notes_are_compacted_to_the_longest_time_of_each_key() {
        let dir = std::env::temp_dir().join(format!("victory-warm-compact-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a folder");
        compact_times(&dir).expect("no file is no error");
        assert!(!dir.join(WARM_TIMES).exists());
        std::fs::write(dir.join("slow-pipelines.txt"), "
zz 9000
").expect("the slow list");
        std::fs::write(dir.join(WARM_TIMES), "
bb 1000

aa 3000

bb 2500

aa 1200
")
            .expect("the notes");
        compact_times(&dir).expect("compacted");
        assert_eq!(
            std::fs::read_to_string(dir.join(WARM_TIMES)).unwrap(),
            "
aa 3000

bb 2500
"
        );
        assert!(!dir.join(format!("{WARM_TIMES}.tmp")).exists());
        // the dealing still hears the slow list as well
        assert_eq!(slow_times(&dir)["zz"], 9000);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A constructed book for [`plan`]: pipeline `n` has shaders `n / 3` (three states of each), whose
    /// containers hold `100 * (n / 3 + 1)` bytes; every fifth pipeline is an early one.
    fn planned(
        count: usize,
        jobs: usize,
        noted: impl Fn(usize) -> u64,
    ) -> (Vec<usize>, Vec<Batch>) {
        // (not in order: the plan must not lean on the order it is given)
        let all: Vec<usize> = (0..count).map(|i| (i * 7) % count).collect();
        let batches = plan(
            &all,
            |n| n % 5 == 0,
            |n| known::Weighed {
                shaders: (n / 3) as u64 + 1,
                bytes: 100 * (n as u64 / 3 + 1),
            },
            noted,
            jobs,
        );
        (all, batches)
    }

    /// Every pipeline is in exactly one list, the early ones' lists come first, and the pipelines of a
    /// tier with the same shaders lie next to each other in one list.
    #[test]
    fn the_plan_hands_out_every_pipeline_once_with_its_shader_group_whole() {
        for (count, jobs) in [(0, 4), (1, 4), (7, 1), (300, 4), (1000, 21), (1001, 0)] {
            let (all, batches) = planned(count, jobs, |_| 0);
            let mut seen: Vec<usize> = batches
                .iter()
                .flat_map(|b| b.pipelines.iter().copied())
                .collect();
            let flat = seen.clone();
            seen.sort_unstable();
            let mut want = all.clone();
            want.sort_unstable();
            assert_eq!(seen, want, "{count} on {jobs}");
            for batch in &batches {
                assert!(!batch.pipelines.is_empty());
                assert_eq!(batch.pipelines.len(), batch.costs.len());
                // one tier a list
                assert!(
                    batch
                        .pipelines
                        .iter()
                        .all(|n| (n % 5 == 0) == (batch.pipelines[0] % 5 == 0))
                );
            }
            // no early pipeline after one that is not
            let first_late = flat.iter().position(|n| n % 5 != 0).unwrap_or(flat.len());
            assert!(
                flat[first_late..].iter().all(|n| n % 5 != 0),
                "an early pipeline after a late one"
            );
            // a shader group of a tier: one run of neighbours in one list
            for batch in &batches {
                let groups: Vec<usize> = batch.pipelines.iter().map(|n| n / 3).collect();
                let mut runs = groups.clone();
                runs.dedup();
                let mut distinct = runs.clone();
                distinct.sort_unstable();
                distinct.dedup();
                assert_eq!(
                    runs.len(),
                    distinct.len(),
                    "a shader group is cut inside a list: {groups:?}"
                );
            }
            let mut homes = HashMap::new();
            for (at, batch) in batches.iter().enumerate() {
                for &n in &batch.pipelines {
                    let home = homes.entry((n % 5 == 0, n / 3)).or_insert(at);
                    assert_eq!(*home, at, "the shader group of {n} is in two lists");
                }
            }
        }
    }

    /// Inside a tier the costliest shader groups come first, a time a run noted counts for more than
    /// the bytes when it is the larger, and shaders an early list compiles cost nothing again later.
    #[test]
    fn the_plan_begins_the_long_compiles_first() {
        let (_, batches) = planned(600, 4, |_| 0);
        // the cost of each list's first pipeline (its group's code) never rises inside a tier
        for tier in [true, false] {
            let firsts: Vec<u64> = batches
                .iter()
                .filter(|b| (b.pipelines[0] % 5 == 0) == tier)
                .flat_map(|b| b.costs.iter().copied().filter(|&c| c > PIPELINE_COST))
                .collect();
            assert!(firsts.windows(2).all(|w| w[0] >= w[1]), "{firsts:?}");
        }
        // the largest containers (the group of 597..600) lead the late tier
        let late = batches
            .iter()
            .find(|b| b.pipelines[0] % 5 != 0)
            .expect("a late list");
        assert_eq!(late.pipelines[0] / 3, 199);
        // a noted time moves a small group to the front: group 2 (pipelines 6, 7, 8, none of them early) took a minute
        let (_, batches) = planned(600, 4, |n| if n == 7 { 60_000 } else { 0 });
        let late = batches
            .iter()
            .find(|b| b.pipelines[0] % 5 != 0)
            .expect("a late list");
        assert_eq!(late.pipelines[0] / 3, 2);
        assert_eq!(late.costs[0], PIPELINE_COST + 60_000 * BYTES_A_MS);
        // the early tier compiled group 0 (pipeline 0 is early): its late pipelines (1, 2) cost a pipeline each
        let (_, batches) = planned(600, 4, |_| 0);
        for batch in batches.iter().filter(|b| b.pipelines[0] % 5 != 0) {
            for (&n, &cost) in batch.pipelines.iter().zip(&batch.costs) {
                if n / 3 == 0 {
                    assert_eq!(cost, PIPELINE_COST);
                }
            }
        }
    }

    /// A list closes at its share of the tier's cost or at `FED_AT_ONCE` pipelines, and a shader
    /// group larger than that is still one list.
    #[test]
    fn a_list_is_closed_by_cost_or_by_count_and_never_cuts_a_group() {
        // one group of 1,000 states, then 2,000 groups of one
        let all: Vec<usize> = (0..3000).collect();
        let batches = plan(
            &all,
            |_| false,
            |n| known::Weighed {
                shaders: if n < 1000 { 1 } else { n as u64 + 1 },
                bytes: 1000,
            },
            |_| 0,
            4,
        );
        let big = batches
            .iter()
            .find(|b| b.pipelines.contains(&0))
            .expect("the big group's list");
        assert_eq!(big.pipelines.len(), 1000);
        for batch in batches.iter().filter(|b| !b.pipelines.contains(&0)) {
            assert!(batch.pipelines.len() <= FED_AT_ONCE);
        }
        // the cost of every list but a tier's last reaches the share, or the next group would pass the count
        let total: u64 = batches.iter().map(|b| b.costs.iter().sum::<u64>()).sum();
        let share = total / 32;
        for batch in &batches[..batches.len() - 1] {
            let cost: u64 = batch.costs.iter().sum();
            assert!(
                cost >= share || batch.pipelines.len() + 1 > FED_AT_ONCE,
                "{cost} of {share}"
            );
        }
    }

    /// A pipeline the book does not weigh (an entry cut short: no shaders, no bytes) shares its code
    /// with none: each is a group of its own and none is lost, whatever else is unweighed.
    #[test]
    fn pipelines_the_book_cannot_weigh_are_not_one_group() {
        let all: Vec<usize> = (0..10).collect();
        let batches = plan(
            &all,
            |_| false,
            |n| {
                if n < 6 {
                    known::Weighed::default()
                } else {
                    known::Weighed {
                        shaders: 9,
                        bytes: 50,
                    }
                }
            },
            |_| 0,
            2,
        );
        let mut seen: Vec<usize> = batches
            .iter()
            .flat_map(|b| b.pipelines.iter().copied())
            .collect();
        seen.sort_unstable();
        assert_eq!(seen, all);
        // the four that share shaders are one run of neighbours; the six unweighed ones each cost a pipeline
        for batch in &batches {
            let firsts = batch.costs.iter().filter(|&&c| c > PIPELINE_COST).count();
            assert!(firsts <= batch.pipelines.len());
        }
        let unweighed: u64 = batches
            .iter()
            .flat_map(|b| b.pipelines.iter().zip(&b.costs))
            .filter(|(n, _)| **n < 6)
            .map(|(_, c)| *c)
            .sum();
        assert_eq!(unweighed, 6 * PIPELINE_COST);
        // weighed alone for lack of the book: no list holds more than the count allows
        let none = plan(&all, |_| false, |_| known::Weighed::default(), |_| 0, 2);
        assert_eq!(none.iter().map(|b| b.pipelines.len()).sum::<usize>(), 10);
    }

    /// The lines of a fed process are read as `child`'s are, and `done` with its memory and `full`.
    #[test]
    fn the_lines_of_a_fed_process_are_read() {
        assert_eq!(parse_said("at 12"), Said::At(12));
        assert_eq!(
            parse_said("made 12 3.50 1"),
            Said::Made(12, 3.5, None, false)
        );
        assert_eq!(parse_said("loaded 7 0.84"), Said::Made(7, 0.84, None, true));
        assert_eq!(
            parse_said("done 2650"),
            Said::Done {
                mb: Some(2650),
                full: false
            }
        );
        assert_eq!(
            parse_said("done 5800 full"),
            Said::Done {
                mb: Some(5800),
                full: true
            }
        );
        assert_eq!(
            parse_said("done"),
            Said::Done {
                mb: None,
                full: false
            }
        );
        for other in ["", "donut 3", "doing 3", "full", "at x", "made 1"] {
            assert_eq!(parse_said(other), Said::Other, "{other:?}");
        }
    }

    /// The lines a fed process said, in order, as `feed` hears them.
    fn heard(list: &[usize], lines: &[&str]) -> Listening {
        let mut turn = Listening::new(list.to_vec());
        for line in lines {
            turn.hear(&parse_said(line));
        }
        turn
    }

    /// A process that ends inside a list leaves what it did not make, counted by number: a number
    /// the book does not hold got no line and is not taken for one made, and the pipeline it was at
    /// is where the worker blames.
    #[test]
    fn what_a_process_leaves_of_its_list_is_counted_by_number() {
        let list = [4, 9, 2, 7, 5];
        // 9 is not in the book (no line at all), 4 and 2 were made, it ended at 7
        let turn = heard(
            &list,
            &["at 4", "made 4 1.00 1", "at 2", "made 2 1.00 1", "at 7"],
        );
        assert_eq!(turn.rest(), [9, 7, 5]);
        assert_eq!(turn.at, Some(7));
        assert_eq!(turn.made, 2);
        assert_eq!(after(&turn.rest(), true, turn.at), After::Blame(1));
        // a line for a number out of the list (or twice) does not take another number off it
        let turn = heard(&list, &["made 3 1.00 1", "made 4 1.00 1", "made 4 1.00 1"]);
        assert_eq!(turn.rest(), [9, 2, 7, 5]);
        // the same lines for a list that says `done`: nothing is left, the next list starts clean
        let mut turn = heard(&list, &["made 4 1.00 1", "done 2000"]);
        assert!(turn.rest().is_empty());
        turn.give(vec![1, 2]);
        assert_eq!(turn.rest(), [1, 2]);
        // loaded ones count as made
        let turn = heard(&[1, 2], &["at 1", "loaded 1 0.50"]);
        assert_eq!(turn.rest(), [2]);
    }

    /// `done <MB> full` ends a process's feeding with nothing left and no pipeline to blame: the
    /// worker takes it as a process that ended well and starts the next one.
    #[test]
    fn a_full_process_is_ended_without_blame() {
        let turn = heard(
            &[3, 4],
            &[
                "at 3",
                "made 3 1.00 1",
                "at 4",
                "made 4 1.00 1",
                "done 5800 full",
            ],
        );
        assert!(matches!(
            parse_said("done 5800 full"),
            Said::Done { full: true, .. }
        ));
        assert!(turn.rest().is_empty());
        assert_eq!(turn.at, None);
        // it exits with 0: well
        assert_eq!(ended(Some(0), false, false), None);
        assert_eq!(after(&turn.rest(), false, turn.at), After::Done);
        // even a full process that had begun nothing of a next list is no failed start
        assert_eq!(failed_in_a_row(3, turn.made), 0);
    }

    /// A full process is handed no list (and none is taken for it), one that is not is handed the
    /// next.
    #[test]
    fn a_full_process_is_asked_for_no_further_list() {
        let mut asked = 0;
        let mut next = || {
            asked += 1;
            Some(vec![9])
        };
        assert_eq!(next_list(true, &mut next), None);
        assert_eq!(next_list(false, &mut next), Some(vec![9]));
        assert_eq!(asked, 1);
        assert_eq!(next_list(false, || None), None);
    }

    /// A process that exits well with part of its lists unmade did not take them: bad, and tried
    /// again (no pipeline to blame); with nothing left it ended well; a stop or a crash is as
    /// [`ended`] says.
    #[test]
    fn an_early_clean_exit_is_bad_and_not_a_finished_list() {
        let rest = [4, 5];
        let early = fed_end(Some(0), false, false, &rest);
        assert!(matches!(early, Some(Ended::Bad(_))));
        assert_eq!(after(&rest, early.is_some(), None), After::Again);
        assert_eq!(fed_end(Some(0), false, false, &[]), None);
        assert_eq!(fed_end(Some(0), false, true, &rest), early);
        assert_eq!(fed_end(Some(1), false, true, &rest), Some(Ended::Stopped));
        assert!(matches!(fed_end(Some(1), false, false, &rest), Some(Ended::Bad(_))));
    }
}
