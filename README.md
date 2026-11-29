# Broadside-RT

> **A developer tool.** Broadside-RT is for developers who want to run and test Xbox Series builds they built or
> dumped themselves, on their own PC. **No game files are included**: no game code, assets, keys or dumps, and none
> are provided or linked. It is not affiliated with or endorsed by Microsoft, NVIDIA or any publisher.
>
> **No titles, anywhere.** No file, commit message, issue or pull request in this project may name a copyrighted
> title, its publisher, its characters or its places. Contributions that do are not accepted. See
> [AGENTS.md](AGENTS.md) and [docs/asset-policy.md](docs/asset-policy.md).

The best performing NVIDIA native Xbox Series builds with ray-tracing, ray-reconstruction, 32:9 ultrawide, Nvidia
Reflex, HDR10, DLSS, frame generation up to 6x, a one-click launcher, and real crash reports.

Based on VIctory-NVIDIA (https://github.com/trustno1-coder/VIctory-NVIDIA), GPL-3.0.

![PLAY.cmd, the launcher: resolution, window, console, DLSS, frame generation, Reflex, HDR10, frame cap, wide interface and speed on one screen](https://github.com/Kemerd/Broadside-RT/releases/download/rt-test-7/launcher.png)

**Download:** [latest test build](https://github.com/Kemerd/Broadside-RT/releases) (`victory.exe`, `victory-win10.exe`, `PLAY.cmd`, `LaunchAMD.bat` and `PRECOMPILE.cmd`).
Put them next to your own `random_xbox_game.exe` and double-click `PLAY.cmd`, or `LaunchAMD.bat` on an AMD or Intel card.

## Precompile: every shader in about half a minute

`PRECOMPILE.cmd` translates every shader of the game and builds its pipelines before you play. One run of the current
build, measured, start to finish in **1 minute 13 seconds**:

| `PRECOMPILE.cmd` choice 1 on an i9-14900K and an RTX 5090 | how many | time | a second | a minute |
|---|---|---|---|---|
| shaders translated, every one from scratch | **28,121** | **34 s** | about 817 | about **49,000** |
| pipelines made | **9,384** | **25 s** | about 375 | about **22,500** |
| pipelines stored in the library | 8,636 | 13 s | about 664 | about 39,900 |

- The shader time runs from the first translation written to the cache to the last (890 MB of them); finding the
  shaders in the game's files and the start come on top, and are inside the 1 minute 13 seconds.
- The pipelines are the ones earlier runs drew with. How fast they go depends on what your graphics driver has already
  compiled: the first time a driver meets these shaders it takes longer.
- Why it is quick: every core translates from one shared list, and translations are cached by the translator's own
  source, not by `victory.exe`. A new build that leaves the translator alone keeps every translation and asks for no
  precompile at all.

| RTX 5090, 2560x1440, DLSS Quality, open world, no frame generation | official settings | this fork (fast) |
|---|---|---|
| median | 11.8 fps | **21.9 fps** |
| best | 18.3 fps | **31.9 fps** |

## Bug ##
1. If faces invisible restart game once
2. If low FPS turn down DLSS, or turn off RT
3. If crash post .dmp and .log
4. If the crash says `DXGI_ERROR_...` (device removed, device hung, driver reset), the card stopped answering.
   This layer pushes the GPU harder and longer than most games do, so:
   - **Take off any GPU overclock or undervolt first** (MSI Afterburner, the NVIDIA app's auto-tune). Settings that
     are stable in other games often aren't here. Test at stock clocks.
   - **Give Windows more time before it resets the GPU (TDR).** Long shader and BVH work can pass Windows' 2-second
     limit. In `regedit`, open `HKEY_LOCAL_MACHINE\SYSTEM\CurrentControlSet\Control\GraphicsDrivers`, add a
     `DWORD (32-bit)` named `TdrDelay` with the value `10` (decimal), and reboot. Delete it to go back.
   - Still crashing at stock clocks with `TdrDelay`? Post the `.dmp` and `.log` as an issue.

## The launcher, `PLAY.cmd`

Enter starts with the recommended settings, or with your last ones. **C** walks through ten choices:

1. **Resolution:** 2560x1440, 1920x1080 upscaled to 1440, 3840x2160, **5120x1440 (32:9)**, **3440x1440 (21:9)**, or any width from 2560 to 7680 at 1440 high. (The game's output can only be patched at 1440 high so far: 16:10 and 2560x1080 are not possible yet.)
2. **Window:** fullscreen with no border (default) or in a window.
3. **Console profile:** Series X, the default and the one to use. Series S (1280x720 inside, much softer) is only for weaker cards.
4. **DLSS:** Quality, Balanced, Performance, DLAA or off. With DLSS on, also **DLSS Ray Reconstruction** on or off (on by default with DLSS; off with the answer, with RAY RECONSTRUCTION in F1, or with `VICTORY_DLSS_RR=0`; NVIDIA's two files for it, 46 MB, are downloaded at the first start, and where they do not arrive Super Resolution draws). Reflections and shadows still need a person's eyes for ghosting and smearing.
5. **Frame generation:** ready to switch on in F1, **2x to 6x** from the start (3x and up need an RTX 50), or not loaded.
6. **NVIDIA Reflex:** on + boost (default), on, or off (frame generation turns it on anyway).
7. **HDR10** on or off (turn Windows HDR on first), and when on its **paper white**: how bright the menus, text and
   any SDR picture sit, 203 nits unless you pick 80 to 1000. On a display without Windows HDR the game stays SDR and
   says so at the top of the picture.
8. **Frame cap:** none, 30, 60, 120, 144 or any.
9. **Interface on ultrawide screens:** kept 16:9 in the middle, or stretched.
10. **Speed:** fast (recommended), plain (only the sampler tables, none of the fast switches), or fast with the title's own ray tracing (experimental, 14-17 fps at 2560x1440 on an RTX 5090 with its card stamps on; the switch alone is still to be measured).

The choices are remembered; `PLAY.cmd last` starts with no questions. What the F1 menu saved for these (picture,
console, DLSS, Ray Reconstruction, frame generation, frame cap, window, Reflex, HDR, HDR paper white, interface,
native ray tracing) is taken over by the launcher at its next start and shown on its first screen; changing them
there (C) replaces them. Every other F1 choice is kept as F1 saved it.

### AMD and Intel cards, `LaunchAMD.bat`

`LaunchAMD.bat` is `PLAY.cmd` for a card without NVIDIA's features. It never asks for or downloads an NVIDIA file:
DLSS, Ray Reconstruction, DLSS frame generation and Reflex are always off, and the game's own upscaling runs. It asks
eight things: resolution (the same sizes, ultrawide and any width from 2560 to 7680), window, console profile, frame
generation, HDR10 and its paper white, frame cap, the interface on ultrawide screens, and speed (fast, plain, or fast
with the game's own ray tracing, emulated; the RTX cores' modes are NVIDIA only and not offered).

- **Frame generation** is off, or **AMD FSR 4, 2x** (experimental, Series X only, `--fg-type fsr4`). FSR 3 frame
  generation needs DLSS's upscaling, so it is not offered. FSR 4 needs AMD's loader, frame generation and upscaler DLLs
  in one folder (`VICTORY_FIDELITYFX_DIR`, `%LOCALAPPDATA%\victory\amd-fidelityfx`, `fidelityfx` beside `victory.exe`,
  or `amd-sdk\FidelityFX\bin` there): `victory.exe get-fsr` fetches the first two into
  `%LOCALAPPDATA%\victory\amd-fidelityfx`, and the upscaler's `amd_fidelityfx_upscaler_dx12.dll` is AMD's and goes into
  that same folder from AMD's own SDK (in a repository checkout, `Get-AMD-FSR.cmd` is the script route). With a file missing the start says which and runs without frame generation.
- `LaunchAMD.bat last` starts with the last choices, no questions. They are kept in `launcher-amd-last.cmd` under
  `%LOCALAPPDATA%\victory`, apart from `PLAY.cmd`'s `launcher-last.cmd`.
- What the F1 menu saved for the rows it asks (picture, console, frame cap, window, HDR, HDR paper white, interface,
  native ray tracing) is taken over as in `PLAY.cmd`. F1's DLSS, Ray Reconstruction, frame generation, frame generation
  type, Reflex and RTX-core rows are taken out of F1's file at each start of this launcher, so a row saved on another
  card cannot turn DLSS back on. The frame generation unlocker rows stay in F1's file for `PLAY.cmd`; this launcher
  starts with them off.
- Not here: the precompile (`PRECOMPILE.cmd` runs `PLAY.cmd`'s choices).

F1 has three HDR rows, each applied at the next start: **HDR10 OUTPUT** (on or off), **HDR PAPER WHITE (NITS)**, and
**HDR PICTURE** (the game renders HDR itself, or its SDR picture is placed at paper white). While one is picked, the
lines under the list say what the output is now and why. HDR10+ is HDR10 with per-scene metadata the game does not
make, so HDR10 is what is sent. How HDR works here, its switches and log lines: [docs/hdr.md](docs/hdr.md).

### Shaders ahead of the first launch, `PRECOMPILE.cmd`

`PRECOMPILE.cmd` translates the game's shaders and makes its pipelines before you play, with your `PLAY.cmd`
choices, so the first launch stutters far less and leaves far less undrawn. The game is not started. It takes every
core at normal priority (the line `VICTORY_PRECOMPILE_IDLE=1` in `victory-settings.txt` gives idle priority, which keeps
the PC usable but lets anything else that is busy starve it), shows done / total, percent, shaders a second, elapsed and an ETA, and
ends with what it translated, what was already cached, what could not be translated and how long it took. Choice 1
makes the pipelines your earlier runs drew with; choice 2 (or `PRECOMPILE.cmd all`) makes every pipeline the game
ever created on this PC, which takes much longer.

- `PLAY.cmd` offers it once when the shader translator or one of its settings changes (a new `victory.exe` that
  leaves the translator alone asks for nothing), and **P** on its first screen runs it right before the start.
- Before the game has run once on this PC it knows the shaders in the game's files and the compute pipelines they
  make. The shaders this layer builds from pieces and the graphics pipelines are only known once the game has run:
  play once, then run `PRECOMPILE.cmd` again and those are covered too.
- After a new version or a new graphics driver it brings back everything your earlier runs used. A new version
  comes with the offer; after a driver update, run it by hand.
- Stop it any time (Ctrl+C or close the window): what is done is kept, and the next run goes on from there.
- Do not start the game while it runs: both write the same cache. Started while the game runs, it stops at once.

## What this fork adds

- **Pipelines from pieces.** The title builds many pipelines from loose pieces (console code, metadata and
  register packets) instead of finished containers. They are now assembled and translated, so those draws happen.
  A stage that does not translate refuses its pipeline when it is created and the title falls back, so it is never
  worse than before. Graphics only for now; compute from pieces is being fixed.
- **The submitting thread in parallel:** one refresh step per list instead of about 52,000 single steps a frame,
  title writes that clear only the refreshes they overlap, merges that read only the 4 KiB parts written, and
  `ExecuteCommandLists` on a thread of its own.
- **Faster loading:** pipelines with static samplers are stored as a sampler table and kept in the pipeline
  library, instead of about 1,100 being made again by the driver every run (1.4 s each).
- **32:9 and HDR10.** The display mode is patched wider, so the camera, culling and motion vectors are made for
  the wide picture; the interface stays 16:9 in the middle. The upload memory that crashed 32:9 runs is fixed.
- **NVIDIA Reflex.** Low latency mode is on by itself whenever frame generation is on, which takes back much of the delay generated frames add. The launcher turns it on with boost by default.
- **Ray tracing (experimental).** The title's own builder calls are interposed (`VICTORY_RT_NATIVE=1`) and its
  structures are built and traced in place on the card. It reaches the world and keeps going at 14-17 fps at
  2560x1440 on an RTX 5090 (59.4-70.9 ms a frame against 39.0 without it, measured with the card stamps of
  `VICTORY_BVH_STATS=1` on, against an off run that drew fewer draws; the switch alone is still to be measured);
  fifteen-minute, 21:9 and 32:9 runs are still to come. Of its ray-tracing work the card spends 18 ms a frame on the title's traces, 2.5 on the builds.
  `VICTORY_RT_HW=1` (F1: RAY TRACING HARDWARE (RTX), ON) puts the RTX cores in front of the title's walks: DXR
  structures built from the title's own builder calls and an inline trace per ray. A walk whose trace misses ends on
  the card at once (the shadow programs and the other hit-or-miss traces end there); a lane walk whose trace hits is
  guided to the title's own leaf, through a table of the title's leaves the card fills after each of its builds, and
  the title's own triangle test answers. Wave walks that hit, and every walk the guide cannot take, run bounded: the
  title's own walk starting just short of the card's nearest hit. `VICTORY_RT_HW=bound` (BOUND ONLY) is that bound
  alone, as ON first shipped, kept to measure ON against; `check` and `check-guided` (CHECK, CHECK GUIDED) count the
  bound's and the guided walk's answers against the title's whole walk. Built, not yet measured in the game. The
  launcher's ray tracing choice (speed screen) starts emulated (3); 4 is the RTX cores (ON) and 5 is BOUND ONLY, both
  opt-in. The title's compressed meshes are now decoded for the RTX cores, so the world's scenes are built whole on
  them, but ON is still slower than emulated in the world (13.8 against 17.7 fps over six minutes on an RTX 5090):
  the title's own walk still runs after the card's hit.
  Next: compacted sizes known on the CPU at the call (the race behind the lost accesses), from a builder of our own;
  then DLSS Ray Reconstruction. Shadow rays on RayQuery would save at most about 1.6 ms a frame.
  Details: `docs/fork-ray-tracing.md`.

## How the frame pipeline was rebuilt

The title was written for a console where the CPU and the GPU share one memory. A PC with an RTX card has two, with
a bus between them. Almost every slow frame came down to that, so the path from the title's draw calls to the picture
on your screen was rebuilt stage by stage. Each stage is behind its own `VICTORY_*` switch, so it can be compared
against the old path, and `PLAY.cmd` turns on the set that measured fastest.

1. **Recording: the title's command lists are written down, not run.** On the console the title records straight
   into GPU memory. Here each list call is noted in a compact list of words (`VICTORY_THIN=1`), and threads of ours
   turn those words into D3D12 calls, in parallel with the title's own threads. The title's recording threads never
   wait for D3D12.
2. **Shaders: console GPU code becomes DXIL.** Every program the title has (vertex, pixel, compute, mesh) is decoded
   from the console's own machine code and translated to DXIL for the RTX card. Wave64 code runs on NVIDIA's 32-lane
   waves. The translated programs are cached on disk, and the host pipelines go into the driver's pipeline library,
   so a second start loads fast.
3. **Pipelines from pieces.** Many of the title's pipelines are not finished containers but loose pieces: a stage's
   code, its metadata and raw register packets. Those are now assembled, the registers read (blend, depth, cull,
   export formats), and the result translated into one host pipeline. A piece that does not translate refuses its
   pipeline when it is made, so the title takes its own fallback instead of drawing garbage.
4. **Memory: where the bytes are, and who moves them.** A title buffer can exist in four places: its own memory, our
   copy in PC memory, an upload heap, and the card. The rebuilt path moves each byte at most once:
   - the title's writes are watched page by page, and only the 4 KiB pages it touched are copied;
   - a buffer the card wrote and the card reads stays on the card (`VICTORY_CARD_STEPS`, the relay), without a trip
     back through the CPU;
   - shaders that read memory by address (the console's 40-bit pointers) find it through a directory of title
     memory on the card, kept in step frame by frame;
   - textures go up in order of use, with room held back for DLSS and frame generation.
5. **Submitting: one thread used to do everything; now it prepares, and others send.** The submitting thread was the
   limit at 32:9. It now takes one refresh step per list instead of about 52,000 single steps a frame, merges only
   the parts that changed, and hands `ExecuteCommandLists` and the fence signals to a thread of their own
   (`VICTORY_SEND_THREAD=1`). It moves straight on to the next submission.
6. **Presenting.** The frame, the interface plane and HDR10 are composed into the swap chain's buffer on the card.
   NVIDIA Streamline adds DLSS Super Resolution, Frame Generation (2x-6x) and Reflex there, before the present.
   Since test 8 the present also waits for the send thread, so the frame's last copy always reaches the card first.

The numbers behind each choice are in [docs/findings.md](docs/findings.md). How the parts fit together is in
[docs/architecture.md](docs/architecture.md).

## Building it

**Which branch:** `main` is the last build that was run in the game and released; build from it if you
want something that works. `dev` takes every change as it lands and can be broken on any given hour:
`git checkout dev` only if you want the newest work and will report what breaks.

```powershell
git clone https://github.com/Kemerd/Broadside-RT
cd Broadside-RT
.\Get-NVIDIA-DLSS.cmd
powershell -ExecutionPolicy Bypass -File scripts\play-nvidia.ps1 -Exe 'D:\Games\MyDump\game_scarlett_master.exe' -Fast
```

Everything below is the upstream README.

---

# VIctory on NVIDIA

> **Reporting a problem?** Please attach **both** logs from the run that went
> wrong. Without them we can only guess. Paste `%LOCALAPPDATA%` into the address
> bar of File Explorer for the default paths below. With `VICTORY_HOME` set,
> look for `logs` there. `victory.exe config` shows the active `data_dir` for crash logs.
>
> 1. **The play log**, in `%LOCALAPPDATA%\victory\logs\`: the newest
>    `victory-nvidia-play-<date>-<time>-<number>.log` (from `victory.exe`) or
>    `victory-nvidia-<date>-<time>.log` (from the script launcher). The window
>    shows its path at the start, on the line `Log: ...`.
> 2. **The crash log**: `%LOCALAPPDATA%\VIctory\data\7952987A\crashes.log`, and,
>    if there is one from that run, the newest `victory-<date>-<time>-<number>.crash.log`
>    in `%LOCALAPPDATA%\VIctory\data\7952987A\temp\`.
>
> Also say which GPU, Windows version (10 or 11) and release you used.
>
> Many errors already have an answer in
> [docs/troubleshooting.md](docs/troubleshooting.md): look there first.

## Frame generation: what your card supports

| Your card | Frame generation | Limits |
| --- | --- | --- |
| GeForce RTX 40 and RTX 50 | **DLSS frame generation** | 2x on RTX 40; more than 2x (up to 6x) needs an RTX 50 |
| GeForce RTX 20 and RTX 30 | **AMD FSR 3 frame generation**, or **DLSS multi frame generation (MFG) through the [MFG Unlocker](https://github.com/dashdogy/MFG-Unlocker) mod** (F1, MFG UNLOCKER; see [below](#mfg-unlocker)) | FSR 3: **2x at most**. MFG Unlocker: a third-party mod, not made or supported by NVIDIA or by this fork; NVIDIA itself offers DLSS frame generation only on RTX 40 and later. DLSS upscaling works on these cards either way, so the Series X profile is fine |
| Other cards (no DLSS) | **None** | FSR 3 frame generation needs DLSS upscaling on, on both consoles |

- **At every start the game tells you** which one your card runs, and why
  not if it can't, at the top of the picture for the first 30 seconds (and
  in the console window).
- **F1 menu, FRAME GEN TYPE**: AUTO (DLSS where the card has it, else FSR 3),
  DLSS, or FSR 3 (also on an RTX 40/50, if you prefer it). FRAME GENERATION
  switches it off or on.
- FSR 3 needs DLSS upscaling on, on both consoles (so does a Series S picture
  other than 1280x720; with DLSS off the start says what was turned off).
- FSR 3 needs AMD's FidelityFX DLLs (`amd_fidelityfx_loader_dx12.dll` and
  `amd_fidelityfx_framegeneration_dx12.dll`, about 30 MB). They are AMD's and
  not part of this program. On a card without DLSS frame generation (or with
  FSR 3 chosen in F1) the first start of `victory.exe` asks once whether to
  download them from AMD's own GitHub (the FidelityFX SDK);
  `victory.exe get-fsr` does it later, and `Get-AMD-FSR.cmd` does it for the
  script launcher. Each file is checked against the copy this fork was tested
  with, and only loaded with AMD's valid signature. A `fidelityfx` folder next
  to `victory.exe`, or `VICTORY_FIDELITYFX_DIR`, works too.

## Quick start: how to run it

**The easy way: one file, nothing to build**

1. Download `victory.exe` from the
   [latest release](https://github.com/Kemerd/Broadside-RT/releases/latest).
2. Put it into the folder of **your own dump** of the title's Xbox Series
   build v1.0.2.1, next to `game_scarlett_master.exe`.
3. Double-click it. Windows may say the publisher is unknown (the file is not
   signed): "More info", then "Run anyway".

The prompts show the title's own gamepad pictures by default. Use
`--set VICTORY_PROMPTS=keys` with `victory play` to draw the stand-in pad's
keyboard keys in them (animated hold prompts retain their original icons). The
optional custom mouse-and-keyboard profile continues to use gamepad prompts.

- The first start asks once whether to download NVIDIA's DLSS and frame
  generation files (about 70 MB) from NVIDIA's own GitHub. They are NVIDIA's
  and are not part of this program; say no and the game still runs, with its
  own upscaling and no frame generation.
- **If it crashes,** it leaves `crash-<time>.log` (the run's log, ending with
  the crash report) and `crash-<time>.dmp` (a small minidump) next to
  `PLAY.cmd`, and the launcher names them. Send both.
- Settings, saves, caches, logs and NVIDIA's and AMD's files are kept under
  `%LOCALAPPDATA%\victory`. The one exception is on Windows 10. Its own Direct3D 12
  stops at shader model 6.5, and the game's translated shaders need 6.6. Without
  6.6 the game shows a black screen and closes within seconds. So the first start
  there offers to fetch Microsoft's newer Direct3D 12 runtime (the D3D12 Agility
  SDK, `D3D12Core.dll`, about 22 MB from nuget.org). It goes into a `D3D12`
  folder beside `victory.exe`. `victory.exe get-d3d12` does the same by hand,
  `Get-D3D12.cmd` does it for a build of your own (into `target\release\D3D12`),
  and `scripts\play-foxhound.ps1` (with `play-nvidia.ps1` and `PLAY_FRAMEGEN.cmd`)
  runs it when that folder is missing and no device runs shader model 6.6.
  The file is checked against Microsoft's signature and the tested SHA-256.
  Windows 11 keeps using its own runtime. A `D3D12` folder that is already
  there, for example from a repack or another guide (1.618, 1.620), is used
  at the version of its `D3D12Core.dll`. Before v2026.11.27.6 that version
  had to be 1.614, or Windows refused Direct3D 12 with `0x887E0003` (the
  fix in .4 and .5 did not take effect).
- To use another drive, set `$env:VICTORY_HOME = 'E:\VIctory Data'` in
  PowerShell, then run `.\victory.exe config` in that window to check the cache
  and save directories. For future launches, run `setx VICTORY_HOME "E:\VIctory Data"`
  and open a fresh terminal from Start. Use an absolute path outside the repository.
  VIctory creates missing directories. Existing files stay in their original location.
  To keep using existing saves, copy the `data` folder with the game closed or
  point `VICTORY_DATA_DIR` at the existing folder.
- `VICTORY_CACHE_DIR` and `VICTORY_DATA_DIR` each override the corresponding
  `[paths]` entry in `victory.toml`. Those entries take precedence over the
  `cache` and `data` defaults under `VICTORY_HOME`. The Pareto launcher uses
  `cache-pareto` unless `VICTORY_CACHE_DIR` is set. GPU drivers and third-party
  SDKs manage their own internal caches separately.
- You need Windows 10 or 11, 32 GB of RAM or more, an SSD and an NVIDIA
  GeForce RTX card with a recent driver. This repository and its releases
  contain no game files.
- **The first start of each new version makes every shader first.** A new
  `victory.exe`, with DLSS frame generation on, runs at about 14 fps on its first
  start and normally from then on. So the first start translates and builds
  every shader before the game's first frame, says so on the console, and then
  plays at the usual frame rate. It takes a while, and it doesn't happen again
  for that version (a mark is kept in `%LOCALAPPDATA%\victory\warmed`). The
  older behaviour, play ten seconds and start the game again, is still there:
  `--set VICTORY_WARMUP_RESTART=10`.
- <a id="mfg-unlocker"></a>**RTX 20 and 30 cards: DLSS multi frame generation
  (MFG) works through the [MFG Unlocker](https://github.com/dashdogy/MFG-Unlocker)
  mod.** The fork supports loading it, but the mod is someone else's: it is not
  made or supported by NVIDIA (whose DLSS frame generation is for RTX 40 and
  later) or by this fork, and we have not tested it on an RTX 20 or 30
  ourselves. It is an option, off by default: **F1, MFG UNLOCKER, ON**, then
  restart. On, the next start
  downloads it by itself from the mod's own GitHub release (v1.7.2, about 5 MB,
  checked against the SHA-256 its author published) into
  `%LOCALAPPDATA%\victory\mfg-unlocker`, and every start loads it. Nothing is
  renamed or copied. The script launcher loads it too
  (`scripts\play-foxhound.ps1`, and Steam through it): before, only
  `victory play` did, so a start from the script carried the switch and no mod.
  What it unlocks is DLSS frame generation, so **DLSS has to be on and FRAME
  GENERATION at 2X or more**; with frame generation off, or FSR 3 picked, the
  mod is left out rather than loaded for nothing, and the start says so.
  Generated frames appear only in the game itself, with its window focused —
  not on the title screen or while loading. The start's notice then reads
  `FRAME GEN: DLSS, UNLOCKED BY A MOD`. On an RTX 20 or 30 the first start also asks once (No unless
  you type y). `victory.exe get-mfg` downloads it by hand. The mod writes its own
  `RTXMFG-...` logs and settings beside `victory.exe`, and Backspace opens its
  menu. The start's notice says "UNLOCKED BY A MOD" and the log says it was
  loaded. If the game crashes or frame generation fails, turn it off in F1 (or
  add `VICTORY_MFG_UNLOCKER=` to `%LOCALAPPDATA%\victory\victory-settings.txt`).
  FSR 3 frame generation (2x) is the fully supported way on those cards. A
  `winmm.dll` copy of the mod beside `victory.exe` still works too.
- RTX 20 and 30 cards can also run
  [DLSS Enabler](https://www.nexusmods.com/site/mods/757) (not ours either;
  tried on an RTX 2080 with the script launcher): frame generation from 2x to
  6x by Streamline's count. It takes four steps of set-up and has known faults,
  in [docs/dlss.md](docs/dlss.md#rtx-20-and-30-cards-dlss-enabler-a-mod-not-ours).

**Choosing a GPU on a PC with more than one**

If VIctory picks a different GPU than you intended, open PowerShell in the
folder containing `victory.exe`. Set `VICTORY_ADAPTER` and launch from the same
window.

```powershell
$env:VICTORY_ADAPTER = 'RTX 5070 Ti'
.\victory.exe
```

Replace `RTX 5070 Ti` with a distinctive part of your GPU's name. VIctory
uses the first hardware adapter whose name contains that text, ignoring case.
If no name matches, it uses its default selection. Check the `adapter` field
on the `host device on the card` line in the play log to see which GPU it chose.

**In the game**

In F1, **CONTROLS** selects Auto, Keyboard, Gamepad, or DualSense (Native). Save and restart to apply it. Auto keeps the mixed input behavior. Keyboard uses keyboard gamepad emulation. Mouse capture remains a separate setting for Auto and Keyboard. Gamepad accepts XInput and uses native Sony HID when XInput is unavailable. DualSense (Native) reads the original DualSense and DualSense Edge over USB or Bluetooth, even if a virtual XInput pad is present.

- **F1** brings up the settings menu (arrow keys pick and change, Enter does
  it): DLSS, frame generation, frame rate cap, `VEHICLE AUTO-CENTER`, and more.
- For controller navigation in F1, set `VICTORY_MENU_PAD=menu` before
  launch. Open F1 with the keyboard or a spare controller button mapped
  to F1 in your input software. On the physical pad in slot 0, D-pad
  up/down picks a row, left/right changes its value, A (Cross) activates it
  and B (Circle) goes back. Select **STATS PANEL (F3)** to toggle F3.
- To also open or close F1 with L3+R3, use `VICTORY_MENU_PAD=1`. Press the
  two sticks within 250 ms of each other while they overlap. Release both
  to rearm. When the game uses that pad, both clicks reach it on their original samples,
  so this shortcut can also trigger a game binding. Use `menu` with a
  dedicated F1 binding if the game uses that combination.
- Controller navigation is off by default. It takes only fresh navigation
  presses while F1 is open, focused and has no controller toggle pending.
  A consumed press stays held back until release or focus loss. In the
  background the full pad passes through. Other controller slots, analog
  sticks and triggers pass through.
- In mouse and keyboard mode, the menu can still read the slot-zero XInput
  pad while the game keeps its keyboard and mouse input. In **Key Bindings**,
  select a row with A, then press the keyboard key or mouse button to assign.
  B cancels a pending assignment or returns to Settings.
- **F3** shows the stats panel (frame rate, frame generation, draws, GPU and
  memory numbers).
- **F1 > STAGE TIMES (MS)** (`VICTORY_STAGE_TIMES`: `1` compact, `2` full;
  live) shows milliseconds a frame by stage in the top left corner, averaged
  over half a second with the longest frame beside: the frame, the submitting
  thread (in full with its largest parts, by the frame line's names), its wait
  for the card, the card's busy time (in full by kind of list, a second late),
  the list translating threads with THIN LISTS on, and ray tracing (emulated or
  RTX cores; the card's trace and build times while those calls are stamped).
- **Pads**: Xbox (XInput) pads, PlayStation 4 and 5 pads, and generic HID
  pads (DirectInput pads), such as the no-name USB pads sold as "PC
  Controller" or "USB Gamepad" (tested with a DragonRise "PC Controller",
  0079:0126). An Xbox pad, while one is connected, is read instead of them.
  Generic pads do not rumble. Their buttons follow the PlayStation
  look-alike layout (Logitech and Nintendo pads get those makers' usual
  numbering, not tested here). A flight stick or a wheel is read as a pad
  too; if one moves the camera by itself, turn generic pads off (below). If
  yours comes out wrong, run `victory.exe pads` in a command prompt and
  press each button: it shows the number each one sends. Then add a line
  `VICTORY_PAD_BUTTONS=` to `%LOCALAPPDATA%\victory\victory-settings.txt`,
  with the numbers for A,B,X,Y,LB,RB,LT,RT,View,Menu,LS,RS (A is the bottom
  button). The default is `VICTORY_PAD_BUTTONS=3,2,4,1,5,6,7,8,9,10,11,12`.
  `VICTORY_GENERIC_PADS=0` turns generic pads off (`VICTORY_DUALSENSE=0`
  turns off only the PlayStation pads).
- **F8** toggles vehicle camera auto-center bypass live (bypassed by default;
  `VICTORY_VEHICLE_AUTO_CENTER=1` or **F1 > VEHICLE AUTO-CENTER** re-enables it).
- **F9** manually toggles mouse cursor capture; **`[`** / **`]`** step mouse
  sensitivity down/up by 15%.
- **Native 1:1 mouse aiming & keyboard controls** (`VICTORY_NATIVE_MOUSE=1` by
  default; `=0` falls back to `VICTORY_MOUSE_CAPTURE`):
  - **Camera & menus**: raw mouse deltas drive 1:1 camera radians with native
    ADS/zoom scaling, and automatically release/restore the cursor on the Pause
    menu, Map, Shop/Modal UI, and the **F1** overlay (click back in to re-lock
    without firing).
  - **On foot / aircraft**: `WASD` move/pitch, `LMB` = RT (fire), `RMB` = LT
    (aim), `MMB` / `H` / `Ctrl` = R3, `Shift` / `F` = L3, `Space` / `Enter` = A,
    `R` / `Backspace` = B, `X` / `Y`, `Q` = LB, `E` = RB, `Esc` = Menu,
    `Tab` = View, Arrow keys = D-pad (when no controller is attached, `IJKL` and
    `Z`/`C` also drive the stand-in right stick and triggers).
  - **Radial wheel (`Q`)**: moving the mouse selects sectors; scrolling the
    mouse wheel cycles sub-slot items via `RT` / `LT` (`VICTORY_WHEEL_SCROLL_INVERT=1`
    inverts wheel direction).
  - **Driving (non-aircraft vehicles)**: `W` = RT (throttle), `S` = LT
    (brake/reverse), `A`/`D` steer, `LShift`/`LCtrl` pitch forward/back
    (bikes/boats), `Space` = A, `E` = RB (handbrake), `F` = L3 (horn), `MMB` = R3
    (look behind), and when the radial wheel is closed `RMB` = LB / `LMB` = RB.
  - **Tuning env vars**: `VICTORY_MOUSE_SENS` (default `0.0015`),
    `VICTORY_MOUSE_INVERT_Y=1`, `VICTORY_WHEEL_SENS` (default `0.008`),
    `VICTORY_WHEEL_SCROLL_INVERT=1`, `VICTORY_VEHICLE_AUTO_CENTER=1`,
    `VICTORY_NATIVE_MOUSE=0`. With native aiming disabled, the existing
    **F1 > MOUSE AND KEYBOARD** mode uses the custom keys and sensitivity in
    `bindings.ini`.

**Building it yourself instead**

Install [Rust](https://rustup.rs) and the
[Visual Studio Build Tools](https://visualstudio.microsoft.com/visual-cpp-build-tools/)
with "Desktop development with C++", then in PowerShell:

```powershell
git clone https://github.com/Kemerd/Broadside-RT
cd Broadside-RT
.\Get-NVIDIA-DLSS.cmd
powershell -ExecutionPolicy Bypass -File scripts\play-nvidia.ps1 -Exe 'D:\Games\MyDump\game_scarlett_master.exe'
```

Put the path to **your** `game_scarlett_master.exe` in the last line. The
first start builds the layer, which takes a few minutes.

**Starting it through Steam (controller support)**

Steam's *Add a Non-Steam Game* browser lists `.exe` files only, so
`play-foxhound.ps1` cannot be picked there — and a game started outside Steam
gets neither Steam's overlay nor Steam Input, which is what a Stadia controller
needs (over Bluetooth it is a generic HID pad, not XInput, and Steam Input is
what turns it into the virtual Xbox pad the title reads).

`scripts\play-foxhound.exe` is that script as a program Steam takes: it starts
Windows PowerShell with `play-foxhound.ps1` beside it and hands every argument
on, so the launch options are the script's own.

1. Build it once (Rust is needed for this repository anyway):

   ```powershell
   scripts\build-steam-launcher.cmd
   ```

2. Steam, **Games → Add a Non-Steam Game → Browse** → the
   `scripts\play-foxhound.exe` that step 1 built, then **Add Selected
   Programs**. Rename it if you like (right-click, Properties).

3. Right-click it, **Properties → Launch Options**, and put the path of **your
   own** `game_scarlett_master.exe` there — nothing else:

   ```
   "D:\Games\MyDump\game_scarlett_master.exe"
   ```

   A first argument that is not a switch is taken as the title and gets `-Exe`
   in front of it; the script's options work as well, e.g.
   `"D:\Games\MyDump\game_scarlett_master.exe" -FrameGen -Dlss balanced`.
   Or write the same lines into `scripts\play-args.txt` (one argument a line,
   `#` for comments) and leave the launch options empty.

   Switches the script takes through `-More` work here too, as `NAME=VALUE`
   (a hashtable cannot be written on a command line): several of them
   comma-separated, in one argument —
   `-More VICTORY_GAMEPAD_LOG=1,VICTORY_AMBIENT=0.8`. `NAME=` unsets a switch.

4. Controllers: Steam, **Settings → Controller** — turn on **Steam Input for
   Xbox/PlayStation controllers** and **Generic Gamepad Configuration Support**
   (a Stadia controller is a generic pad, so that second one is what makes
   Steam Input answer for it). Start the game from Steam and, in its controller
   settings, pick a gamepad template.

   The game has to be started from Steam for this: Steam Input only reaches a
   game Steam itself started. Pair the controller first (Stadia: hold
   **Stadia** + **Y** until the light flashes; Windows, Settings, Bluetooth),
   and check under Settings → Controller that Steam lists it.

   If nothing answers in the game, start it once with
   `... -More VICTORY_GAMEPAD_LOG=1`: the log
   (`%LOCALAPPDATA%\victory\logs`, the file the console names on its `Log:`
   line) then says, per pad slot, which XInput path answered and what the pad
   sent, or that no pad answered it at all.

   **F1's MOUSE AND KEYBOARD (`VICTORY_MNK=1`) turns the pad reader off
   altogether** — the mouse and the keyboard stand in for the pad instead, and
   then neither the Stadia controller nor Steam Input's virtual pad is read.
   For a controller, switch MOUSE AND KEYBOARD off in F1 (the console line
   `mouse/keyboard on: ...` at the start says when it is on).

- The whole chain is what Steam started (its PowerShell, the script,
  `victory.exe`, the title), so Steam counts the game as running and keeps its
  overlay and Steam Input on it until the game window closes.
- The F1 menu's saved settings stay where the script keeps them
  (`victory-settings.txt` in this folder), because this runs the same script.
- **Release download instead:** if `victory.exe` sits in your dump's folder, add
  *that* to Steam with no launch options — started with no arguments it plays
  the title beside it. Its switches are the built-in launcher's own, though,
  and its F1 menu saves to `%LOCALAPPDATA%\victory\victory-settings.txt`.

Options, requirements in full and the details are under
[How to run it](#how-to-run-it).

A fork of [VIctory](https://github.com/Marvisak/VIctory), a compatibility layer
that runs an Xbox Series title natively on Windows from files **you** supply,
tuned for **NVIDIA RTX** cards.

> **This repository contains no game files, code or assets.** You need your
> own legally obtained copy of the title. It is not affiliated with or endorsed
> by the title's developer or publisher, nor by NVIDIA. See
> [docs/asset-policy.md](docs/asset-policy.md).

## Built from many projects, and from running every one of them

This repository did not come from one place, and the base it stands on today
is the end of a long comparison, not the start of the work. Over several weeks
we built, ran and measured many projects on the same NVIDIA PC:
[Marvisak's VIctory](https://github.com/Marvisak/VIctory),
[fxceless's fork](https://github.com/fxceless/victory-fork),
[the 7900 XTX fork](https://github.com/avatarmanz/VIctory-7900XTX),
[Belobug's](https://github.com/Belobug/VIctory-Belobug-AMD),
[DexNom's](https://github.com/DexNom/VIctory),
[CGBJ's cool_fox](https://github.com/codec-d/cool_fox), Kelvaroq's, Neptune,
xcl (another layer for the same title) and then
[foxhound](https://github.com/readmet3xt-lab/foxhound). On each we found what
stopped it on an RTX card, fixed or worked around it, measured the result, and
carried what we learned to the next. Every pull request sent here was built
and run on the same card before it was merged. No single project got here
alone, and choosing the base that runs best was only one result of that work.

### What this fork brings

Not one fix but a long line of them: days of work, much of it around the clock,
across every one of those codebases, more than 300 measured runs on the same
RTX PC, and each fault chased towards its cause before the next build. In rendering, in
speed, in the picture and in simply being able to play it:

**Rendering fixes**

- **Draws no longer skipped on NVIDIA.** NVIDIA caps the view heap below what
  the title asks for; thousands of draws a frame were dropped, the screen
  rarely updated and the character jumped from place to place. The pool of
  descriptor slots was reworked until almost none were.
- **Menus, loading screens and subtitles on Series S**, black until then (the
  interface plane laid over the game), and **faces that move** (their network
  carried through as integers): ported from fxceless's pull requests 1189 and
  927 and made to work on this card.
- **The intro video without flicker**: its frames came out of order.
- **Black blobs gone**: a single bad number from a shader, spread by blur and
  the upscaler into patches on faces and in the air, is caught where it is
  written.
- **White, hazy rooms explained and tamed**: the title's ray tracing was
  running with its structure builder off, so every ray missed. Which passes
  can be left out without filling the picture with rainbow glitter was worked
  out pass by pass.
- **The ray-tracing structure builder running on NVIDIA**, on CGBJ's renderer:
  the draws dropped for it went from thousands a frame to one.
- **White-outs with black holes further into the game** followed up in frames
  captured in play: thousands of draws a frame were being dropped there for
  that same missing structure.

**Speed**

- **Memory compares moved to the card**: 11 to about 22 frames a second on the
  base of the time.
- **Settings measured, not guessed**: one switch at a time, on the same scene,
  run after run.
- **The base itself chosen by measurement**: the same rooms went from 15-17
  frames a second to 26-30, at a higher resolution.
- **The 30 frames a second were the title's own frame interval**, not the
  layer's limit: found, and lifted.

**Picture and frames**

- **DLSS in place of the title's upscaler**, with its model and mode to choose.
- **DLSS frame generation with up to six frames shown for each one rendered**,
  switched and changed while playing, without a restart, once it was on at the
  start or made ready with `-FrameGenReady` (foxhound's is 2x, set at the start). By Streamline's own count it shows exactly 2, 4 and 6.
- **Why frame generation showed nothing on a full 12 GB card**, found and
  fixed: the card's memory is now shared out so that it has room.
- **The frame rate at the top left of the picture**: frames rendered a second
  and, with frame generation, frames shown (`FPS: 28.4  FG: 170.4`).

**Playing it**

- **The F1 settings menu**, in every build: DLSS, frame generation, frame rate
  cap, console profile, picture size, the light estimates and the main speed
  switches. Each change is saved to `victory-settings.txt` at once and applied
  at the next start ("SAVE AND RESTART NOW" does that for you; lines marked
  LIVE change at once).
- **The F3 stats panel**, in every build: frame rate and frame time, frames
  shown with frame generation, draws, how busy the GPU and the submitting
  thread are, copies, RAM and VRAM. The menu switches it too.
- **The stage times** (F1 > STAGE TIMES (MS)), in every build: milliseconds a
  frame by stage in the top left corner, under the stats panel when it is on.
- **Open water without dark blocks.** Two of the title's water light programs
  run on 32-lane cards only in a form that left whole tiles of the sea dark
  (around boats, along shores, under bridges) and cost about 15 ms of the
  card a frame. The blocks are fixed now (64-lane programs on 32-lane waves),
  so both run unless WATER LIGHT in the menu is OFF
  (`VICTORY_WATER_LIGHT=0`): that leaves them out on 32-lane cards, for 30 fps
  instead of 25 on the first boat ride (RTX 5070) with water that is darker
  and bluer.
  `--set VICTORY_WATER_VOLUME_PORTALS=1` separately enables an experimental
  lowering for the volume-portals compute shader on 32-lane hosts. An explicit
  `VICTORY_WAVE_WIDE` setting takes precedence.
- **The screen stays on with a pad in hand.** The title's pad input arrives
  through GameInput's synthetic pad, which the system's activity timer never
  counts, so Windows turned the picture off mid-session on its display
  timeout. A display and sleep request is now held for the whole run
  (`VICTORY_KEEP_AWAKE=0` leaves the power plan alone).
- **One command to play**: the launcher builds the layer the first time and
  applies what the menu saved.
- **`Get-NVIDIA-DLSS.cmd`**: the eight NVIDIA files that are loaded, about
  70 MB, taken out of NVIDIA's 263 MB release without downloading the rest.
  NVIDIA's licence does not let a repository carry them, so they come from
  NVIDIA. DLSS Ray Reconstruction's two more (`sl.dlss_d.dll` and
  `nvngx_dlssd.dll`, 46 MB) come the same way and only where it is turned on:
  `Get-NVIDIA-DLSS.cmd -RayReconstruction` here, `victory get-dlss
  --ray-reconstruction` for the launcher, or by themselves at the next start
  whenever DLSS is on and Ray Reconstruction is not turned off
  (`--no-ray-reconstruction`, RAY RECONSTRUCTION off in F1, or
  `VICTORY_DLSS_RR=0`).

**Tested, not assumed**

- Every pull request sent here was read line by line and, where it touched the
  game, built and run on this card before it was merged: ten so far.

Where each of these is today: this fork's own code in this tree is the F1
menu, the stats panel in every build, the water light switch, frame
generation from 2x to 6x with its live switching and memory handling, the
lifted frame rate cap, the frame rate line, the launcher and the NVIDIA file
fetcher. The foxhound line carries the descriptor slots, the
compares on the card, the interface plane and the face network in its own
form. The black-blob scrub, the graphics card picker and the ray-tracing
builder path are in this repository's history, and come over as this base
turns out to need them.

### The base since 2026-11-26: foxhound

On 2026-11-26 this fork moved onto
[readmet3xt-lab/foxhound](https://github.com/readmet3xt-lab/foxhound)
(`02fc18a`, GPL-3.0-or-later). On the same PC it ran the same rooms at close to
twice the frame rate of what this fork had, at a higher resolution, so its
tree is now this one's, with its history kept, and this fork's own additions
are on top. What foxhound is and how it got there is in its own README, kept as
[docs/README-foxhound.md](docs/README-foxhound.md); its measurements are in
[docs/findings.md](docs/findings.md).

What foxhound brings:

- the Series X profile at a native 2560x1440;
- DLSS Super Resolution and DLSS Frame Generation through NVIDIA Streamline,
  loaded when the game runs (nothing of NVIDIA's is needed to build);
- an estimate of indirect light and of reflections in place of the title's ray
  tracing, and fewer stalls at scene cuts.

What this fork has on top of it is under
[What this fork brings](#what-this-fork-brings) above.

## Where it stands

Tested on one PC: Windows 11, Ryzen 7 9800X3D, 64 GB RAM, **GeForce RTX 5070
12 GB**; the title's Xbox Series build v1.0.2.1, Series X profile, 2560x1440
output, DLSS Quality. Frame rates are the layer's own count, in the opening
rooms.

| | |
|---|---|
| Opening rooms | mostly 26-30 frames a second rendered (33-38 ms a frame) |
| Frame generation | 2x to 6x on top of that: by Streamline's own count, exactly 2, 4 and 6 frames shown for each one rendered |
| Device losses, crashes | none in the measured runs |
| Before this base (Series S, 720p to 1080p by DLSS) | 15-17 frames a second in the same rooms |

foxhound's own measurements, on an RTX 4070 SUPER, are in its README.

What is known to be wrong:

- **No ray tracing.** The title's own is off (`VICTORY_BVH_BUILDER=1`, or the
  menu's RAY TRACING, turns it on: slow and with a broken picture on this
  base). An estimate stands in for indirect light and reflections.
- **Frame generation needs room in the card's memory.** The layer fills the
  card with textures up to its budget; with frame generation on from the start
  the launcher holds a fifth of the budget back (a little less while it is only
  ready), so a few more textures can come late. Switched on from the menu on a
  full 12 GB card it can still say that memory is past the budget; it then
  runs, perhaps unevenly.
- **Frames are only generated while the game's window has the focus**, and
  about a second passes after a change before they come.
- **The first run of every new build stutters** while the driver compiles
  pipelines (foxhound's README, *Warming up*, says how to make them ahead).
- **32:9 (-Res wide, VICTORY_DISPLAY_WIDE) has not been run on the title.** It
  is written (the image is patched for the wide output, the interface composite
  is placed in the middle, DLSS and frame generation take the wide sizes from
  the title) and compiled, not seen. What a first run has to show is listed in
  docs/dlss.md's 32:9 notes. If the world looks stretched, the title kept a
  16:9 camera: try VICTORY_ASPECT=5120x1440 with it (it widens projections in
  our copy only, so the title's own culling stays narrow).
- "SAVE AND RESTART NOW" can leave the old game's process behind without a
  window; it goes when the PC restarts.
- What foxhound lists as wrong (the heat-haze pass left out, hitches in
  cutscenes) applies here too.

## How to run it

You need Windows 10 or 11 (x64), a CPU with AVX2, 32 GB of RAM or more, an
SSD, an NVIDIA GeForce RTX card with a recent driver (RTX 40 or later for frame
generation, with hardware-accelerated GPU scheduling on; more than 2x needs an
RTX 50), [Rust](https://rustup.rs) (the toolchain is pinned), the Visual Studio
Build Tools with "Desktop development with C++", and **your own dump** of the
title's Xbox Series build v1.0.2.1 (the folder with
`game_scarlett_master.exe`).

The translated shaders need a D3D12 runtime and GPU driver that support Shader
Model 6.6 with directly indexed descriptor heaps. Parts of the world drawn with
mesh shaders also require GPU support (`D3D12_OPTIONS7`). GeForce RTX 20 series
and later have this feature. GeForce GTX 10 series cards lack it even with the
Agility SDK installed.

```powershell
git clone https://github.com/Kemerd/Broadside-RT
cd Broadside-RT
copy victory.example.toml victory.toml      # then set game_dir to your dump's folder, outside this one
.\Get-NVIDIA-DLSS.cmd                        # once: NVIDIA's DLSS and frame generation files, about 70 MB
.\Get-D3D12.cmd                              # once, Windows 10 only: Microsoft's newer Direct3D 12 runtime, about 22 MB
scripts\play-nvidia.ps1 -Exe 'D:\Games\MyDump\game_scarlett_master.exe'
```

The first start builds the layer (a few minutes). `Get-NVIDIA-DLSS.cmd` gets
NVIDIA's files from
[NVIDIA-RTX/Streamline](https://github.com/NVIDIA-RTX/Streamline) into
`nvidia-sdk\` (git-ignored). They are NVIDIA's, under NVIDIA's licences, which
are saved beside them; this repository does not carry them and may not. Nothing
is downloaded unless you run that file; `VICTORY_STREAMLINE_DIR` names another
folder if you have the Streamline SDK already.

`scripts\play-nvidia.ps1` is `scripts\play-foxhound.ps1` under the name this
fork has always had; its options:

| Option | What |
|---|---|
| *(none)* | Series X profile, 2560x1440, DLSS Quality, no frame rate cap, frame generation ready but off |
| `-FrameGen`, `-FrameGenX 4` | frame generation on from the start, 2 to 6 frames shown for each one rendered |
| `-Dlss off` / `dlaa` / `balanced` / `performance` | the title's own upscaling, or another DLSS mode |
| `-Fps 60` | a frame rate cap (30 is the title's own) |
| `-SeriesS` | the Series S profile: 1280x720 inside, faster, softer |
| `-Res 1080to1440` / `4k` | scene at 1080p upscaled by the title / the stock 3840x2160 output |
| `-Res wide` | Series X at 5120x1440 (32:9): the title's own camera, culling and motion vectors made for the wide picture, the interface kept 16:9 in the middle; another wide size: `-Res 1440 -More @{VICTORY_DISPLAY_WIDE='3440x1440'}` |
| `-NoFrameGenReady` | frame generation only with `-FrameGen` (it is otherwise made ready at every start, so the menu can switch it) |
| `-FgType auto` / `dlss` / `fsr` | which frame generation (see the top of this page); FSR 3's DLLs from `VICTORY_FIDELITYFX_DIR`, else `amd-sdk\FidelityFX\bin` here |
| `-Preload` | every shader and the pipelines of earlier runs made before the game starts (once per build or driver; what is done is kept), with a progress window over the title's own splash screen: the step, how far it is, about how long is left, and Skip (or Esc) to start the game at once |
| `-Splash <file or URL>` / `-NoPreloadWindow` | another picture behind the preload's window (a URL is fetched once into `%LOCALAPPDATA%\victory\splash`) / the preload's progress in the console only |
| `-Build diag` | the diagnostics build (slower; captures, timelines, recording time in the F3 panel) |
| `-More @{VICTORY_X='1'}`, `-More VICTORY_X=1` | add or override any switch (the second form where a hashtable cannot be written: Steam's launch options, `play-args.txt`) |

The first wide start patches and writes its own copy of the image
(`images\native-1440p-5120x1440-...`), like the other pictures.

What the F1 menu saved (`victory-settings.txt`) goes over these at every start;
delete that file to go back to them. Full screen: start the game, then run
`.\scripts\fullscreen.ps1` in another window. Logs go to
`%LOCALAPPDATA%ictory\logs`, saves to `%LOCALAPPDATA%ictory\data`. Alt+Enter toggles
borderless full screen; exclusive full screen isn't used.

`Play-MyRig.cmd` (`scripts\play-rig.ps1`) is a wrapper around `victory.exe play`
that checks the PC first (commit room, a game process left behind, fast and slow
cores, the card's memory) and picks the settings for it. Its `-Summary` turns a
run's log into frame rate, stalls and memory numbers, so settings can be compared.
See [docs/rig-launcher.md](docs/rig-launcher.md).

If the menu works but loading a scene closes the game, see the
[Windows memory troubleshooting guide](docs/windows-memory.md). It shows how
to check memory on systems with 32 GB of RAM or GPUs with 8 GB of VRAM.

## How it works, and the findings

- [docs/README-foxhound.md](docs/README-foxhound.md): foxhound's own README
  (set-up by hand, warming up, its switches).
- [docs/troubleshooting.md](docs/troubleshooting.md): common errors and what
  to do about them.
- [docs/architecture.md](docs/architecture.md): the layer's parts.
- [docs/findings.md](docs/findings.md): measurements behind the choices.
- [docs/dlss.md](docs/dlss.md): DLSS and Frame Generation.
- [docs/hdr.md](docs/hdr.md): HDR10 output, what the title is told, and what DLSS and frame generation see.
- [docs/linux-proton.md](docs/linux-proton.md): building on Linux and first
  runs under Proton (experimental).
- [docs/fork-ray-tracing.md](docs/fork-ray-tracing.md): the title's ray tracing
  and the light estimate.
- [docs/asset-policy.md](docs/asset-policy.md): what may and may not be in this
  repository.
- [docs/crash-addresses.md](docs/crash-addresses.md): the stops seen most often,
  by their address in `crashes.log`, with what is known of each.

## Credits

A tree of other people's work with a little on top; the history is kept.

- **[foxhound](https://github.com/readmet3xt-lab/foxhound)** by
  readmet3xt-lab: the base of this fork since 2026-11-26, and through it:
- **[VIctory](https://github.com/Marvisak/VIctory)** by Marvisak and its
  contributors: the loader, the runtime services, the Direct3D 12 back end and
  the shader recompiler.
- **[fxceless/victory-fork](https://github.com/fxceless/victory-fork)**,
  **[avatarmanz/VIctory-7900XTX](https://github.com/avatarmanz/VIctory-7900XTX)**,
  **[codec-d/cool_fox](https://github.com/codec-d/cool_fox)**,
  **[DexNom/VIctory](https://github.com/DexNom/VIctory)**,
  **[Belobug/VIctory-Belobug-AMD](https://github.com/Belobug/VIctory-Belobug-AMD)**
  and the others foxhound's README names.
- Everyone who sent pull requests to this fork before the move; that work is
  in the history, on the branch that was `main` until then.
- Testing save sharing (F1 > EXPORT SAVE / IMPORT SAVE) with their own saves, in
  [discussion #520](https://github.com/trustno1-coder/VIctory-NVIDIA/discussions/520):
  [DueTonight](https://github.com/DueTonight) and
  [mikan123pro](https://github.com/mikan123pro).
- NVIDIA Streamline, DLSS and Reflex are NVIDIA's; they are loaded at run time
  from a folder you supply.
- Much of this fork's code was written with
  [Claude Code](https://claude.com/claude-code).

## License

GPL-3.0-or-later, as VIctory and foxhound. See [LICENSE](LICENSE); the one file
that is not covered is named in [docs/asset-policy.md](docs/asset-policy.md).
