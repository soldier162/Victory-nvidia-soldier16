# DLSS and DLSS Frame Generation (NVIDIA Streamline)

Three switches, all off by default:

- `VICTORY_DLSS=1`: DLSS Super Resolution does the title's FidelityFX upscaling
  (its `ffxDispatch`), from the same colour, depth, motion vectors, exposure and
  reactive mask into the same output, at the same place of the title's command
  list.
- `VICTORY_FRAMEGEN=1`: DLSS Frame Generation (2x) on our present, from the depth
  and motion vectors of the last upscaling submitted before the present.
- `VICTORY_DLSS_RR=1` (with `VICTORY_DLSS=1`; `victory play` and `PLAY.cmd` set
  it whenever DLSS is on, `VICTORY_DLSS_RR=0` turns it off): DLSS Ray
  Reconstruction draws in place of Super Resolution wherever the title's G-buffer is found and
  converted, once a survey in the run has confirmed how it is read (see "Ray
  Reconstruction"). Drawing in the title since 28 November 2026 ("The first
  runs with Ray Reconstruction drawing").

Nothing NVIDIA ships is in this repository. The library is loaded at run time
from a folder you name; if anything is missing (the folder, a signature, a
feature on this GPU, the device hand-over), the log says what, and the title's
own upscaling and our plain present run as before.

## Setup

1. Download NVIDIA's Streamline SDK release (NVIDIA RTX SDK license) from
   <https://github.com/NVIDIA-RTX/Streamline/releases> and unpack it outside the
   repository. Tested: `streamline-sdk-v2.14.16.zip`, unpacked to
   `C:\dev\sdk\streamline-sdk-v2.14.16`. Its `bin\x64` folder holds what is
   loaded:
   - `sl.interposer.dll` (loaded by us; its Authenticode signature is checked),
   - `sl.common.dll`, `sl.dlss.dll`, `sl.dlss_g.dll`, `sl.reflex.dll`,
     `sl.pcl.dll` (Streamline's plugins; it checks their NVIDIA signatures),
   - `nvngx_dlss.dll` (DLSS Super Resolution, 310.x), `nvngx_dlssg.dll` (DLSS
     Frame Generation),
   - `sl.dlss_d.dll` and `nvngx_dlssd.dll` (Ray Reconstruction, 46 MB, only
     loaded with `VICTORY_DLSS_RR=1`). The launcher fetches both into its own
     NVIDIA folder (`%LOCALAPPDATA%\victory\nvidia-sdk\Streamline\bin\x64`)
     at the next start whenever Ray Reconstruction is on, which is every start
     with DLSS on unless it is turned off (`victory play
     --no-ray-reconstruction`, RAY RECONSTRUCTION off in F1, the Ray
     Reconstruction choice of `PLAY.cmd`, `--set VICTORY_DLSS_RR=0`); a
     download that fails or does not come leaves Super Resolution drawing and
     the start going on; `victory get-dlss --ray-reconstruction` fetches
     them at once. `PLAY_FRAMEGEN.cmd` (`scripts\play-foxhound.ps1`) does the
     same into the repository's `nvidia-sdk` folder when F1's saved settings
     (or `-More`) do not turn it off, as it is on with DLSS there too. It writes into no other folder: for a
     `VICTORY_STREAMLINE_DIR` of your own, `scripts\get-nvidia-sdks.ps1
     -RayReconstruction` (with `-To` for another folder than the repository's
     `nvidia-sdk`) fetches them. Without them the log names the missing file,
     the folder and these ways to get it, and Super Resolution runs. Tested:
     the script's fetch (both files, and only the two again after they were
     deleted); not run yet: the launcher's fetch on a first start.
   A newer `nvngx_dlss.dll` (the DLSS SDK, <https://github.com/NVIDIA/DLSS>,
   `lib\Windows_x86_64\rel`) can replace the one in that folder.
2. `VICTORY_STREAMLINE_DIR=<that bin\x64 folder>`; the default is
   `C:\dev\sdk\streamline-sdk-v2.14.16\bin\x64`.
3. Check the PC without the title (a few seconds):
   - `victory upscaler-check`: Streamline loads, and what this GPU supports.
   - `victory upscaler-check --device`: the host device is made and handed over
     to Streamline, DLSS's render sizes for the output are listed, and DLSS runs
     three times on stand-in textures.
   - `victory upscaler-check --present`: as `--device`, then three seconds of
     presents in a window of ours with frame generation on stand-in depth and
     motion vectors and a stand-in colour without the interface; it reports how
     many frames frame generation showed and how many presents were tagged
     with that colour. With a device, the check ends by switching frame
     generation off, letting the swap chain go and calling `slShutdown`
     (`VICTORY_CHECK_TEARDOWN=0`: not; the process then fails fast at its
     exit, code 0xC0000409, which some shells show as 9).
   - `VICTORY_STREAMLINE_PRESENT=1` with `--present`: DLSS alone, 120
     upscalings with a present after each through Streamline's proxy of our
     swap chain (no "presentCommon() was not observed" may follow).
   - `VICTORY_DLSS_RR=1` with `--device`: after the DLSS rounds, Ray
     Reconstruction runs three times on stand-in guides in the mode it picks
     over its own optimal sizes, with `VICTORY_RR_PRESET`'s model, its
     estimated video memory is printed, and Super Resolution runs once more
     after it (history reset). If it did not load, one line says why (an
     unknown `VICTORY_RR_PRESET`, its two files missing, or no answer from the
     plugin or the GPU). See "The first Ray Reconstruction runs without the
     title".

Windows 10 2004 or later, a GeForce RTX GPU (frame generation: RTX 40 or
later), hardware-accelerated GPU scheduling on (frame generation needs it).

## Black screen after shader precompilation

The first launch after precompilation or an update can take a few minutes.
If the screen stays black after three minutes, try these checks one at a time.

1. In the NVIDIA App, open **Graphics → Program Settings**, then select or
   add `victory.exe`. Set its **DLSS Override** options to **Off** or
   **Use the 3D application setting**, then launch again.
2. If the screen is still black, open PowerShell in the folder containing
   `victory.exe`. Launch once with DLSS off to see whether the picture returns.

   ```powershell
   .\victory.exe play --dlss off
   ```

If the problem persists, include the play log from a run of at least three
minutes when reporting it. See the [README](../README.md) for where to find
the logs and what to include.

## Switches

| Variable | Values | Default | What |
|---|---|---|---|
| `VICTORY_DLSS` | `1` | off | DLSS in place of the title's FidelityFX upscaling |
| `VICTORY_FRAMEGEN` | `1` | off | DLSS Frame Generation on our present; needs `VICTORY_THIN=1` or `VICTORY_ASYNC_SUBMIT=1` (the line of submissions) |
| `VICTORY_DLSS_RR` | `1` | on with DLSS in `victory play` and `PLAY.cmd` (`0` off); the layer alone: off unless `1` | DLSS Ray Reconstruction in place of Super Resolution: its plugin is loaded beside DLSS and checked, and it draws wherever the title's G-buffer is found and converted that frame, once the survey (`VICTORY_RR_SURVEY`) has confirmed the reading; Super Resolution takes every other upscaling (see "Ray Reconstruction"); needs `VICTORY_DLSS=1` (without it a warning and no change); the launcher fetches its two files ("Setup"); F1 item "RAY RECONSTRUCTION" (off is saved as `0`), `victory play --no-ray-reconstruction` (`--ray-reconstruction` is still accepted and changes nothing), applied at the next start |
| `VICTORY_RR_PRESET` | `default`, `d`, `e`, `f` | `default` (NGX picks F) | the Ray Reconstruction model for every mode: D, E and F are its transformer models, F the newest; any other value leaves Ray Reconstruction off for the run with a warning while the rest of DLSS runs; F1 item "RAY RECONSTRUCTION MODEL", applied at the next start |
| `VICTORY_DLSS_NR` | `1` | off | DLSS Neural Rendering (Streamline feature 1004): its feature is added to those Streamline loads beside Ray Reconstruction's, support, the requirements Streamline states and the buffer tags it says are required are logged, and the plugin and the model are looked for in the Streamline folder and their signatures checked; nothing is drawn by it, because its options header is not public (see "Neural rendering"); needs `VICTORY_DLSS=1` (without it a warning and no change); F1 item "NEURAL RENDERING (OPTIONS PRIVATE)", applied at the next start |
| `VICTORY_RR_SPECULAR_MOTION` | `0` | on | `0`: the title's motion vectors are not tagged a second time as Ray Reconstruction's specular motion vectors (by default they are, when they are render-size; see "What Ray Reconstruction is given"); no F1 item |
| `VICTORY_RR_SURVEY` | `0`, or an upscaling number | `60` | the survey of the G-buffer reading: its first sample is taken at the n-th upscaling with a G-buffer; `0`: no survey, the reading is trusted and Ray Reconstruction draws at once; another value warns and means 60; diagnostics, no F1 item |
| `VICTORY_RR_NORMALS` | `oct24`, `octahedral`, `xyz` (`view-xyz` and `world-xyz` mean `xyz`) | `oct24` | the layout of the normals target: `oct24` the title's (g, b, a one 24-bit word holding a 12-bit octahedral pair), `octahedral` an 8-bit pair * 0.5 + 0.5 in rg, `xyz` rgb as xyz * 0.5 + 0.5; the normal is passed on in the space it is stored in; read once; needs `VICTORY_DLSS_RR`; no F1 item |
| `VICTORY_RR_GBUFFER` | `<albedo>,<normals>,<roughness>,<fourth>` | `0,1,gloss:1.r,f0:2` | which of the four G-buffer targets (0 to 3, the title's slot numbers) holds what: the roughness `<i>.<c>` (`c` one of `r g b a`) or `gloss:<i>.<c>` (roughness is one minus it); the fourth `f0:<i>` (that target's rgb is the title's reflectance code, and the albedo is the diffuse part already), a metalness channel `<i>.<c>` (F0 between 0.04 and the albedo, the diffuse part the albedo times one minus it) or `none` (F0 0.04); the first reading, before the title's shaders were read, is `VICTORY_RR_NORMALS=view-xyz VICTORY_RR_GBUFFER=0,1,2.r,2.g VICTORY_RR_ALBEDO=srgb`; read once; no F1 item |
| `VICTORY_RR_ALBEDO` | `view`, `srgb`, `linear` | `view` | how the albedo's bytes are made linear: `view` as the title's own view of the target reads them (sRGB where its view or the texture is sRGB), `srgb` always decoded, `linear` as stored (an sRGB texture is still read through its sRGB view); read once; no F1 item |
| `VICTORY_RR_GREY_F0` | a comma list of shading models (0 to 31), or `none` | `21,22` | the shading models (target 0's alpha & 31) whose reflectance is target 2's red alone: the guide pass gives them red's F0 in all three channels, as the title's subsurface lighting does (see "Target 2 for the skin models" below); with the reflectance read from target 2 (`f0:<i>`) only; another value leaves Ray Reconstruction off for the run with a warning naming it; read once; diagnostics, no F1 item |
| `VICTORY_RR_TARGETS` | `1`, or a comma list of upscaling numbers | off | diagnostics: logs the textures the title's passes write around the upscaling, lines start `RR targets:`; `1` samples the 1st, 300th and 3000th upscaling (so `1` cannot mean only the first; `1,2` can), a list such as `1200,5000` those; needs `VICTORY_DLSS=1`, not the Ray Reconstruction plugin; no F1 item (it costs a lock and a hash per draw and dispatch while on) |
| `VICTORY_DLSS_MODE` | `dlaa`, `quality`, `balanced`, `performance`, `ultraperformance` | `quality` (`dlaa` with frame generation alone) | the scene's size: 1, 2/3, 0.58, 1/2, 1/3 of the output; the DLSS mode follows the sizes the title then passes |
| `VICTORY_DLSS_RANGE` | `0` | on | where no mode's optimal render size holds the title's render (a driver override can answer one size of its own for every mode), the mode whose range of render sizes (the least and the most each answer gives) holds it is taken, for Super Resolution and Ray Reconstruction alike, with one line in the log; `0`: not, as before the fallback existed; no F1 item |
| `VICTORY_DLSS_PRESET` | `default`, `auto`, `j`, `k`, `l`, `m` (`e`, `f` deprecated) | `default` | the DLSS model: one letter for every mode, or `auto` for what NVIDIA's own override recommends per mode (`m` at performance, `l` at ultra performance, `k` elsewhere). `m`/`l` cost extra tensor work without native FP8 (RTX 20 and 30), so `default` stays the shipped default |
| `VICTORY_STREAMLINE_DIR` | a folder | see above | where `sl.interposer.dll` and the rest are |
| `VICTORY_STREAMLINE_LOG` | a folder | none | Streamline's own log files there, verbose |
| `VICTORY_DLSS_JITTER` | `x,y` | `1,1` | multipliers for the jitter DLSS is given (`-1,1` flips x) |
| `VICTORY_DLSS_MV` | `x,y` | `1,1` | multipliers for the motion-vector scale |
| `VICTORY_DLSS_REACTIVE` | `0` | on | `0`: the title's reactive mask is not given to DLSS |
| `VICTORY_FSR_PATH` | `1` | off | the title's FidelityFX path at `VICTORY_DLSS_MODE`'s scale with its own FidelityFX (no Streamline): the comparison for DLSS; Series S only, at `quality` or `dlaa` (see Frame generation alone) |
| `VICTORY_FRAMEGEN_HUDLESS` | `0` | on (with `VICTORY_FRAMEGEN=1`) | `0`: no colour without the interface is copied or tagged on Series X (generated frames then warp the interface) |
| `VICTORY_STREAMLINE_PRESENT` | `1` | off | DLSS without frame generation: our swap chain is Streamline's proxy of it, so Streamline sees the presents (no "presentCommon() was not observed") |
| `VICTORY_REFLEX` | `on` (or `1`), `boost` | off | Reflex by itself, with or without frame generation, whenever Streamline is loaded (`VICTORY_DLSS=1` or `VICTORY_FRAMEGEN=1`): `slReflexSleep` where the title asks for the reading that opens a frame's simulation (where its frame begins while it reads no input), the latency markers at their own times, a line of Reflex's state every ten seconds. `on`: low latency; `boost`: low latency with boost. Unset: every call made of Streamline is as before the switch existed |

## How it works

**Where the title upscales.** The title imports `ffxCreateContext`,
`ffxDestroyContext`, `ffxQuery` and `ffxDispatch` from
`amd_fidelityfx_loader_xbox.dll`, which loads `amd_fidelityfx_upscaler_xbox.dll`
itself. With a switch on, the executable's imports of the loader are bound to
ours (`victory_hle::modules::fidelityfx::Interpose`), which call the title's own
DLL for everything; only an upscale `ffxDispatch` (type `0x10001`) is taken. The
title's upscaler context stays the title's own, so its upscaling runs again on
any frame DLSS does not take.

**Series X does not use FidelityFX by itself.** Run logs: the upscaler DLL is
loaded on every Series S run and on no Series X run (stock or 1440p). The
renderer selection at title+0x7e9421 picks renderer 7 (the FidelityFX path)
only when the console is a Series S (title+0x75140 tests the device type for
6, Lockhart) and a capability bit is set; Series X takes renderer 6, the
title's own temporal pass. So with DLSS or frame generation available, the app
patches the image (`native_1440p::prepare_upscaler`, from DexNom's
`prepare_fsr_4k`): renderer 7 always, and the FidelityFX path's render size
code at title+0x28ef69a notes the FidelityFX quality mode of `VICTORY_DLSS_MODE`
and takes its scaled branch, whose scale is the mode's. The title computes the
render size itself there (scale times the output size, truncated); it does not
ask `ffxQuery` for it, so a query answer cannot change it. The temporal scene
scale (title+0x28f1e7e) is set to the same scale, as the stock Series X image
pairs them (2/3 each). Every patched instruction is checked against the stock
bytes first (the test `patches_the_upscaler_path` does so with the retail
executable). Image caches: `images\native-1440p-upscaler-<mode>-sdr` (with
`VICTORY_NATIVE_1440P=1`), `images\upscaler-<mode>` (otherwise).

**At the dispatch.** On the title's thread the dispatch's textures are checked
(host copies, states a shader can read or write); then a step is put into the
title's list (`crate::list::external`): run at once, or with `VICTORY_THIN=1`
written into the list's stream and run where it is translated, in order. The
step prepares the inputs as a compute shader's would be prepared (aliased
views, uploads of title-written textures, depth twins), moves each into the
state the title gave FidelityFX, records `slEvaluateFeature` into the host list
with the textures as local tags in those states (Streamline moves them to what
it needs and back), marks the output as written on the host, and has the
title's draw state set again before its next draw. Viewport 1, frame index =
the upscaling's number.

Constants from the dispatch: jitter, motion-vector scale (FidelityFX's scale
over the render size), near, far, vertical field of view, reset; from the
context's flags: HDR, inverted depth, auto exposure (no exposure texture),
display-resolution motion vectors, jittered motion vectors. The title passes
no camera matrices: the projection is made of the field of view, the render
aspect and the depth range; camera motion is in the motion vectors, so the
clip-to-previous-clip matrices are the identity and the camera stands at the
origin. DLSS Super Resolution reads none of the matrices; frame generation may.

**Frame generation.** Streamline is used with manual hooking: nothing of D3D12
or DXGI is hooked globally. The host device is handed over (`slSetD3DDevice`);
the direct queue is made through Streamline's device proxy (the native queue
behind it runs everything); our swap chain is made through its factory proxy
on the queue proxy. A list that recorded an upscaling is noted; when it is
submitted, its depth and motion vectors become the latest. Each present (on
the line's thread, `VICTORY_THIN=1`) then gets a frame token of the title's
frame number, the latency markers (simulation, render submit, present), the
constants and the depth and motion-vector tags in the states the submissions
left them in (viewport 0), and frame generation is switched on; a present
without a new upscaling (menus, loads) switches it off and clears the tags.
Reflex low latency is on (frame generation needs it); without `VICTORY_REFLEX`
`slReflexSleep` is not called and the markers are all sent at the present. On
Series S, whose interface is a second plane, the scene plane is the colour
without the interface and the interface plane its colour and alpha
(premultiplied, as our composer blends them).

**Reflex by itself** (`VICTORY_REFLEX=on` or `boost`; code:
`streamline.rs` and `streamline/reflex.rs`). Reflex and the latency markers
(PCL) are asked for whenever Streamline is loaded, and `slReflexSetOptions` is
called once with the mode the switch names. A Reflex frame is one index:
every frame token of it is made from that index (`slGetNewFrameToken` with
the index, where the token is used), on whichever thread.

Where the sleep goes. The title begins its frames with a wait for the frame
origin (`frame.rs`) and hands that wait's token to the frame's submissions
and its present. The first runs with the sleep and the simulation start at
that wait (2026-11-26, two runs) showed the title reading its pad once a
frame and after the frame's first submission: in the world 101 of 108 frames
in ten seconds had their reading too late for an input sample, and none had
one. What a frame submits right after its origin wait is a simulation made
before it; the reading that follows is the input of a later frame's
simulation, and the sleep at the origin wait held back a finished frame.
Reflex's sleep belongs right before the input of the simulation it paces,
and the guide (`ProgrammingGuide.md` 2.10) gives a frame's token where its
simulation starts and the same token to its rendering and present. So now
the reading opens the simulation, and the next origin wait takes it:

| When | Thread | Call |
|---|---|---|
| the title asks GameInput for its current reading, before the reading is picked, when no simulation is open, the newest frame's simulation has ended at its submission, and the thread is the one that opens simulations | the reading's | `slReflexSleep` with a new index, then simulation start and controller input sample of that index |
| the next origin wait (the frame takes the open simulation: its token now names that index) | the title's | nothing |
| the origin wait of a frame with no simulation to take | the title's | a new index; simulation start at once while more than half of the last 8 frames took a simulation (a reading missed), else `slReflexSleep` first, as before |
| the title's first `ExecuteCommandLists` with the frame's token on a queue of the direct list type (a copy or compute queue's submission is not the frame's render submission) | the title's | simulation end, render submit start |
| our present of the frame begins | the presenting one | render submit end (and before it what the frame still owes), then present start |
| our present returned | the presenting one | present end |

So the sleep delays the title's reading to just in time, the reading's
simulation runs between the simulation start and end, and the latency Reflex
measures and reduces starts at the input. This takes the title to be one
frame deep (the simulation read after frame N's first submission is the one
frame N + 1 submits); from outside the title one frame deep and two look the
same. Further readings of an open simulation (other kinds, other devices)
send nothing and sleep no more; a reading on another thread than the one
that opens simulations never sleeps (that role passes on after 8 frames
without an opening); a reading before the newest frame's simulation ended
opens nothing (it is that simulation's, or that frame is in its sleep at the
origin wait, so two sleeps never overlap). The origin wait that comes takes
the open simulation however long after its reading (in the world's slow
stretches that is 80 to 370 ms). A reading that comes while a simulation has
waited longer than four of the last intervals between origin waits, and at
least 250 ms, lets it go and opens another (the title read input and began
no frame, as in a load). A menu that reads every tenth frame keeps the sleep
at the origin wait on the other nine: Reflex's guide has `slReflexSleep`
called always, and whether its pacing bears frames without one the guides on
disk do not say.

Each marker goes once a frame and in that order. The title's present is bound
to its frame when the title calls it (by the frame token in its first plane,
else by order), so the host's present finds the frame's index when its turn
comes on the line's thread, where the title may already be in its next frame.
A frame that never submits gets its simulation end and render submit start at
its present. The indexes the host presents keep rising (frame generation's
constants and present markers use them): a second present of one frame's
token gets that frame's index and sends no marker again; another present the
title began no frame for takes the simulation a reading opened, if one is
open, and completes it, and else (the check's) gets a frame of its own with
every marker there. With
frame generation the present's constants and tags use the same index: the
one the reading opened, so the constants, the tags, the present's markers and
the simulation's all name one frame. The DLSS upscaling's tokens are not
these (they count upscalings) and did not change.
`sl_pcl.h` 2.14.16 has no general input-sample marker any more (6 is struck
out as deprecated): the controller's (13) is the one sent, for a pad or a
keyboard reading. The latency ping (`ePCLatencyPing`, a window message) and
the flash indicator are not sent.

A token is Streamline's object and the headers do not say how many it keeps
(`sl_core_api.h`: no more than three frames in flight are expected; the guide
makes one a frame). With the switch about nine are made a frame on three or
more threads, so while one is in use no other is made: a lock is held from
`slGetNewFrameToken` until the call that reads the token has returned (a
frame's markers; `slSetConstants` and `slEvaluateFeature` of the upscaling;
`slSetConstants` and `slSetTagForFrame` of frame generation, whose token is
made after the lock of the calls is taken). A marker may therefore wait for
as long as an upscaling takes to record; the ten-second line has the wait.
The one token read without the lock is the sleep's: held across the sleep the
lock would stop the markers of the frame before. The lock of the frames'
bookkeeping is let go once a marker's token is made, before the markers are
sent: the next thread to decide waits for the token's lock and its markers
still leave after these, but a submission of the title's that owes nothing
does not wait for another thread's `slPCLSetMarker`. Without the switch there
is no lock.

The sleep has no bound in the header and runs on the title's thread (the one
that reads input, or the one that waits for the frame origin), so its length
is watched: the longest of each place is in the ten-second line, one over
250 ms is warned of once, and after one over 2 s no further sleep is asked for
in the run (one warning; the markers go on). A sleep that never returns
cannot be ended from our side. If the title holds a lock of its own while it
reads input, a thread that waits for that lock stands for the sleep too; the
longest sleep at a reading says how long that can be.

**The colour without the interface on Series X.** There the title keeps the
interface in a target of its own (3840x2160, RGBA8, with its own depth) and
blends it over the frame itself: one triangle with the shaders vertex
`0602c2384acbb3b2`, pixel `a78d088fa55aa495` (blend one, 1 - source alpha: the
interface target is premultiplied), the last draw into the texture it presents,
after the scene's composite into that texture. Every frame listing of
2026-11-26 has it once a frame (stock 3840x2160 output), and the 1440p runs
with DLSS bind the same pipeline from frame 3 on. With frame generation
(`crate::streamline::before_target_draw`, called by `draw::State::draw`): in
front of that draw, when its one target is a texture the title presented
before, the target is copied into a texture of ours (two, in turn; the back
buffer's size and format, always a copy's destination), recorded into the
title's list at that place. A list makes one copy. When the list is submitted
the copy is noted, and the present of that texture tags the first copy
submitted since its last present as `kBufferTypeHUDLessColor`. Other pipelines
that draw into a presented texture are named in the log once each: an interface
element drawn there before the composite would be in the copy, one drawn after
it is warped as before. The interface target is not tagged as the interface's
colour and alpha: its size is not the back buffer's at a 1440p output.

**The camera's planes.** The title names the far plane first (near 10000, far
0.15, inverted depth), which FidelityFX takes in either order: its upscaler
reads the smaller distance as the near plane and lets the inverted-depth flag
say which end of the depth range it is. Streamline names the planes as they
are, so the common constants put them in order where they are made
(`plan::Camera::constants`, through `planes_in_order`): near 0.15, far 10000,
and `cameraViewToClip` and its inverse made of them, for Super Resolution,
Ray Reconstruction and frame generation alike. Before that, the upscaling's
constants took 10000 for the near plane, and the projection made of them was
an endless depth range from there; frame generation's present already ordered
the planes itself, so its constants are unchanged. The log lines that print
the dispatch's own fields still show the planes as the title names them. Unit
tested (`planes_named_far_first_are_put_in_order`); in the title, `DLSS Frame
Generation: first frame with depth and motion vectors tagged` should still say
near=0.15 far=10000, and Streamline's own log should carry no warning about
the constants.

**Notes on 32:9.** `-Res wide` (`VICTORY_DISPLAY_WIDE=5120x1440`) has been
written and compiled, not run on the title. A first run answers these, and the
log is where to look:

- How big is the interface target at 5120x1440? If it is 5120x1440 and not
  3840x2160, the middle band squashes it: set `VICTORY_UI_LETTERBOX=0`.
- Does the composite take its uv from interpolated vertices or from the pixel
  position? From vertices, the band shows the whole interface. From the pixel
  position, it shows only its middle half.
- Is the camera wide? If the world looks stretched, the title kept a 16:9
  camera.
- What does DLSS say is optimal? Read the `render sizes for [5120, 1440]` lines
  (Quality should come to 3413x960, the log has the real numbers).
- What does the frame generation line say at that size?

**Windowed and full screen.** The system's Alt+Enter is not taken for the
window on any swap chain the host makes (`DXGI_MWA_NO_ALT_ENTER`): Streamline
wants frame generation off across such a change, and FidelityFX's frame
interpolation swap chain hangs in exclusive full screen. Alt+Enter toggles
borderless full screen; exclusive full screen isn't used. The swap chain
keeps its size and the system scales it to the window. When the presented size or format
changes, frame generation is switched off before the swap chain's buffers are
made again, and on again at the next present with an upscaling.

**Frame generation alone** (`VICTORY_FRAMEGEN=1` without `VICTORY_DLSS=1`)
leaves the upscaling to the title's own FidelityFX, which is made for the
Series S sizes only (1280x720 or 1920x1080 in, 1920x1080 out); at other sizes
its upscaler is not made and the title divides by zero at its first upscaling.
So without DLSS (asked, or available on this card) the app leaves the
FidelityFX path out on Series X, where frame generation then gets no
upscalings and stays off, and on Series S keeps the scene at 1280x720 unless
the mode is `dlaa` (an `upscaling` line at the start says which). The same
holds for `VICTORY_FSR_PATH=1`. Use both switches on Series X.

## Ray Reconstruction

`VICTORY_DLSS_RR=1` (with `VICTORY_DLSS=1`; without it a warning and the
switch stays off) lets DLSS Ray Reconstruction draw in place of Super
Resolution at the title's upscale, wherever the title's G-buffer is found and
converted that frame, once a survey in the run has confirmed how the G-buffer
is read. Super Resolution takes every other upscaling. With the switch unset
every path is as without it.

**On by default.** `victory play` and `PLAY.cmd` set `VICTORY_DLSS_RR=1`
whenever DLSS is on, so Ray Reconstruction is on with DLSS. It is off with
`VICTORY_DLSS_RR=0` (`--set VICTORY_DLSS_RR=0`), with `--no-ray-reconstruction`,
with RAY RECONSTRUCTION off in F1 (saved as `0`; an empty saved value is the
default, which is on, in `victory play`, `PLAY.cmd` and `PLAY_FRAMEGEN.cmd` alike) and with the launcher's Ray Reconstruction question
answered Off; with DLSS off it is never asked for. `--ray-reconstruction` is
still accepted so that older command lines work, and changes nothing. A run of
15 minutes drew 22,000 upscalings with it and none failed or fell back to
Super Resolution, but that says the plumbing holds, not that the picture is
right: reflections and shadows still need a person's eyes for ghosting and
smearing before anyone calls it finished.

**From the launcher.** `PLAY.cmd` asks for Ray Reconstruction right after the
DLSS mode and saves the answer as `C_RR` in
`%LOCALAPPDATA%\victory\launcher-last.cmd`. A file written by a launcher from
before Ray Reconstruction has no `C_RR` line, and a start with the last
choices (Enter on the first screen, or `PLAY.cmd last`) then comes up with Ray
Reconstruction on, the default, unless F1's saved settings have RAY
RECONSTRUCTION off (they go over the last choices). A saved `C_RR=0` stays
off. The launcher writes `C_RR` from the next start on.

What has been seen, and where:

- In the title, the nine runs of "The first runs with VICTORY_RR_TARGETS" (a
  build from before the guide pass): the plugin loads, is supported on this
  GPU and answers at 2560x1440 and at 5120x1440, with frame generation on in
  all nine and HDR output in two. Super Resolution did every upscaling.
- Without the title, "The first Ray Reconstruction runs without the title":
  Ray Reconstruction evaluates on stand-in guides at 16:9, 21:9 and 32:9
  outputs in the mode and model asked for, with every tag of the table below,
  and Super Resolution runs cleanly after it.
- In the title with the guide pass and the survey built in, one run (28
  November 2026, frame generation and HDR on): supported and loaded
  (Streamline 2.14.16, NGX 310.9.16), the reading line, `the guide pass is
  built` and `G-buffer survey: the pass is built; the first sample is taken
  at upscaling 60`. It ended in the menus before the title's first
  upscaling, so no sample was taken and Ray Reconstruction drew nothing
  ("The first runs with Ray Reconstruction drawing").
- Not run yet: Ray Reconstruction drawing in the title at all; the guide pass
  on the title's own targets; a survey sample; Ray Reconstruction in the
  title with frame generation, with HDR output, at 21:9 or 32:9; the
  launcher's fetch of its two files on a first start (its folder now holds
  both; which fetch put them there was not traced).

**What runs.** Streamline loads the plugin (feature 1001, `sl.dlss_d.dll` and
`nvngx_dlssd.dll`, from the folder DLSS is loaded from) and asks whether this
GPU supports it; the plugin's own list of required tags and its version are
logged, and once that it is loaded and answering. At each upscaling the mode
is picked once, over Ray Reconstruction's own optimal sizes for the output
(each asked once and kept): of its five modes (DLAA, quality, balanced,
performance and ultra performance; it has no ultra quality: `DLSS-RR
Integration Guide.pdf` 3.2, in the release's `docs`) the one with the smallest
optimal size that holds the title's render size, as for Super Resolution. If
none holds it (a driver override can answer one size of its own for every
mode), the mode whose range of render sizes (the least and the most size each
answer also gives) holds it is taken, as for Super Resolution, with one line
in the log; `VICTORY_DLSS_RANGE=0` turns that off for both. If no range holds
it either, Super Resolution takes the upscaling. Ray Reconstruction has no
dynamic resolution (guide 3.3): a change of render size makes its feature
again. The model is
`VICTORY_RR_PRESET`'s in every mode: D, E and F are Ray Reconstruction's
transformer models, F the newest and NVIDIA's default (`sl_dlss_d.h`); unset,
NGX picks, and NGX 310.9.16 picks F: in Streamline's logs of the runs without
the title, NGX's Ray Reconstruction lines say "Using Default Overriden Preset
Preset_F" for the default and for `f` alike, and Preset_E for `e`, so the
choice reaches NGX (an earlier block of the same lines says Preset_D whatever
is asked; which call it belongs to was not traced).

The calls, in order: `slDLSSSetOptions` (Super Resolution's options, in the
same mode), `slDLSSDSetOptions` (the mode, the model, the normals and roughness
packed, the camera matrices left unset), `slSetConstants` (the reset forced on
a switch between the two features, whose histories are each other's stale
ones), then `slEvaluateFeature(FEATURE_DLSS_RR)` with the tags below. The first
Super Resolution upscaling after a Ray Reconstruction one first switches Ray
Reconstruction's mode off (`slDLSSDSetOptions`), since it overrides Super
Resolution while it is on. `slFreeResources` runs for both features when the
title's upscaler is destroyed. Ray Reconstruction's estimated video memory
(`slDLSSDGetState`) is logged after its first evaluation and after each change
of mode or size.

**What Ray Reconstruction is given.** Every input NVIDIA's guides name
(`ProgrammingGuideDLSS_RR.md`, section 4.1, and `DLSS-RR Integration
Guide.pdf`, 3.4, both in the Streamline release's `docs`), against what this
layer gives:

| Input | What the layer gives | Seen in a run |
|---|---|---|
| colour | the colour the title gives its FidelityFX upscale: HDR (the title's flag is set in all nine runs), lit and resolved by the title's own passes, its ray results included ("Whether it can be the denoiser" below). So Ray Reconstruction works here as a guided upscaler, not as the title's denoiser. A colour without the HDR flag leaves the upscaling to Super Resolution | the flag: the nine runs' `DLSS: upscaling recorded` lines (`hdr=true`) |
| depth | the title's, as Super Resolution gets it | stand-ins, without the title |
| motion vectors | the title's, as Super Resolution gets them (render size in all nine runs: `display_motion_vectors=false`) | stand-ins, without the title |
| diffuse albedo | target 0's rgb made linear (through an sRGB view where the title's view is sRGB, by the shader where our copy cannot take one), as it stands: the title's material shaders have already taken the metalness out. R11G11B10_FLOAT | the layout: shader code ("The title's G-buffer") |
| specular albedo | `EnvBRDFApprox2` of the guide (4.2.1), from F0 decoded from target 2 (F0 = e * e * (2 - e * e); for shading models 21 and 22, the skin, red's F0 in all three channels, as the title's subsurface lighting takes it, `VICTORY_RR_GREY_F0`), the roughness squared and N.V. The title keeps no specular albedo, and the layer has no view rotation for its world-space normal, so N.V comes from the surface the depth describes (the pixel and its nearer neighbour on each axis put back into view space; a neighbour off the picture or in the sky is not used, and with none on an axis N.V is 1). R11G11B10_FLOAT | shader code; the N.V source is an approximation |
| normals and roughness | packed in one R16G16B16A16_FLOAT texture (`normalRoughnessMode` packed): the 12-bit octahedral normal of target 1 decoded and passed as the title stores it, in world space with z up; the roughness 1 - target 1's red, linear, with no square root. NVIDIA takes normals in either space when specular motion vectors are given (integration guide 3.4.3) | shader code; the survey checks it in a run (not run yet) |
| specular motion vectors | the title's surface motion vectors tagged a second time (`VICTORY_RR_SPECULAR_MOTION`, on by default; only when they are render-size, as the guide wants). The guide's documented alternative to a hit distance with matrices: true for rough surfaces, whose reflections move with them, wrong for mirrors | stand-ins, without the title |
| specular hit distance, camera matrices | not given: the title computes no hit distance the layer can see, and passes no camera matrices (see "How it works"); the guide ties the matrices to the hit distance, so both stay unset (the header's defaults) | the plugin evaluates without them (no "Missing DLSSDContext inputs" in Streamline's logs of the runs without the title) |
| transparency overlay, colour before transparency, depth of field, subsurface scattering, responsivity | none: the title's passes for these are its own and nothing marks them for the layer | - |
| sky | told from the depth's far value (no G-buffer channel marks it): diffuse albedo 0.5, specular albedo, normal and roughness 0 (guide 3.4.1 to 3.4.4) | shader code |
| exposure, auto exposure, sharpness | given as to Super Resolution, but Ray Reconstruction ignores them (integration guide 3.7) | - |
| mode, render size | Ray Reconstruction's own five modes and optimal sizes, no dynamic resolution (above) | runs without the title |

**How the G-buffer is found.** By what it writes, with no hash and no name.
The title's deferred material draws bind six colour targets, the motion vectors
DLSS is given at slot 4. On a draw whose slot 4 is the motion target, slots 0
to 3, by the title's own slot numbers (from our records of its views, so a
null view moves no target up), are the G-buffer when all four are other
resources of the render size, slot 0 an 8-bit typeless, unorm or sRGB texture
and slots 1 to 3 8-bit unorm. The title's view formats are noted beside them
and logged. The imposter draws (motion at slot 2) and the draws that write the
motion vectors alone are not counted; the title's fixup pass rewrites the
imposters' pixels into the common layout before lighting. Only after eight
upscalings in a row in which no draw wrote the G-buffer (a menu, a load) is
there none: with `VICTORY_THIN=1` a single such upscaling is ordinary (the
upscaling's list can be translated before that frame's draws are counted), and
leaving it to Super Resolution would flip the two features and reset both
histories.

**How it is read.** As the title's shaders write and read it ("The title's
G-buffer, from its shaders"), which is the default of the three reading
switches: albedo in target 0 as its view reads it, the 12-bit octahedral
normal in target 1's g, b, a, the roughness 1 - target 1's red, F0 in target
2's rgb. `prepare` logs the reading in use. The first reading, made from
formats and bind order before the shaders were read, was wrong for the
normals, the roughness and the specular albedo; it stays reachable through the
switches (`VICTORY_RR_NORMALS=view-xyz VICTORY_RR_GBUFFER=0,1,2.r,2.g
VICTORY_RR_ALBEDO=srgb`) and no longer is the default.

**The survey: Ray Reconstruction draws only on a confirmed reading.** A wrong
reading would fail nowhere: Ray Reconstruction would draw from garbage normals
and nothing in a log would show it. So until a sample confirms the reading,
Super Resolution takes the upscalings. At the 60th upscaling with a G-buffer
(`VICTORY_RR_SURVEY`), a compute pass of ours is recorded into the title's
list where the guide pass goes. One thread an 8x8 tile, it compares the
normals the reading decodes (and the two other layouts the reading knows) with
the surface normals the depth describes, in view space, as least-squares sums
(M, the sum of g d^T, and C, the sum of d d^T, for the depth's normal g and a
decode's normal d), sums g and each decode's d on their own, and counts the
sky, the reflectance codes, the roughness in eighths, the albedo, target 0's
alpha bits and each shading model's surface. The fit R = M * inverse(C) is
the linear map that best takes the decoded normals to the depth's; a right
reading gives a rotation (the camera's, for normals stored in world space).

The decision (`survey.rs`; its constants were set from the raw sums of the
runs of 28 November 2026, "The first runs with Ray Reconstruction drawing",
each halfway between what the stored decode and the wrong ones measured):

- *Alignment.* Each decode's `align` is the centred (Procrustes) correlation
  of d with g: the means are taken off M (M - sum g sum d^T / n over the n
  fitted pixels), and the sum of its singular values is divided by the square
  root of g's spread about its mean times d's. It is 1 when one rotation or
  reflection takes d to g, near 0 for normals unrelated to the surfaces, and
  gives nothing to a decode that is only a bias. That matters here: the
  depth's normals face the eye by construction (they are turned toward it),
  so their mean is long (about 0.6 to 0.8), and a measure taken without the
  means would score a bias plus noise nearly as high as a true fit.
- *Fits* when R has a rotation's columns (all three 0.6 to 1.15 long, the
  |cos| of every pair at most 0.25: the first path, the bounds as before), or
  when its align is at least `ALIGNED` (0.51) and at least `ALIGN_MARGIN`
  (0.30) over the best of the other two decodes. Strong normal maps shorten R's
  columns while the alignment holds: the second path takes those.
- *Does not fit* when another decode is clearly ahead of it (the same two
  bounds the other way round), or when its align is under `UNALIGNED` (0.51,
  the level of `ALIGNED`: the runs put the line between related and unrelated
  decodes in one place) and its columns are no rotation (one under 0.3 long, or a pair's |cos| over
  0.6). Anything between is undecided.
- *Not counted.* A sample with under 15% of the render surface, under 4096
  fitted pixels, or decoded normals that do not span three directions (the
  smallest eigenvalue of C over the pixel count under 0.02: a floor, a wall,
  the sea, normals all one way), or the depth's own normals all one way
  (their spread 1 - |mean g|^2 under `DEPTH_SPREAD`, 0.21: glass or a fence
  across the picture, which the depth has in front of the G-buffer's
  surfaces, so that no decode can be aligned with it) saw too little. Its line says so, it gives its
  count back, and it does not use up one of the eight samples;
  `RECORDED_MOST` (32) bounds the samples recorded in a run, these included.
- *The verdict.* The reading's own decode fits: confirmed, Ray Reconstruction
  draws from the next upscaling. Another decode is clearly ahead of it:
  refuted at once, Ray Reconstruction is off for the run, and the warning
  names that decode, both aligns and its `VICTORY_RR_NORMALS` value. Only the
  reading's own align is low, with no other decode ahead: one such sample does
  not refute (one scene of glass, of water or a cutscene is no evidence
  against the reading), the second in a row (`REFUTING_IN_A_ROW`, 2) does. A
  counted sample that does not refute ends that row; one not counted leaves
  it as it was. Undecided, or the first low sample: the next sample 300
  upscalings later. No sample of eight decided (or 32 recorded): the reading
  stays unconfirmed for the run.
- 1200 upscalings after the confirmation one more sample is taken: an R more
  than 0.15 (Frobenius) from the first means the camera turned the fit, so the
  normals are stored in world space. It does not close the gate either way.

What R's rows tell, when a decode is aligned and its columns are still off:
the rows are view x, y and z. x and y alike with z apart is the field of
view's scale (a wrong field of view with the right aspect stretches the
depth's positions across the view against along it, which scales the
normals' x and y alike against their z); x and y
apart points at the aspect, or at a horizontal angle taken for the vertical
one. A determinant of minus is a reflection: one axis of the decode flipped.
In the runs of 28 November 2026 the stored decode's rows were x 0.88 to 1.00
and z 0.95 to 1.12, and y 0.33 to 0.84: y apart from x, but not in a fixed
ratio (y over x 0.37 to 0.95 from scene to scene, at 16:9 and at 32:9
alike). A field of view or an aspect taken wrong would scale every scene
alike, so these rows do not point at either; the field-of-view correction is
not made, and a run whose rows hold one ratio across scenes would be the
evidence for it.

Each sample's line is followed by a raw-sums line: the counters as the pass
left them, the fixed point (1/64) taken off, with M, C, sum g and each
decode's sum d. Any run's sample can be worked again offline from it, and the
constants above were set from the title's own numbers that way; the eight
samples they came from are in the survey's tests
(`the_runs_numbers_hold_their_margins`,
`a_wrong_reading_is_refuted_by_the_stored_decode`), which hold every margin
named above.

The counters are the one read-back of the feature, and the one exception to
"data the card made stays on the card" (`AGENTS.md`): 1 KB a sample (256
counters), copied into a read-back buffer behind the pass in the title's list,
read by a worker of ours (`victory-rr-survey`), never on a recording thread,
at most 32 times a run (eight that count). No pixel leaves the card. A sample
costs about 70 atomics a tile into 256 words, and one or two more for each
shading model in the tile (about 1.8 million at 1706x960); not measured.

**Why Super Resolution takes an upscaling.** Each reason is logged once: no
Ray Reconstruction mode takes the render size, no depth, the G-buffer reading
is not confirmed yet, no draw wrote the G-buffer in eight upscalings in a row,
none is known yet, its size is not the render size, the colour is not HDR, the
depth or a target is not readable by a compute shader, the camera has no
usable field of view or its projection cannot be inverted, the pass or the
textures are not built yet (both are made on worker threads), or a reading
switch value is not understood. If a Ray Reconstruction call itself fails, it
is off for the rest of the run and Super Resolution records that upscaling and
every one after.

**Bytes.** Only the targets the reading names are loaded (three with the
default, 12 bytes a pixel) plus the depth (five loads a pixel, nearly all from
the cache), and three textures of ours are written (16 bytes a pixel), all in
default heaps on the card: about 26 MB read and 26 MB written a frame at
1706x960, about 26 MB of video memory, beside the plugin's own (303 MB at
2560x1440 quality, 598 MB at 5120x1440 quality, from `slDLSSDGetState` in the
runs without the title). Nothing crosses the bus but the survey's counters.
The cost of the pass is not measured.

**Whether it can be the denoiser.** Ray Reconstruction replaces a denoiser
that works on a noisy ray-traced image. The title's rays feed screen probes, an
irradiance cache, shadows and half-size reflections, all resolved inside the
title before the colour reaches FidelityFX (`docs/fork-ray-tracing.md`); the
nine target logs show the ray results resolved at half size and filtered at
render size into textures other than the colour DLSS is given. So here Ray
Reconstruction is a guided upscaler fed an already resolved colour; whether
the title's resolve passes could be left out for it is not known.

**Known limits of the guides.** Where what Ray Reconstruction is given differs
from what its guide assumes, by the title's design and not by the reading:

- Glass, water and the other transparents are drawn after the G-buffer, by
  forward draws into the colour (the target logs count 57 writers of the
  colour in one frame). The four targets keep the surface behind them, so
  there the albedo, the normal and the roughness Ray Reconstruction gets are
  of what is behind, while the colour shows both; where such a draw writes
  the depth and the motion vectors too, the N.V and the motion are the
  transparent's. No transparency overlay and no colour before transparency is
  given: the title keeps neither apart. The runs' dumps show such draws
  writing the depth: a window's pane and a fence across the picture are
  planes in the depth in front of the G-buffer's surfaces. Through a window
  the sky then has the pane's depth, not the far value, so the guide pass
  does not give it the sky's defaults and passes the G-buffer's own values
  there (a black albedo, a downward normal); a survey sample through a fence
  is not counted (`DEPTH_SPREAD`).
- The specular motion vectors are the surfaces' own: right for rough
  surfaces, whose reflections move with them, wrong for mirror-like ones
  (calm water, glass, polished metal), whose reflections may smear or lag.
  There is no hit distance to work the true ones out from.
- N.V of the specular albedo comes from the surface the depth describes, not
  from the title's normal (the layer has no view rotation for its
  world-space normal): normal-map detail is missing from it, and at depth
  edges the nearer neighbour stands in.
- The colour is already lit, denoised and resolved by the title's own
  passes, its temporal ones included, before it reaches the upscale. Ray
  Reconstruction still upscales and anti-aliases it, guided by the G-buffer;
  it does not replace the title's denoising, and what it can add over Super
  Resolution here is from the guides (edges, materials), not a cleaner ray
  result.

## The title's G-buffer, from its shaders

What the four targets hold was read from the title's own shaders, offline, on
both sides: the passes that write the targets and the lighting passes that read
them. The normals (oct24, in world space) and target 0's sRGB view have since
been confirmed in runs ("The first runs with Ray Reconstruction drawing"); the
rest is from code. No shader text is kept here (`docs/asset-policy.md`): only
the layout, in our words. The guide pass reads the targets this way (the
switches' defaults), and the survey ("Ray Reconstruction") checks the normals
against the depth in every run.

**The layout in the target logs.** In all nine runs of "The first runs with
VICTORY_RR_TARGETS", at 1706x960 and at 3413x960 alike, the draws that write
the motion vectors DLSS is given come in three shapes:

- the deferred material draws (`PS_DeferredTextured` and its relatives, 80
  pixel shaders seen): six colour targets and the depth. Slot 0 is an 8-bit
  typeless texture (format 27), slots 1, 2, 3 and 5 are R8G8B8A8_UNORM (28) and
  slot 4 is the motion vectors (R16G16_FLOAT, 34). "Target 0" to "target 3"
  below are slots 0 to 3; slot 5 is a fifth 8-bit texture of extras;
- the imposter draws (`PS_Octa`, `PS_OctaVsplit`, `PS_OctaSLODReZ` and their
  relatives, six pixel shaders seen): slots 0 and 1 only, the same two
  textures, the motion vectors at slot 2, and a layout of their own (below);
- a few draws that write the motion vectors with no colour target beside them
  (`PS_VelocityFill`, `PS_AlphaVelocityDepthResolve`).

So the finder's rule (four other render-size targets on a draw that writes the
motion vectors) picks the material draws only, and the motion vectors are at
slot 4 there and at slot 2 on the imposters.

**The passes that write the same four textures afterwards, before lighting.**
All of them write through unordered-access views, so none is a draw the finder
counts, and the guide pass reads what they leave:

| Pass | What it does to targets 0 to 3 |
|---|---|
| `CS_2GBufFixupAndClearTemp` (one dispatch) | only where the stencil says imposter ((stencil & 23) = 3): rewrites the imposters' two-target layout into the four-target one |
| `CS_ProjDecalResolve_Scalarized`, `_Vectorized` | blends projected decals in: the albedo decoded, blended and encoded again, the roughness and the reflectance blended, the decals' normals gathered in an 8-bit texture of its own (it writes a second such texture as well) |
| `CS_ResolveToGBufferTiled_0` to `_7` (eight dispatches) | writes another layer's surface in (albedo, normal and roughness blended, reflectance and the 16-bit number of target 3 written), folds the decals' gathered normals into target 1 and resets the two decal textures; it also rewrites the motion vectors and slot 5 |
| `PS_TiledWeathering_*` (64 pixel shaders seen, about 40 draws a frame) | wetness, dust and the like: albedo, normal, roughness and reflectance decoded, changed and encoded again |

Every one of them decodes and encodes with the encodings of the table below;
none packs a channel differently or clears a target. The lists give the order
the passes were recorded in, per thread, not the order they ran in, and each
list stops at 200 passes: no other program was listed writing the four
textures in any of the nine logs, which is not proof that none does. Then the
tiled lighting draws (`VS_TiledLighting`, 128 pixel shaders seen) and
`PS_SSSResolve` read the four targets, the depth and the stencil, and write the
colour DLSS is given.

**What each channel holds.** "draw" is a deferred material draw's pixel
shader, "later" one of the four passes above, "reader" the tiled lighting or
the subsurface resolve.

| Target | Channel | Holds | Encoding | Known from |
|---|---|---|---|---|
| 0 | rgb | diffuse colour: the base colour already times one minus the metalness | sRGB-encoded bytes | draw: writes the base colour times one minus the metalness with no curve of its own, so its view of the typeless texture must be the sRGB one (inferred: the logs print the texture's format, not the view's). later: the decal resolve, the tiled resolve and the weathering draws decode the sRGB curve by hand, blend, and encode it again. reader: multiplies its diffuse light by rgb as loaded, with no curve and no metalness |
| 0 | a | the shading model's number in the low five bits, flags in bits 5 and 7 | integer / 255 | draw: small integers / 255. later: the fixup writes 5 or 0, the tiled resolve a number under 32. reader: the subsurface resolve branches on (a * 255) & 31, where 0 is "nothing to do": it turns the number into a set of feature bits, one of which (models 21 and 22 alone) makes the reflectance red's in all three channels (below); the tiled lighting tests bit 7 in one branch. The character material draw writes 21 or 22 with bit 5 set |
| 1 | r | one minus the linear roughness | plain | draw: 1 - saturate(roughness). later: the tiled resolve blends toward saturate(1 - roughness), the weathering draws blend it toward 1, the fixup carries the imposters' value over unchanged. reader: takes 1 - r, squares it into the GGX alpha (floor 0.001), and looks its environment table up by (N.V, the unsquared value) |
| 1 | g, b, a | the unit normal in world space (z up), octahedral, 12 bits a component | the three bytes make one 24-bit number g + 256 b + 65536 a: x is its low 12 bits, y its high 12, each trunc(2047.5 v + 2047.5) | draw: the interpolated normal, normalised, straight into this packing with no matrix. later: the fixup encodes it, the tiled resolve and the weathering draws decode and encode it. reader: decodes it and takes its dot products with the view ray and the light vectors directly; the space is the world's, see the second answer below |
| 2 | rgb | specular reflectance at normal incidence (F0), a channel each; for models 21 and 22 in red alone, green and blue holding other amounts | e = sqrt(1 - sqrt(1 - F0)), so F0 = e * e * (2 - e * e) | draw: 0.04 scaled by a material factor, rising with the metalness; the character material draw (models 21 and 22) encodes a reflectance this way in red only, and writes two other values in green and blue. later: the fixup, the tiled resolve and the weathering draws write the same square roots. reader: both the tiled lighting and the subsurface resolve compute e * e * (2 - e * e) a channel; the subsurface resolve then puts red's in green and blue for models 21 and 22 |
| 2 | a | an amount for the shading model (0.5 where unused) | plain | draw; later (the fixup puts the imposters' third value here). reader: the subsurface resolve only; the three tiled lighting shaders read do not load it |
| 3 | r, g | two more amounts for the shading model | plain, dithered | draw; later. reader: the subsurface resolve only |
| 3 | b, a | a 16-bit number, low byte in b | integer / 255 a byte | draw; later (the tiled resolve). reader: the tiled lighting uses it as an index into a table of records |
| slot 4 | rg | the motion vectors DLSS is given | float | draw; later: the tiled resolve rewrites them. No reader was looked at |
| slot 5 | rgba | extras of some materials, zero from most | 8-bit | draw; later. Not loaded by the lighting shaders read: no reader-side evidence |

The octahedral pair, both ways. Encoding: divide the normal by the sum of its
components' absolute values; where z is below zero add saturate(-z) to x and to
y, each with that component's own sign; store trunc(2047.5 v + 2047.5).
Decoding: v = n * 2 / 4095 - 1 for each of the two; z = 1 - |x| - |y|; with
t = saturate(-z), take t from x where x is zero or above and add it where x is
below, the same for y; normalise.

**The imposters' two targets, before the fixup.** Target 0 holds the albedo
(rgb, as above) and in its alpha the value that belongs in target 1's red.
Target 1 holds the octahedral pair as two plain bytes (v * 0.5 + 0.5 in red and
green, same fold, same space), a third value in blue and zero in alpha. The
fixup decodes that pair and writes target 1 as (target 0's old alpha, the
12-bit packing), target 2 as one reflectance from the pass's constants (same
encoding, the same in all three channels) with the third value in its alpha,
target 3 afresh, and target 0's alpha as shading model 5 where the third value
is above zero and 0 elsewhere. The lighting decodes one layout for every pixel,
so the fixup has run on every imposter pixel by then.

**Five questions the guide pass depends on, and their answers.**

1. *After the last writer, do targets 0 to 2 hold what the draws wrote?* Yes,
   the same encodings: every later writer read decodes and encodes them as the
   draws do, and the one pass that changes a layout (the fixup) changes the
   imposters' into the common one. For the guide pass: read the targets at the
   upscaling, as it does; nothing has to be recorded earlier and kept.
2. *How is the normal decoded, and in which space is it?* As in the table: 12
   bits a component, octahedral. World space, with z up. The lighting makes its
   view ray from nine frame constants times (x, y, 1) of the pixel, scales it by
   the linear depth for the position, and takes the decoded normal's dot
   products with that ray and with the light vectors, with no matrix on the
   normal between. That ray's space is the world's: the same position, less a
   frame constant, is the coordinate of a world-space texture projected along
   one of the three axes, the axis being drawn by weights made from the
   normal's own components, and the fixup samples a top-down map with the
   position's x and y. Writer side: the pixel shader applies no matrix, and in
   the one mesh stage followed the normal is turned by the instance's matrix
   alone, the camera's being applied to the position afterwards. For the guide
   pass: decode the 12-bit pair and pass the normal as it is. World space is
   what NVIDIA's guide asks for when Ray Reconstruction works the specular
   motion out itself, and accepts in either case. The first reading's `view-xyz`
   was wrong, and the layer has no view rotation to bring this normal to view
   space, so the N.V of the specular albedo needs another source (a view-space
   normal rebuilt from the depth is the one at hand).
3. *What does the lighting do with one minus target 1's red?* It is the linear
   roughness: saturated (after a frame constant is added, and a blend toward
   another, neither of which the layer can read), then squared into alpha
   before the specular term, and squared again inside it. For the guide pass:
   write 1 - r as it is, since NVIDIA asks for linear roughness; no square root.
4. *How is target 2 decoded, and what do the two alphas select?* Reflectance
   F0 = e * e * (2 - e * e) a channel, which is 1 - (1 - e * e)^2. Target 0's
   alpha is the shading model's number and target 2's alpha an amount for that
   model. Neither says "no surface here": no channel of the four targets marks
   the sky, and whether the targets are cleared each frame was not traced. For
   the guide pass: the specular albedo is `EnvBRDFApprox2` of this F0 (not of
   0.04 and the albedo by a metalness: no target holds a metalness), and the
   sky is told from the depth's far value and given NVIDIA's defaults (albedo
   0.5, the rest zero).
5. *Is target 0's rgb the diffuse colour as it stands?* Yes. The lighting
   multiplies its diffuse light by it directly; the material shaders have
   already multiplied the base colour by one minus the metalness, and no curve
   is applied in the shader. The bytes are sRGB encoded. For the guide pass:
   decode the sRGB curve (or read through an sRGB view) and write the result as
   the diffuse albedo, without the "times one minus the metalness" the first
   reading applied.

**Target 2 for the skin models (21 and 22).** The two sides seemed to
disagree: the character material draw (`PS_DeferredPedTexturedNC`) writes
shading model 21 or 22 into target 0's alpha and a reflectance code into
target 2's red only, with two other values in green and blue, while the
lighting decodes target 2 a channel at a time. The reader settles it. The
subsurface resolve (`PS_SSSResolve`, drawn as the tiled lighting's subsurface
class) is the one reader that takes the shading model's number: it decodes
F0 for all three channels first, then maps the number, through a table of its
own, to a set of feature bits. Models 21 and 22 are the only numbers with one
particular bit set, and under that bit, before the lighting, the green and
blue reflectance are replaced by red's: those pixels are lit with a grey F0,
red's, and target 2's green and blue are never read as a reflectance for
them. Every other model keeps its three channels, and so do the three tiled
lighting shaders read (of the other two tile classes), which do not take the
shading model's number at all. One further case was seen and is not modelled:
when a value in slot 5 is set (a second bit is then added at run time), that
grey F0 is blended toward a colour made from target 0 by a frame constant
the layer cannot read. For the guide pass: for models 21 and 22, take red's
F0 in all three channels (`VICTORY_RR_GREY_F0`, default `21,22`); the
survey's line gives each shading model's share of the surface and the share
of its pixels whose target 2 is not grey, which is the run's check on this
(nearly all tinted for 21 and 22 if this holds; a large tinted share on
another model is reported, not added by guess). In the runs of 28 November
2026 models 21 and 22 never had 0.5% of the surface in a sample, and the face
measured in the dumps is model 29, whose target 2 was grey on all its pixels
in every sample;
no listed model had much of its reflectance tinted (model 0 at most 14%, the
rest 0 to 1%, model 18 33% on 1.1% of the surface). So no model was added,
and 21 and 22 stay on the shader trace's two sides alone.

In switch terms this reading is the default: `VICTORY_RR_NORMALS=oct24`,
`VICTORY_RR_GBUFFER=0,1,gloss:1.r,f0:2`, `VICTORY_RR_ALBEDO=view`,
`VICTORY_RR_GREY_F0=21,22`.

**What was read, and what was not.** Read: the fixup; one of the eight tiled
resolves; one of the two decal resolves; two of the 64 weathering pixel
shaders; three of the 128 tiled lighting pixel shaders (all three decode the
normal, the roughness and the reflectance alike) and the subsurface resolve
(its shading model table and what it does with target 2 for each);
six of the 80 material pixel shaders and the character material draw's, one
mesh stage and three imposter pixel shaders. Not read: every other variant. Not traced: the order the later passes
run in, whether anything writes the four textures between the lighting and the
upscaling, whether they are cleared, the views' formats, the two frame
constants added to the roughness, and what the stencil's classes mean beyond
the imposters'. All of it is from shader code; the survey ("Ray
Reconstruction") reads numbers back from the targets to confirm the normals in
a run, and prints the view formats, the reflectance codes, the roughness and
the albedo beside them (in runs since 28 November 2026: "The first runs with
Ray Reconstruction drawing").

## DLSS 5 (3D-guided neural rendering)

The layer has a switch for the feature's plugin since the section "Neural rendering"
below; it draws nothing with it. The rest of this section is the picture of 28
November 2026 and is kept as it was.

Not in this layer, and nothing here is labelled DLSS 5. What NVIDIA has
shipped, what an application like this one can get, and what the layer runs
instead:

**As of 28 November 2026.** Checked against the GitHub releases that day: the
newest public Streamline is v2.14.16 (16 October 2026, after v2.14.1 of 8
September; <https://github.com/NVIDIA-RTX/Streamline/releases>), and the
newest DLSS SDK v310.9.16 (the same day, bug fixes and stability only;
<https://github.com/NVIDIA/DLSS/releases>). The DLSS SDK's own notes date what
this layer uses: 310.9.1 (8 September 2026) added Ray Reconstruction's
transformer preset F, 310.6.0 (21 April 2026) frame generation's 5x and 6x
modes, 310.5.0 (6 January 2026) Super Resolution's presets L and M. NVIDIA's
DLSS developer page (<https://developer.nvidia.com/rtx/dlss/get-started>)
offers "DLSS 4.5", its package "SL 2.14.16 / NGX 310.9.16": the release this
layer is built and tested against. No newer Streamline, plugin, NGX model or
preset is public, so nothing is fetched beyond what "Setup" fetches, and
nothing in this layer is labelled DLSS 5.

**What NVIDIA announced.** DLSS 5 was announced on 16 March 2026 (GTC) as a
real-time neural rendering model: per NVIDIA's release, it "takes a game's
color and motion vectors for each frame as input" and uses an AI model to add
photoreal lighting and materials anchored to the scene's 3D content, with
controls for intensity, colour grading and masking, integrated through
Streamline like the other DLSS features, arriving in the autumn of 2026
(<https://nvidianews.nvidia.com/news/nvidia-dlss-5-delivers-ai-powered-breakthrough-in-visual-fidelity-for-games>).
NVIDIA's GeForce news of September 2026 has it available in a first title
made with a partner, on GeForce RTX 50 Series GPUs
(<https://www.nvidia.com/en-us/geforce/news/dlss-5-3d-guided-neural-rendering/>).

**What the public SDK holds (Streamline 2.14.16).** This PC's SDK folder
holds only the release's `bin\x64` (its DLLs), so the headers, the docs and
the file list were read from the release zip. `sl_core_types.h` declares
the feature (`kFeatureDLSS_NR = 1004`) and three buffer types for it
(`kBufferTypeUpliftInputColor` 70, `kBufferTypeUpliftOutputColor` 71, `kBufferTypeUpliftControlMask` 72), and the
changelog of 2.14.0 names a new plugin, `sl.dlss_nr`. The 2.14.16 release
ships no such plugin, no NGX model (`nvngx_dlssnr.dll`), no header of the
feature's options and no programming guide for it (its file list, below). NGX 310.9.16 looks for the model at
load and finds none: its log, in the runs without the title, has
"nvngx_dlssnr.dll doesn't exist in any of the search paths" and "Feature
dlssnr failed to load ... from cache". With no options structure and no
guide there is nothing to call it with, so the feature cannot be integrated
from the public SDK.

**NVIDIA on access.** In NVIDIA's developer forum, a reply by the forum's
NVIDIA staff to developers asking for the SDK (post 11, 9 November 2026,
<https://forums.developer.nvidia.com/t/official-dlss-5-neural-rendering-plugin-access-for-unreal-engine-5-8-2/382731/11>):
"The DLSS 5 SDK is not available for public access yet. There is no
evaluation license or otherwise preview related release available. Current
DLSS 5 solutions are in close cooperation with developer partners only." The
same reply says a general release will be announced on NVIDIA's pages.

**When a public SDK ships it.** By NVIDIA's description it takes two inputs,
the final colour and the motion vectors, and this layer already holds both at
the title's upscale (the output of Super Resolution or Ray Reconstruction and
the title's motion vectors). It can be adopted then, as one more feature after
the upscaling, behind a switch of its own.

**Not used: runtimes found inside other shipped games.** Copies of the model
taken out of games that ship it, and third-party wrappers built on them, are
deliberately not used: they are not licensed to this project, and the layer
loads only what NVIDIA publishes for applications.

**The newest neural models the SDK here does run.** The defaults already
take them. Super Resolution with `VICTORY_DLSS_PRESET` unset (F1 "DLSS
MODEL" DEFAULT) runs NGX's default per mode, `sl_dlss.h`: K for DLAA,
quality and balanced (the owner's balanced is K), M for performance, L for
ultra performance; `l` and `m` ask for those in every mode. Ray
Reconstruction runs its transformer preset F (`VICTORY_RR_PRESET`, F1 "RAY
RECONSTRUCTION MODEL"; the default since Streamline 2.14.0, and NGX 310.9.16
picks it). Frame generation's model is NGX's (`nvngx_dlssg.dll`, with its 5x
and 6x modes). Frame generation's "Preset C" is an override of the NVIDIA app,
not something an application asks for: Streamline's `DLSSGOptions`
(`sl_dlss_g.h` 2.14.16) has no preset field at all.

**Other neural pieces of NVIDIA's, and why they are not part of this.**

Each of the RTX Kit's pieces is a library the renderer builds its own shaders
or training against; a translation layer runs the title's compiled shaders and
has no source to build them into. The newest releases on 28 November 2026:

- Neural shaders (RTX Kit, cooperative vectors; RTXNS 1.6.0, 23 November
  2026, whose DX12 path needs the DirectX preview Agility SDK, Shader Model
  6.10's cooperative vectors): small networks trained per material and run
  inside the renderer's own shaders. The title's shaders are the title's; a
  translation layer has no trained networks to put in them.
- Neural texture compression (RTX Kit; RTXNTC 0.10.1-beta, 4 November 2026,
  a beta whose own notes say its DX12 cooperative-vector path, on the Shader
  Model 6.10 preview, is for testing only and not to be shipped): textures
  compressed offline into network weights and decoded by the renderer's own
  sampling code. The title's textures are its block-compressed assets, and
  its shaders sample them.
- Neural radiance cache (RTX Kit, RTX Global Illumination; NRC 0.16.0.0, 3
  October 2026): trained from the renderer's own path-traced rays while it
  runs. The title's rays are its own and feed its own caches ("Whether it can
  be the denoiser").
- RTX Dynamic Vibrance (`kFeatureDeepDVC`; the release does ship its plugin,
  `sl.deepdvc.dll`, and model): a colour and saturation filter on the finished
  picture, not neural rendering of light or materials. By its own guide
  (`ProgrammingGuideDeepDVC.md`) it takes SDR input after tone mapping only,
  and on HDR images it may give colour artefacts; the owner plays with HDR10
  output. It would change the title's look rather than render it, so it is
  left out.

The release's file list (its zip's directory, 511 entries) was read for
anything of the feature: the only match is the changelog.

## Neural rendering

`VICTORY_DLSS_NR=1` (with `VICTORY_DLSS=1`; without it a warning and the
switch stays off) takes stock of DLSS Neural Rendering, Streamline feature
1004. It is off by default, it draws nothing, and with it unset the layer
does what it did before it existed: no feature is added to the list handed to
Streamline, no buffer is made, and at most one line is logged.

**What is public.** Streamline's `sl_core_types.h` (release 2.14.16)
declares the feature and three buffer types for it, which `streamline/abi.rs`
mirrors and nothing more:

| Declaration | Value | Use |
| --- | --- | --- |
| `kFeatureDLSS_NR` | 1004 | the feature id, beside `kFeatureDLSS_RR` (1001) |
| `kBufferTypeUpliftInputColor` | 70 | the colour in |
| `kBufferTypeUpliftOutputColor` | 71 | the colour out; it may be the same resource as the input |
| `kBufferTypeUpliftControlMask` | 72 | an optional 4-channel control mask |

**Whose files.** The plugin (`sl.dlss_nr.dll`) and the model
(`nvngx_dlssnr.dll`) are NVIDIA's own. They are supplied by the person who
runs the build, outside this repository, under their own agreement with
NVIDIA. This project does not carry them, does not redistribute them and does
not fetch them: `Get-NVIDIA-DLSS.cmd`, `victory get-dlss` and
`scripts\get-nvidia-sdks.ps1` know neither name. They are looked for in the
folder Streamline loads every plugin from (`VICTORY_STREAMLINE_DIR`), which is
also where NVIDIA's other files are. The plugin is never named to Streamline:
feature 1004 is added to the list handed to `slInit`, and the interposer finds
the plugin by it.

**What the switch does.**

1. Adds feature 1004 to the features Streamline loads, beside Ray
   Reconstruction's.
2. Looks for the two files in that folder and checks the Authenticode
   signature of each one found, without going online. The log says which are
   present and whether each signature verifies. A file whose digest no longer
   matches its signature (`HashMismatch`) was changed after NVIDIA signed it,
   and NVIDIA's own loader refuses it: that is said apart from "not supported
   here", which is Streamline's answer about the card and the driver. A file
   that is absent or not signed is a warning naming the folder and both file
   names, and the run goes on exactly as though neural rendering had never been
   mentioned.
3. Asks Streamline whether the feature is supported (`slIsFeatureSupported`)
   and what it requires (`slGetFeatureRequirements`), and logs both, with the
   buffer tags it says are required. The OS and driver minimums are read out
   of that answer; they are not written in this code or in this document, so
   they are never out of date.
4. Logs the feature's version when it is supported.

**What is still private.** The options header, the evaluate parameters, the
presets and the programming guide of the feature are not public. The layer
therefore makes no evaluate call, makes no buffer tags for 70, 71 or 72, and
binds no function of the plugin: no public header names one, and a name that
is not in a public header does not go in the code. Where the feature for an
upscale is chosen, one function stands in for the call. It fails with "neural
rendering's options are not public yet (needs the options header)" and logs once
what is present and what is missing, so that the log reads as a checklist on
the day the header is published. Super Resolution, Ray Reconstruction, frame
generation and Reflex do what they did without the switch.

**The two commands that show the plugin is found** (the title closed; set
`VICTORY_DLSS_NR=1` in the shell, and `VICTORY_STREAMLINE_DIR` if NVIDIA's
files are not in the launcher's folder):

- `victory upscaler-check`: the library loads, and for neural rendering the
  lines say whether Streamline supports it on this GPU, the requirements it
  states (its OS and driver minimums included), the required buffer tags, and
  each of the two files with its size and signature result.
- `victory upscaler-check --device`: the same lines, then the device hand-over
  and the DLSS rounds as above.

What these two commands could not prove at the time of writing is stated by
their own output: a plugin found and accepted is not neural rendering drawing,
and the per-frame line that counts Ray Reconstruction's upscalings must read
the same with the switch on as with it off.

## Log lines

At start: `Streamline: DLSS Super Resolution is supported on this GPU`
(requirements), `Streamline loaded (manual hooking, no downloads)`, the `display`
line with `through the title's FidelityFX path`. At the device: `Streamline: DLSS
Super Resolution loaded streamline=… ngx=…` (and frame generation, Reflex),
`the direct queue was made through the device proxy`, `our swap chain is
Streamline's proxy`. At the title: `FidelityFX: the title's import goes through
ours`, `FidelityFX: the title made its upscaler` (flags, sizes), `FidelityFX:
the title's first upscale dispatch` (every field), `DLSS: upscaling recorded in
place of the title's FidelityFX` (render and output sizes, DLSS mode, optimal
size, formats; again when they change). Every second: `DLSS per frame: …
upscalings by DLSS, … failed, … left to the title's FidelityFX` and `DLSS Frame
Generation: … presents with it on, … off, … frames shown by it (status …)`.
While Streamline warns that the card's memory is past its budget (`warning:
out of VRAM`, 39), the first line ends with `… of them with the card's memory
past its budget`: those upscalings are recorded all the same.
`FidelityFX: the title's own upscaling runs: <why>` names each reason once.

Ray Reconstruction (`VICTORY_DLSS_RR`): at start `Streamline: DLSS Ray
Reconstruction is supported on this GPU`, `Streamline: DLSS Ray Reconstruction
says it needs these buffer tags` (the plugin's own required list) and
`Streamline: DLSS Ray Reconstruction is asked for (VICTORY_DLSS_RR)`, or a
warning that names its missing file, the folder and how to get it, or that
`VICTORY_RR_PRESET` is not understood; at the device `Streamline: DLSS Ray
Reconstruction loaded streamline=… ngx=…`, `the G-buffer is read as: …` (the
reading switches' values; the reflectance part ends `grey F0 for target 0
models 21, 22`, or `none`) and `the guide pass is built`; at the first
upscaling `DLSS Ray Reconstruction: loaded and answering; it draws in place of
Super Resolution once the G-buffer survey confirms the reading`. Then:

- `G-buffer survey: the pass is built; the first sample is taken at upscaling
  60 …` (or `G-buffer survey off (VICTORY_RR_SURVEY=0)`);
- `the G-buffer is render target slots 0 to 3 of the draws whose slot 4 is the
  motion target …` (each slot's texture format and the title's view format;
  again when the set changes) and `the guide textures are made (WxH)`;
- each sample: `G-buffer survey sample i/8 (record r/32): WxH, surface %,
  sky %, N pixels fitted, the depth's normals' spread s;` (s is
  1 - |mean g|^2, under 0.21 the sample is not counted; i is the counted
  number, which a sample not counted gives back, so the next one repeats
  it; r is the recorded number, never repeated, which pairs a sample's
  lines) one part per decode, the reading's first (`<name> (the reading's)
  fits`, `does not fit` or `undecided`, then `align A, rows [x, y, z],
  lengths [...], cosines [...], determinant ±, spread s`; or `undecided: no
  fit (no normals that span)`), the share of grey and of dark reflectance
  codes, the roughness in eighths, the albedo's mean (with whether it came
  through an sRGB view or the shader's decode), target 0's alpha bits ever
  set and ever clear, the shading models with at least 0.5% of the surface
  (`models (target 0 alpha & 31: share of surface, share of those with a
  reflectance not grey) 21 12.3% 98%, …`, most pixels first, or `none`; the
  second share is 0 without a reflectance target), and R;
- right after it: `G-buffer survey sample i (record r/32) raw sums: WxH, S surface pixels,
  K sky, F fitted; sum g [...]; <decode>: M [[...], [...], [...]], C xx, yy,
  zz, xy, xz, yz [...], sum d [...]` for each of the three decodes, exact
  (the fixed point taken off), to work the sample again offline;
- the verdict: `the normals layout (VICTORY_RR_NORMALS) is confirmed; Ray
  Reconstruction draws from here` (only the normals are judged; the
  roughness, albedo, reflectance and model parts of the line are logged, not
  judged); the warning `the reading's normals (X, align a) do not fit the
  depth's surfaces, Y (align b) does (VICTORY_RR_NORMALS=Y); Ray
  Reconstruction is off for this run` (another decode clearly ahead); `the
  reading's normals (X) are not aligned with the depth's surfaces in this
  sample (align a) and no other decode is clearly ahead; one such sample
  does not refute the reading …` (the first such sample), and on the second
  in a row the warning `… do not fit the depth's surfaces in 2 samples in a
  row, and neither do … nor …`; `too little of the picture is surface, or its
  normals or the depth's are all one way (a menu, a cutscene, the sky, the
  sea, glass or a fence across the picture); not counted …`; `undecided; … the next sample is taken 300 upscalings later`;
  the warning `no sample of 8 decided (n of at most 32 recorded, …)`; or `its
  counters did not arrive in 30 s` (the list did not run, or ran twice);
  later `the fit turned by … since the confirmation: the normals are stored
  in world space` or `the fit moved by …`;
- while it draws, at the first evaluation and at each change of mode or size:
  `DLSS Ray Reconstruction: upscaling recorded in place of the title's
  FidelityFX` (mode, render and output sizes, tags, `preset`,
  `specular_motion`, guide formats, evaluations), `estimated video memory for
  the upscaling (slDLSSDGetState)` (`vram_mb`), and `optimal render size for
  this output (beside Super Resolution's)`;
- once a run, after 256 upscalings in the world (the G-buffer drawn since
  the upscaling before): `DLSS Ray Reconstruction: the title's jitter over
  256 upscalings in the world: n distinct (64 at most counted), x in [a, b],
  y in [c, d] (NVIDIA's guide asks for 32 phases or more; …)`, with `more
  than 64` when more were seen and `, k not a finite pair` when some were
  not. It is the jitter as the title gives it, before `VICTORY_DLSS_JITTER`,
  and is gathered while Ray Reconstruction is on, before the survey confirms
  too. 1 distinct (x and y in [0, 0]) is no jitter: DLSS then only smooths
  edges and cannot reconstruct detail below the output size; 2 to 31 is
  under the 32 phases the guide asks for;
- `DLSS Ray Reconstruction: no optimal size holds the render (a driver
  override?); a mode whose range holds it is used` (render, output, mode),
  once, only when the range fallback picked the mode (Super Resolution's own
  line starts `DLSS: no optimal size holds the render`);
- `Super Resolution takes this upscaling: <why>` (once per reason, "Why Super
  Resolution takes an upscaling"), and on the `DLSS per frame` line `x by Ray
  Reconstruction, y by Super Resolution in its place`; a failed Ray
  Reconstruction call: `DLSS Ray Reconstruction failed and is off for this
  run: …`.

Streamline's own log (`VICTORY_STREAMLINE_LOG`) should show the feature made at
the render size for the output, the preset NGX uses (`Using … Preset_F`) and no
"Missing DLSSDContext inputs". `VICTORY_RR_TARGETS`: lines that start `RR
targets:` at the chosen upscalings, a header with the four known textures, one
line per pass, and a summary of the render-size textures.

Target dumps (a diagnostics build with `VICTORY_DUMP_TARGETS=1`; "The first
runs with Ray Reconstruction drawing"), on each dumped frame Ray
Reconstruction drew: `Ray Reconstruction guide values (sky: a zero normal;
unit: a length within 0.02 of 1; roughness of the texels with a normal)` for
`normal-roughness` (frame, texture, width, height, sky, unit, other,
non_finite, unit_percent_of_surface, roughness_low, roughness_mean,
roughness_high), and `Ray Reconstruction guide values (linear; per channel
over the texels not at the sky's default)` for `albedo` and
`specular-albedo` (frame, texture, width, height, sky_default, non_finite,
counted, low, mean, high). For each title target of two half floats (formats
33 and 34, the motion vectors among them): `target values as signed: the
largest magnitude of either channel is the picture's full scale` (format,
largest).

Frame generation: `DLSS Frame Generation switched frame=… on=… code=…` at each
change; `DLSS Frame Generation: first frame with depth and motion vectors
tagged` (sizes, the states of the two textures, near, far, jitter,
motion-vector scale, `interface_plane`, `interface_free_copy`); `video memory
as the system counts it, right before the first present with frame generation
on` and `… 240 presents with frame generation on later`; `DLSS Frame
Generation status changed` (anything but 0 is a fault); `DLSS Frame Generation:
a present failed hresult=…`. Series X: `DLSS Frame Generation: the colour
without the interface is copied in front of the title's interface composite
(first time)` (size, format, pipeline), `DLSS Frame Generation: this pipeline
draws into the texture the title presents` (once per pipeline), and every ten
frame-rate lines `DLSS Frame Generation, colour without the interface, last ten
lines: … copies in front of the title's interface composite, … presents tagged
with one, … presents with frame generation on had none; … interface composite
draws into a presented texture (… after a copy in their list), … draws of other
pipelines into one`.

Reflex by itself (`VICTORY_REFLEX`): at start `Streamline: Reflex by itself is
asked for (VICTORY_REFLEX) and supported`; at the device `Streamline: Reflex
options set … code=0 mode=…` and `Reflex by itself is on`; then about every
ten seconds `Reflex state: low latency available, …; latency report over N
frames: … from simulation start to the end of GPU rendering on average …;
since the last line: N frames begun: N with an input sample, N took the
simulation a reading opened, N had none to take and no sleep (most of the
last 8 frames took one), N slept at the origin wait (fewer did);
readings asked for: N opened a simulation, N were part of an open one, N came
before the newest frame's simulation ended, N on another thread than the one
that opens them; N simulations let go at a reading because no origin wait
took them within … ms (the bound now), N input samples
lost (…), N frames whose first submission came before their simulation
started; sleeps at a reading N of … ms on average (the longest … ms), at the
origin wait N of …; on the frame's origin-wait thread and on another:
openings N and N, first submissions N and N, title presents N and N; from the
origin wait to the first submission … ms on average over N (the longest …
ms), from the first submission to the next opening …, from an opening to the
origin wait that took it …; N simulations ended by a submission with the
title's token and N by one found by order, N presented without a submission
before, N presents with no frame begun, N presents bound by the title's token
and N by order, N frames never presented, … ms waited for a frame token in
use (the longest wait … ms)`. The total is
the difference of two time stamps of the report (`gpuRenderEndTime` less
`simStartTime`); the header names no unit for them. `Reflex stays off` or
`Reflex by itself stays off` with the reason, if it does not run. Once each,
if it happens: `Reflex: one slReflexSleep took … ms, more than the 250 ms …`
and `Reflex: one slReflexSleep took … ms, more than 2000 ms: no further sleep
is asked for in this run …` (the line then says `NO sleep is asked for any
more`).

## The first run with Reflex by itself in the title

Run twice in the title (2026-11-26) with the sleep at the origin wait; not run
yet with the sleep at the reading. Through the launcher: `-More @{
VICTORY_REFLEX = 'on' }` with DLSS or frame generation on. Before it, without
the title: `victory upscaler-check --present` with `VICTORY_REFLEX=on` goes
through both sleeps, every marker and the state on stand-in frames (each
begins, submits, takes the reading of the next simulation and presents) and
ends with a `Reflex state:` line with `180 frames begun: 180 with an input
sample, 179 took the simulation a reading opened`, `1 slept at the origin
wait` (the first frame) and 180 sleeps at a reading (the input samples count
simulations: the one the last reading opened is never taken). In the title,
the
ten-second line should show:

1. `low latency available` on a GeForce card, and after the first line a
   `latency report over N frames` with a total that is not 0. The total (game
   to render) should be larger than in the runs with the sleep at the origin
   wait (about 1.9 GPU frame times there) by about the simulation's time: the
   report now starts at the input.
2. In the world: `with an input sample` and `took the simulation a reading
   opened` near the frames begun, `slept at the origin wait` near 0, `sleeps
   at a reading` near the frames begun, and `came before the newest frame's
   simulation ended`, `on another thread`, `let go at a reading` and `lost` near 0.
   That is the sleep at the input. `slept at the origin wait` large with the
   pad in use instead: the title's readings come before its frames'
   submissions, nothing opens, and the sleep stays where it was.
3. The threads (which the runs before could not show): `openings N and N`
   mostly in the second number: the title reads on another thread than the one
   that waits for the frame origin. Mostly in the first: that thread reads
   itself, after its frame's submission went to another thread (then `first
   submissions` are mostly in the second number too).
4. The gaps: `from the origin wait to the first submission` well under a
   millisecond in the world (the frame submits a finished simulation at once);
   `from an opening to the origin wait that took it` about a frame's
   simulation. `frames whose first submission came before their simulation
   started` above a few: the title is deeper than one frame there, and the
   simulation's end is marked a frame late.
5. As many frames begun as the frame-rate line counts frames. Many more begun
   than presented (`frames never presented` large): the title waits for the
   frame origin more than once a frame.
6. `presents bound by the title's token` for nearly all presents. `by order`
   instead: the plane's token is not the origin wait's, and in a title that
   begins its next frame before it presents the last one the present's
   markers would name the wrong frame.
7. `presented without a submission before` and `presents with no frame
   begun` near 0 in gameplay.
8. The frame rate with and without the switch: Reflex should cost a few
   percent at most when it is on (more with boost), and the frame-pacing
   line (`VICTORY_TIMER_LOG=1`) should stay even. Our own clock still paces
   the title's flip wait; if the two fight, the pacing line shows it.
9. With frame generation (`VICTORY_FRAMEGEN_X=2`; both runs so far had 0):
   no `DLSS Frame Generation status changed` (2 is "Reflex not seen") and no
   `common constants cannot be found for frame N` in Streamline's log (the
   present's markers and the constants name one frame index).
10. With DLSS, frame generation and Reflex on together (the most tokens a
    frame): still no `common constants cannot be found`, no `DLSS: the
    upscaling was not recorded: slEvaluateFeature …` and no `frame
    generation: slSetConstants` or `slSetTagForFrame` warning. One of them
    with the switch and none without: a token named another frame by the
    time it was read.
11. `simulations ended by a submission with the title's token` for nearly all
    frames. `by one found by order` instead: the title does not tag its
    submissions (or tags them with something else than the origin wait's
    token), the newest running frame is taken, and a frame still submitting
    after the title began the next one ends the next one's simulation early.
12. `the longest … ms` of both kinds of sleep under a frame's time, and
    neither of the two `one slReflexSleep took` warnings, also with the
    window minimised or without focus for a while (whether the sleep stands
    then is not in the headers). A frame rate that drops with the switch
    while the sleeps at a reading stay short: the title holds a lock while it
    reads input that its other threads need.
13. `ms waited for a frame token in use` small against ten seconds of frames
    (it is a sum), and its longest wait about what an upscaling takes to
    record (the frame generation time line has that number).

## The first run with frame generation in the title

Switches: `VICTORY_DLSS=1 VICTORY_DLSS_MODE=quality VICTORY_FRAMEGEN=1
VICTORY_THIN=1 VICTORY_NATIVE_1440P=1`, Series X (the launcher: `-FrameGen`).
Before it, once: `victory upscaler-check --present` (below, line 1).

1. Without the title: `frame generation: 180 presents, 180 with it on, 360
   frames shown by it, 180 presents tagged with a colour without the
   interface, status 0x0`, then `Streamline shut down: ok (0)`, exit code 0.
   (Fewer than 360 shown, 291 in one run of 2026-11-27, when the PC is busy:
   frame generation drops a generated frame that comes too late.)
2. It started: `Streamline loaded … dlss=true framegen=true`, `Streamline: DLSS
   Frame Generation loaded`, `Streamline: Reflex low latency … on=true code=0`,
   `the direct queue was made through the device proxy`, `our swap chain is
   Streamline's proxy`. `frame generation stays off` or `not running (see
   above)` anywhere: it does not run; the line before says why.
3. It switched on in the world: `DLSS Frame Generation switched … on=true
   code=0` at the first frame with an upscaling, then `first frame with depth
   and motion vectors tagged` with `near=0.15 far=10000`, `depth_inverted=true`,
   `interface_free_copy=true`.
4. Generated frames are shown: each second `DLSS Frame Generation: N presents
   with it on, 0 off, 2N frames shown by it (status 0x0)`. `frames shown`
   equal to `presents`: none was generated. Our caption and frame-rate line
   count the title's frames only; NVIDIA's overlay or PresentMon shows twice
   that. (`DLSSG_IndicatorText`, a DWORD of 2 under
   `HKLM\SOFTWARE\NVIDIA Corporation\Global\NGXCore`, makes frame generation
   write its state on the picture.)
5. No fault: no `DLSS Frame Generation status changed`, no `a present failed`,
   no line of target `streamline` at ERROR, no `presentCommon() was not
   observed`. A pink tint over the picture is frame generation's own sign of
   an invalid state.
6. Off and on: at the pause menu, a load or a video, `DLSS Frame Generation
   switched … on=false` when the title stops upscaling and `on=true` when it
   upscales again; the per-second line then counts presents `off`. If the
   pause menu keeps upscaling, frame generation stays on behind it.
7. The interface: the ten-second line has as many `copies` as `presents tagged
   with one`, about one per present with frame generation on, and `had none`
   near 0 in gameplay; the map, the subtitles and the prompts stand still and
   sharp while the camera turns. `this pipeline draws into the texture the
   title presents` should name one pipeline, the scene's composite (blend
   false); any other with `blend true` is an interface element drawn outside
   the interface target. Compare with `VICTORY_FRAMEGEN_HUDLESS=0`: the
   interface wobbles at the edges of moving things behind it.
8. Motion vectors (`VICTORY_DLSS_MV`, default `1,1`): turn the camera slowly
   and evenly past upright edges (poles, door frames) and look at a still
   interface element's neighbourhood and at the edges. Right: edges stay
   single in every frame. Wrong sign or scale: every other frame shows the
   edge doubled or pulled the wrong way (a judder at half the shown rate), and
   DLSS itself smears a trail behind moving edges. Try `-1,1` (x flipped; turn
   left and right), `1,-1` (y flipped; look up and down), then `2,2` and
   `0.5,0.5` (scale): if `1,1` is right, each of them is visibly worse. The
   `DLSS: upscaling recorded` line has `mvec_scale` (1/1706, 1/960 at Quality:
   the title's vectors are in render pixels).
9. Jitter (`VICTORY_DLSS_JITTER`, default `1,1`): stand still and look at fine
   detail (wire, lettering on signs, distant railings). Right: it settles
   within a second to a sharp, steady picture. Wrong sign: it stays soft and
   crawls. Try `-1,1`, `1,-1`, `-1,-1`; take the sharpest steady one. The
   jitter changes nothing for frame generation itself.
10. Video memory: the two `video memory … frame generation on` lines; the
   difference of `in use` is what frame generation took (NVIDIA: about 489 MB
   at 1440p). `in use` over the budget of the card's own memory, or the PC's
   shared memory growing by hundreds of MB in the memory line, means it does
   not fit: use a smaller DLSS mode. So does `DLSS: Streamline recorded an
   upscaling with the card's memory past its budget`.
11. A removed device: `host GPU device removed after …`, `; device removed:
   …`, `DLSS Frame Generation: a present failed hresult=0x887a0005` (removed),
   `0x887a0006` (hung) or `0x887a0007` (reset), the window gone with exit code
   0x887a0005. With `VICTORY_STREAMLINE_LOG=<folder>` Streamline's own log has
   the plugin's last words.

## The first runs with VICTORY_RR_TARGETS

Nine runs in the night of 27 November 2026, release build, Series X, with
`VICTORY_DLSS=1`, `VICTORY_DLSS_MODE=quality`, `VICTORY_FRAMEGEN=1`,
`VICTORY_THIN=1`, `VICTORY_DLSS_RR=1`, `VICTORY_RR_TARGETS=1` and
`VICTORY_STREAMLINE_DIR` at the repository's SDK folder, keys scripted past the
menus (`VICTORY_KEYS_FILE`): seven at a 2560x1440 output, two at 5120x1440 with
`VICTORY_HDR=1`, seven of the nine with `VICTORY_RT_NATIVE=1`. The build was
the one before the guide pass: it loaded Ray Reconstruction and asked it its
questions, and Super Resolution did every upscaling. Ray Reconstruction has
still not been seen drawing.

What the logs showed, the same in all nine:

- The plugin loads and is supported on this GPU: "OS 10.0.26200 (needs
  10.0.0), driver 621.1.0 (needs 535.15.0)", Streamline 2.14.16, NGX 310.9.16.
- The plugin's own list of required tags is depth, motion vectors, input
  colour and output colour (kinds 0, 1, 3, 4). The guides are not in that
  list, though the plugin's published source refuses an evaluation without the
  albedo, the specular albedo and the normals with the roughness.
- Its optimal render size in quality mode is 1707x960 for 2560x1440 (smallest
  1280x720, largest 2560x1440) and 3413x960 for 5120x1440 (2560x720 to
  5120x1440), the same as Super Resolution's: it takes the 32:9 shape. The
  title renders 1706x960 at 2560x1440, one column narrower than that optimum,
  and 3413x960 at 5120x1440.
- No warning and no error from the layer's Streamline code.
- The target lists: the draws that write the motion vectors and the passes
  that rewrite their targets are in "The title's G-buffer, from its shaders".
  The colour DLSS is given is written by the tiled lighting draws and by
  forward draws (57 writers in one frame), so it is a lit, resolved image.
- With native ray tracing on, the ray results are resolved at half size
  (`CS_RaytracingResolve` into 853x480 at a 1706x960 render size) and
  render-size filter passes follow (`CS_SpatialFilter`, `CS_FinalGather`,
  `CS_TemporalResolve2_Opaque`, `CS_BilateralBlur`, `CS_UpdateHistory`,
  `CS_ScreenProbes_TemporalResolve`), none of them into the colour DLSS is
  given. Whether Ray Reconstruction could stand in for any of them stays open.

Each list stops at 200 passes, so a frame of 320 to 1300 passes is not listed
whole. No pictures were saved in these runs (no diagnostics build was run).

To run it again, through the launcher, in the world: `-More @{ VICTORY_DLSS =
'1'; VICTORY_DLSS_RR = '1'; VICTORY_RR_TARGETS = '1' }` (with the usual DLSS
switches), and once more with `VICTORY_RT_NATIVE = '1'` added. Read the
`RR targets:` lines:

1. The header: the four textures the upscaling is given (colour, depth, motion
   vectors, output), with address, size and format.
2. Passes marked `[binds the upscaling's depth]` (a depth view bound, not a
   proven write, so forward and sky passes show too): the render targets bound
   together with that depth are the G-buffer set; four or more is the filter. Note their formats and sizes.
3. Which pass writes `[colour]`, and which passes sit between the G-buffer and
   it, by program name.
4. Whether any trace, resolve or denoise-like pass (by name) writes a texture of
   the render size, or only smaller ones (probe grids, half size). That says
   whether Ray Reconstruction could replace a denoiser here.
5. The summary line of render-size textures.

Also read `Streamline: DLSS Ray Reconstruction says it needs these buffer tags`
(the plugin's own required list) and the line for Ray Reconstruction's optimal
size at the output size in use: a 32:9 output would show whether it takes that
shape.

Then in a diagnostics build (`--profile diag --features diagnostics`),
`VICTORY_CAPTURE=<folder> VICTORY_CAPTURE_FRAMES=<n> VICTORY_DUMP_TARGETS=1`
saves the same textures as pictures named by the same addresses, to read the
encodings. The pictures stay outside the repository (`docs/asset-policy.md`).

## The first Ray Reconstruction runs without the title

Six runs of `victory upscaler-check --device` on 27 November 2026, a debug
build, RTX 5090, driver 621.40, with `VICTORY_DLSS_RR=1` and
`VICTORY_STREAMLINE_DIR` at the repository's SDK folder (not the launcher's).
The guides are stand-in textures in the state a compute pass leaves them in,
so these runs say nothing of the title's G-buffer; they show that the plugin
takes the calls, the tags and the models as this layer makes them. Every run
exited 0 with "the device is fine" and "Streamline shut down: ok (0)".

| Output | Switches | Ray Reconstruction ran as | Model | Video memory |
|---|---|---|---|---|
| 2560x1440 (16:9) | none more | quality, 1706x960 (its optimum 1707x960) | 0 (NGX: F) | 303 MB |
| 3440x1440 (21:9) | `VICTORY_RR_PRESET=f` | quality, 2293x960 | 6 (F) | 404 MB |
| 5120x1440 (32:9) | `VICTORY_DLSS_MODE=performance` | performance, 2560x720 | 0 | 417 MB |
| 5120x1440 (32:9) | `VICTORY_RR_SPECULAR_MOTION=0` | quality, 3413x960 | 0 | 598 MB |
| 2560x1440 | `VICTORY_RR_PRESET=e` | quality, 1706x960 | 5 (NGX: Preset_E) | 328 MB |
| 2560x1440 | `VICTORY_RR_PRESET=k` | did not load: "VICTORY_RR_PRESET is not one of default, d, e, f; Super Resolution is what ran" | - | - |

- The tags in every run that drew: input colour, depth, motion vectors,
  output colour, normals and roughness, diffuse albedo, specular albedo,
  specular motion vectors; without the last with
  `VICTORY_RR_SPECULAR_MOTION=0`.
- Ray Reconstruction's own optimal sizes match Super Resolution's in every
  mode, at 21:9 and 32:9 too (32:9: DLAA 5120x1440, quality 3413x960,
  balanced 2970x835, performance 2560x720, ultra performance 1707x480).
- After the three Ray Reconstruction rounds, Super Resolution ran in the same
  mode with its history reset ("Super Resolution ran again after Ray
  Reconstruction: as quality, feature Super Resolution, history reset true").
- Streamline's own logs of these runs have no "Missing DLSSDContext inputs"
  and nothing about the matrices.
- Not covered: frame generation and HDR output (`--device` makes no swap
  chain and presents nothing; the check's camera always sets the colour's
  HDR flag), and the launcher's NVIDIA folder.

## The first runs with Ray Reconstruction drawing

Ray Reconstruction draws in the title. The owner's run of the evening
(`VICTORY_DLSS_RR=1`, frame generation and HDR on) had ended in the menus
before the first upscaling, so no sample was due there. The runs below, of
28 November 2026, went into the world unattended (windowed, A pressed only
while a menu waited, the right stick turned now and then; the owner's
choices: DLSS balanced, frame generation 6X, HDR10, the fast set, the F1
file's settings, `--ray-reconstruction`; Streamline 2.14.16, NGX 310.9.16,
RTX 5090, driver 621.40). The world starts in a cutscene.

| Run (log) | Picture | Build | Survey | Ray Reconstruction in the world |
|---|---|---|---|---|
| A (`victory-nvidia-play-20261128-112359-28840.log`) | 2560x1440, render 1484x835 | release, the survey's first constants | sample 1 a shot through a fence (oct24 align 0.24, the others 0.16 and 0.18; one low sample, not refuting); sample 2 confirmed (oct24 0.75, xyz 0.27, octahedral 0.25); the turn sample: turned by 0.58, world space | after the second the confirmation came in, 110 of 116 per-second lines at 1.00, the rest 0.90 to 1.11 (a second's share); the lines before it by Super Resolution; frame generation 6 frames a present |
| B (`victory-nvidia-play-20261128-112906-36520.log`) | 5120x1440, render 2969x835 | as A | sample 1 the fence (0.30, 0.13, 0.18: undecided); sample 2 confirmed (0.77, 0.30, 0.27); no turn sample before the run's end | 110 of 118 lines at 1.00, the rest 0.90 to 1.12; frame generation on but showing no frame of its own (below) |
| C (`victory-nvidia-play-20261128-113346-39044.log`) | 2560x1440 | diagnostics, target dumps | sample 1 confirmed (0.81, 0.19, 0.20) in a close-up of the cutscene; the turn sample turned by 2.25 | 98 of 108 lines at 1.00, the rest 0.89 to 1.11 (the dumps slow some seconds); guide dumps on frames 10337 and 11257 |
| D (`victory-nvidia-play-20261128-113917-9856.log`) | 2560x1440 | as C, `VICTORY_RR_NORMALS=octahedral` | refuted at sample 1: `the reading's normals (octahedral, align 0.20) do not fit the depth's surfaces, oct24 (align 0.76) does (VICTORY_RR_NORMALS=oct24)` | none, as it should be: Super Resolution every upscaling; this run is also the reference without Ray Reconstruction, with the same capture frames |
| B2 (`victory-nvidia-play-20261128-115205-34580.log`) | 5120x1440 | release, the constants below | sample 1 the fence: the depth's normals' spread 0.035, not counted; then confirmed (0.91, 0.25, 0.33; spread 0.792); the turn sample turned by 2.73 | 137 of 151 lines at 1.00, the rest 0.92 to 1.14 |

In every run: `the guide textures are made` at the render size,
`estimated video memory for the upscaling` 254 MB at 2560x1440 and 501 MB at
5120x1440, `upscaling recorded in place of the title's FidelityFX` with
`specular_motion=true`, preset 0 (NVIDIA's default for the mode) and the
guide formats 10, 26, 26, `HDR: swap chain set to HDR10 (G2084, P2020)`; and
none of `failed and is off for this run`, a device removal, `its counters did
not arrive in 30 s`, `no sample of 8 decided`, `no Ray Reconstruction mode
takes this render size`, the range fallback's line, or "Missing DLSSDContext
inputs" in Streamline's log. The G-buffer line names slots 0 to 3 as read
(target 0 typeless with an sRGB view, `f27 view f29`: the albedo's default
`view` holds). The game ran at mostly 10 to 20 frames a second in the
world, with or without Ray Reconstruction (Super Resolution's seconds before
the confirmation were no faster), so its cost is not told apart from the
rest. The one line in each run with a share of both is the second the
confirmation came in.

The constants, from these numbers (`survey.rs`, and its tests that hold
them): in the samples that count (A 2, A 3, B 2, C 1, C 2, D 1) the stored
decode's align was 0.715 to 0.813 and the wrong decodes' 0.148 to 0.298, so
`ALIGNED` and `UNALIGNED` are halfway, 0.51; the stored decode led the best
wrong one by 0.474 at the least, and one unrelated decode led another by
0.122 at the most (in B's fence shot), so `ALIGN_MARGIN` is halfway, 0.30.
The fence shots are where the first constants could have gone wrong: there
every decode is unrelated to the depth (the depth is the fence's plane, the
G-buffer the scene behind it), and A's counted as one refuting sample. Their
depth normals' spread was 0.039 and 0.048 against 0.374 to 0.504 in every
other sample, so `DEPTH_SPREAD` is halfway, 0.21, and such a sample is not
counted. B2, built with them, confirms: its fence sample (oct24 0.40, which
under `UNALIGNED` with its columns no rotation would have counted against the
reading) was not counted, and the next confirmed at 0.91 against 0.33.

The jitter: `23 distinct (64 at most counted), x in [-0.3426752, 0.49024487],
y in [-0.41904163, 0.46351433]` in every run, at both sizes. The title
jitters (the first dispatch's zero is that frame's only); 23 is FidelityFX's
own count for this scale, 8 times (output over render) squared at balanced,
and under the 32 phases NVIDIA's guide asks for Ray Reconstruction ("Limits").

The guides in the dumps of run C (frames 10337, a close-up in a diner, and
11257, a cell with a window): the normals `unit_percent_of_surface=100.0`,
`non_finite=0`, level floors (0.5, 0.5, 1.0) and ceilings (0.5, 0.5, 0)
wherever the camera looks, walls one colour per orientation; the roughness
mean 0.64 and 0.66, materials told apart; the albedo the diffuse colour
without light, the same picture as target 0's, mean (0.36, 0.28, 0.28) and
(0.25, 0.20, 0.19); the specular albedo dark and grey, mean 0.069 and 0.084,
brighter at grazing angles, the faces untinted; the motion target smooth,
mid-grey where nothing moves, its `largest` 3.9 to 12.4 on frames without
bars (the cutscene's letterbox bars hold -65504 in both channels, so
on those frames the signed picture's scale is the bars'). The models' alpha
picture is flat per material (a face 29, a shirt 7, most of the room 0). Ray
Reconstruction's output in frame 10337 matches its input colour (each
channel's mean within 0.6 of 255, the largest difference of a cell's mean
1.6), and the presented frames are sharp, not smeared, black or colour
shifted, with the interface drawn after it. Against D's frames of the same
shots (Super Resolution, the same capture frames): the same picture where
the camera is in the same place; where a shirt differs in colour the input
colour already differs (the cutscene's moment, not the upscaler).

Frame generation at 5120x1440: in B and B2 its lines say `presents with it
on` with as many frames shown as presents (6 at 2560x1440 in A), and
Streamline's log says `DLSS-G disabled: window not focused`: the unattended
window at the display's full width did not have the focus (C's did not
either). The owner's own run of the evening at 5120x1440 without Ray
Reconstruction showed 6 frames a present; this is the focus of an unattended
window, not Ray Reconstruction.

What is still open: models 21 and 22 never had 0.5% of the surface, so the
grey-F0 default has no run's check yet; run B had no turn sample (B2 has
one); 21:9 and frame generation 2X (runs 2 to 4 below) are not run; preset E
and F by `VICTORY_RR_PRESET` (run 7) are not run. Frame generation's own
frames at 5120x1440 with the window focused are shown by the runs at e15135a
below. The F1 row and the launcher
no longer call it untested or recommend Off: runs A, B, C and B2 drew it in
the world at 16:9 and 32:9 with HDR, with no error and no fallback; the
runs above stay open.

The runs as first planned, for what is left of them:

The runs. Each is `victory play --ray-reconstruction` (the RAY
RECONSTRUCTION row in F1 does the same at the next start) with DLSS at
quality, played past the menus into gameplay for a minute or more, with
`--set VICTORY_STREAMLINE_LOG=<folder>` for Streamline's own log. The
picture size is F1's SERIES X PICTURE row: a saved row in the menu's file
wins over `--res`.

| Run | Picture | Frame generation | HDR10 | Shows |
|---|---|---|---|---|
| 1 | 2560x1440 (16:9) | off | off | the fetch, the G-buffer lines, the survey's verdict, RR drawing |
| 2 | 2560x1440 | 2X | off | RR under frame generation |
| 3 | 3440x1440 (21:9) | off | off | 21:9 |
| 4 | 3440x1440 | 2X | off | 21:9 with frame generation |
| 5 | 5120x1440 (32:9) | off | on | 32:9, the HDR swap chain |
| 6 | 5120x1440, DLSS balanced | 6X | on | the owner's own setting (`PLAY.cmd`: wide, balanced, frame generation 6x, HDR on, the fast set; RAY RECONSTRUCTION picked once, "From the launcher") |
| 7 | 2560x1440 | off | off | `--set VICTORY_RR_PRESET=e`: the model reaches NGX (`Preset_E` in Streamline's log) |
| 8 | 2560x1440 | off | off | `--set VICTORY_RR_NORMALS=octahedral`: a wrong reading is refuted, `oct24` named as the fit |

What each log must show, in order:

1. At start: `Streamline: DLSS Ray Reconstruction is supported on this GPU`
   and `... is asked for (VICTORY_DLSS_RR)`; no warning that names a missing
   `sl.dlss_d.dll` or `nvngx_dlssd.dll` (run 1 downloads them first: the
   launcher says so before the title starts).
2. At the device: `DLSS Ray Reconstruction loaded streamline=2.14.16 ...`,
   `the G-buffer is read as: ...` with the defaults (`oct24`,
   `0,1,gloss:1.r,f0:2`, `view`), `the guide pass is built` and `G-buffer
   survey: the pass is built`.
3. In gameplay: `the G-buffer is render target slots 0 to 3 of the draws
   whose slot 4 is the motion target ...` (slot 0's view format answers
   whether target 0 is read through an sRGB view), `the guide textures are
   made (WxH)` at the render size.
4. The survey: `G-buffer survey sample 1/8 (record 1/32): ...` with `oct24 (the reading's)
   fits` (its align near 1, the other two decodes' well under it), its
   raw-sums line, and, with characters on screen, models 21 or 22 in the
   models part with a share not grey near 100%; samples in menus or
   cutscenes say `not counted`. Then `the normals layout (VICTORY_RR_NORMALS)
   is confirmed; Ray Reconstruction draws from here`, and 1200 upscalings later `the fit turned by ... the normals are
   stored in world space` (or `moved by`, when the camera did not turn). In
   run 8 instead: the warning `the reading's normals (octahedral, align a)
   do not fit the depth's surfaces, oct24 (align b) does
   (VICTORY_RR_NORMALS=oct24)`. The aligns, rows, column lengths, cosines and
   spread of the fitting and of the refused decodes in runs 1 and 8, with
   their raw-sums lines, are the margin the survey's constants have
   (`ALIGNED`, `ALIGN_MARGIN`, `UNALIGNED`); they belong in this section, and
   the constants are set from them.
5. Drawing: `DLSS Ray Reconstruction: upscaling recorded in place of the
   title's FidelityFX` (mode, render size, the tags with `specular motion
   vectors`, `preset`, `specular_motion=true`) and `estimated video memory
   for the upscaling (slDLSSDGetState)` with `vram_mb`. Once a run, the
   jitter line: its distinct count goes into this section, and decides
   whether the title's phase count (`answer_phase_count` in the FidelityFX
   module) is the next change.
6. Every second after the confirmation: `DLSS per frame: ... ; x by Ray
   Reconstruction, y by Super Resolution in its place` with x near the
   upscalings a frame and y near 0; with frame generation also `DLSS Frame
   Generation: ... presents with it on, ... frames shown by it`.
7. With HDR10: `HDR: swap chain set to HDR10 (G2084, P2020)`. Only that line
   counts as HDR output having run.
8. Nowhere: `DLSS Ray Reconstruction failed and is off for this run`, a
   device removal, `its counters did not arrive in 30 s`, `no sample of 8
   decided`, `no Ray Reconstruction mode takes this render size`; in
   Streamline's log no "Missing DLSSDContext inputs".

A failure in 4 to 6 has a remedy the code allows without a new build:
`VICTORY_RR_SPECULAR_MOTION=0` when Streamline's log blames the specular
motion vectors, the `VICTORY_RR_NORMALS` value the survey names when it
refutes the default, and `VICTORY_RR_SURVEY=0` only to see Ray
Reconstruction draw on a reading the survey left undecided (the survey line
says which). Then this section takes the log names and numbers (the F1 row lost
"(UNTESTED)" after runs A, B, C and B2, above).

**Proving the guides with target dumps.** A diagnostics build (`cargo build
--profile diag -p victory --features diagnostics`, `target\diag\victory.exe`)
run with `VICTORY_CAPTURE=<folder>` (outside the repository: the pictures
stay out of it, `docs/asset-policy.md`), `VICTORY_DUMP_TARGETS=1` and
`VICTORY_CAPTURE_WORLD=1` saves the title's targets of the 2nd, 6th, 30th
and 80th frame after the first frame of 500 draws or more;
`VICTORY_CAPTURE_WORLD_ALSO=<n,...>` adds frames counted from that one (Ray
Reconstruction draws only after the survey's confirmation, so frames a few
hundred into the world, such as `300,600`), and `VICTORY_CAPTURE_FRAMES=<n,...>`
names frames by number. On each such frame Ray Reconstruction drew, our three
guides are saved after the title's targets, with their values lines ("Log
lines"):

| File | What it must show |
|---|---|
| `frame-<n>-rr-normal-roughness-<w>x<h>-f10.png` | the normal as colour (n * 0.5 + 0.5; the sky black): smooth over flat surfaces, steps at edges only, one colour for one orientation wherever the camera looks (world space, z up: level ground about (0.5, 0.5, 1.0)); `unit_percent_of_surface` 95 or more, `non_finite` 0 |
| `frame-<n>-rr-normal-roughness-<w>x<h>-f10-alpha.png` | the linear roughness as grey (0 to 1, unscaled): materials told apart, not one flat grey; `roughness_mean` between 0.05 and 0.95 |
| `frame-<n>-rr-albedo-<w>x<h>-f26.png` | the diffuse colour without light or shadow (shown through the sRGB curve; the data is linear); its `mean` near the survey line's albedo mean |
| `frame-<n>-rr-specular-albedo-<w>x<h>-f26.png` | dark and mostly grey, brighter on metals and at grazing angles, faces untinted (model 29 in the runs, grey already; models 21 and 22 get red's F0, `VICTORY_RR_GREY_F0=none` is the A/B); its `mean` 0.02 to 0.5 |
| the title's depth | the far value at the sky, a range over the surfaces, not one flat value |
| the motion target's `-signed.png` | mid-grey where nothing moves, smooth fields where the camera turns; its `largest` finite, and not 0 while the camera moves |
| the 8-bit targets' `-alpha.png` | target 0's the shading-model numbers (flat per material), target 1's the packed normal's high byte |

No `frame-*-rr-*` file on a listed frame means Ray Reconstruction did not draw
that frame. For the picture, the reference is a run with Super Resolution
alone (`VICTORY_DLSS_RR` unset) and the same capture frames: replay does not
run DLSS (`docs/replay.md`), so no exact A/B of one frame exists, and the
two runs' frames are compared by scene, not by number. Ray
Reconstruction's output must not be smeared, black, colour shifted or carry
the interface; where it is, the guide dumps of that frame say which input is
wrong.

### The runs at e15135a

The same trial on the branch's head (e15135a: the jitter's own G-buffer flag,
the final survey constants), 28 November 2026, the owner's choices as above,
300 s in the world for the release runs and 240 s for the diagnostics ones.
In B, E, W and S the run's own window was brought to the front once the world
began (WScript.Shell's `AppActivate` with the run's process id), as a player's
click does; A was left unfocused, as the runs before were.

| Run (log) | Picture | Build | Survey | In the world |
|---|---|---|---|---|
| A (`victory-nvidia-play-20261128-121757-20616.log`) | 2560x1440, render 1484x835 | release | the fence shot not counted (depth spread 0.063; oct24 0.24, xyz 0.15, octahedral 0.16); confirmed at the next sample (0.89 against 0.26 and 0.29); turned by 2.32, world space | of the 258 per-second lines from the confirmation, 256 at 0.9 or more by Ray Reconstruction (207 at 1.00), one at 0.88 (that second's upscalings were 0.88 a frame too), the confirmation's own second 0.33 and 0.67; `0.00 by Super Resolution in its place` on every other; frame generation on in every present but showing one frame each (the window had no focus) |
| B (`victory-nvidia-play-20261128-122518-21660.log`) | 5120x1440, render 2969x835 | release | the fence not counted (0.059; 0.43, 0.15, 0.21); confirmed (0.91 against 0.24 and 0.33); turned by 2.70 | 271 of 272 lines from the confirmation at 0.9 or more, the other the confirmation's second; frame generation 6 frames a present on all 285 lines of the world (4597 presents, 27582 frames), Streamline's `DLSS-G interpolation state changed from disabled to enabled` once the window had the focus |
| E (`victory-nvidia-play-20261128-123203-3988.log`) | 5120x1440 | release, `VICTORY_DLSS_RR=0` | none (Super Resolution alone) | Super Resolution every upscaling, frame generation 6 frames a present |
| W (`victory-nvidia-play-20261128-123923-38164.log`) | 5120x1440 | diagnostics, target dumps at the world's frames 2, 6, 30, 80, 600, 1200 | confirmed; turned by 0.66 | 172 of 175 lines at 0.9 or more (the dumps' seconds the rest); guides dumped on frames 8972 (+80, the diner) and 9492 (+600, the cell) |
| S (`victory-nvidia-play-20261128-124705-12908.log`) | 5120x1440 | as W, `VICTORY_DLSS_RR=0` | none | the Super Resolution pictures of the same moments (frames 9228, 9748, 10348) |

Every run: no `failed and is off for this run`, no `do not fit the depth's
surfaces`, no `no sample of 8 decided`, no `counters did not arrive`, no
`no Ray Reconstruction mode takes this render size`, no device removal, no
error line; Streamline's logs have no `[error]` line and no "Missing
DLSSDContext inputs". A and B log the guide pass, `the G-buffer is render
target slots 0 to 3` (target 0 `f27 view f29`), `the guide textures are made`
at the render size, the jitter line (23 distinct, the same ranges as before),
`upscaling recorded in place of the title's FidelityFX` with
`tags=[3, 0, 1, 4, 14, 7, 8, 10]` and `specular_motion=true`, 254 MB (A) and
501 MB (B) by slDLSSDGetState, and `HDR: swap chain set to HDR10`. NGX takes
the driver's built-in dlssd snippet with its default preset for every mode.

The guides at 5120x1440 (W): frame 8972, normals `unit_percent_of_surface=100.0`,
`non_finite=0`, roughness mean 0.52; albedo mean (0.344, 0.267, 0.187); specular
albedo mean (0.071, 0.071, 0.071), grey. Frame 9492: roughness mean 0.67,
albedo mean (0.279, 0.239, 0.229), specular albedo mean (0.057, 0.057, 0.057).
The pictures: the normals one colour per orientation, the people and the
cloth smooth; the albedo unlit and shadowless, the same picture as target 0;
the specular albedo dark grey, the skin untinted; the motion target grey
where nothing moves and the walking prisoner coloured in 9492; the depth a
gradient with the people in front.

Ray Reconstruction's output against its input: in 8972 the output is the
input's picture (channel means 27.6, 26.8, 26.7 against 28.2, 27.3, 27.2;
the largest cell difference 1.3 of 255), and the title's dithered hair comes
out as whole strands. In the cell (9492, and C's 11257) the output is the
input times one factor over the whole picture (2.5 and 2.0 in every cell of
a 4x8 grid); Super Resolution's output in the same room (D's 2556) is its
input times 1.3, also uniformly. A uniform factor is an exposure, not the
upscaler's work: the dumps hold each texture as it is at the end of the
frame, after the title's own passes, and the presented frames of the same
moment are alike in brightness and colour with either (W against S: 9492
(48.3, 36.7, 28.4) against 9748 (46.0, 35.5, 27.1); 10092 (45.1, 35.2, 27.2)
against 10348 (50.4, 38.5, 29.4)). Side by side the hair, the fence and the
window's glow are as sharp with Ray Reconstruction as with Super Resolution,
with nothing smeared, black or shifted, and the interface's prompt drawn
over the picture after the upscale. Frame 10092 kept only 32 of its targets
(the frames in flight move which frame a recording counts for), so its
guides were not saved; its presented frame was.

The frame rate in the world, from 40 s in to the end (host frame lines,
frames over time): A, Ray Reconstruction at 2560x1440, 16.9 a second; B, Ray
Reconstruction at 5120x1440, 14.1 (15.9 from 90 s); E, Super Resolution at
5120x1440, 11.9 (11.8 from 90 s); B2 of the first round, Ray Reconstruction at
5120x1440, 11.4. The title's frames are set by the host's preparing (18 to 25
ms a frame) and its wait on the card, which other crews' builds and tests on
the same machine change from run to run, so the runs do not tell Ray
Reconstruction's cost apart: it is not seen as a loss at either size.

## What is verified and what is not

Verified:

- The plugin loads, is supported and answers in the title, at 2560x1440 and
  5120x1440, with frame generation on (the nine runs with
  `VICTORY_RR_TARGETS`; a build without the guide pass).
- Ray Reconstruction evaluates on stand-in guides at 16:9, 21:9 and 32:9
  outputs, in the mode and model asked for, with every tag this layer gives,
  and Super Resolution runs after it with its history reset ("The first Ray
  Reconstruction runs without the title"). The model hint reaches NGX.
- An unknown `VICTORY_RR_PRESET` leaves Ray Reconstruction off and the rest
  of DLSS on.
- `get-nvidia-sdks.ps1 -RayReconstruction` fetches the two files, and fetches
  only those when the rest are there.
- The guide pass and the survey compile with the host's shader compiler for
  every reading, and the survey's fit, refusal and undecided cases hold on
  made-up numbers (the crate's tests), the centred alignment, the refusal
  only on evidence and the samples not counted included.
- Streamline's constants put the camera's planes in order for every feature
  (`planes_named_far_first_are_put_in_order`); the dumps' pictures and
  counts map their values as described (`signed_alpha_and_srgb_pictures_map_their_values`);
  the jitter's count and its line (`the_jitter_is_counted_by_its_distinct_pairs_and_said_at_256`).
- The G-buffer reading, from the title's shaders read offline ("The title's
  G-buffer, from its shaders"), and in runs: the normals (oct24, world
  space) confirmed by the survey at 2560x1440 and 5120x1440, a wrong reading
  refuted with the right one named, the albedo through target 0's sRGB view.
- Ray Reconstruction drawing in the title, every upscaling after the
  confirmation, at 2560x1440 and 5120x1440 with HDR10 and frame generation
  6X switched on, with no error and no fallback ("The first runs with Ray
  Reconstruction drawing"); the guides in target dumps; its output's colour
  against its input.
- The survey's constants (`ALIGNED`, `ALIGN_MARGIN`, `UNALIGNED`,
  `DEPTH_SPREAD`) set from the runs' numbers, and held by tests on them.
- The title's jitter: 23 distinct pairs in 256 upscalings.

Not verified:

- The per-model counts behind `VICTORY_RR_GREY_F0` for models 21 and 22
  (never 0.5% of the surface in a sample).
- Frame generation's own frames with Ray Reconstruction at 5120x1440 (the
  unattended window had no focus); 21:9; frame generation 2X.
- The launcher's fetch of the two files on a first start.
- The roughness, albedo and reflectance readings (`VICTORY_RR_GBUFFER`,
  `VICTORY_RR_ALBEDO`): they are from shader code, and the survey only logs
  them (roughness by eighths, albedo mean, grey and dark reflectance codes);
  its verdict judges the normals alone.
- The specular motion vectors and the missing hit distance in a real frame
  (the plugin took them on stand-ins only).
- The survey's cost on the card (at most eight samples a run; not measured).
- Picture quality in play: two cutscenes' frames compared by us from dumps
  (sharp, colour kept); the owner's eyes in gameplay, not yet.

For initialized synthetic inputs, output readback, nonzero failure exits and
bounded warm-up/timing measurements, see [the deterministic SR check](upscaler-validation.md)
(`victory upscaler-check --validate`). The existing `--device` check remains a smoke test.

## RTX 20 and 30 cards: DLSS Enabler (a mod, not ours)

[DLSS Enabler](https://www.nexusmods.com/site/mods/757) answers for the card in
NVIDIA's place: Streamline then reports DLSS Frame Generation as supported, and
the mod makes the frames itself (FSR 3.1 based), so the F1 menu's 2X to 6X run
on an RTX 20 or 30. NVIDIA does not support this. Tried: DLSS Enabler 4.9.0 on
an RTX 2080 8 GB, driver 621.40, Windows 11, with the script launcher
(`PLAY_FRAMEGEN.cmd`, `scripts\play-nvidia.ps1`).

1. Its `version.dll` goes beside `target\release\victory.exe` as `winmm.dll`:
   victory.exe imports `winmm.dll`, not `version.dll`, so a `version.dll` there
   is never loaded. The mod writes its settings and logs beside it.
2. F1, FRAME GEN TYPE, DLSS (AUTO loads AMD's FSR 3 files into the process as
   well).
3. In `OptiScaler.ini`, written beside victory.exe at the first start:
   - `Dx12Upscaler=dlss` and
     `NvngxDlssPath=<repository>\nvidia-sdk\Streamline\bin\x64\nvngx_dlss.dll`.
     Without them it does not find NVIDIA's DLSS and puts another upscaler in
     its place (XeSS, else its own FSR).
   - `DisableFlipMetering=true`. With NVIDIA's flip metering on, the PC froze
     twice within three minutes of frame generation (6x, then 3x); the driver
     did not recover and the PC had to be restarted. Off: 7.5 minutes over two
     runs at 2x to 6x without a freeze.
4. `nvidia-sdk\Streamline\bin\x64\nvngx_dlssg.dll` renamed out of the way. With
   it there and NVIDIA's DLSS upscaling on, the mod stopped every start during
   the device hand-over (0xC0000409, 0xC0000374). These cards do not run that
   file anyway; `Get-NVIDIA-DLSS.cmd` puts it back.

The mod stays off in a process with a console window or console output, so the
launcher starts the layer without a window and reads its output through a pipe
(closing the launcher's window no longer ends the game). victory.exe started
on its own (`victory.exe play`, a double click) has a console window, and the
mod does not run there.

By Streamline's own count, frames shown for each one rendered: 2.00, 3.00,
4.00, 5.00 and 6.00, status 0 throughout. Series S, DLSS balanced, 4x: 11.4
frames a second rendered, 45.6 shown (306 s). Series X at 1080p upscaled: 9 to
10 rendered, 45 to 61 shown at 5x and 6x.

Known: the process crashes when it ends (0xC0000005, after Streamline has shut
down); one start in nine stopped during the device hand-over (an access
violation in victory.exe) and the next one ran. The runs without a freeze also
had `VICTORY_TEXTURE_ROOM_PERCENT=65`, which was not tested apart from flip
metering. As with NVIDIA's, frames are generated only while the window has the
focus.

## Limits

- Ray Reconstruction (`VICTORY_DLSS_RR`) draws in the title only after the
  survey confirms the reading, a few seconds into the world (Super
  Resolution until then). It takes 254 MB of video memory at 2560x1440 and
  501 MB at 5120x1440 (`slDLSSDGetState`), and is set at the start only (the
  F1 items apply at the next start).
- Jitter under 32 phases: the title jitters, 23 distinct pairs in 256
  upscalings at balanced (the first dispatch's zero is that frame's only).
  23 is FidelityFX's own count for the scale (8 times its square, 1.725 at
  balanced), and NVIDIA's guide asks Ray Reconstruction for 32 or more. A
  larger count while Ray Reconstruction is on would go through the title's
  phase-count query (`answer_phase_count` in the FidelityFX module, which
  now leaves the title's own answer); that is the next change, not made.
- Transparents (glass, water) are drawn after the G-buffer, so Ray
  Reconstruction's guides there describe what is behind them ("Known limits
  of the guides").
- A start with a `launcher-last.cmd` from before Ray Reconstruction comes up
  without it ("From the launcher").
- The specular albedo's N.V comes from the surface the depth describes, not
  from the title's normal (the layer has no view rotation): bump detail of
  the normal maps is missing from it, and at depth edges the nearer neighbour
  stands in.
- No reflection-true motion: the specular motion vectors are the surfaces'
  own, right for rough surfaces and wrong for mirrors, whose reflections may
  then smear (not run yet); there is no hit distance for Ray Reconstruction to work them
  out from.
- Ray Reconstruction is a guided upscaler here, not the title's denoiser: the
  colour it is given is already lit and resolved by the title.
- The survey reads back 1 KB of counters a sample, at most eight a run (the
  one read-back of the feature; `VICTORY_RR_SURVEY=0`: none).
- DLSS 5 (3D-guided neural rendering) is not available to this layer: see
  "DLSS 5 (3D-guided neural rendering)".
- Motion vectors: blocks of wrong motion inside character silhouettes (likely
  the heat-haze pass `731a39171b568298`) show as smearing with DLSS and as
  warped shapes in generated frames.
- The colour without the interface on Series X is a copy in front of one
  known draw (the interface composite by its shaders, this build's); not yet
  seen running in the title. Interface drawn into the frame by another
  pipeline is not told apart. The interface's own colour and alpha are not
  tagged there.
- Camera matrices are made, not the title's (see above).
- "presentCommon() was not observed" (Streamline, once a run, with DLSS and no
  frame generation): our swap chain is not Streamline's then, so its common
  plugin sees no present; it frees nothing it retired (what DLSS let go of when
  the title's upscaler is destroyed stays allocated until the process ends).
  `VICTORY_STREAMLINE_PRESENT=1` gives it the presents.
- HDR output (`VICTORY_HDR=1`, HDR10, never scRGB, which frame generation
  refuses with status 4) and what DLSS and frame generation are told about it:
  [hdr.md](hdr.md). Compiled and unit-tested only: not yet run with DLSS or
  frame generation, in the title or in `upscaler-check --present`.
- Video memory: the title's FidelityFX context stays allocated beside DLSS's;
  frame generation needs about 0.5 GB more at 1440p.
- Latency: frame generation holds a frame back; it is meant for a base frame
  rate of 60 and up.
- Reflex by itself (`VICTORY_REFLEX`) is set at the start only: no line in the
  F1 menu, no change while the title runs. It does not load Streamline alone
  (it needs `VICTORY_DLSS=1` or `VICTORY_FRAMEGEN=1`). No latency ping and no
  flash indicator are sent, so NVIDIA's tools measure no input sampling
  latency from them.
- `slShutdown` is not called in the title; the process ends with the title.
  Where the title leaves through the C runtime's exit with frame generation
  on, the process may fail fast at its very end as the check did without its
  shutdown (exit code 0xC0000409): no fault of the run before it.

Credits: the FidelityFX description layouts and the image patch of the
FidelityFX path are DexNom's (DexNom/VIctory, GPL-3.0-or-later).
