//! PC-native CPU and discrete-GPU execution pipeline (`VICTORY_PC_PIPELINE=1`).
//!
//! Why this module exists: the title was authored for a fixed-frequency console
//! with 8 symmetric cores and a single unified memory pool shared by CPU and GPU.
//! A modern gaming PC instead combines:
//! - asymmetric / hybrid CPU topologies (P-cores + E-cores or multi-CCD layouts)
//!   under a preemptive desktop scheduler; and
//! - a discrete GPU connected across PCIe, with a hard local VRAM budget enforced
//!   by WDDM paging (`QueryVideoMemoryInfo`).
//!
//! Where the bytes are, and who moves them:
//! - Hot GPU-read/GPU-written structures (`by_address` ray-tracing BVH arenas,
//!   `>= 64 KiB` title buffers, active `4 MiB` world allocator windows, render
//!   targets, and DLSS/MFG surfaces) are budgeted so their card copies stay in
//!   local GDDR VRAM (`D3D12_HEAP_TYPE_DEFAULT`), with pageable `VirtualAlloc`
//!   CPU mirrors (`CardCpu::Private`) instead of `L0` PCIe custom heaps.
//!   Changed CPU pages move once (`CardCpu::Private` -> upload -> card), and GPU
//!   passes read and write them in place on the card without crossing PCIe.
//! - Streamed title textures (`KINDS[1]`) are governed by a tiered soft sweep
//!   target and a whole-card headroom guard below the DXGI budget, so first
//!   uploads never push `DEFAULT` heaps over budget or crowd ray-tracing arenas
//!   into PC shared memory.
//! - Command-list recording (`list::thin`), dynamic descriptor allocation
//!   (`descriptor::slots`), and submission/landing (`queue::behind`, `host`)
//!   are decoupled so `victory-list-*` workers never block on GPU fences or hold
//!   `host.submitted` against `victory-submit`.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

/// Whether the PC-native CPU and GPU pipeline adaptations are active
/// (`VICTORY_PC_PIPELINE=1`; off when unset or `0` so default legacy behavior
/// is unchanged).
pub(crate) fn on() -> bool {
    crate::asked_for!("VICTORY_PC_PIPELINE")
}

/// Discrete GPU local-VRAM tier derived from DXGI's reported local budget.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VramTier {
    /// `<= 8.5 GiB` local budget (8 GB cards).
    Tight8Gb,
    /// `<= 12.5 GiB` local budget (10-12 GB cards, e.g. RTX 4070 / 5070).
    Mid12Gb,
    /// `<= 16.5 GiB` local budget (16 GB cards).
    High16Gb,
    /// `> 16.5 GiB` local budget (20-32+ GB cards).
    Ultra24GbPlus,
}

/// Partitioned discrete-VRAM plan (in bytes) for a given local DXGI budget.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct VramPlan {
    pub(crate) tier: VramTier,
    /// Minimum local-VRAM margin kept below DXGI `budget` when admitting
    /// optional new texture heap blocks (`room_for_first_upload`), before
    /// adding any active ray-tracing arena reserve.
    pub(crate) whole_card_margin_bytes: u64,
    /// Soft byte target for title-filled host textures (`KINDS[1]`): idle copies
    /// above this target are swept first without ever refusing active draws.
    pub(crate) soft_texture_bytes: u64,
    /// Hard byte ceiling on `DEFAULT`-heap texture copies (`KINDS[1]`) admitted
    /// over `room_line` via `first_upload_decision`, keeping streamed mips from
    /// pushing 8-12 GB cards past their DXGI local budget into WDDM paging.
    pub(crate) max_texture_bytes: u64,
    /// Idle milliseconds after which texture copies above `soft_texture_bytes`
    /// become eligible for sweeping.
    pub(crate) soft_idle_ms: u64,
    /// Minimum KiB size for title buffers admitted onto `DEFAULT` VRAM (`card_for`).
    pub(crate) card_buffers_min_kb: u64,
    /// Maximum MiB of `DEFAULT`-heap copies for shader-written title buffers
    /// (`CARD_BYTES[0]`) so ray-tracing arenas are never crowded into PCIe RAM.
    pub(crate) card_buffers_max_mb: u64,
    /// Maximum MiB of `DEFAULT`-heap copies for active `4 MiB` title memory
    /// windows (`WINDOW_CARD_BYTES`) so vertex/index/meshlet/constant reads stay
    /// in local VRAM instead of crossing PCIe from `L0`.
    pub(crate) window_card_mb: u64,
    /// Share of DXGI local `budget` (percent) up to which active windows may
    /// take `DEFAULT` VRAM once target and buffer reserves settle.
    pub(crate) window_card_percent: u64,
    /// Idle milliseconds after which unreferenced card-backed windows release
    /// their `WINDOW_CARD_BYTES` slot for active world windows.
    pub(crate) window_idle_ms: u64,
    /// Bytes reserved in the texture queue for `by_address` ray-tracing arenas
    /// not yet allocated when `VICTORY_RT_NATIVE=1`.
    pub(crate) rt_arena_reserve_bytes: u64,
}

impl VramPlan {
    /// Pure discrete-VRAM tier classification from `budget_mb` (`0` = unknown).
    pub(crate) const fn tier_for_budget_mb(budget_mb: u64) -> VramTier {
        if budget_mb > 0 && budget_mb <= 8_704 {
            VramTier::Tight8Gb
        } else if budget_mb > 0 && budget_mb <= 12_800 {
            VramTier::Mid12Gb
        } else if budget_mb > 0 && budget_mb <= 16_896 {
            VramTier::High16Gb
        } else {
            VramTier::Ultra24GbPlus
        }
    }

    /// Pure discrete-VRAM partition for `tier` and whether native GPU ray tracing
    /// (`rt_native`) is enabled.
    pub(crate) const fn for_tier(tier: VramTier, rt_native: bool) -> Self {
        const MIB: u64 = 1 << 20;
        match tier {
            VramTier::Tight8Gb => Self {
                tier,
                whole_card_margin_bytes: 512 * MIB,
                soft_texture_bytes: if rt_native { 1_408 * MIB } else { 1_920 * MIB },
                max_texture_bytes: if rt_native { 2_048 * MIB } else { 2_816 * MIB },
                soft_idle_ms: 2_500,
                card_buffers_min_kb: 256,
                card_buffers_max_mb: if rt_native { 768 } else { 1_152 },
                window_card_mb: 512,
                window_card_percent: 82,
                window_idle_ms: 10_000,
                rt_arena_reserve_bytes: if rt_native { 1_024 * MIB } else { 0 },
            },
            // 10-12 GB cards (DXGI budget ~9,500-11,175 MiB):
            // - run 20261201-190622 vs 20261201-184621 proved `card_buffers_min_kb=64`
            //   saves ~35 ms on the GPU and ~25 ms on the CPU, and runs 20261201-193505
            //   and 20261201-205512 measured 1,240-1,262 MiB total >= 64 KiB title
            //   buffers (`card_buffers_max_mb >= 1,312` holds all of them in GDDR VRAM
            //   with 0.0 ms CPU snapshots).
            // - run 20261202-154512 (`VICTORY_RT_HW=native-card`) measured 1,185 MiB in
            //   card buffer copies, 512 MiB in window card sides, and 1,610 MiB in active
            //   texture copies, while cumulative streamed textures (3,677 MiB) pushed
            //   DXGI `used` to 10,143 / 10,634 MiB. Setting `whole_card_margin_bytes` to
            //   1,024 MiB and `soft`/`max_texture_bytes` to 1,536 / 1,920 MiB keeps all
            //   1,280 MiB of >= 64 KiB buffers + 640 MiB active windows + DXR structures
            //   in GDDR7 VRAM with > 1 GiB of headroom so WDDM never spills to system RAM.
            VramTier::Mid12Gb => Self {
                tier,
                whole_card_margin_bytes: if rt_native { 1_024 * MIB } else { 896 * MIB },
                soft_texture_bytes: if rt_native { 1_536 * MIB } else { 2_048 * MIB },
                max_texture_bytes: if rt_native { 1_920 * MIB } else { 2_688 * MIB },
                soft_idle_ms: if rt_native { 2_000 } else { 3_000 },
                card_buffers_min_kb: 64,
                card_buffers_max_mb: if rt_native { 1_280 } else { 1_408 },
                window_card_mb: if rt_native { 640 } else { 1_408 },
                window_card_percent: if rt_native { 86 } else { 90 },
                window_idle_ms: 5_000,
                rt_arena_reserve_bytes: if rt_native { 1_152 * MIB } else { 0 },
            },
            VramTier::High16Gb => Self {
                tier,
                whole_card_margin_bytes: 640 * MIB,
                soft_texture_bytes: if rt_native { 3_840 * MIB } else { 4_864 * MIB },
                max_texture_bytes: if rt_native { 5_632 * MIB } else { 7_168 * MIB },
                soft_idle_ms: 4_000,
                card_buffers_min_kb: 64,
                card_buffers_max_mb: 2_048,
                window_card_mb: if rt_native { 2_048 } else { 3_840 },
                window_card_percent: 92,
                window_idle_ms: 20_000,
                rt_arena_reserve_bytes: if rt_native { 1_536 * MIB } else { 0 },
            },
            VramTier::Ultra24GbPlus => Self {
                tier,
                whole_card_margin_bytes: 768 * MIB,
                soft_texture_bytes: 8_192 * MIB,
                max_texture_bytes: u64::MAX,
                soft_idle_ms: 5_000,
                card_buffers_min_kb: 64,
                card_buffers_max_mb: 6_144,
                window_card_mb: 6_144,
                window_card_percent: 93,
                window_idle_ms: 30_000,
                rt_arena_reserve_bytes: if rt_native { 2_048 * MIB } else { 0 },
            },
        }
    }

    /// Pure discrete-VRAM partition for `budget_bytes` (`0` = unknown) and
    /// whether native GPU ray tracing (`rt_native`) is enabled.
    pub(crate) const fn for_budget(budget_bytes: u64, rt_native: bool) -> Self {
        Self::for_tier(Self::tier_for_budget_mb(budget_bytes >> 20), rt_native)
    }
}

/// Pins the adapter's tier budget to the highest DXGI local budget seen so far.
/// WDDM briefly dips `QueryVideoMemoryInfo` during commit bursts (run
/// 20261130-224617 dipped from 11,175 MB to 8,309 MB for 2.5 s at world load,
/// which previously downgraded `Mid12Gb` to `Tight8Gb` and stranded active
/// world windows in PCIe RAM). Callers that check current headroom still compare
/// `used` against the live DXGI `budget`.
fn stabilize_budget(peak: &AtomicU64, budget_bytes: Option<u64>) -> u64 {
    match budget_bytes {
        Some(b) if b > 0 => peak.fetch_max(b, Ordering::Relaxed).max(b),
        _ => peak.load(Ordering::Relaxed),
    }
}

/// Cached [`VramPlan`] for the active adapter, when [`on`] is enabled.
pub(crate) fn vram_plan(budget_bytes: Option<u64>, rt_native: bool) -> Option<VramPlan> {
    if !on() {
        return None;
    }
    static PEAK_BUDGET: AtomicU64 = AtomicU64::new(0);
    let stable = stabilize_budget(&PEAK_BUDGET, budget_bytes);
    let plan = VramPlan::for_budget(stable, rt_native);
    static LOGGED: std::sync::Once = std::sync::Once::new();
    if stable > 0 {
        LOGGED.call_once(|| {
            tracing::info!(
                tier = ?plan.tier,
                budget_mb = stable >> 20,
                rt_native,
                whole_card_margin_mb = plan.whole_card_margin_bytes >> 20,
                soft_texture_mb = plan.soft_texture_bytes >> 20,
                max_texture_mb = if plan.max_texture_bytes == u64::MAX { 0 } else { plan.max_texture_bytes >> 20 },
                card_buffers_min_kb = plan.card_buffers_min_kb,
                card_buffers_max_mb = plan.card_buffers_max_mb,
                window_card_mb = plan.window_card_mb,
                window_card_percent = plan.window_card_percent,
                window_idle_ms = plan.window_idle_ms,
                rt_arena_reserve_mb = plan.rt_arena_reserve_bytes >> 20,
                "PC discrete-VRAM pipeline plan active (VICTORY_PC_PIPELINE=1)"
            );
        });
    }
    Some(plan)
}

/// PC CPU core-scheduling parameters derived from logical processor count and
/// hybrid efficiency classes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CpuPlan {
    /// Number of `victory-list-*` worker threads for `VICTORY_THIN=1`.
    pub(crate) thin_threads: usize,
    /// Number of threads used for parallel title-memory refreshes (`shadow::wide`).
    pub(crate) wide_threads: usize,
    /// Stream batch size in `u64` words before handing a chunk to a worker.
    pub(crate) thin_chunk_words: usize,
    /// Poll interval in microseconds when `victory-submit` waits on a CPU-written
    /// memory value without an explicit wake.
    pub(crate) submit_poll_us: u64,
    /// Whether the CPU has slower efficiency cores (`EfficiencyClass < max`)
    /// suitable for background compilation and deferred object drops.
    pub(crate) has_efficiency_cores: bool,
}

impl CpuPlan {
    /// Pure CPU pipeline sizing from `(logical_processors, fast_processors)`.
    /// `fast_processors == 0` or `== logical_processors` means uniform cores.
    pub(crate) const fn for_topology(logical_processors: usize, fast_processors: usize) -> Self {
        let has_efficiency = fast_processors > 0 && fast_processors < logical_processors;
        let fast_threads = if has_efficiency { fast_processors } else { logical_processors };
        // Scale list-translation workers to half the logical processors (e.g.
        // 10 workers on a 20-thread i5-13600K, 8 on 16-thread, 12 on 24+ threads)
        // so list bursts drain without starving the title's simulation threads.
        let half = logical_processors / 2;
        let thin_threads = if half < 6 {
            6
        } else if half > 12 {
            12
        } else {
            half
        };
        // With `VICTORY_WAIT_SPIN=150` keeping fork-join straggler waits at
        // ~2.5 ms (run 20261202-175121), using 3/4 of fast threads (clamped to
        // 4..=12; e.g. 9 of 12 P-core threads on i5-13600K) gives 50% more
        // parallel throughput for the 61.5 ms/frame of `shadow::wide` buffer
        // refreshes while leaving 3 P-core threads + E-cores free.
        let wide_raw = fast_threads * 3 / 4;
        let wide_threads = if wide_raw < 4 {
            4
        } else if wide_raw > 12 {
            12
        } else {
            wide_raw
        };
        Self {
            thin_threads,
            wide_threads,
            // 4,096 words (32 KiB, fitting comfortably in L1d) reduces `READY`
            // queue lock + condvar handoffs by 4x compared to 1,024 words.
            thin_chunk_words: 4096,
            submit_poll_us: 250,
            has_efficiency_cores: has_efficiency,
        }
    }
}

/// Detected [`CpuPlan`] for this machine.
pub(crate) fn cpu_plan() -> &'static CpuPlan {
    static PLAN: OnceLock<CpuPlan> = OnceLock::new();
    PLAN.get_or_init(|| {
        let sets = crate::cores::cpu_sets();
        let total = sets.len().max(std::thread::available_parallelism().map_or(8, |n| n.get()));
        let best = sets.iter().map(|s| s.1).max().unwrap_or(0);
        let fast = sets.iter().filter(|s| s.1 == best).count();
        let plan = CpuPlan::for_topology(total, fast);
        if on() {
            tracing::info!(
                logical = total,
                fast = if plan.has_efficiency_cores { fast } else { total },
                thin_threads = plan.thin_threads,
                wide_threads = plan.wide_threads,
                thin_chunk_words = plan.thin_chunk_words,
                submit_poll_us = plan.submit_poll_us,
                hybrid = plan.has_efficiency_cores,
                "PC CPU pipeline plan active (VICTORY_PC_PIPELINE=1)"
            );
        }
        plan
    })
}

/// Efficiency-core CPU set IDs (`EfficiencyClass < max`), empty on uniform CPUs.
pub(crate) fn efficiency_cpu_sets(sets: &[(u32, u8, u8, u8)]) -> Vec<u32> {
    let Some(best) = sets.iter().map(|s| s.1).max() else {
        return Vec::new();
    };
    let slow: Vec<u32> = sets.iter().filter(|s| s.1 < best).map(|s| s.0).collect();
    if slow.len() == sets.len() {
        Vec::new()
    } else {
        slow
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vram_plan_tiers_match_discrete_gpu_budgets() {
        const MIB: u64 = 1 << 20;
        let p8 = VramPlan::for_budget(7_200 * MIB, true);
        assert_eq!(p8.tier, VramTier::Tight8Gb);
        assert_eq!(p8.card_buffers_min_kb, 256);
        assert_eq!(p8.card_buffers_max_mb, 768);
        assert_eq!(p8.window_card_mb, 512);
        assert_eq!(p8.window_card_percent, 82);
        assert_eq!(p8.window_idle_ms, 10_000);
        assert_eq!(p8.rt_arena_reserve_bytes, 1_024 * MIB);

        // RTX 5070 / 4070 SUPER class (~10,180-11,200 MiB DXGI budget).
        let p12_rt = VramPlan::for_budget(10_437 * MIB, true);
        assert_eq!(p12_rt.tier, VramTier::Mid12Gb);
        assert_eq!(p12_rt.whole_card_margin_bytes, 1_024 * MIB);
        assert_eq!(p12_rt.soft_texture_bytes, 1_536 * MIB);
        assert_eq!(p12_rt.max_texture_bytes, 1_920 * MIB);
        assert_eq!(p12_rt.soft_idle_ms, 2_000);
        assert_eq!(p12_rt.card_buffers_min_kb, 64);
        assert_eq!(p12_rt.card_buffers_max_mb, 1_280);
        assert_eq!(p12_rt.window_card_mb, 640);
        assert_eq!(p12_rt.window_card_percent, 86);
        assert_eq!(p12_rt.window_idle_ms, 5_000);
        assert_eq!(p12_rt.rt_arena_reserve_bytes, 1_152 * MIB);

        let p12_no_rt = VramPlan::for_budget(10_183 * MIB, false);
        assert_eq!(p12_no_rt.tier, VramTier::Mid12Gb);
        assert_eq!(p12_no_rt.rt_arena_reserve_bytes, 0);
        assert_eq!(p12_no_rt.whole_card_margin_bytes, 896 * MIB);
        assert_eq!(p12_no_rt.soft_texture_bytes, 2_048 * MIB);
        assert_eq!(p12_no_rt.max_texture_bytes, 2_688 * MIB);
        assert_eq!(p12_no_rt.soft_idle_ms, 3_000);
        assert_eq!(p12_no_rt.card_buffers_min_kb, 64);
        assert_eq!(p12_no_rt.card_buffers_max_mb, 1_408);
        assert_eq!(p12_no_rt.window_card_mb, 1_408);
        assert_eq!(p12_no_rt.window_card_percent, 90);
        assert_eq!(p12_no_rt.window_idle_ms, 5_000);

        let p16_rt = VramPlan::for_budget(15_200 * MIB, true);
        assert_eq!(p16_rt.tier, VramTier::High16Gb);
        assert_eq!(p16_rt.card_buffers_min_kb, 64);
        assert_eq!(p16_rt.card_buffers_max_mb, 2_048);
        assert_eq!(p16_rt.window_card_mb, 2_048);
        assert_eq!(p16_rt.window_card_percent, 92);
        assert_eq!(p16_rt.window_idle_ms, 20_000);

        let p16_no_rt = VramPlan::for_budget(15_200 * MIB, false);
        assert_eq!(p16_no_rt.window_card_mb, 3_840);

        let p24 = VramPlan::for_budget(23_000 * MIB, true);
        assert_eq!(p24.tier, VramTier::Ultra24GbPlus);
        assert_eq!(p24.card_buffers_min_kb, 64);
        assert_eq!(p24.card_buffers_max_mb, 6_144);
        assert_eq!(p24.window_card_mb, 6_144);
        assert_eq!(p24.window_card_percent, 93);
        assert_eq!(p24.window_idle_ms, 30_000);
    }

    #[test]
    fn cpu_plan_scales_for_hybrid_and_uniform_processors() {
        // 20-thread hybrid (6 P-cores / 12 threads + 8 E-cores / 8 threads).
        let hybrid = CpuPlan::for_topology(20, 12);
        assert!(hybrid.has_efficiency_cores);
        assert_eq!(hybrid.wide_threads, 9);
        assert_eq!(hybrid.thin_threads, 10);
        assert_eq!(hybrid.thin_chunk_words, 4096);
        assert_eq!(hybrid.submit_poll_us, 250);

        // 16-thread uniform processor.
        let uniform = CpuPlan::for_topology(16, 16);
        assert!(!uniform.has_efficiency_cores);
        assert_eq!(uniform.wide_threads, 12);
        assert_eq!(uniform.thin_threads, 8);

        // 8-thread quad-core clamps up to 6 workers; 32-thread clamps at 12.
        assert_eq!(CpuPlan::for_topology(8, 8).thin_threads, 6);
        assert_eq!(CpuPlan::for_topology(32, 32).thin_threads, 12);
    }

    #[test]
    fn efficiency_sets_extract_only_lower_class_processors() {
        let hybrid = vec![
            (100, 1, 0, 0),
            (101, 1, 1, 0),
            (102, 0, 2, 1),
            (103, 0, 3, 2),
        ];
        assert_eq!(efficiency_cpu_sets(&hybrid), vec![102, 103]);

        let uniform = vec![(100, 0, 0, 0), (101, 0, 1, 1)];
        assert!(efficiency_cpu_sets(&uniform).is_empty());
    }
}
