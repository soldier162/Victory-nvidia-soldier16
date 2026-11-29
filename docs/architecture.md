# Architecture

```
 user's files (outside repo)             VIctory
 ───────────────────────────             ─────────────────────────────────────────
 game assets ──────────────────────────► victory-pipeline + victory-game
                                         (victory-formats, victory-shader)
                                                    │
                                                    ▼
                                         cache_dir: converted data
                                                    │
 game executable ─► victory-loader ────► title code (native x86-64)
                    prepare, map, bind      │ imports
                                            ▼
                                         victory-hle ── host Windows (shared APIs)
                                            │ D3D12.X
                                            ▼
                                         victory-gpu ─► host D3D12
                                            │ shaders at pipeline creation
                                            ▼
                                         victory-shader ◄─► cache_dir
```

Shaders are translated when the title creates a pipeline, from the bytes it
passes, wherever it loaded them from (executable, archive, memory).
Converting them ahead of time from files is only a warm-up.

## Crates

| Crate | Role |
|-------|------|
| `victory-core` | config, asset-policy guard, logging |
| `victory-pe` | read-only PE32+ and import-library analysis |
| `victory-loader` | prepare, map, bind, inline call/entry hooks (`callhook`), and start the title image |
| `victory-hle` | console API implementations, host pass-through policy, and native mouse/input hooks (`mousehook`, `gameinput`) |
| `victory-gpu` | D3D12.X objects, command lists and GPU memory → host D3D12 |
| `victory-shader` | Xbox shader containers → host shaders |
| `victory-formats` | the GPU's texture layouts (sizes, tiling, detiling), BCPack, audio codecs |
| `victory-pipeline` | converter trait, content-addressed cache |
| `victory-game` | the title-specific formats, build identities, hooks |
| `apps/victory` | command-line front end |
| `xtask` | asset-policy check, git hooks |
| `tests/fixtures/hle-probe` | a stand-in "title" (our own code) for loader tests |

Everything except `victory-game` is platform-level and can be tested with
any Xbox Series title.

## Import resolution

For every `dll!function` the title imports, in order:

1. our implementation in `victory-hle::modules` (always wins);
2. the host's own function, if `HostPolicy` allows that DLL;
3. an export of a DLL the title ships beside its executable, mapped like
   the executable (only DLLs neither of the above serves);
4. a generated stub that names the import when called (`--unimplemented
   trap` breaks into the debugger and aborts; `zero` logs once and returns 0).

`LoadLibrary*` of a console-only DLL we implement (e.g. `xgameruntime.dll`)
returns a pseudo handle; `GetProcAddress` on it finds our functions.
`LoadLibrary*` of a title DLL returns its mapped image, mapping it first if
nothing imports it. By name, as by import, a title gets only host DLLs
`HostPolicy` passes through, and `GetProcAddress` on one returns our
override where import binding would.
`QueryApiImpl` hands out our runtime objects by provider and interface id
(`victory-hle::modules::xgameruntime` lists the areas); online areas answer
as an offline console. Game saves are files under `VICTORY_DATA_DIR`.

Title storage is a drive on the console, and titles build paths on that.
`victory-hle::modules::files` binds every path-taking title import
(kernel32 and the C/C++ runtime) and rewrites paths on a virtual drive to
the host folder behind it; persistent local storage is one such drive over
a folder under `VICTORY_DATA_DIR`. Other paths reach the host unchanged.

An exe's code reaches its static TLS as slot 0; mapped as a DLL it gets
another slot, so the loader redirects those loads (`victory-loader::tls`).
`victory-loader::callhook` uses the same `rel32`-reachable trampoline pool for
verified call-site redirects and entry/return hooks (`victory-hle::mousehook`
for 1:1 mouse camera injection and vehicle auto-center bypass, coordinated with
`victory-hle::modules::gameinput` and `lifecycle`).
`victory run --execute` installs a crash reporter that names faults as
`module+rva` and unwinds the faulting thread's stack
(`victory-loader::crash`).

`victory census` shows this classification without running anything (it
does not map title DLLs; `victory run` without `--execute` does).

## Shaders

`victory_shader::ir::build` turns a native program into SSA, one
instruction per machine instruction. `victory_shader::structure` then
removes EXEC: lane masks become per-lane booleans, wave-wide mask tests
become per-lane branches, and vector instructions keep a guard only where
a lane can reach them with its EXEC bit clear. `victory_shader::resource`
traces each descriptor and scalar memory address to the root parameter it
comes from (table, heap, root descriptor or constant). A descriptor a
waterfall loop reads from the first lane (`v_readfirstlane_b32`) is traced
to the per-lane load or choice that gives each lane its own (a mask's
`v_cndmask_b32`, or an if/else whose arms each set it: traced on the paths
the lanes take, from structurisation), and accessed with a non-uniform heap
index in one pass. `victory translate`
runs every shader it finds (containers, SGD5 files) through these and
lists what they cannot handle yet.

### Ahead of a run: `victory precompile`

`victory precompile <exe or folder>` (`PRECOMPILE.cmd`, `PLAY.cmd
precompile [all]`) takes a start's options, the F1 menu's file and
NVIDIA's folder (`play::settle`), puts the settings into the environment
as that start would, and then, without starting the title, does at idle
priority on every core what a run would otherwise do while it plays
(`precompile::steps`; `victory preload` and `victory shaders` take the
same path). It stops with a plain sentence when no D3D12 device or no
cache folder is there (`shader_cache::precompile_ready`): translations
made under the default host facts, or kept nowhere, would be counted and
never looked up.

What can be known before the title runs comes from three sources, all
found before the first translation so that the progress line has its
total at once:

1. **The title's files.** The quick look reads the first MiB of every
   file under the folder and takes the programs and the files that start
   with the shader file's magic; when no file starts with it, every file
   is read whole (`--deep`, and `victory preload` and `victory shaders`,
   always do that). This is every container the title passes itself.
2. **The book's containers** (`known-shaders.bin`, read with
   `known::kept`, which never cuts a torn end, so a game may be
   appending): what earlier runs on this PC met, among them the
   containers this layer builds from pieces, which exist nowhere else. A
   record whose BLAKE3 is not its name is skipped.
3. **The book's pipelines plus the files' compute pipelines.** Graphics
   pipelines exist only in the book of earlier runs; the pipelines made
   are those earlier runs drew with (the early and the slow list), or all
   of them with `--every-pipeline`. A compute pipeline is its one
   container, so `known::note_compute` writes each compute container of
   the files into the book under the key the title's own creation gives
   it (one compute shader, no graphics state, `make::Pending::new`), and
   these are made too: a PC with no earlier run gets its compute
   pipelines. They are made by `victory warm`'s processes, so that the
   driver's cache keeps them. Those a run makes while it loads (the early
   list) and the slow ones are then stored in the pipeline library the
   runs start with (`warm::into_library`, written out at most once a
   minute and at the end). A compute pipeline known from the files alone
   is in the driver's cache, not in the library, until a run has made it
   while loading or found it slow: the library is written out whole at
   every save, and one that no run draws with would only make it bigger.

   `victory warm` notes the pipelines it found slow (a second or more) in
   `warm-times.txt` of the `pipelines` folder, not in `slow-pipelines.txt`:
   that list means "a run drew with it and it took long", which is what
   the default set is made from, and a warm's own notes made every
   pipeline a warm had once found slow part of every later default warm
   (the set grew from about 4,500 to 9,477). The warm reads both when it
   deals the slow ones out over its processes.

   `VICTORY_WARM_LANES=1` (off by default) starts the warm's processes
   once and feeds each lists over its input (`warm::feed`), where the
   default starts one for every chunk of up to 40 pipelines; a process
   takes 1.2 to 2.2 s to start, so with the driver's cache warm the
   starts were the whole run. The lists (`warm::plan`) keep every shader
   group, the pipelines that differ only in graphics state, whole and
   next to each other, begin with the costliest and close at an eighth
   of a process's share of the work, and the progress line's percentage
   follows that cost. A process ends when its own memory has grown by
   `VICTORY_WARM_CHILD_MB` (3,072) past its first list, and a crash or a
   hang still costs the one pipeline it was at. What is made, its names
   in the library and its marks are the same as without the switch.
   `VICTORY_WARM_LEFT_OUT=1` tells a pipeline a run would leave out on
   purpose (`make::Pending::left_out`) as not made instead of compiling
   it, and `VICTORY_WARM_NO_RT_MEMORY=1` keeps a warm's processes from
   making the ray tracing structures' memory (about 1.6 GB of commit
   each) that they never use.

Offline and run time share the code that decides what is stored: a
translation goes through `shader_cache::looked_up`, the function behind
`host_shader` (the run) and `precompile` (the tool), and a pipeline
through `HostPipeline::new`. A cache entry is named by `CacheKey::new`
over the translator's build key and the container. The build key is the
BLAKE3 of the translator's sources (`victory-gpu`'s `build.rs`), the
loop limit, the group barriers, `name=value` of every switch in `KEYED`,
`VICTORY_EARLY_DEPTH=1` while it is on, the clean-up passes
(`shader_opt`) and the host facts (`host_settings`). Two tests guard it:
`an_entry_made_ahead_is_the_one_a_run_looks_up` (an entry made ahead is
the one file a run reads, and no second one appears) and
`every_switch_of_the_translator_is_keyed_or_named` (every switch the
translator reads is in the key, keyed through its own reader, or named
as one that does not change a translation).

`warm-done.txt` says which pipelines were made under a fingerprint: the
translator's build key, the driver's version, the static samplers' order
and `name=value` of the two switches that shape a root signature
(`VICTORY_PIPELINE_SAMPLER_TABLE`, `VICTORY_ROOT_SRV_DIRECT`). A new
driver or another root signature form makes them again. Beside it, in
the cache's `pipelines` folder, a whole precompile writes its mark into
`precompile-done.txt`, and `victory precompile --offer` writes the mark
it offered for into `precompile-asked.txt`. The mark needs no device:
the BLAKE3 of the program's bytes and of `name=value` of every
translator switch, so `PLAY.cmd` asks once for each build and settings,
and again once the cache is emptied: the whole cache folder, or only the
shader cache (`precompile::no_translations`; a precompile that ran to its
end takes the offer's mark away, so only a "no" holds then).

A run and a precompile hold the named mutex `Local\victory-cache-in-use`
for as long as they live (`precompile::hold_cache`). A precompile that
finds it held ends before it opens the cache: opening the book cuts a
torn end off, which would cut the record a running game is writing.

Exit statuses: 0 done (also when the pipelines were skipped because
Direct3D 12 is below shader model 6.6; then no mark is written), 1 an
error (no device, no cache folder), 3 stopped by Ctrl+C (nothing done is
lost, and no pipeline of a stopped process is named bad), 4 the game or
another precompile is using the cache (nothing done), 10 from
`--offer` when a precompile is due.

Measured on the 32-thread development PC at idle priority with a debug
build of the tool (a release build translates faster), on a cache that
already held 11,318 of the title's translations: the quick look found
28,111 shaders in 20 files within about 8 s, then 16,176 were translated
and 617 could not be in 2:50, about 99 a second on average. A second run
found all 27,494 cached and ended in 20 s (the 617 are tried again each
time). The pipelines earlier runs drew with, 3,102 of them, were made in
4:24, 7 to 16 a second, and stored in the library in 10 s.
