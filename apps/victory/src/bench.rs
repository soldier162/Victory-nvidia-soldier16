//! `victory bench translate|shaders <folder> --jobs N --out <file>`: the
//! precompile's shader step with a measuring stick on it.
//!
//! The step is the one `victory shaders` runs (`precompile::shaders_with`);
//! this adds one record per translation and a summary, so that a change to
//! the translator, the allocator or the file layer can be judged on thread
//! CPU and on the bytes it wrote, not on a wall clock that other work on the
//! PC moves.
//!
//! - `translate` leaves the shader cache unopened: every container found is
//!   translated and nothing is kept, which is the translator alone.
//! - `shaders` translates into the cache `VICTORY_CACHE_DIR` names, the file
//!   layer included.
//!
//! The records are written to a tab separated file outside the repository.
//! Where the bytes are: the containers are in memory already (the finding
//! step's copy, which the translation reads in place); the entry a
//! translation wrote is read back once, after the translating step ended, so
//! that the read does not sit in the rate being measured.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result};
use clap::ValueEnum;

use crate::precompile;

/// What the benchmark translates into.
#[derive(Clone, Copy, PartialEq, Eq, Debug, ValueEnum)]
pub(crate) enum Mode {
    /// The translator alone: no cache folder is open, nothing is kept.
    Translate,
    /// The whole shader step, into the scratch cache `VICTORY_CACHE_DIR` names.
    Shaders,
}

/// How one translation ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// Translated now.
    Translated,
    /// Found in the cache by the call (another process wrote it meanwhile).
    Cached,
    /// The converter said no, or panicked; why.
    Failed(String),
}

/// One shader of the step.
#[derive(Clone, Debug)]
pub(crate) struct Record {
    /// Position in the list the step translated from (to find the container again).
    index: usize,
    /// The container's BLAKE3, first 16 hex digits (what a run's log names it by).
    hash: String,
    /// The stage its entry holds; known after the read-back, only with a cache.
    stage: Option<String>,
    container_bytes: usize,
    /// The DXIL's size, from the entry.
    dxil_bytes: Option<usize>,
    /// CPU cycles of the worker thread over the translation (kernel included),
    /// not wall time: it does not move with what else the PC is doing.
    cycles: u64,
    outcome: Outcome,
    /// BLAKE3 of the entry the translation wrote, whole, in hex.
    entry_hash: Option<String>,
}

/// Takes the records of a step: workers hand theirs over once, at their end.
pub(crate) struct Recorder {
    keeps: bool,
    records: Mutex<Vec<Record>>,
}

/// The 16 hex digits of a container's hash.
fn short(hash: &[u8; 32]) -> String {
    blake3::Hash::from_bytes(*hash).to_hex()[..16].to_owned()
}

/// Cycles the calling thread has used, kernel included (`QueryThreadCycleTime`);
/// 0 where the call fails or there is no such call.
#[cfg(windows)]
fn thread_cycles() -> u64 {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThread() -> *mut std::ffi::c_void;
        fn QueryThreadCycleTime(thread: *mut std::ffi::c_void, cycles: *mut u64) -> i32;
    }
    let mut cycles = 0u64;
    // SAFETY: the calling thread's own pseudo handle, which is not closed, and a
    // u64 on this stack for the answer.
    let ok = unsafe { QueryThreadCycleTime(GetCurrentThread(), &mut cycles) } != 0;
    if ok { cycles } else { 0 }
}

#[cfg(not(windows))]
fn thread_cycles() -> u64 {
    0
}

/// User and kernel seconds this whole process has used so far
/// (`GetProcessTimes`); `None` where the call fails or there is none.
#[cfg(windows)]
pub(crate) fn process_seconds() -> Option<(f64, f64)> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut std::ffi::c_void;
        fn GetProcessTimes(
            process: *mut std::ffi::c_void,
            creation: *mut u64,
            exit: *mut u64,
            kernel: *mut u64,
            user: *mut u64,
        ) -> i32;
    }
    let (mut creation, mut exit, mut kernel, mut user) = (0u64, 0u64, 0u64, 0u64);
    // SAFETY: this process's own pseudo handle, and four u64 on this stack, the
    // size and layout of the FILETIMEs the call fills (100 ns units).
    let ok = unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    } != 0;
    ok.then(|| (user as f64 / 1e7, kernel as f64 / 1e7))
}

#[cfg(not(windows))]
pub(crate) fn process_seconds() -> Option<(f64, f64)> {
    None
}

impl Recorder {
    /// A recorder; `keeps` is whether the step writes entries to a cache.
    pub(crate) fn new(keeps: bool) -> Self {
        Self {
            keeps,
            records: Mutex::new(Vec::new()),
        }
    }

    /// Whether the step keeps its translations in the shader cache.
    pub(crate) fn keeps(&self) -> bool {
        self.keeps
    }

    /// Runs one translation (`run`: whether the cache had it already, or why
    /// it does not translate) on this thread and returns its answer with the
    /// record of it. `index` is the container's place in the step's list.
    pub(crate) fn measure(
        &self,
        index: usize,
        hash: &[u8; 32],
        container: &[u8],
        run: impl FnOnce() -> Result<bool, String>,
    ) -> (Result<bool, String>, Record) {
        let before = thread_cycles();
        let done = run();
        let cycles = thread_cycles().saturating_sub(before);
        let outcome = match &done {
            Ok(false) => Outcome::Translated,
            Ok(true) => Outcome::Cached,
            Err(why) => Outcome::Failed(why.clone()),
        };
        let record = Record {
            index,
            hash: short(hash),
            stage: None,
            container_bytes: container.len(),
            dxil_bytes: None,
            cycles,
            outcome,
            entry_hash: None,
        };
        (done, record)
    }

    /// Adds a worker's records.
    pub(crate) fn merge(&self, part: Vec<Record>) {
        if part.is_empty() {
            return;
        }
        self.records
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend(part);
    }

    /// Reads back the entry of every record that made or found one: its size
    /// and stage, and its BLAKE3. `containers[index]` is the container of the
    /// record with that index; `entry_of` gives the file an entry is in (none
    /// where nothing is kept). Done on `threads` threads once the translating
    /// step has ended, so that the reads are not in its rate.
    pub(crate) fn read_back(
        &self,
        containers: &[&[u8]],
        threads: usize,
        entry_of: &(dyn Fn(&[u8]) -> Option<PathBuf> + Sync),
    ) {
        if !self.keeps {
            return;
        }
        let mut all = std::mem::take(&mut *self.records.lock().unwrap_or_else(|e| e.into_inner()));
        if all.is_empty() {
            return;
        }
        let per = all.len().div_ceil(threads.max(1));
        std::thread::scope(|s| {
            for chunk in all.chunks_mut(per) {
                s.spawn(move || {
                    for record in chunk {
                        if matches!(record.outcome, Outcome::Failed(_)) {
                            continue;
                        }
                        let Some(container) = containers.get(record.index) else {
                            continue;
                        };
                        let Some(path) = entry_of(container) else {
                            continue;
                        };
                        let Ok(bytes) = std::fs::read(&path) else {
                            continue;
                        };
                        record.entry_hash = Some(blake3::hash(&bytes).to_hex().to_string());
                        if let Some((stage, dxil)) =
                            victory_hle::modules::d3d12x::entry_facts(&bytes)
                        {
                            record.stage = Some(stage);
                            record.dxil_bytes = Some(dxil);
                        }
                    }
                });
            }
        });
        self.records
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend(all);
    }

    /// Every record, by container hash (then by place), so that two runs of
    /// one input give lines in the same order.
    pub(crate) fn into_records(self) -> Vec<Record> {
        let mut all = self.records.into_inner().unwrap_or_else(|e| e.into_inner());
        all.sort_by(|a, b| (&a.hash, a.index).cmp(&(&b.hash, b.index)));
        all
    }
}

/// A reason on one line with no tab, so that the file stays a table.
fn one_line(text: &str) -> String {
    let flat: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    flat.chars().take(300).collect()
}

/// The records as a tab separated table: a header line, then a line per
/// shader. `-` is a column that does not apply (a failure has no entry; a run
/// that keeps nothing has no stage, size or hash).
pub(crate) fn table(records: &[Record]) -> String {
    let mut out = String::with_capacity(96 * (records.len() + 1));
    out.push_str(
        "hash\tstage\tcontainer_bytes\tdxil_bytes\tthread_cycles\toutcome\tentry_blake3\tdetail\n",
    );
    let dash = |v: Option<String>| v.unwrap_or_else(|| "-".to_owned());
    for r in records {
        let (outcome, detail) = match &r.outcome {
            Outcome::Translated => ("translated", String::new()),
            Outcome::Cached => ("cached", String::new()),
            Outcome::Failed(why) => ("failed", one_line(why)),
        };
        out.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            r.hash,
            dash(r.stage.clone()),
            r.container_bytes,
            dash(r.dxil_bytes.map(|n| n.to_string())),
            r.cycles,
            outcome,
            dash(r.entry_hash.clone()),
            detail
        ));
    }
    out
}

/// The value at percentile `pct` (0 to 100) of `sorted` by nearest rank; 0
/// for none.
fn percentile(sorted: &[u64], pct: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let rank = ((pct / 100.0) * sorted.len() as f64).ceil() as usize;
    sorted[rank.clamp(1, sorted.len()) - 1]
}

/// How many entries repeat an entry written earlier in the same step: the
/// records with an entry, less the distinct entries.
fn repeated_outputs(records: &[Record]) -> usize {
    let hashes: Vec<&str> = records
        .iter()
        .filter_map(|r| r.entry_hash.as_deref())
        .collect();
    let distinct: std::collections::HashSet<&str> = hashes.iter().copied().collect();
    hashes.len() - distinct.len()
}

/// Cycles with thousands marked, for reading: `1,234,567`.
fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// The summary lines of a step.
pub(crate) fn summary(
    mode: Mode,
    records: &[Record],
    seconds: f64,
    process: Option<(f64, f64)>,
) -> String {
    let count = |f: fn(&Outcome) -> bool| records.iter().filter(|r| f(&r.outcome)).count();
    let translated = count(|o| *o == Outcome::Translated);
    let cached = count(|o| *o == Outcome::Cached);
    let failed = count(|o| matches!(o, Outcome::Failed(_)));
    // the cycles of those that ran the translator (a cache hit costs a lookup)
    let mut cycles: Vec<u64> = records
        .iter()
        .filter(|r| r.outcome != Outcome::Cached)
        .map(|r| r.cycles)
        .collect();
    cycles.sort_unstable();
    let total: u64 = cycles.iter().sum();
    let rate = if seconds > 0.0 {
        (translated + failed) as f64 / seconds
    } else {
        0.0
    };
    let mut out = String::new();
    out.push_str(&format!(
        "Bench {}: {} translated, {} failed, {} found cached, in {:.2} s of translating\n",
        match mode {
            Mode::Translate => "translate",
            Mode::Shaders => "shaders",
        },
        grouped(translated as u64),
        grouped(failed as u64),
        grouped(cached as u64),
        seconds
    ));
    out.push_str(&format!(
        "  {:.1} shaders a second ({:.0} a minute), failures counted\n",
        rate,
        rate * 60.0
    ));
    match process {
        Some((user, kernel)) => {
            out.push_str(&format!("  CPU of the whole process: {user:.1} s user, {kernel:.1} s kernel (the finding step included, the read-back not)\n"))
        }
        None => out.push_str("  CPU of the whole process: not available here\n"),
    }
    out.push_str(&format!(
        "  thread cycles per shader: p50 {}, p99 {}, max {}, total {}\n",
        grouped(percentile(&cycles, 50.0)),
        grouped(percentile(&cycles, 99.0)),
        grouped(cycles.last().copied().unwrap_or(0)),
        grouped(total)
    ));
    if mode == Mode::Shaders {
        out.push_str(&format!(
            "  outputs that repeat an earlier output of this step: {}\n",
            grouped(repeated_outputs(records) as u64)
        ));
    }
    out
}

/// Refuses a record file inside the repository (a benchmark's records are
/// per-run output, and nothing of a run goes into the tree), and a path
/// that names no file.
pub(crate) fn check_out(out: &Path) -> Result<()> {
    anyhow::ensure!(
        out.file_name().is_some(),
        "--out must name a file: {}",
        out.display()
    );
    anyhow::ensure!(!out.is_dir(), "--out is a folder: {}", out.display());
    victory_core::ensure_outside_repo(out)
        .with_context(|| format!("--out {} is inside the repository", out.display()))
}

/// `victory bench`: finds the shaders under `paths` as `victory shaders`
/// does, translates them on `jobs` threads, prints the summary and writes
/// the records to `out`.
///
/// Needs `VICTORY_CACHE_DIR` set to a scratch folder: the step opens the
/// book beside the cache, and a benchmark must never write into the cache a
/// player's runs use.
pub(crate) fn run(mode: Mode, paths: Vec<PathBuf>, jobs: Option<usize>, out: &Path) -> Result<()> {
    check_out(out)?;
    anyhow::ensure!(
        std::env::var_os("VICTORY_CACHE_DIR").is_some_and(|v| !v.is_empty()),
        "set VICTORY_CACHE_DIR to a scratch folder first: the benchmark must not write into the cache runs use"
    );
    let recorder = Recorder::new(mode == Mode::Shaders);
    let ended =
        precompile::shaders_with(crate::default_paths(paths)?, jobs, true, Some(&recorder))?;
    ended.say();
    let records = recorder.into_records();
    print!(
        "{}",
        summary(
            mode,
            &records,
            ended.translate_seconds,
            ended.process_at_translate_end
        )
    );
    if let Some(dir) = out.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).with_context(|| format!("cannot make {}", dir.display()))?;
    }
    std::fs::write(out, table(&records))
        .with_context(|| format!("cannot write {}", out.display()))?;
    println!(
        "  {} records in {}",
        grouped(records.len() as u64),
        out.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A hash that differs in its first byte only.
    fn hash(n: u8) -> [u8; 32] {
        let mut h = [0u8; 32];
        h[0] = n;
        h
    }

    /// A container that is not one: the translator itself says no.
    fn broken(bytes: &[u8]) -> Result<bool, String> {
        victory_shader::emit::translate(bytes)
            .map(|_| false)
            .map_err(|e| e.to_string())
    }

    /// Two containers, one that translates (here: answered by the closure)
    /// and one the real converter refuses, from two workers: both are
    /// recorded, the failed one as failed with its reason, by hash.
    #[test]
    fn two_containers_make_two_records_and_a_failure_is_recorded_as_failed() {
        let recorder = Recorder::new(false);
        let garbage = b"constructed bytes that are no container".to_vec();
        std::thread::scope(|s| {
            s.spawn(|| {
                let (done, record) = recorder.measure(1, &hash(2), &garbage, || broken(&garbage));
                assert!(done.is_err());
                recorder.merge(vec![record]);
            });
            s.spawn(|| {
                let (done, record) = recorder.measure(0, &hash(1), b"ok", || Ok(false));
                assert_eq!(done, Ok(false));
                recorder.merge(vec![record]);
            });
        });
        let records = recorder.into_records();
        assert_eq!(records.len(), 2);
        // by hash: 01.. before 02..
        assert_eq!(records[0].outcome, Outcome::Translated);
        assert_eq!(records[0].container_bytes, 2);
        assert_eq!(records[0].hash.len(), 16);
        assert!(matches!(&records[1].outcome, Outcome::Failed(why) if !why.is_empty()));
        assert_eq!(records[1].container_bytes, garbage.len());
        // the file: a header and a line each, eight columns each
        let text = table(&records);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 3);
        assert!(lines.iter().all(|l| l.split('\t').count() == 8), "{text}");
        assert!(lines[1].contains("\ttranslated\t"));
        assert!(lines[2].contains("\tfailed\t"));
    }

    /// A call that found its entry in the cache is recorded as such.
    #[test]
    fn a_hit_is_recorded_as_cached() {
        let recorder = Recorder::new(false);
        let (done, record) = recorder.measure(0, &hash(9), b"x", || Ok(true));
        assert_eq!(done, Ok(true));
        assert_eq!(record.outcome, Outcome::Cached);
    }

    /// The entry a translation wrote is read back whole: its hash is the
    /// BLAKE3 of its bytes, and a file that does not decode has no stage.
    #[test]
    fn the_read_back_hashes_the_entry() {
        let dir = tempfile::tempdir().unwrap();
        let entry = dir.path().join("entry");
        std::fs::write(&entry, b"entry bytes").unwrap();
        let recorder = Recorder::new(true);
        let (_, a) = recorder.measure(0, &hash(1), b"first", || Ok(false));
        let (_, failed) = recorder.measure(1, &hash(2), b"second", || Err("no".into()));
        recorder.merge(vec![a, failed]);
        let containers: Vec<&[u8]> = vec![b"first", b"second"];
        let wanted = entry.clone();
        recorder.read_back(&containers, 2, &move |_| Some(wanted.clone()));
        let records = recorder.into_records();
        assert_eq!(
            records[0].entry_hash.as_deref(),
            Some(blake3::hash(b"entry bytes").to_hex().as_str())
        );
        assert_eq!(records[0].stage, None);
        // a failure has no entry to read
        assert_eq!(records[1].entry_hash, None);
    }

    /// Each record is paired with the entry of its own container: eight
    /// containers, each with a file of its own bytes, records merged out of
    /// order and split over several threads' chunks.
    #[test]
    fn each_record_reads_its_own_containers_entry() {
        let dir = tempfile::tempdir().unwrap();
        let bodies: Vec<Vec<u8>> = (0..8u8).map(|i| vec![i; 5 + i as usize]).collect();
        let entry_of = |c: &[u8]| Some(dir.path().join(blake3::hash(c).to_hex().as_str()));
        for body in &bodies {
            std::fs::write(
                entry_of(body).unwrap(),
                [b"entry of ".as_slice(), body].concat(),
            )
            .unwrap();
        }
        let recorder = Recorder::new(true);
        // indices in reverse, in two merges, as workers would hand them over
        for part in [[7usize, 6, 5, 4], [3, 2, 1, 0]] {
            let records = part
                .iter()
                .map(|&i| {
                    recorder
                        .measure(i, &hash(i as u8), &bodies[i], || Ok(false))
                        .1
                })
                .collect();
            recorder.merge(records);
        }
        let views: Vec<&[u8]> = bodies.iter().map(|b| &b[..]).collect();
        recorder.read_back(&views, 3, &entry_of);
        for record in recorder.into_records() {
            let own = [b"entry of ".as_slice(), &bodies[record.index]].concat();
            assert_eq!(
                record.entry_hash.as_deref(),
                Some(blake3::hash(&own).to_hex().as_str()),
                "record {} read another container's entry",
                record.index
            );
        }
    }

    /// A run that keeps nothing reads nothing back.
    #[test]
    fn nothing_is_read_back_when_nothing_is_kept() {
        let recorder = Recorder::new(false);
        let (_, a) = recorder.measure(0, &hash(1), b"first", || Ok(false));
        recorder.merge(vec![a]);
        recorder.read_back(&[b"first"], 1, &|_| panic!("no entry is looked up"));
        assert_eq!(recorder.into_records()[0].entry_hash, None);
    }

    /// Nearest rank: of 1..=100 the p50 is 50 and the p99 is 99; of one value
    /// every percentile is it; of none, 0.
    #[test]
    fn percentiles_are_nearest_rank() {
        let hundred: Vec<u64> = (1..=100).collect();
        assert_eq!(percentile(&hundred, 50.0), 50);
        assert_eq!(percentile(&hundred, 99.0), 99);
        assert_eq!(percentile(&hundred, 100.0), 100);
        assert_eq!(percentile(&[7], 99.0), 7);
        assert_eq!(percentile(&[], 50.0), 0);
    }

    /// Entries that equal an earlier one count once each time they come again.
    #[test]
    fn repeated_outputs_are_counted() {
        let mk = |h: Option<&str>| Record {
            index: 0,
            hash: String::new(),
            stage: None,
            container_bytes: 0,
            dxil_bytes: None,
            cycles: 0,
            outcome: Outcome::Translated,
            entry_hash: h.map(str::to_owned),
        };
        let records = vec![
            mk(Some("a")),
            mk(Some("b")),
            mk(Some("a")),
            mk(Some("a")),
            mk(None),
        ];
        assert_eq!(repeated_outputs(&records), 2);
        assert_eq!(repeated_outputs(&[]), 0);
    }

    /// A reason with a tab or a line break stays on its line of the table.
    #[test]
    fn a_reason_stays_one_cell() {
        assert_eq!(one_line("a\tb\nc"), "a b c");
        assert_eq!(one_line(&"x".repeat(1000)).len(), 300);
    }

    /// The summary says the count of each outcome and the percentiles.
    #[test]
    fn the_summary_counts_outcomes() {
        let recorder = Recorder::new(false);
        let (_, a) = recorder.measure(0, &hash(1), b"a", || Ok(false));
        let (_, b) = recorder.measure(1, &hash(2), b"b", || Err("no".into()));
        let (_, c) = recorder.measure(2, &hash(3), b"c", || Ok(true));
        recorder.merge(vec![a, b, c]);
        let text = summary(
            Mode::Translate,
            &recorder.into_records(),
            2.0,
            Some((3.0, 1.0)),
        );
        assert!(
            text.contains("1 translated, 1 failed, 1 found cached"),
            "{text}"
        );
        assert!(
            text.contains("1.0 shaders a second (60 a minute)"),
            "{text}"
        );
        assert!(text.contains("3.0 s user, 1.0 s kernel"), "{text}");
    }

    /// A record file inside the repository is refused; one in a scratch
    /// folder, and a path that names no file, are judged as they are.
    #[test]
    fn the_record_file_is_refused_inside_the_repository() {
        let inside = Path::new(env!("CARGO_MANIFEST_DIR")).join("records.tsv");
        assert!(check_out(&inside).is_err());
        let scratch = tempfile::tempdir().unwrap();
        assert!(check_out(&scratch.path().join("records.tsv")).is_ok());
        assert!(check_out(scratch.path()).is_err());
        assert!(check_out(Path::new("")).is_err());
    }

    #[test]
    fn thousands_are_marked() {
        assert_eq!(grouped(0), "0");
        assert_eq!(grouped(999), "999");
        assert_eq!(grouped(1000), "1,000");
        assert_eq!(grouped(1234567), "1,234,567");
    }
}
