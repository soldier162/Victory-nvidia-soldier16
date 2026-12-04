//! Disk store for PC-native detiled texture uploads (`textures-data.bin` and
//! `textures-index.bin` inside `<cache_dir>\textures`).
//!
//! Where the bytes are, and who moves them:
//! - On a hit: 256-byte row-pitch detiled bytes live in `textures-data.bin`
//!   (Windows standby RAM cache or NVMe). [`load_into_upload`] moves each byte
//!   once via `FileExt::seek_read` directly into `Staging.data` mapped on
//!   `D3D12_HEAP_TYPE_UPLOAD`, and the card's copy engine moves it onto
//!   `D3D12_HEAP_TYPE_DEFAULT`. The title's tiled RAM is not copied into a
//!   full `Vec<u8>` and CPU micro/macro-tile detiling is skipped.
//! - On a miss: CPU detiling writes into a pooled system-RAM `Vec<u8>`, copies
//!   once into `Staging.data` (`D3D12_HEAP_TYPE_UPLOAD`), and hands that RAM
//!   `Vec<u8>` over a bounded `sync_channel(32)` to one low-priority worker on
//!   efficiency/background cores (`victory-texstore`). Write-combined upload
//!   memory is never read back.

use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

const DATA_FILE: &str = "textures-data.bin";
const INDEX_FILE: &str = "textures-index.bin";
const INDEX_MAGIC: u32 = 0x5458_5332;
const INDEX_VERSION: u32 = 2;
const ALIGN: u64 = 4096;
const POOL_CAP: usize = 8;
const POOL_MAX_BUF: usize = 32 * 1024 * 1024;
const CHANNEL_CAP: usize = 32;
const DEFAULT_CAP_GB: u64 = 24;
const STARTUP_PRELOAD_LIMIT: u64 = 2 * (1 << 30);
const OFFLINE_PRELOAD_LIMIT: u64 = 4 * (1 << 30);
const LOG_EVERY: u64 = 1000;
const FILE_FLAG_SEQUENTIAL_SCAN: u32 = 0x0800_0000;

/// Fixed 48-byte index entry appended to `textures-index.bin` after its
/// 4 KiB-aligned payload has been written to `textures-data.bin`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct IndexRecord {
    magic: u32,
    version: u32,
    key_lo: u64,
    key_hi: u64,
    offset: u64,
    size: u32,
    checksum: u32,
    fingerprint: u64,
}

const _: () = assert!(std::mem::size_of::<IndexRecord>() == 48);

impl IndexRecord {
    fn new(key: (u64, u64), offset: u64, size: u32, fingerprint: u64) -> Self {
        let mut rec = Self {
            magic: INDEX_MAGIC,
            version: INDEX_VERSION,
            key_lo: key.0,
            key_hi: key.1,
            offset,
            size,
            checksum: 0,
            fingerprint,
        };
        rec.checksum = rec.compute_checksum();
        rec
    }

    fn compute_checksum(&self) -> u32 {
        let mut h = blake3::Hasher::new();
        h.update(b"victory-texstore-idx-v1");
        h.update(&self.magic.to_le_bytes());
        h.update(&self.version.to_le_bytes());
        h.update(&self.key_lo.to_le_bytes());
        h.update(&self.key_hi.to_le_bytes());
        h.update(&self.offset.to_le_bytes());
        h.update(&self.size.to_le_bytes());
        h.update(&self.fingerprint.to_le_bytes());
        let bytes = h.finalize();
        let b = bytes.as_bytes();
        u32::from_le_bytes([b[0], b[1], b[2], b[3]])
    }

    fn valid_for(&self, data_len: u64) -> bool {
        self.magic == INDEX_MAGIC
            && self.version == INDEX_VERSION
            && self.size > 0
            && (self.offset & (ALIGN - 1)) == 0
            && self.offset.checked_add(u64::from(self.size)).is_some_and(|end| end <= data_len)
            && self.checksum == self.compute_checksum()
    }

    fn as_bytes(&self) -> [u8; 48] {
        // SAFETY: IndexRecord is #[repr(C)] with plain integer fields and no padding (size asserted 48).
        unsafe { std::mem::transmute::<Self, [u8; 48]>(*self) }
    }

    fn from_bytes(raw: &[u8; 48]) -> Self {
        // SAFETY: any 48-byte sequence is a valid bit pattern for IndexRecord's integer fields,
        // read unaligned before magic/version/checksum validation.
        unsafe { raw.as_ptr().cast::<Self>().read_unaligned() }
    }
}

#[derive(Clone, Copy, Debug)]
struct Entry {
    offset: u64,
    size: u32,
    fingerprint: u64,
}

/// Sampled 128-bit key and 64-bit fingerprint probed from the title's tiled texture memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ProbeKey {
    pub(crate) key: (u64, u64),
    pub(crate) fingerprint: u64,
}

struct SaveJob {
    key: (u64, u64),
    fingerprint: u64,
    buf: Vec<u8>,
}

/// Summary returned by [`preload_cache`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PreloadStats {
    pub entries: usize,
    pub preloaded_bytes: u64,
}

struct Store {
    dir: PathBuf,
    read_file: File,
    entries: RwLock<HashMap<(u64, u64), Entry>>,
    queued: Mutex<HashSet<(u64, u64)>>,
    pool: Mutex<Vec<Vec<u8>>>,
    tx: Option<SyncSender<SaveJob>>,
    cap_bytes: u64,
    written_bytes: AtomicU64,
    hits: AtomicU64,
    hit_bytes: AtomicU64,
    saves: AtomicU64,
    saved_bytes: AtomicU64,
}

static STORE: OnceLock<Arc<Store>> = OnceLock::new();

fn enabled_from(var: Option<&str>, pc_pipeline: bool) -> bool {
    match var.map(str::trim) {
        Some("1") => true,
        Some("0") => false,
        Some(_) => false,
        None => pc_pipeline,
    }
}

/// `VICTORY_TEXTURE_CACHE=1` (or unset when [`crate::pc_pipeline::on`] is active;
/// `VICTORY_TEXTURE_CACHE=0` turns it off): caches PC-native detiled texture
/// upload bytes on disk under `<cache_dir>\textures`.
pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let env = std::env::var("VICTORY_TEXTURE_CACHE").ok();
        enabled_from(env.as_deref(), crate::pc_pipeline::on())
    })
}

/// Maximum size of `textures-data.bin` (`VICTORY_TEXTURE_CACHE_GB`, default 24 GiB).
fn cap_bytes() -> u64 {
    static CAP: OnceLock<u64> = OnceLock::new();
    *CAP.get_or_init(|| {
        let gb = std::env::var("VICTORY_TEXTURE_CACHE_GB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|&n| n > 0)
            .unwrap_or(DEFAULT_CAP_GB);
        gb.saturating_mul(1 << 30)
    })
}

fn align_up(v: u64) -> u64 {
    (v.saturating_add(ALIGN - 1)) & !(ALIGN - 1)
}

fn lower_worker_priority(what: &str) {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_LOWEST,
    };
    crate::cores::keep_off_the_frames_cores(what);
    // SAFETY: lowers only the calling background worker thread's priority.
    unsafe {
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST);
    }
}

fn load_index_entries(dir: &Path) -> std::io::Result<(HashMap<(u64, u64), Entry>, u64)> {
    let data_path = dir.join(DATA_FILE);
    let index_path = dir.join(INDEX_FILE);
    let data_len = std::fs::metadata(&data_path).map_or(0, |m| m.len());
    let mut map = HashMap::new();
    let mut max_end = 0u64;
    let Ok(idx) = File::open(&index_path) else {
        return Ok((map, 0));
    };
    let idx_len = idx.metadata().map_or(0, |m| m.len());
    let whole_records = (idx_len / 48) as usize;
    if whole_records == 0 {
        return Ok((map, 0));
    }
    map.reserve(whole_records);
    let mut raw = Vec::new();
    idx.take((whole_records as u64) * 48).read_to_end(&mut raw)?;
    for chunk in raw.chunks_exact(48) {
        let mut arr = [0u8; 48];
        arr.copy_from_slice(chunk);
        let rec = IndexRecord::from_bytes(&arr);
        if rec.valid_for(data_len) {
            let end = rec.offset + u64::from(rec.size);
            if end > max_end {
                max_end = end;
            }
            map.insert(
                (rec.key_lo, rec.key_hi),
                Entry {
                    offset: rec.offset,
                    size: rec.size,
                    fingerprint: rec.fingerprint,
                },
            );
        }
    }
    Ok((map, align_up(max_end)))
}

impl Store {
    fn open(dir: PathBuf, cap: u64, spawn_writer: bool) -> std::io::Result<Arc<Self>> {
        std::fs::create_dir_all(&dir)?;
        let data_path = dir.join(DATA_FILE);
        let index_path = dir.join(INDEX_FILE);

        // Ensure textures-data.bin exists before opening the shared reader handle.
        let _ = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&data_path)?;
        let (entries_map, mut next_offset) = load_index_entries(&dir)?;

        let read_file = OpenOptions::new().read(true).open(&data_path)?;
        let (tx, rx) = if spawn_writer {
            let (tx, rx) = sync_channel::<SaveJob>(CHANNEL_CAP);
            (Some(tx), Some(rx))
        } else {
            (None, None)
        };

        let store = Arc::new(Self {
            dir,
            read_file,
            entries: RwLock::new(entries_map),
            queued: Mutex::new(HashSet::new()),
            pool: Mutex::new(Vec::with_capacity(POOL_CAP)),
            tx,
            cap_bytes: cap,
            written_bytes: AtomicU64::new(next_offset),
            hits: AtomicU64::new(0),
            hit_bytes: AtomicU64::new(0),
            saves: AtomicU64::new(0),
            saved_bytes: AtomicU64::new(0),
        });

        if let Some(rx) = rx {
            let mut data_out = OpenOptions::new()
                .create(true)
                .truncate(false)
                .read(true)
                .write(true)
                .open(&data_path)?;
            let mut index_out = OpenOptions::new()
                .create(true)
                .read(true)
                .append(true)
                .open(&index_path)?;
            let writer_store = Arc::clone(&store);
            let _ = std::thread::Builder::new()
                .name("victory-texstore".into())
                .spawn(move || {
                    lower_worker_priority("victory-texstore");
                    let zero_pad = [0u8; ALIGN as usize];
                    while let Ok(job) = rx.recv() {
                        writer_store.write_one(&mut data_out, &mut index_out, &mut next_offset, &zero_pad, job);
                    }
                });
        }

        Ok(store)
    }

    fn write_one(
        &self,
        data_out: &mut File,
        index_out: &mut File,
        next_offset: &mut u64,
        zero_pad: &[u8; ALIGN as usize],
        mut job: SaveJob,
    ) {
        let size = job.buf.len();
        let aligned = align_up(size as u64);
        let already = self.entries.read().unwrap().contains_key(&job.key);
        if !already
            && size > 0
            && u32::try_from(size).is_ok()
            && next_offset.saturating_add(aligned) <= self.cap_bytes
        {
            let offset = *next_offset;
            let write_ok = (|| -> std::io::Result<()> {
                data_out.seek(SeekFrom::Start(offset))?;
                data_out.write_all(&job.buf)?;
                let pad = (aligned - size as u64) as usize;
                if pad > 0 {
                    data_out.write_all(&zero_pad[..pad])?;
                }
                data_out.flush()?;
                let rec = IndexRecord::new(job.key, offset, size as u32, job.fingerprint);
                index_out.write_all(&rec.as_bytes())?;
                index_out.flush()?;
                Ok(())
            })();

            if let Ok(()) = write_ok {
                *next_offset = offset + aligned;
                self.written_bytes.store(*next_offset, Relaxed);
                self.entries.write().unwrap().insert(
                    job.key,
                    Entry {
                        offset,
                        size: size as u32,
                        fingerprint: job.fingerprint,
                    },
                );
                let saves = self.saves.fetch_add(1, Relaxed) + 1;
                let saved_bytes = self.saved_bytes.fetch_add(size as u64, Relaxed) + size as u64;
                let hits = self.hits.load(Relaxed);
                if (hits + saves).is_multiple_of(LOG_EVERY) {
                    self.emit_stats(hits, saves, self.hit_bytes.load(Relaxed), saved_bytes);
                }
            }
        }
        self.queued.lock().unwrap().remove(&job.key);
        self.recycle_buffer(&mut job.buf);
    }

    fn recycle_buffer(&self, buf: &mut Vec<u8>) {
        if buf.capacity() == 0 || buf.capacity() > POOL_MAX_BUF {
            return;
        }
        let mut pool = self.pool.lock().unwrap();
        if pool.len() < POOL_CAP {
            let mut returned = std::mem::take(buf);
            returned.clear();
            pool.push(returned);
        }
    }

    fn take_buffer(&self, size: usize) -> Option<Vec<u8>> {
        if size == 0 || size > POOL_MAX_BUF {
            return None;
        }
        let mut buf = self.pool.lock().unwrap().pop().unwrap_or_default();
        buf.clear();
        buf.resize(size, 0);
        Some(buf)
    }

    fn wants_save(&self, key: (u64, u64), size: usize) -> bool {
        if self.tx.is_none() || !(16 * 1024..=POOL_MAX_BUF).contains(&size) {
            return false;
        }
        let aligned = align_up(size as u64);
        if self.written_bytes.load(Relaxed).saturating_add(aligned) > self.cap_bytes {
            return false;
        }
        if self.entries.read().unwrap().contains_key(&key) {
            return false;
        }
        !self.queued.lock().unwrap().contains(&key)
    }

    fn submit_save(&self, key: (u64, u64), fingerprint: u64, mut buf: Vec<u8>) {
        let Some(ref tx) = self.tx else {
            self.recycle_buffer(&mut buf);
            return;
        };
        {
            let mut q = self.queued.lock().unwrap();
            if !q.insert(key) {
                drop(q);
                self.recycle_buffer(&mut buf);
                return;
            }
        }
        match tx.try_send(SaveJob { key, fingerprint, buf }) {
            Ok(()) => {}
            Err(TrySendError::Full(mut job) | TrySendError::Disconnected(mut job)) => {
                self.queued.lock().unwrap().remove(&key);
                self.recycle_buffer(&mut job.buf);
            }
        }
    }

    /// Where the bytes are: PC-native 256-byte row-pitch bytes in `textures-data.bin`
    /// (standby RAM or NVMe). Moves each byte once via `seek_read` straight into
    /// `dst_upload_ptr` (`D3D12_HEAP_TYPE_UPLOAD`) for `CopyTextureRegion` to read onto
    /// the card; the CPU never reads `dst_upload_ptr`.
    fn load_into(&self, key: (u64, u64), expected_fp: Option<u64>, dst_upload_ptr: *mut u8, dst_size: usize) -> bool {
        if dst_upload_ptr.is_null() || dst_size == 0 {
            return false;
        }
        let entry = {
            let guard = self.entries.read().unwrap();
            guard.get(&key).copied()
        };
        let Some(entry) = entry else {
            return false;
        };
        if entry.size as usize != dst_size {
            return false;
        }
        if let Some(fp) = expected_fp
            && entry.fingerprint != 0
            && entry.fingerprint != fp
        {
            return false;
        }

        // SAFETY: caller guarantees `dst_upload_ptr` points to at least `dst_size` writable bytes
        // mapped in the texture's upload buffer (`Staging.data`), exclusively owned during refresh.
        // We only write into this slice via OS `ReadFile` and never read back from it.
        let dst = unsafe { std::slice::from_raw_parts_mut(dst_upload_ptr, dst_size) };
        let mut done = 0usize;
        while done < dst_size {
            match self.read_file.seek_read(&mut dst[done..], entry.offset + done as u64) {
                Ok(0) | Err(_) => return false,
                Ok(n) => done += n,
            }
        }

        let hits = self.hits.fetch_add(1, Relaxed) + 1;
        let hit_bytes = self.hit_bytes.fetch_add(dst_size as u64, Relaxed) + dst_size as u64;
        let saves = self.saves.load(Relaxed);
        if (hits + saves).is_multiple_of(LOG_EVERY) {
            self.emit_stats(hits, saves, hit_bytes, self.saved_bytes.load(Relaxed));
        }
        true
    }

    fn emit_stats(&self, hits: u64, saves: u64, hit_bytes: u64, saved_bytes: u64) {
        let entries = self.entries.read().map_or(0, |m| m.len());
        tracing::info!(
            dir = %self.dir.display(),
            entries,
            hits,
            hit_mb = hit_bytes >> 20,
            saves,
            saved_mb = saved_bytes >> 20,
            "pc texture cache stats"
        );
    }
}

/// Opens `<cache_dir>\textures`, loads `textures-index.bin` immediately so
/// early uploads hit without stalling, and spawns an E-core warm-up pass that
/// reads up to 2 GiB of `textures-data.bin` into the OS standby cache.
pub fn use_texture_cache(dir: PathBuf) {
    if STORE.get().is_some() {
        return;
    }
    let active = on();
    let Ok(store) = Store::open(dir.clone(), cap_bytes(), active) else {
        return;
    };
    let count = store.entries.read().map_or(0, |m| m.len());
    let bytes = store.written_bytes.load(Relaxed);
    if STORE.set(store).is_ok() {
        tracing::info!(
            dir = %dir.display(),
            active,
            entries = count,
            mb = bytes >> 20,
            "pc texture cache opened"
        );
        // Only pre-warm 2 GiB of `.vtex` data into standby RAM when at least
        // 20 GiB of physical RAM is free at launch (run 20261201-155756 started
        // with 11.2 GiB free and dropped to 14 MB free during world load).
        if active && bytes > 0 && crate::host::available_physical_ram().is_some_and(|free| free >= 20 << 30) {
            let warm_dir = dir;
            let _ = std::thread::Builder::new()
                .name("victory-texstore-warm".into())
                .spawn(move || {
                    lower_worker_priority("victory-texstore-warm");
                    let stats = preload_cache(&warm_dir);
                    tracing::info!(
                        entries = stats.entries,
                        preloaded_mb = stats.preloaded_bytes >> 20,
                        "pc texture cache warmed into standby memory"
                    );
                });
        }
    }
}

fn resolve_textures_dir(cache_dir: &Path) -> PathBuf {
    if cache_dir.join(INDEX_FILE).is_file()
        || cache_dir.join(DATA_FILE).is_file()
        || cache_dir.file_name().is_some_and(|n| n.eq_ignore_ascii_case("textures"))
    {
        cache_dir.to_path_buf()
    } else {
        cache_dir.join("textures")
    }
}

fn warm_file_sequential(path: &Path, limit: u64) -> u64 {
    if limit == 0 {
        return 0;
    }
    let Ok(mut file) = OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_SEQUENTIAL_SCAN)
        .open(path)
    else {
        return 0;
    };
    let len = file.metadata().map_or(0, |m| m.len()).min(limit);
    if len == 0 {
        return 0;
    }
    let mut chunk = vec![0u8; 1 << 20];
    let mut total = 0u64;
    while total < len {
        let ask = ((len - total) as usize).min(chunk.len());
        match file.read(&mut chunk[..ask]) {
            Ok(0) | Err(_) => break,
            Ok(n) => total += n as u64,
        }
    }
    total
}

/// Optional override for how many GiB of `textures-data.bin` are warmed into
/// Windows standby RAM (`VICTORY_TEXTURE_PRELOAD_GB`, unset = 2 GiB at startup /
/// 4 GiB offline; `0` disables preloading).
fn preload_limit_from(var: Option<&str>, default: u64) -> u64 {
    match var.and_then(|v| v.trim().parse::<u64>().ok()) {
        Some(gb) => gb.saturating_mul(1 << 30),
        None => default,
    }
}

fn preload_limit(default: u64) -> u64 {
    static OVERRIDE: OnceLock<Option<String>> = OnceLock::new();
    let var = OVERRIDE.get_or_init(|| std::env::var("VICTORY_TEXTURE_PRELOAD_GB").ok());
    preload_limit_from(var.as_deref(), default)
}

/// Preloads up to `STARTUP_PRELOAD_LIMIT` (or `VICTORY_TEXTURE_PRELOAD_GB`) of
/// `textures-data.bin` into the Windows standby cache.
pub fn preload_cache(cache_dir: &Path) -> PreloadStats {
    let dir = resolve_textures_dir(cache_dir);
    let (entries, valid_bytes) = load_index_entries(&dir).unwrap_or_default();
    let mut limit = preload_limit(STARTUP_PRELOAD_LIMIT);
    if let Some(free) = crate::host::available_physical_ram() {
        // Leave at least 6 GiB free so standby warming never crowds the title's heap.
        limit = limit.min(free.saturating_sub(6 << 30));
    }
    let preloaded_bytes = warm_file_sequential(
        &dir.join(DATA_FILE),
        valid_bytes.min(limit),
    );
    PreloadStats {
        entries: entries.len(),
        preloaded_bytes,
    }
}

/// Ensures `textures_dir` (`<cache_dir>\textures`) exists, validates any
/// existing `textures-index.bin` and `textures-data.bin` (trimming torn index
/// tails), and warms `textures-data.bin` plus loose `.png`/`.dds` files under
/// `game_dir` into the Windows standby cache. Returns `(cached_count, preloaded_bytes)`.
pub fn prepare_and_warm(textures_dir: &Path, game_dir: &Path) -> std::io::Result<(usize, u64)> {
    std::fs::create_dir_all(textures_dir)?;
    let data_path = textures_dir.join(DATA_FILE);
    let index_path = textures_dir.join(INDEX_FILE);
    if !data_path.exists() {
        let _ = OpenOptions::new().create(true).truncate(false).write(true).open(&data_path)?;
    }
    if !index_path.exists() {
        let _ = OpenOptions::new().create(true).truncate(false).write(true).open(&index_path)?;
    }

    let (entries, valid_bytes) = load_index_entries(textures_dir)?;
    // Rewrite a clean compact index if a torn tail or duplicate existed on disk.
    if let Ok(meta) = std::fs::metadata(&index_path) {
        let expected_idx_len = (entries.len() as u64) * 48;
        if meta.len() != expected_idx_len && meta.len() % 48 != 0 {
            let whole = (meta.len() / 48) * 48;
            if let Ok(f) = OpenOptions::new().write(true).open(&index_path) {
                let _ = f.set_len(whole);
            }
        }
    }

    let limit = preload_limit(OFFLINE_PRELOAD_LIMIT);
    let mut preloaded = warm_file_sequential(&data_path, valid_bytes.min(limit));
    if game_dir.is_dir() && preloaded < limit {
        preloaded += warm_loose_textures(game_dir, limit - preloaded);
    }
    Ok((entries.len(), preloaded))
}

fn warm_loose_textures(root: &Path, mut budget: u64) -> u64 {
    let mut warmed = 0u64;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if budget == 0 {
            break;
        }
        let Ok(iter) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in iter.flatten() {
            if budget == 0 {
                break;
            }
            let path = entry.path();
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_dir() {
                if path.file_name().is_some_and(|n| n.eq_ignore_ascii_case("Cache")) {
                    continue;
                }
                stack.push(path);
            } else if ft.is_file()
                && path
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("dds") || e.eq_ignore_ascii_case("png"))
            {
                let n = warm_file_sequential(&path, budget);
                warmed += n;
                budget = budget.saturating_sub(n);
            }
        }
    }
    warmed
}

/// Logs current hit and save totals at `INFO`.
pub fn log_stats() {
    if let Some(store) = STORE.get() {
        store.emit_stats(
            store.hits.load(Relaxed),
            store.saves.load(Relaxed),
            store.hit_bytes.load(Relaxed),
            store.saved_bytes.load(Relaxed),
        );
    }
}

/// Hashes texture descriptor words and the entire `tiled` byte slice using
/// BLAKE3 (`128`-bit key + `64`-bit verification fingerprint = 192-bit full
/// cryptographic digest over 100% of the tiled bytes). Called after `with_title`
/// has resolved `VICTORY_SOFT_VIEWS=copies`, eliminating sparse-sample collisions
/// and unmapped soft-view placeholder reads.
pub(crate) fn full_key(
    desc_words: &[u32],
    first_mip: u32,
    mip_count: u32,
    staging_size: usize,
    tiled: &[u8],
) -> Option<ProbeKey> {
    if tiled.is_empty() || staging_size == 0 {
        return None;
    }
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"victory-texstore-full-v2");
    hasher.update(&first_mip.to_le_bytes());
    hasher.update(&mip_count.to_le_bytes());
    hasher.update(&(tiled.len() as u64).to_le_bytes());
    hasher.update(&(staging_size as u64).to_le_bytes());
    hasher.update(&(desc_words.len() as u32).to_le_bytes());
    for &w in desc_words {
        hasher.update(&w.to_le_bytes());
    }
    hasher.update(tiled);

    let digest = hasher.finalize();
    let b = digest.as_bytes();
    let lo = u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
    let hi = u64::from_le_bytes([b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]]);
    let fp = u64::from_le_bytes([b[16], b[17], b[18], b[19], b[20], b[21], b[22], b[23]]);
    Some(ProbeKey {
        key: (lo, hi),
        fingerprint: if fp == 0 { 1 } else { fp },
    })
}

/// Deterministic sample offsets (`<= 16` slices of up to 64 bytes, `< 1 KiB`
/// total) across `[0 .. read_len)`, always covering start, middle, and tail.
#[cfg(test)]
fn sample_offsets(read_len: usize) -> ([usize; 16], usize, usize) {
    let mut offs = [0usize; 16];
    if read_len == 0 {
        return (offs, 0, 0);
    }
    if read_len <= 64 {
        return (offs, 1, read_len);
    }
    if read_len <= 1024 {
        let mut count = 0usize;
        let mut pos = 0usize;
        while pos + 64 <= read_len && count < 15 {
            offs[count] = pos;
            count += 1;
            pos += 64;
        }
        let tail = read_len - 64;
        if count == 0 || offs[count - 1] != tail {
            offs[count] = tail;
            count += 1;
        }
        return (offs, count, 64);
    }
    let last = read_len - 64;
    for (i, slot) in offs.iter_mut().enumerate() {
        *slot = (i * last) / 15;
    }
    offs[0] = 0;
    offs[8] = last / 2;
    offs[15] = last;
    (offs, 16, 64)
}

/// Hashes texture descriptor words + up to 16 deterministic 64-byte slices read
/// straight from the title's memory via [`crate::host::read_into`] into a stack
/// buffer (kept for unit tests).
#[cfg(test)]
pub(crate) fn probe_key(
    desc_words: &[u32],
    first_mip: u32,
    mip_count: u32,
    memory: usize,
    read_len: usize,
    staging_size: usize,
) -> Option<ProbeKey> {
    if memory == 0 || read_len == 0 || staging_size == 0 {
        return None;
    }
    let (offs, count, slice_len) = sample_offsets(read_len);
    if count == 0 || slice_len == 0 {
        return None;
    }

    let mut hasher = blake3::Hasher::new();
    hasher.update(b"victory-texstore-key-v1");
    hasher.update(&first_mip.to_le_bytes());
    hasher.update(&mip_count.to_le_bytes());
    hasher.update(&(read_len as u64).to_le_bytes());
    hasher.update(&(staging_size as u64).to_le_bytes());
    hasher.update(&(desc_words.len() as u32).to_le_bytes());
    for &w in desc_words {
        hasher.update(&w.to_le_bytes());
    }

    // Bytes are in the title's tiled texture memory `[memory .. memory + read_len)`.
    // Each sampled 64-byte slice is fault-safely copied once into `buf` on the stack
    // solely to feed BLAKE3.
    let mut buf = [0u8; 64];
    for &off in &offs[..count] {
        let addr = memory.checked_add(off)? as *const u8;
        let dst = &mut buf[..slice_len];
        if !crate::host::read_into(addr, dst) {
            return None;
        }
        hasher.update(&(off as u64).to_le_bytes());
        hasher.update(dst);
    }

    let digest = hasher.finalize();
    let b = digest.as_bytes();
    let lo = u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
    let hi = u64::from_le_bytes([b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]]);
    let fp = u64::from_le_bytes([b[16], b[17], b[18], b[19], b[20], b[21], b[22], b[23]]);
    Some(ProbeKey {
        key: (lo, hi),
        fingerprint: if fp == 0 { 1 } else { fp },
    })
}

/// Reads cached detiled bytes for `key` directly into `dst_upload_ptr`
/// (`D3D12_HEAP_TYPE_UPLOAD`).
#[cfg(test)]
pub(crate) fn load_into_upload(key: (u64, u64), dst_upload_ptr: *mut u8, dst_size: usize) -> bool {
    let Some(store) = STORE.get() else {
        return false;
    };
    store.load_into(key, None, dst_upload_ptr, dst_size)
}

/// Reads cached detiled bytes for `probed` directly into `dst_upload_ptr`
/// (`D3D12_HEAP_TYPE_UPLOAD`), verifying both the 128-bit key and 64-bit fingerprint.
pub(crate) fn load_probed_into_upload(
    probed: ProbeKey,
    dst_upload_ptr: *mut u8,
    dst_size: usize,
) -> bool {
    let Some(store) = STORE.get() else {
        return false;
    };
    store.load_into(probed.key, Some(probed.fingerprint), dst_upload_ptr, dst_size)
}

/// True when `probed` is not yet cached and the store has capacity to save `size` bytes.
pub(crate) fn wants_save(probed: ProbeKey, size: usize) -> bool {
    let Some(store) = STORE.get() else {
        return false;
    };
    store.wants_save(probed.key, size)
}

/// Borrows a system-RAM buffer of `size` bytes from the bounded pool so CPU
/// detiling can write into cached RAM, copy once to `D3D12_HEAP_TYPE_UPLOAD`,
/// and pass the buffer to [`submit_save`] without ever reading back from upload memory.
pub(crate) fn take_buffer(size: usize) -> Option<Vec<u8>> {
    STORE.get()?.take_buffer(size)
}

/// Hands a detiled system-RAM buffer to the background E-core writer via
/// `try_send`. Never blocks the calling upload thread.
pub(crate) fn submit_save(probed: ProbeKey, buf: Vec<u8>) {
    if let Some(store) = STORE.get() {
        store.submit_save(probed.key, probed.fingerprint, buf);
    }
}

/// Returns an unused system-RAM buffer to the bounded pool when detiling aborted.
pub(crate) fn return_buffer(mut buf: Vec<u8>) {
    if let Some(store) = STORE.get() {
        store.recycle_buffer(&mut buf);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_save_and_load_into_upload() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("textures");
        let store = Store::open(dir.clone(), 64 << 20, false).unwrap();

        let source_tiled: Vec<u8> = (0..32_768usize)
            .map(|i| ((i.wrapping_mul(131).wrapping_add(17)) & 0xff) as u8)
            .collect();
        let desc_words = [2u32, 256, 256, 1, 8, 71, 1, 0, 0, 0, 0, 0, 0, 0];
        let probed = probe_key(
            &desc_words,
            0,
            8,
            source_tiled.as_ptr() as usize,
            source_tiled.len(),
            65_536,
        )
        .expect("mapped synthetic buffer yields key");

        let payload: Vec<u8> = (0..65_536usize)
            .map(|i| ((i.wrapping_mul(73).wrapping_add(9)) & 0xff) as u8)
            .collect();

        let mut data_out = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(dir.join(DATA_FILE))
            .unwrap();
        let mut index_out = OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(dir.join(INDEX_FILE))
            .unwrap();
        let mut next_offset = 0u64;
        let zero_pad = [0u8; ALIGN as usize];
        store.write_one(
            &mut data_out,
            &mut index_out,
            &mut next_offset,
            &zero_pad,
            SaveJob {
                key: probed.key,
                fingerprint: probed.fingerprint,
                buf: payload.clone(),
            },
        );
        assert_eq!(next_offset, 65_536);

        let mut simulated_upload = vec![0u8; payload.len()];
        assert!(store.load_into(
            probed.key,
            Some(probed.fingerprint),
            simulated_upload.as_mut_ptr(),
            simulated_upload.len(),
        ));
        assert_eq!(simulated_upload, payload);

        // Re-opening from disk recovers the exact entry and bytes.
        let reopened = Store::open(dir.clone(), 64 << 20, false).unwrap();
        let mut second_upload = vec![0u8; payload.len()];
        assert!(reopened.load_into(
            probed.key,
            Some(probed.fingerprint),
            second_upload.as_mut_ptr(),
            second_upload.len(),
        ));
        assert_eq!(second_upload, payload);

        let stats = preload_cache(&dir);
        assert_eq!(stats.entries, 1);
        assert_eq!(stats.preloaded_bytes, 65_536);
    }

    #[test]
    fn torn_tail_index_ignored() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("textures");
        std::fs::create_dir_all(&dir).unwrap();

        let good_payload = vec![0x5au8; 20_000];
        let aligned_len = align_up(good_payload.len() as u64) as usize;
        let mut disk_data = good_payload.clone();
        disk_data.resize(aligned_len, 0);
        std::fs::write(dir.join(DATA_FILE), &disk_data).unwrap();

        let good_key = (0x1122_3344_5566_7788u64, 0x99aa_bbcc_ddee_ff00u64);
        let good_rec = IndexRecord::new(good_key, 0, good_payload.len() as u32, 0x1234_5678);

        // Record pointing past end of textures-data.bin.
        let past_end_key = (0xdead_beef_u64, 0xcafe_f00d_u64);
        let past_end_rec = IndexRecord::new(past_end_key, aligned_len as u64, 32_768, 0x9999);

        // Record with corrupted checksum.
        let bad_crc_key = (0x4242_u64, 0x2424_u64);
        let mut bad_crc_rec = IndexRecord::new(bad_crc_key, 0, 4096, 0x7777);
        bad_crc_rec.checksum ^= 0xffff_ffff;

        let mut index_bytes = Vec::new();
        index_bytes.extend_from_slice(&good_rec.as_bytes());
        index_bytes.extend_from_slice(&past_end_rec.as_bytes());
        index_bytes.extend_from_slice(&bad_crc_rec.as_bytes());
        // Torn 19-byte trailing write from an interrupted process exit.
        index_bytes.extend_from_slice(&[0xabu8; 19]);
        std::fs::write(dir.join(INDEX_FILE), &index_bytes).unwrap();

        let store = Store::open(dir.clone(), 64 << 20, false).unwrap();
        assert_eq!(store.entries.read().unwrap().len(), 1);

        let mut dst = vec![0u8; good_payload.len()];
        assert!(store.load_into(good_key, Some(0x1234_5678), dst.as_mut_ptr(), dst.len()));
        assert_eq!(dst, good_payload);

        let mut bad_dst = vec![0u8; 32_768];
        assert!(!store.load_into(past_end_key, None, bad_dst.as_mut_ptr(), bad_dst.len()));
        assert!(!store.load_into(bad_crc_key, None, bad_dst.as_mut_ptr(), 4096));

        let (count, warmed) = prepare_and_warm(&dir, tmp.path()).unwrap();
        assert_eq!(count, 1);
        assert_eq!(warmed, aligned_len as u64);
        // Torn 19-byte tail was trimmed to a clean 48-byte multiple.
        assert_eq!(std::fs::metadata(dir.join(INDEX_FILE)).unwrap().len() % 48, 0);
    }

    #[test]
    fn preload_limit_respects_override_and_default() {
        assert_eq!(preload_limit_from(None, 2 << 30), 2 << 30);
        assert_eq!(preload_limit_from(Some("0"), 2 << 30), 0);
        assert_eq!(preload_limit_from(Some("16"), 2 << 30), 16 << 30);
        assert_eq!(preload_limit_from(Some("invalid"), 4 << 30), 4 << 30);
    }

    #[test]
    fn disabled_when_switch_zero() {
        assert!(!enabled_from(Some("0"), false));
        assert!(!enabled_from(Some("0"), true));
        assert!(!enabled_from(Some(" 0 "), true));
        assert!(!enabled_from(None, false));
        assert!(enabled_from(None, true));
        assert!(enabled_from(Some("1"), false));
        assert!(enabled_from(Some("1"), true));
    }
}
