# Upstream pull requests reviewed (base 8f50fc2, upstream main 64d4931)

67 of the upstream repository's open pull requests, read against this fork at 8f50fc2
(which holds all of upstream main, 64d4931): 50 numbered 390 to 521 on 2026-11-27, then
the 17 numbered 527 to 563, every one opened before this crew's first commit (14d9751,
01:00Z on 2026-11-28). This is not all of them. On 2026-11-28 (UTC) 291 were open: the
105 below 390 were not read, nor the 134 above 563, all opened after the crew began. Each
one read was judged by one question: does it remove real per-frame or per-draw cost, fix a
real fault, or lower memory in a way that prevents a crash, on our pipeline (card steps,
flights, in-place memory, parallel submit, sampler tables, pipeline pieces)? Where it
did, the idea was put on our mechanisms rather than the patch taken over them.

Verdicts: **taken** (the patch's change, typed onto our code), **idea re-implemented**
(the same gain done our way), **left** (with the reason), **handed** (to the crew that
owns the code). The commit is the one on the crew branch that carries it; its note
names the pull request and its author.

## What was measured, and what was not

- **No game run was made in this round.** The trial that was to decide the default
  changes (bake pass, unlocked write faults, pool sizes, `VICTORY_WC_BAR`) did not
  take place, so every default stays as it was and no switch has a frame-time figure
  from this PC, for or against. Runs to make, all with the same build and switch file
  (the launcher's fast preset plus `VICTORY_PIPELINE_SAMPLER_TABLE=1`), every switch
  as a `--set` line: two baselines with nothing extra, then
  `VICTORY_BAKE_TEXTURES_MS=0`, `VICTORY_FAULT_UNLOCKED=1`,
  `VICTORY_THIN_THREADS=12` with `VICTORY_UNDER_THREADS=8`, and `VICTORY_WC_BAR=1`.
  A switch wins when the median ms/frame of its in-world frame lines is at least 5 %
  below both baselines with no new error line. The fault split for
  `VICTORY_FAULT_UNLOCKED` is printed only by a diagnostics build.
- **The three hot-path ports (469, 444, 448) rest on equivalence tests and benches.**
  They have no switch, and a build of 8f50fc2 has another translator hash and so
  another state of the shader cache, so they were not timed against a base build. A
  diagnostics run before and after would settle what they give a frame.
- **The second pass's four ports (563, 558, 559, 560) rest on tests too.** 560's test
  fails without the change and matches the console on the 5090; 559's RDNA form ran on
  the 5090 and WARP (no AMD card here, so the crash it avoids was not seen); 558's choice
  is a unit test (no driver override was set); 563's command form was tried in Windows
  PowerShell on a scratch folder named with a typographic apostrophe, where the old
  quoted form stops with "The string is missing the terminator".
- **Runs to add to the trial above**, each a `--set` line against the same baselines:
  `VICTORY_TEXTURE_CATCHUP=1` with `VICTORY_TEXTURE_STAGE_MS=24` and
  `VICTORY_TEXSPK_PASS_MS=16` (532), `VICTORY_CARD_AWAKE=0` (542). A release profile with
  `lto = "thin"` and `codegen-units = 1` (537) needs two builds and the same pair of runs.
- The older kept logs were started by the development script with ray tracing on;
  they are used below only for counts (refusals, passes, pages), never as a
  frame-time baseline.

## The pull requests

| PR | Author | Verdict | Reason | Commit |
|---|---|---|---|---|
| 563 | ghptc | taken | The F1 restart's paths reach the new PowerShell as environment values, not inside its source: a typographic apostrophe in a folder name ends a quoted string in PowerShell, so the restart never came however the plain `'` was doubled. The new console starts in the launcher's own folder (the title may change its own), and the script makes `-Exe` whole before it changes folder. It does not touch our 511 port (03d681f): the kept names and the restart's arguments are separate. Its menu test, which starts PowerShell from the test binary, is left. Merged with the fixes branch, whose restart carries the start's options and `--set` lines (`carried`) and quotes every value with each quote PowerShell knows doubled, U+2018 to U+201B included, the paths stay quoted that way (the `--set` lines have to be in the source anyway) and the folder part is what remains of this port. | a5f2f34 |
| 560 | kibagami-nc | taken | The loop retry of a wave64 program is given only when it fits a 32-lane host: one that still asked for 64 lanes threw away the first lowering's named blocks, `widen` stopped at 64 and the program was refused, on NVIDIA too (upstream issue 539, the scene under water; the heap defragmentation's relocations). Its wave64 test is taken and fails without the change; its LDS loop tests are left. The launcher's leave-out of the defragmentation stays until a run shows the program safe. | e8f3757 |
| 559 | BackseatDrivers-Unbound | idea re-implemented | A buffer's size asked through a non-uniform handle of its own, where AMD's compiler crashed the game on ten compute programs (RX 9060 XT and 9070 XT). Done on an AMD RDNA host only (`set_host_rdna`, with the host's kind in `host_settings` for the cache's key), so NVIDIA's translations are unchanged: the patch changed every host's and was not tried on NVIDIA. | 34b5779 |
| 558 | jhon17parizotto-byte | idea re-implemented | A driver-side DLSS override answers every mode with its own optimal size, so a 1280x720 scene fit no mode and the picture was black. Ours asks the modes' ranges only when no optimal size holds the render, so every render a mode is found for today keeps its mode; the patch offered a mode's most whenever its optimal was smaller, which can move renders between modes. `VICTORY_DLSS_RANGE=0` as before. Its frame generation log lines are left. | 45f4063 |
| 555 | regiumlepidi | left (ours does it) | The host device already goes on the card with the most memory of its own, or the one `VICTORY_ADAPTER` names (`hardware_adapter`), not Windows' first adapter, and Streamline's adapter query uses the same choice. | |
| 550 | kibagami-nc | left | A code table that starts after the instructions: off by default, and the author's own A/B with it on shows a program reading below the new start (18-19 ms of card time a frame became 76-224 ms on an RTX 3080 Ti). The Xid 13 it aims at was not seen here: no device removal in the 38 kept logs of the 5090. | |
| 548 | vilanx | left (ours does it) | The counting allocator is built only with diagnostics here: `copystat` is `cfg(feature = "diagnostics")` in `crates/victory-gpu/src/lib.rs`. | |
| 546 | gilmarcs | left | An Intel Arc hang workaround (a rest pipeline after a mesh pipeline): no effect off Intel, but it adds an atomic swap to every recording call on every card and 295 lines across `draw.rs`, `host.rs` and `list.rs`, which other crews are changing. For after the merge, if Arc is to be supported. | |
| 543 | fladit123 | left | Best-fit texture pool placement: off by default, memory only, with no in-game figure; the author measured slower allocation under the pool's lock and more heap in 44 of 70 traces. A 32 GB card does not run the pool short. | |
| 542 | M4gnif1cus | left for now | `VICTORY_CARD_AWAKE=0` in the launchers: measured on another fork, on a laptop whose CPU and card share cooling. Ours was set from a replay of a captured frame (30 ms sent in one go took 38-40 ms with the card's clocks let down). In the trial list above. | |
| 541 | Remorc-e | left | Interface layout at the 1440p output, by patching the title's settings store through code in its padding and a larger interface pool: a layout fault, not performance, in `native_1440p.rs`, which the wide output uses too. For whoever owns that patch; it costs a 4K interface layer. | |
| 538 | kibagami-nc | left | Page mappings that cannot be served leave memory as it was. The warning it acts on (an unknown page) is in none of the 38 kept logs, and its look-ahead for batched copies adds a pass with a hash map under the physical lock on every call. Its first part (look the pages up before the unmapping in `XMemMapPhysicalPages`) costs nothing and is the one to take if the warning ever shows. | |
| 537 | hqjake | left | (a) The allocator gate is ours already (548). (b) `panic = "abort"` would end the process where the pipeline workers, the send thread and the landing catch a panic (3b66ddb). (c) `target-cpu=x86-64-v3` drops every CPU without AVX2, where ours checks for it at run time. (d) Thin LTO and one codegen unit: unmeasured, in the trial list. (e) The cache's single flight is load-time only: each shader is translated once under its own `OnceLock`. | |
| 534 | Wiktorxd-1 | left | (a) A NaN-safe composer clamp: a picture change (NaN shown white instead of black) on a pass ours has rewritten. (b) Every pixel shader's float colour held to +-65024, on by default: it would also clamp `R32_FLOAT` targets that hold more than colour. The cause is ours, where 16-bit float stands in for R9G9B9E5 (`resource.rs`); a clamp belongs to those targets only. | |
| 532 | henriazz10 | left for now | A larger texture pass budget on cards over 12 GB, catch-up on and a 24 ms stage: default changes measured only at the title screen, and the in-world hand test ran together with 516. In the trial list above. | |
| 530 | flavor1337 | left | The Agility SDK for the unit test binaries, staged by hand: test setup only, no change to a run. | |
| 527 | JoeY54 | left | A DLSS check that reads its output back and times warm calls: a tool of 1,024 lines, no change to a run. | |
| 521 | Wiktorxd-1 | left | The NaN scrub in `raise` is dead code here (`unpack` cannot give NaN, Inf or a negative, and `max` with `pack` already give the same pixel); the room and stage-budget numbers rest on one 12 GB card. | |
| 519 | (handle withheld) | left | A 2,647-line launcher window on an unmerged menu redesign, hooking a launcher script this fork does not use; no performance content. | |
| 516 | henriazz10 | left for now | (a) `VICTORY_FAULT_UNLOCKED` on by default: the mechanism is already ours, off unless asked; not measured here, the PR's own before/after is within noise, and its plain `OnceLock` would drop the switch from `VICTORY_AB`. If a run wins, the default goes in the launcher's settings table. (b) Taking the soft views out of the guards' lock: left, it opens a lost-write race with our default `VICTORY_SOFT_VIEWS=copies`. | |
| 512 | Sorcky1 | taken | One reading of an RTX card's generation and workstation kind from its name, for the frame generation check and the MFG Unlocker offer: a Quadro RTX 5000 no longer counts as an RTX 50, RTX PRO Blackwell and RTX 2000 Ada are known. Our port still reads a name with no space after RTX. Tests only (offers and notices, no frame time). | 3d33ebf |
| 511 | Sorcky1 | taken | `VICTORY_HOME` and `VICTORY_ADAPTER` survive the launcher's clearing: with a home set, caches and saves went to the default folder, and a named card was dropped at the first F1 restart. Saves written in the old place stay read while the home's data folder holds none, and the start says which folders were left behind; nothing is moved. | 03d681f |
| 510 | ghptc | idea re-implemented (part) | Only the kept-name compare without case (Windows names are case-insensitive), with its unit test, folded into the 511 port. Its launcher and save-backup script edits, the README, a new dev-dependency and a test that starts the exe are left. | 03d681f |
| 506 | Quicexo28 | taken (part) | The scalar lowerings of `s_pack_lh_b32_b16`, `s_pack_hh_b32_b16`, `s_bitreplicate_b64_b32` and `s_bfm_b64`, with device tests: over the kept logs they were the refusal of 106, 6 and 14 distinct shaders (68 of 767 untranslated ones in a pipeline-pieces run), dropped with their draws. Its device-method handling (ours sends both methods to pipeline pieces), its root-constants rule (byte 20; our dumps contradict it) and its "SCC unchanged" addition (dead: `writes_scc` already leaves these out) are left. No bench or frame-time figure. | cd368e3 |
| 502 | g25367329-alt | left | Two off-by-default low-spec switches with no description and no measurement; our card buffers already stop at 70 % of the budget, and the trim can let buffers go that are then made again. | |
| 501 | ballsimulation | left | Lazy compares and narrowed flight writes: two off-by-default switches that deliver shader writes up to two frames late. The tree already has the cause-level mechanism for the same 174 MB heap (`VICTORY_PORT_CONSTANTS`, F1 row), never yet run on this PC: trial that first. | |
| 500 | zicrwang | left | Language detection and Chinese overlays: replaces our dot font with GDI text made at each repaint and rewrites the menu; no performance or fault content. | |
| 499 | tiadiff | left for now | Larger thin and under pools for 16+ logical CPUs: no measurement of its own, put in the launcher's settings instead of where the pools read their sizes, turns on `VICTORY_PLACED_ORDER` (tests only behind it), and names the title in a variable. If thin 12 / under 8 wins a run, the defaults scale with `available_parallelism` where the pools start, as the wide threads already do. | |
| 498 | tiadiff | left | Three scratch allocations: two safe parts save tens of microseconds and one 16-byte allocation a submission; the third is on a path that runs only with `VICTORY_LAND=0`. | |
| 497 | tiadiff | left (ours does it) | No repeated wait for a slow pipeline: our `skip_wait` does this and more under the same variable, and the launcher's fast preset turns it on (one 6.5 s window: 8 waits begun, 50 not). Whether plain starts get it by default is the owner's call. | |
| 492 | AsterionXeity | taken | The frame generation launcher script's game-folder search reads folder names literally, so a game in a folder named with `[ ]` is found. Tried in both PowerShells on a scratch folder; the game was not started. | fda4b80 |
| 490 | fromrivertothesea | left | Withdrawn by its author, whose own numbers confirm our default (16.6 fps with the pass, 20.3 without). | |
| 487 | noelmom | taken | A card that makes DLSS Frame Generation frames but was refused by Streamline reads UNAVAILABLE (CHECK HAGS AND LOG) instead of NOT ON THIS CARD. Notice text only. | 5bca1f2 |
| 482 | Dyslex1337 | left | PC layout, mouse look and an F2 page: 1,289 lines that replace our key bindings and rewrite the menu. The title registers no mouse device, so mouse look would have to go through the stand-in pad's right stick; that small part is the one worth keeping if it is ever wanted. | |
| 481 | cloph-dsp | taken | `VICTORY_WC_BAR=1` maps only copies at or past the write-back cutoff that would also get a card side, the rule the write-back is skipped by; it mapped every size and took the write-back from small results (upstream issue 355, patch by MJ26gaming: about 1,450 fewer draws a frame and the fill light gone; submit thread 27.5 to 24.5 ms on an RX 9070 XT). Mode 2 keeps the old behaviour. Off by default; no run on this PC, so no F1 row yet. | cfeec82, e7769dd |
| 480 | superboynick | left | Measurements of a 12 GB laptop card with switches this tree lacks; its "several submissions in flight" is already our default. Lead kept: the single mapping lock (upstream PR 87) needs a wait measurement in a diagnostics run before any port. | |
| 479 | JoeY54 | left | 44 files bundling other pull requests. Its two indirect test fixes come from 425; see there. Scratch given back at landing is memory only and needs proof that nothing reads a landed list's scratch; the idle trim never fires here. | |
| 477 | wildheathen | left | Windows that grow: off by default, memory only, keeps two live copies of the same bytes with shader writes reaching the other a frame late. | |
| 475 | s0ngo73 | left | Its fast-cores switch measured as a loss by its author on our CPU layout (+3.4 % time a draw); the ambient floor is a picture change outside this review. | |
| 473 | mohi0321 | left | Mip streaming under the budget: memory, not time, and no memory fault here; it would halve our kept empty heaps. One line (`!reserved &&` before the placed pool in `host_texture_as`) is worth taking if levels on demand is ever tried. | |
| 471 | cosminn1337 | left | Its cap is backwards for our `room()`; the opposite idea (drop the launcher's frame generation reserve when no backend is live) helps only 8-12 GB cards and is unmeasured. | |
| 470 | docerol | left | Linux notes; nothing for this pipeline. | |
| 469 | HungrySharkNet | idea re-implemented (part 1) | The asked-ahead page ranges of the write-watch journal kept in order, touching ones made one, and looked up by halving at all four readers, where a submission walked the whole list under the journal's lock for each range. The patch searched a list it was still appending to out of order; ours adds in order. Bench, 6,000 lookups over 1,887 ranges: 1.63 ms walked against 0.06 ms halved (`rustc -O`); 12.8 against 0.60 ms in a test build. The reader's 7.0 ms was not reproduced. Parts 2 and 3 (`VICTORY_DESC_MEMCPY`, `VICTORY_LIST_CACHE`) left: one copies opaque descriptors as bytes past our replay recorder, the other runs a closed list again by a hash of its words and reads dynamic slots already given to other lists. | c674a8a |
| 462 | Togicx | left | DualShock 4 over HID is already ours; the Switch Pro half is device support with no performance or fault angle. | |
| 458 | KyleS98 | left for now | Waterfall loops proven by shape (draft): applies and its tests pass, but the gain is card time (2.5-4 ms where the card is the limit) while our frames are CPU-limited, and a dark tile-edged patch seen in 3 of 5 runs with it is unresolved. Next candidate behind a switch in the shader cache key once the CPU side is no longer the limit. | |
| 448 | Wiktorxd-1 | taken (part) | The heap buffer pass walks only slots that hold a range (packed with an index by slot), and the spans map is sized from the last pass with its copies moved instead of cloned. Reader's bench on a 737,000-slot table with 83,000 views: spans 1.5-2.0 ms by slot against 0.2-0.4 ms packed, not reproduced here. Our naming of the views that removed the device and the unwatched bookkeeping are kept. | 281f907 |
| 444 | Wiktorxd-1 | taken | Dynamic descriptor slots kept as bits, 64 to a word, searched and given back a word at a time under the lock every recording thread shares, with bounds checks and a test holding it against the old walk over 300,000 operations. Bench (`rustc -O`), ns a table, walk against words: 39.3 / 12.1 (1-16 slots), 43.8 / 14.8 (1-32), 31.1 / 14.9 (1-8). The reader's 26.0 / 8.7 was not reproduced. | 95256b8 |
| 439 | ghptc | left | Adds context to a start warning that is in none of the kept logs, in a file other crews are editing; no effect on a run. | |
| 428 | PsyloZ | taken (part) | (a) The frame generation count is clamped to what the card makes when switching off too: Streamline refused the unclamped off, it was never recorded and was asked again at every present (711 times in one run on an RTX 40; the 5090 is not affected). (b) and the reflection change are handled at the cause by upstream main, which the base holds; (c) `VICTORY_NAN_SCRUB` is off by default and unmeasured; (d) is diagnostics we already have. | 2e837b1 |
| 426 | Pierrespeick | left | A frame log summary script; as sent it fails on Python 3.10 (`fromisoformat` and the trailing Z), and its upload counts need a diagnostics build. No runtime change. | |
| 425 | Togicx | left (fixed elsewhere) | The two indirect tests that fail with `VICTORY_INDIRECT_REST` off: taken first (b3e0705), then given back (6ff9761), as the fixes branch fixes the same two tests on the same lines (9fe12c2) and only one can merge. Its 31-file lint cleanup is handed to whoever merges after all crews (with the 16 fork-only lint findings): done now it is a merge hazard. | |
| 423 | wike1701 | taken (mechanism) | `VICTORY_BAKE_TEXTURES_MS=0` keeps a bake draw on the bake path with only its own sources brought up to date, so the pass over the whole queue before a bake can be switched off from F1. Over the kept logs 3,413 such passes took 41.5 s (worst 5 s window 1,046 ms in 28 passes, 107 windows of 100 ms or more), and the bake's own sources had failed=0 in all 4,963 lines. The default stays 1500 until a run shows the hitches go without new faults. | 51281af |
| 419 | justrealyme | left | Title thread masks remapped fastest cores first, on by default: an exact no-op on the owner's CPU (fast cores already come first), helps only interleaved layouts, and changes hard affinity on one run's evidence. | |
| 418 | Mericas77 | left | Pad letters by key position: no longer fits our rebindable keys. The idea (resolve unset letter defaults from the US scan code through the active layout) is a sound later fix for AZERTY players. | |
| 414 | wilu222 | left | Superseded by 512, which also fixes the MFG Unlocker offer and the Quadro case; credited there. | 3d33ebf |
| 408 | krofty | left | Section generations (draft): a 2,322-line foundation with no consumer; turns the views census read lock into one mutex on paths our parallel submit uses, and the lifetime fault it guards is already absent here. | |
| 404 | Kikoarl | left | Raw constant buffer reads: off by default, unmeasured, matters only with `VICTORY_PORT_CONSTANTS` on, and its in-place shortcut bypasses the card steps' ordering. | |
| 403 | Kikoarl | handed | 32-lane builder lowering, placed structure views, node answer: to the ray tracing work. Matters only with the builder on; it also changes `lane_uniform` for every program and has no game run. | |
| 402 | Kikoarl | handed | A line of its own for ray tracing resolve pipelines: to the ray tracing work. No effect by default (those pipelines are left out unless ray tracing is on); about 60 lines on our queue when wanted. | |
| 401 | Kikoarl | handed | Recycling a budget of fault-made pages: to the ray tracing branch (wf-rt), which fixes it at the cause. The fault is real: arena pages stop at 49,152, and a ray-traced trial with `VICTORY_MEMORY_FAULT_PAGES=40000` reached them in about 2 minutes (by default the run's fault budget is 2,048 pages, 4 % of them), after which new pages read zeros. wf-rt 392000a gives a held page back when the title frees or decommits the memory under it, which an age rule on fault-made pages alone would not cover; its 431 lines in `memory.rs` are where any recycling goes, so none is put on `take_faults` here. | |
| 400 | Kikoarl | taken (part) | A panic while a host pipeline is made is caught and logged with its key, and the pipeline is left without one as a refused one is, where it ended the worker, left the pipeline unset and stranded the waiting counts. Its rescue of dead workers is left: it assumes a stack overflow under Wine, which ends the process on Windows. No kept log holds a panic. | 3b66ddb |
| 399 | Kikoarl | left | A gate on new texture blocks: never fires on a 32 GB card, testers saw no gain, and its by-address part works against our 97 % rule. | |
| 394 | BlackBookOfficial | left | Early release of unmapped textures under host memory pressure: never fires here (about 122 GB free), and as written it replaces the card's rule instead of adding to it. Worth doing again as a second pass beside `vram_keep_below` for 16-64 GB players. | |
| 393 | tippythetaidum | left | Bounding the sky light: handled at the cause by upstream main (the depth found from the frame's table), which the base holds. Its depth-free pass is the fallback if a world run shows the reflection stand-in still not running. | |
| 392 | Sadounet01 | left | `VICTORY_AB` in release builds: a measuring tool only, and it misses one gate (`VICTORY_MAP_THREADS`). Its 4070 Ti figure for `VICTORY_UPLOAD_AHEAD=0` (1-2 ms a frame faster) is worth a run on the 5090. | |
| 391 | ZackariaB | left | Interface sized for 3840x2160 on a 1440p output: not performance, adds code caves to the title image, switches itself off on the owner's wide display, and adds a `GetDesc` and allocations on the bind path. | |
| 390 | Wiktorxd-1 | left | Resetting draw state by field skips our `sampler_tail` / `sampler_seen`; the target state cache skips `ensure_state` while about 45 places move a texture's state without a title barrier; no measurement. A safe form (a change counter bumped where a list's states change) should be measured first. | |

## Handed on, not from a pull request

- **The release launcher and folder names.** Found while reading 492: `PLAY.cmd` fails
  when its folder path holds `(` or `)` (an unquoted echo inside a block: "was
  unexpected at this time") or `!` (delayed expansion is on before the paths are read).
  The tested fix on reduced copies: read the paths under `setlocal
  DisableDelayedExpansion`, then use `"!VX!"` / `"!HERE!"` (lines 6-14, 23, 249-252 and
  the `:win10` block). For whoever owns the launcher.
- **The lint cleanup** (425's 31 files plus 16 fork-only findings): one mechanical commit
  after every crew has merged.
- **The menu test** that did not compile at the base (a `Menu` made without
  `capturing`) is fixed in 14d9751; it came with upstream's merge, not with a pull
  request.

## Upstream main merged on 2026-11-29: defaults that changed

The merge (0d3c73aa) kept our pipeline and carried upstream's fixes onto it.
These are the defaults it changed or brought in, and what was decided for each.
Every switch keeps its name; "off" means it is there but off unless asked for.

| Switch or behaviour | Decision | Why |
|---|---|---|
| Frame generation at a plain start (`victory play` with no `--framegen`) | **ours**: ready but off, as before; `--framegen-ready` taken as a no-op and handed on to restarts, `--no-framegen-ready` still turns it off | upstream made it off by default; PLAY.cmd's recommended "Ready, off" passes no flag and lost F1's frame generation |
| First start of a new victory.exe | **accepted**: every shader is preloaded before the game (upstream), instead of our 30 s warm-up restart; `--set VICTORY_WARMUP_RESTART=<s>` still gives the restart | only with frame generation ready or on, which the default above is again, so a launcher start gets it |
| Faulted ray tracing pages (`VICTORY_RT_FAULT_MB`, `VICTORY_RT_FAULT_KEEP`) | **ported** from 43ae63fd (#688): held under 1024 MiB, the oldest idle ones go back; `VICTORY_MEMORY_FAULT_PAGES` still sets the budget in pages | our once-only count stopped every later fault for good |
| `VICTORY_FAULT_UNLOCKED` | **ours**: off | changes the concurrency of our write watch on every run; see #516 above |
| `VICTORY_SCRATCH_SHARED` | **off** | rewrites our scratch under the launcher's `VICTORY_CARD_STEPS=2`; its own end-to-end check fails, upstream too |
| `VICTORY_SUBMIT_SPLIT` with our `VICTORY_SEND_THREAD=1` | **fixed**: the split sender waits for our send thread before it sends, and its thread is `victory-send-split` | nothing ordered the two on the queue |
| `VICTORY_PIPELINE_SLOW` unset with a warm library | accepted: no limit while a warm library serves the run | slow pipelines load from it as fast as any |
| `VICTORY_LIBRARY_STATIC_SAMPLERS` unset | accepted: pipelines whose static samplers were primed in a fixed order are kept in the library | the fix our own note asked for (the places are in the name) |
| `VICTORY_LAND_BEFORE_REMAP` | accepted | flights that write remapped pages land first; waits only where one does |
| `VICTORY_CARD_BATCH`, `VICTORY_SCRATCH_ANY_SIZE`, `VICTORY_UAV_POOL`, `VICTORY_GPU_RO_SKIP`, `VICTORY_ROOT_CACHE`, `VICTORY_LIBRARY_STORE_LATER`, `VICTORY_PIPELINE_PREFETCH`, `VICTORY_PIPELINE_COMPUTE_WAIT`, `VICTORY_PLACED_CONSTANTS` | accepted | upstream's defaults; reuse and batching that leave our send, landing and descriptor design as it is |
| `VICTORY_GONE_NEUTRAL`, `VICTORY_SAMPLE_MASK` | accepted | correctness: streamed-out slots read a neutral texture, not black; the sample mask is kept, but only with `VICTORY_SAMPLE_MASK=1` (off by default: objects came and went with it) |
| `VICTORY_HDR_CLAMP` | accepted | holds pixel float outputs to the half-float range, so no infinity reaches our HDR path |
| `VICTORY_WAVE_FOLDED`, `VICTORY_WAVE_PAIR`, `VICTORY_QUAD_DIVERGENT`, `VICTORY_MEMORY_NEAR` | accepted | translator correctness, in the shader cache's key |
| `VICTORY_SEND_BAR`, `VICTORY_WINDOWS_BAR_MB` unset | accepted: on only with a small shared GPU budget (or, for the windows, a small host) | out-of-memory faults on 16 GB PCs (#1520); bigger machines keep them off |
| `VICTORY_LEVELS_ON_DEMAND` unset on cards with 8 GB or less | accepted | the launcher sets it to 0 anyway |
| Upstream's per-frame timing module (5dcb1829) | dropped | log only |
