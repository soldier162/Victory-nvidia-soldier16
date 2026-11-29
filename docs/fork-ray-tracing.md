# Ray tracing in this fork: what the title does and what has been built

Status, 2026-11-25, midday: **with `VICTORY_BVH_BUILDER=1` rooms get their
indirect light** (runs light-10, light-11, n19), for some 40 ms more of the
card's time a frame (the dorm: 75 of 90 ms busy against 34 of 64). Off by
default. **`VICTORY_AMBIENT=1`** puts an estimate of that light in its place
for next to nothing (below).

Status, 2026-11-27, evening (Pacific; the logs are named by UTC, 11-28):
**`VICTORY_RT_NATIVE=1`** puts the layer in front of the title's builder
calls and lets the same translated builder run. It reaches the world and
keeps running (no crash, no removed device in any run), at 59.4 ms a frame
against 39.0 without it (2560x1440, below). It is still marked untested:
no run lasted fifteen minutes, no 21:9 or 32:9 run reached the world, title
memory reached its page cap in the longest run, and no picture was compared.

Status, 2026-11-28: **`VICTORY_RT_HW=1`** (with `VICTORY_RT_NATIVE=1`) has
the card's ray tracing cores end every walk whose trace misses and guide
each lane walk whose trace hits straight to the title's own instance and
leaf, the title's code still testing that leaf (below, "The card's ray
tracing cores"). Built and unit-tested, its pieces run on the card; in the
game's runs so far every world top level got the veto, so the card's walks
have not been measured yet. Off by default.

Status, 2026-11-29: **`VICTORY_RT_HW=native`**, `native-card` and
`check-native` (with `VICTORY_RT_NATIVE=1`) have the card drive each lane
walk (a trace of every triangle the ray crosses, each handed to the title's
own loop to decide) and decide on the card, by a seal written in list order,
which top levels may be traced (below, "The native walk" and "The seal").
Coded and unit-tested; no run has used them, so nothing about their speed,
their hit counts or their picture is known. Off by default.

## What the title does

The title's indirect light (probes, bounce, reflections) and the
shadows of its lamps and sun are ray traced. Without them, anything the sun
does not hit directly is black: interiors, the shadowed side of a face, rooms
lit only by lamps.

The title does not use a ray-tracing API:

- Traversal is ordinary compute-shader code: a stack in shared memory per
  lane, or, for the top level of the wave walks (below), one stack the whole
  wave shares; and loads through raw 40-bit addresses of title memory.
- The static world's acceleration structures ship pre-built in the title's
  data, in the console GPU's native node format (64-byte nodes: box nodes with
  four children and 16-bit float bounds, 128-byte box nodes with 32-bit float
  bounds, triangle nodes, instance nodes). They are unpacked on the GPU.
- A set of builder programs (from the title's `XboxBvhBuilder.dll`, 52 compute
  programs) builds and refits the dynamic structures on the GPU every frame.
- Only the per-node test is hardware: the instructions
  `image_bvh64_intersect_ray` and `image_bvh_intersect_ray`. One call tests a
  ray against a box node's four children (returning the hit children, nearest
  first) or against a triangle node (returning the intersection's numerator,
  denominator and barycentric numerators).

So the host's own ray tracing (DXR) cannot simply take the walks over: the
traversal loops live in 64 of the title's own programs, a DXR structure holds
no bytes they can read, and what the title shades after a hit is read from its
own nodes (below, "The title's two walks" and "The hardware path"). The
geometry is only partly hidden. At the builder's calls the title does
describe its dynamic geometry and instances in Direct3D's own records:
56-byte geometry descriptions with index format 53 or 57 and vertex format
6 or 16, read as such in runs B, C and F (`unread` 0 in the world, 1 to 2 a
frame while streaming), and 64-byte instance records for the top levels.
Two of those numbers are Direct3D's but not what the title's builder
library reads them as: index format 53 is a cluster stream of the
library's own and vertex format 16 a quantized position, with bit 15 of the
stride a winding flip ("Compressed geometry", below). What its builds
never describe are the static world's structures, which ship packed in the
console's node format; their unpackings name geometry descriptions too, but
whether those read as Direct3D's is not known yet (the `statics` clause of
`VICTORY_BVH_STATS`). This fork runs the title's builder and traversal as
translated shaders and emulates the one instruction. With `VICTORY_RT_HW` the
card's ray tracing cores go in front of that: DXR structures are built from
the title's own builder calls, and each walk traces them first. A miss ends
the walk; a lane walk's hit hands the title the instance and the leaf the
card found, so the title's own code tests only that; anything else is the
title's walk, begun just short of the card's hit (below, "The card's ray
tracing cores").

## The title's two walks (read from the trace programs' listings)

All 64 trace programs walk in one of two shapes, the ones the console
driver's inline RayQuery compiles to (the hit kind is literally
`den > 0 ? 0xFE : 0xFF`, flipped by the instance's facing flag). Counted by
the recogniser (`crates/victory-shader/src/emit/walks.rs`) over the 64
programs saved offline: **24 programs of lane walks (78 walks) and 40 of
wave walks (319 walks), none refused** (a first count off the listings said
25 and 39; it was a miscount).

- **Lane walks.** One loop a lane, the top level and the bottom levels
  through the same 64-bit node test (base 0, box sorting, barycentrics), a
  stack in LDS pushed with `ds_write_b32` and popped with one
  `ds_wrxchg_rtn_b32`. When the stack runs over, the walk goes on without
  it through the parent table (header dword 14). Among them the irradiance
  cache, primary probes, the gathers, the screen probes' mixed programs, the
  full shadow rays and collision.
- **Wave walks.** The top level walked by the whole wave with a 32-bit node
  test: the node pointer is the same for every lane, (pointer, lane mask)
  pairs go on a stack the wave shares (`ds_write2_b32`, popped with
  `ds_read2_b32`, at most 256), and at an instance each lane walks the bottom
  level in a loop of its own (a 32-bit test, a stack per lane from LDS byte
  1024). Among them the shadow traces, the shared visibility buffer and
  screen probes' binning, and the distant shadows.
- **Where the top level comes from** differs: a view in a descriptor table
  in some lane walks, a dword loaded from a title buffer in the wave walks
  and others. So the hardware path picks its structure by the node's title
  address, not by a binding (below).
- **Any-hit (alpha) code** runs on the candidate inside the innermost loop
  in the shadow traces, the visibility buffer and collision (by a rough
  reading), and in the lane walks of `CS_Primary_GatherVBuffer` (and its
  `_WithFar` form): its triangle block loads from a buffer and from title
  memory and compares the hit kind with 0xFE (front facing) before it
  commits, and stores nothing but its stack. So no program is taken to be
  opaque only: the guided walk runs that block on the leaf it hands over,
  and a candidate the block lets go sends the walk on as the bounded walk
  (below). The other programs have not been read for one, program by program.
- **After a hit** the shading reads the title's own nodes: the instance
  node's dwords 12, 13 and 15, and the triangle node's dword 12 (geometry
  index and flags), dwords 13-14 (primitive index), dword 15 (which vertex
  each barycentric weighs) and its vertex positions. DXR's inline query
  cannot give vertex positions, so the title's builder keeps running and
  its leaves stay where its walks find them.

## What this fork adds

1. **The builder programs translate** (all 52, with host pipelines on the RX
   7900 XTX; the title creates 53 such pipelines). They pass buffer addresses in a spilled parameter table
   rather than in descriptors. Added: the spilled user-data table, root
   unordered-access views (translator and host binding), byte and 16-bit buffer
   accesses, and several control-flow shapes.
2. **Title memory by raw address from shaders.** A directory with one entry per
   64 KiB of title address space leads a shader to the layer's host copy of
   that memory; loads, stores, atomic add/sub and float min/max go through it.
   Before a dispatch the host makes ready the memory its root views and root
   constants name.
3. **The ray test, emulated in DXIL.** Four slab tests and a sorting network
   for box nodes; a watertight ray/triangle test for triangle nodes; both forms
   of the instruction. A plain Rust reference lives in
   `crates/victory-shader/src/bvh.rs`; tests run the emitted DXIL on the GPU
   over 311 ray/node cases and compare with the reference bit for bit.
4. **The trace and shading programs translate** (59 of 64 trace programs, and
   the irradiance-cache shading program). This needed lane masks treated as
   plain numbers on some paths, and exact forms for programs written for
   64-lane waves running on a GPU with 32-lane waves.
5. **A safety rule on the host side.** The builder's stages run only while
   every builder pipeline the title has created has a host pipeline; otherwise
   none run (`VICTORY_BVH_BUILDER=1` asks for it; `VICTORY_BVH_QUARANTINE=1`
   also keeps the builder's stores out of title memory, for a first test). A
   partly working builder wrote garbage bounds into title memory and crashed
   the title.

## The native path (`VICTORY_RT_NATIVE=1`)

The switch binds the title's imports of the builder library's seven
functions to ours (`crates/victory-hle/src/modules/bvh_builder.rs`), which
call the library and hand the GPU side what its dispatches do not say, and
it lets the builder's stages run as `VICTORY_BVH_BUILDER=1` does. The
dispatches name a structure, its scratch memory and a copy's destination by
their start alone; the calls name lengths.

| call | what ours does before the library's own runs |
|---|---|
| constructor, destructor | counted; "the title made its structure builder" is logged |
| build, batched | for each build, asks the library's prebuild calculation again (it runs on the CPU and records nothing) and notes the structure's length and its scratch memory's (the larger of build and update scratch) for the GPU side (`victory_gpu::structure_extent`); keeps the slot the build stores its compacted size at, from the post-build facts of the batched description, and lets go of an older slot at the same address when a build names none (an update in place, its source its own address, keeps its structure's slot); counts bottom levels, top levels, updates and a top level's instances |
| copy | a compaction (mode 1) is as long as the size in its source's slot (`victory_gpu::structure_copied`); a clone (mode 0) as long as its source; the other modes are sized by the guess. Only compactions were seen |
| prebuild info | forwarded and timed |
| rehydrate, batched | forwarded and counted; a refusal is logged |
| Morton width | forwarded |

The structures are still built by the title's own 53 builder pipelines,
translated, in place in the layer's copies of title memory on the card;
nothing of them is staged in between, and the traversal is the title's own
programs as before. At start the log says "all seven of the title's builder
calls go through ours" (a warning names any that is missing) and "all of its
programs have host pipelines pipelines=53". Every ten seconds a standing line
"ray tracing (VICTORY_RT_NATIVE), over N frames ..." says what was built
(structures a second and a frame, bottom, top, updates, instances a top
level, unpacked, copies by mode) and traced (dispatches and draws a frame
that walk the structures), and the calls' time in the library and in ours.
`VICTORY_BVH_STATS=1` adds the card's time per kind of call and for the
dispatches that walk the structures (`trace`), and the geometry counts;
`VICTORY_RT_TRACE=1` logs the first calls of each kind whole. Each program
on the trace line ends with its direct dispatches and their threads
(`[1.0 direct of N threads]`, a range with its mean when the size varies,
or `[indirect]`), and our time on the title's threads is split by hook.
`VICTORY_PROGRAM_STATS=1` does the same for every compute dispatch, and for
the draws by run into one set of targets, in a line of its own every ten
seconds (`card time by program`; see `crates/victory-gpu/src/host/program_stamps.rs`).

### The runs it was measured in

All at 2560x1440, DLSS Quality, the launcher's fast set, in a window, from the
same save, on the RTX 5090. Medians of the ten-second lines in the world.

| run | log | build | switches |
|---|---|---|---|
| A | victory-nvidia-play-20261128-020342-26820 | 3ded815 | fast set only |
| B | victory-nvidia-play-20261128-020646-26992 | 3ded815 | + `VICTORY_RT_NATIVE=1 VICTORY_BVH_STATS=1 VICTORY_RT_TRACE=1` |
| C | victory-nvidia-play-20261128-021116-39408 | 3ded815 | + `VICTORY_RT_NATIVE=1 VICTORY_BVH_STATS=1 VICTORY_BVH_SIZE_EARLY=1` |
| F | victory-nvidia-play-20261128-023300-21164 | fc48f9c | + `VICTORY_RT_NATIVE=1 VICTORY_BVH_STATS=1` |

A, B and C had 65 to 75 s of world each, F about 197 s; the other runs of
that evening were closed at the PC before they counted. A drew 345 draws a
frame fewer than the others (programs that did not translate), so A against
the rest is not like for like.

What F built a frame: 65.6 bottom levels, 5 top levels with 957.5 instances
each, 64 updates; 359 geometries, 259,951 triangles, no procedural boxes;
compactions 0.32 a frame, no clones, no other copies; 16 dispatches and no
draws walked the structures. The library's prebuild size was 204 bytes a
triangle (B and C as well). 224 calls a second took 3.45 ms a second in the
library and 2.66 ms a second in ours.

### The frame cost

| | off (A) | on (F) | on (B) | on, early size (C) |
|---|---|---|---|---|
| ms a frame | 39.0 | 59.4 | 70.9 | 67.9 |
| card busy a frame, ms | 32.0 | 47.7 | 49.75 | 62.4 |
| submitting thread worked, ms | 31.5 | 56.8 | 58.75 | 66.7 |
| card ms, all builder kinds | - | 2.51 | 2.60 | 1.10 |
| card ms, trace (16 dispatches) | - | 18.36 | 11.30 | 20.63 |

Card ms a frame by kind, calls a frame in brackets:

| kind | F | B | C |
|---|---|---|---|
| bottom | 0 (0) | 0.00 (0) | 0.00 (0) |
| top | 0.41 (1) | 0.40 (1) | 0.43 (1) |
| update | 1.20 (3.7) | 0.89 (3.7) | 0.20 (2.9) |
| mixed | 0.86 (1.3) | 1.29 (1.3) | 0.44 (1.1) |
| compact | 0 (0.3) | 0.00 (0.4) | 0.00 (0.1) |
| copy | 0 | 0.00 (0) | 0.00 (0) |
| rehydrate | 0.04 (0) | 0.02 (0) | 0.03 (0) |

A call is one batch. Each figure is an upper bound: card work still running
when the first stamp is written counts in that call. The trace figure also
takes in any program outside the builder that stores by address, and it
swings a lot from line to line (B 3.20 to 36.61 ms, C 0.24 to 91.73).

So the switch costs the card time, not only the CPU's: 15.7 ms more a frame
busy in F, 17.75 in B, 30.4 in C (an older pair on the tree before the
merges, foxhound-20261127-014105 against -014712: 50-64 against 21-27). Of
it, the stamps account for 14 ms (B) to 22 ms (C), nearly all of it trace;
the rest is the rest of the frame the title draws with the switch on. In F
the submitting thread is the limit (it works 56.8 of 59.4 ms; the card is 80 %
busy and idle 10.8 ms a frame behind it); in C the card is (the submitting
thread waits for it 28.3 ms a frame). So in F card time taken out alone
would not shorten the frame; the submitting thread's would, down to the
card's 47.7 ms.

What still costs in F, besides trace: on the submitting thread lists' steps
20.7 ms (refreshes 11.8), copies in the card's memory 7.8, write watch 7.7,
waiting for flights 6.5, planning steps done on the card 5.9. The builder's
own steps there are small: settling 0.54 ms, landing 0.50, steps of ours 1.60.

### The size written early (`VICTORY_BVH_SIZE_EARLY=1`, off)

A compacted copy is as long as the size its build stored into a small title
buffer, which the title reads back and allocates by. On the card that size
lands as late as our submission (see "Known gaps"), so the title can read an
older structure's. Waiting for such submissions (`VICTORY_BVH_SIZES_WAIT=1`)
did not mend it. The early size was to replace that: at the build call, on
the title's thread, the library's prebuild size (never smaller than the
compacted one) is stored into the slot, and the card's later write over it is
cut out of what comes back. Tried in C against B:

| | B (off) | C (on) |
|---|---|---|
| copies that found the early size | - | 1,065 of 1,763 (60.4 %) |
| lost accesses below 4 GiB a frame | 12.0 | 35.25 |
| card ms, trace | 11.30 | 20.63 |
| card busy a frame, ms | 49.75 | 62.4 |
| pages taken a minute | 5,319 | 2,779 |

The library's call changed an early size 0 times, so what takes it out of
the slot before the copy is not known. It needed 95 % of copies and a tenth of
B's losses; it stays off and the race stays open.

### The upload scan

A top level's instances are in a list's upload memory: a structure's address
is an instance's last 8 bytes, and the first page of each is named before the
dispatch (`Memory::named_in_upload`). The scan read from the named block to
the end of the run of taken blocks, so it read the stale tails of earlier
uploads and the allocations behind, under the module's mutex, on the threads
that translate lists. Now (5a6b3a5) `upload::block` answers the one
allocation that holds the address and the bytes it asked for, and the scan
runs once per list and allocation. Time per frame over all threads:

| line | B (C) | F |
|---|---|---|
| naming memory in upload buffers | 12.94 (8.91) ms | 0.10 ms |
| root views | 14.55 (10.15) ms | 1.20 ms |
| binding | 17.85 (11.70) ms | 3.60 ms |

That is thread time given back on the translating threads, not frame time.
"in structures the builder's calls named" stayed 0 and the pages found empty
were 110 a frame against 117. Open: in F the accesses lost below 4 GiB were
155 to 245 a frame, and 450 to 570 after title memory reached its page cap 70
s into the world, against 12.0 in B; D (victory-nvidia-play-20261128-023715-3252,
the same build as F, 77 s of world) had 32 to 61. Whether the narrower scan
(neighbouring allocations' structures are no longer named ahead) or the
stretch of play caused it, these runs cannot tell. The same 16:9 run with the
build before it (3ded815) settles it.

## The hardware path (DXR structures and inline ray queries)

Whether the host's ray-tracing hardware can take over part of the work,
weighed against the title's own design above (before `VICTORY_RT_HW` was
built; what was built is below, "The card's ray tracing cores"):

1. **The node test cannot be handed over by itself.** The title's programs
   call the console instruction for one node they pick and run the stack
   themselves. DXR has no call that tests a ray against one caller-supplied
   node: a ray query walks a whole structure of the host's own, opaque
   format. The emulated node test has no hardware counterpart to swap in.
2. **A hit has to come back as a title node.** The instruction returns only
   distances and barycentric numerators (or child pointers); each trace
   program keeps the hit node's pointer and reads the console bytes behind
   it: its own data in the bytes of a triangle node's unused vertices, and
   the instance node above it (`crates/victory-shader/src/bvh.rs`). A
   hardware hit would have to be mapped back to a title node, so the title's
   structures would still be needed. (Done since: DXR's instance index is the
   title's record index, and a table per bottom level gives the title's leaf
   by geometry and primitive, below.)
3. **The title's builder keeps running either way.** The title reads
   compacted sizes back and allocates by them on its CPU; a DXR structure
   would be a second set beside the title's, not a replacement, built from
   the geometry the calls describe (the dynamic one) and, for the static
   world, from the geometry its unpackings name (whether that reads as
   Direct3D's is open, see above).
4. **The measured split.** The builder kinds cost the card 1.10 to 2.60 ms a
   frame (C, F, B), the walking dispatches 11.30 to 20.63 (B, F, C; in F
   18.36, seven times the builder kinds). A hardware traversal could only
   touch the latter.

Verdict, by those numbers: trace is the larger share, but a hardware
traversal that replaces the title's fits only a trace that needs no hit
record, and of those only visibility-only shadow traces (any hit ends the
ray, nothing is read behind it) were seen. In the dorm (timing run light-13,
"Known gaps") shadows were 1.6 of 24 ms of traces; the large ones
(`RaytraceVBuffer` 7.9, the screen probes 6.4, the irradiance cache 3.5)
read what was hit and need the title's own traversal. So replacing walks
saves at most about 1.6 ms a frame now.

`VICTORY_RT_HW` goes around points 1 to 3 rather than replacing the
title's code. The card's trace of a DXR structure (a second set, mirrored
from the title's builder calls, while the title's builder keeps running)
tells each recognised walk where its nearest hit is; a miss ends the walk
at its root, and a lane walk's hit is handed to the title's code as the
instance node and the triangle node it lies in (point 2), which the
title's own instruction then tests. So it reaches every recognised walk,
the large ones too, and what it saves is the walk down to the hit, not
just the boxes in front of it; a walk it cannot guide keeps the bound
(the boxes in front of the hit skipped). How much that is has not been
measured: in the runs so far every world top level got the veto.

The next step is correctness: the compacted-size race (docs/bug-journal.md),
behind the accesses lost below 4 GiB. The interposer has the prebuild size at
the call; the prebuild size stored early (`VICTORY_BVH_SIZE_EARLY`, run C)
was found in the slot by only 60 % of the copies and made the losses worse,
so first what takes the value out of the slot before the copy is found, then
the title is given a compacted size that is known on the CPU at the call. A
builder of our own is where that size comes from: its layout fixes its size
from the inputs, so it can be written at the call instead of by the card a
frame later. The builder kinds are too small for one to win card time; its
case is that size (the hardware path did not need one: it mirrors the
title's builds into DXR structures of the host's).

## The structures (from dumps of the arenas, `VICTORY_MEMORY_DUMP`)

- Header, 64 bytes: dword 0 the version 6 in the low half and marks in the high
  (0x8000 bottom level, 0x4 compacted, 0x2 rehydrated, 0x100 still packed),
  dword 1 the size in 64-byte nodes, 3 the number of elements, 4-9 the bounds,
  10 the offset of the box nodes, 12 the root's node pointer, 13 the offset of
  the elements, 14 the offset of the parent table (from the header; the static
  ones' index counts the leaves too, so it is negative).
- An instance is 128 bytes at the top level's offset 13: a 3x4 matrix in dwords
  0-11, id and mask, flags, the root pointer (bit 30 set for static ones), the
  bottom level's address in 256-byte units. Read off the walks: they load
  dwords 12-15 (id and mask, the hit-group contribution and flags, the root
  pointer with 0x3fffffff for none, the bottom level's base) and put the ray
  through the 12 floats at bytes 64-111.
- What the title hands a top-level build is not that: it is Direct3D's own
  64-byte instance record (`D3D12_RAYTRACING_INSTANCE_DESC`: a 3x4 matrix,
  id and mask, contribution and flags, the bottom level's title address as a
  plain 64-bit address; `crates/victory-gpu/src/rt.rs` `InstanceRecord`),
  which the title's builder turns into the 128-byte nodes.
- The static world's structures are shipped **packed ("dehydrated")** and
  unpacked in place, once, by DecompressHeader, Box32/Box16Rehydration and
  LeafRehydration when they have been streamed in (3,000 in the opening).
- Dynamic ones are built, their compacted size read back by the title from a
  small buffer, and copied to a place of that size.

## How title memory by address is held (`memory.rs`)

Pages of 64 KiB in arenas on the card, whole title buffers in their own copies,
pages with small title buffers as windows of title memory. The module's
comment has the rules. In short: what the builder stores stays on the card
(only small title buffers it was given to write come back); a packed structure
goes up whole when the builder comes to it; title buffers take its stores only
after it was given them as an unordered access view.

| variable | does |
|---|---|
| `VICTORY_BVH_BUILDER=1` | the builder's stages run |
| `VICTORY_BVH_FENCES=0` | no fences around the builder's buffer atomics (beloooo's 72e748ea has them too) |
| `VICTORY_BVH_SIZES_WAIT=1` | submissions that ask for structures' sizes are waited for (off: no help, slow) |
| `VICTORY_BVH_BOUNDS=0` | the builder's accesses are not bounded |
| `VICTORY_BVH_TRACE=1` | logs what sizes are asked, when they came, and the copies (diagnostics); every 600 frames a line "bvh trace summary" counts, for the whole run, the copies made while the size's place held another value and the copies that land on another |
| `VICTORY_BVH_SIZE_ANSWER=0` | leaves compacted-size slots to the builder's own late store (on by default) |
| `VICTORY_BVH_QUARANTINE=1` | nothing it stores comes back to title memory |
| `VICTORY_RT_FAULT_MB` | the budget for pages taken by faults (1024 MiB); over it, the oldest that no packed structure owns and no shader looked at in the last frames go back |
| `VICTORY_RT_FAULT_KEEP=0` | keep the old, once-only count of 2048 faulted pages |
| `VICTORY_MEMORY_FAULT_PAGES` | the same budget in pages, over both of the above (PLAY.cmd's fast set: 40000) |
| `VICTORY_MEMORY_CARD_MB` | the most of it on the card (4096) |
| `VICTORY_MEMORY_OWNED=0` | tests only: the build always asks the kernel what was written in the arenas and the directory, since `memory.rs` does not tell all its own writes |
| `VICTORY_MEMORY_DUMP=<folder>` | a file `go` there writes the arenas out (diagnostics) |
| `VICTORY_UPLOAD_LOW=0`, `VICTORY_LENT_HEAP=0` | lists' upload memory above 2^40, no view heap for lists without one, as before |

Every ten seconds the log has a line "title memory by address: ..." with pages,
dispatches, faults and what came.

## The card's ray tracing cores (`VICTORY_RT_HW`)

`VICTORY_RT_HW`, with `VICTORY_RT_NATIVE=1` and a card of ray tracing tier
1.1; the F1 row **RAY TRACING HARDWARE (RTX)**, next to RAY TRACING NATIVE.
Read at start: the translator is told at device creation, and its answer
keys the shader cache. Without `VICTORY_RT_NATIVE` or the tier it says so
once and the walks stay emulated. Off, nothing is built or bound and every
program translates byte for byte as before. `VICTORY_RT_HW_MASK=1` (off,
native modes only) is the native modes' other switch.

### The modes

| F1 value | `VICTORY_RT_HW` | translator mode (`intersect.rs`) | what the walks do |
|---|---|---|---|
| OFF | unset or anything else | `RAY_QUERY_OFF` 0 | the title's walks, emulated; nothing of ours built |
| ON | `1` or `on` | `RAY_QUERY_ON` 1 | a miss ends the walk (both shapes); a lane walk whose trace hit is guided to the title's instance and leaf; the rest bounded |
| BOUND ONLY | `bound` | `RAY_QUERY_BOUND` 3 | the bound alone, exactly as ON first shipped (8c1286e): the baseline ON is measured against |
| CHECK (SLOW) | `check` | `RAY_QUERY_CHECK` 2 | traces as the bound does, never begins past the origin, counts what the bound and the miss end would change |
| CHECK GUIDED (SLOW) | `check-guided` | `RAY_QUERY_CHECK_GUIDED` 4 | as ON, but a guided walk that is done goes on as the title's whole walk, and counts where the two part |
| NATIVE | `native` | `RAY_QUERY_NATIVE` 5 | each lane walk is driven by the card: one trace with every triangle a candidate, each handed to the title's own loop; the handed leaf gets the title's own triangle test. Wave walks as ON, traced only where the seal says whole |
| NATIVE (CARD TRIANGLE) | `native-card` | `RAY_QUERY_NATIVE_CARD` 6 | as `native`, the handed leaf's answer made from the card's distance, barycentrics and face |
| CHECK NATIVE (SLOW) | `check-native` | `RAY_QUERY_CHECK_NATIVE` 7 | as `native`, then the title's whole walk runs behind the driven one and both are counted. Slow |

`VICTORY_RT_HW_MASK=1` (off, read once with `asked_for!`) or's
`RAY_QUERY_MASKED` (0x100) into the word of a native mode: the trace is to use
the walk's own instance mask where one is recognised. In `native` and
`native-card` the trace then uses the recognised mask; `check-native` still
traces every instance and counts what the mask would have hidden
(`MASK_WRONG`; "The native walk", "The mask"). Any other mode drops the word.
The F1 menu has the three native values (above) and its own row for the mask,
`RAY TRACING NATIVE: WALK MASK`; PLAY.cmd options 6 to 8 set the three modes.

BOUND and CHECK are pinned byte for byte by the lowering tests
(`hw_walks_tests.rs`: `bound_alone_is_the_walk_first_shipped_byte_for_byte`,
and the CHECK pin in the miss end's test), so a change to ON never moves
the baseline, and every older value of the switch lowers as it did. The host
side (`rt.rs`, `parse_mode`) builds and binds the same structures in the
seven modes that are not OFF; the lowering and the counts buffer differ, and
the native modes add the seal's passes and memory, the lookup table's tag, the
rows of `TopSlots::table_native` and the other record order of
`card::record_native` ("The seal"). `parse_mode` ignores case and takes the
dash as written. The shader cache keys on the mode
(`host_settings()[4]`) and on the translator's source, so a build with
changed walks translates every program again on its first run.

### What is built

In `crates/victory-gpu/src/rt.rs` and `rt_leaves.rs`, hooks in
`crates/victory-hle/src/modules/bvh_builder.rs`:

1. **Bottom levels.** Each bottom level the title builds or updates is built
   again through DXR right after the title's call, in the same list
   (`list::external`), from the same geometry descriptions (one layout,
   `rt::GeometryDesc`, Direct3D's 56 bytes). Updated in place only over ours
   of the same flags and shape, else rebuilt. An update over itself is keyed
   by the extent the structure already has (`kept_extent` in the builder's
   hook, `kept_title_len` in `rt.rs`): keyed by the fresh build's size it
   reached over the compacted structures packed behind it and dropped them,
   in ours and in `memory.rs`'s extents. Unpacked statics are built
   from the geometry their unpacking names, keyed by the bytes their packed
   header says they take unpacked (statics ship compacted; the builder's
   size of a fresh build would reach over their neighbours), 256 bytes when
   the header is not there yet; one refused for room waits and is tried
   again, 32 a call, after the call's own builds and never where the same
   call builds. So do the title's own builds that are not updates (it never
   repeats them), in the modes other than ON only; in ON one refused for room
   stays refused (the veto), because a build tried frames later may read
   vertex memory the title has since reused, and ON gives no signal: a waiting build reads its geometry from the host copies
   when it is tried, as statics do, so if the title rewrote those vertices
   in between, ours would differ from the title's (CHECK GUIDED counts
   that). A compaction moves ours, or a build waiting at its source, or
   carries the source's refusal to its destination; a clone clones it; a copy
   forgets any build waiting where it writes; any other copy lets ours go.
   A compaction's length is the size its slot holds when the copy is
   recorded, and that is often an older structure's (the compacted-size
   race; the real size is the card's, not on the CPU at the call): in the
   first `VICTORY_RT_MISSING_TRACE` run the title packed its compactions
   back to back at 0xc200, 0x2c00, 0x400 bytes while the slots said
   0x30ac0, 0x7040, 0x8c0, the same slot lengths (0x26380, 0x19f240) came
   back on unrelated copies frames apart, and each over-long one dropped
   its neighbours: most of the `never built` and `inside another` addresses
   of the vetoed top levels (55 of the 64 never built were built, copied or
   updated again a frame later).
   So every length but a static's (its packed header's) is taken as an
   upper bound (`Entry::len_bound`): a compaction is never keyed longer than
   ours at its source (`compactions cut to their source`), nor past ours
   that begins inside it, and ours below a structure put in (a build, a
   copy, a top level) is cut to end where it begins instead of dropped
   (`trimmed`). Only ours whose start is covered by a build or a top level,
   or at the copy's own address, is dropped. Why that keeps the veto's
   guarantee: what is put in writes from its own start on, never at ours'
   start, so the title's structure there, if anything names it, is the one
   ours was built for (or it is dead, and nothing names it until a build or
   copy at its start replaces ours); ours is the whole structure in memory
   of ours, so a shorter title length takes nothing from what it can hit
   (`StructureMap::take_overlapping`, `StructureMap::alias`).
   `memory.rs`'s extents are bounded the same way, and they do drive drops:
   a compaction from a structure whose extent is gone reads no size (it is
   checked against the source's extent) and is unsized, and a clone takes
   its source's extent as its length. So a compaction's extent ends where
   the first extent that begins inside it begins, which is kept
   (`memory::copied_len`; in the run a copy into 0xd6ca7cc00 of 0x30ac0
   had removed the extent of the structure at 0xd6caa0400 that the title
   still named), and only the one at its own address is replaced; the one
   below is cut as before. An unsized compaction moves ours at its source
   by ours' own length (a compaction is never longer than what it
   compacts), cut by `alias` as any is; only with nothing of ours at the
   source is ours at both ends let go. What a compaction is taken to write
   over (top-level slots no longer traced, waiting builds forgotten) is
   bounded by the same length (`StructureMap::compacted_len`), so a
   waiting static past the cut, never rebuilt by the title, is not lost.
   Every indexed or quantized geometry is decoded on the card before it is
   built ("Compressed geometry", below). Before that, the stride 0x8008
   (v16) was taken as it stood: BOUND and the CHECK modes built it, and DXR
   would read some 2 GB past the copy of the vertices. Of that day's 8
   runs, the only two with such a build both ended 30-31 s after it (a
   write to 0 at the title's own 30 s watchdog), with the card's log lines
   stopping some 3 s after the build: consistent with the card never
   finishing the frame, though no fence wait was measured to show it. A
   refusal (by reason: unread, boxes, index or vertex format, stride,
   alignment, no host copy, no room, stream, ...) leaves nothing of ours at
   the address.
2. **When a top level may name ours** (`Entry::named_from`). A static from
   the retry queue, and ours moved to new memory, are named by top levels
   only 8 frames (`HOLD`) on: no build of the title's orders theirs ahead of
   a list on another thread. Ours built again over its own memory is named
   at once, but never before what stood there was (`named_from_after`).
   Whether a build may go into the memory ours already holds is `reusable`:
   always, when it is large enough, unless that memory's build or the new
   one is a retried static's and the hold has not run out (the title orders
   its own successive builds of one structure, so ours, recorded right
   after each, follow each other the same way; a retried static is recorded
   into whatever list makes the next call). Until 23683a3 memory not yet
   named was never reused: every build of a bottom level the title builds
   each frame moved it again and held it back another 8 frames, so once
   moved it was never named again, and every top level over it got the
   veto (docs/bug-journal.md, 2026-11-28).
3. **Top levels.** Every top level the title builds or updates gets one DXR
   build into a fixed slot of its own (16 slots, each as large as 32,768
   instances). Its 64-byte records are read where they lie in the list's
   upload memory, which only the title's CPU wrote before the call (records
   anywhere else get the veto: a list not yet submitted, or the CPU after
   the call, may still write them), and written into the instance ring in
   one move (`patch_instances`): record i to place i, each one's bottom
   level swapped for ours and its contribution (the low 24 bits of dword 13)
   pointed at our table of its leaves; the matrix, id, mask and flags stay
   the title's. On any refusal, or an instance that can be hit naming a
   bottom level we lack, the slot gets the **veto** instead: a top level of
   one procedural box over everything, made once, whose trace answers
   "something at 0" and so bounds nothing.
   **Records outside upload memory** (the title's builder or its shaders
   wrote them, so only the card's copy of title memory has them: the world's
   top levels) are read on the card (`rt_records.rs`): at the build's place
   in the list, where the title's own build reads them, a pass over the
   copies of title memory (`memory::card_pages`) looks each record's bottom
   level up in a table of ours (every structure by title address, sorted,
   bisected in the shader; one table a frame and map generation) and writes
   the record into the card's own instance ring, the top level built from
   that. A record that can be hit and names none of ours becomes a record of
   the veto's box (the **per-record veto**: any trace of that top level ends
   on the veto, so the walk is the title's, as with the veto top level); one
   that cannot be hit is written as in the CPU path. The pass counts what it
   found into a cell of verdict memory, read some frames later.
4. **The tables of the title's leaves** (`rt_leaves.rs`), one for each
   bottom level of ours of triangles, below.
5. **The slot table** (root SRV t251, 16 rows of start, length and a traced
   mark) and a run of 17 views in each view heap (host word 0x107,
   `views_base`): the 16 slots' structures, then the leaf tables' buffer as
   view 16 (`LEAVES_VIEW`, the translator's `RT_LEAF_VIEW`, a raw unordered
   access view), a null raw one where the tables were not made (it reads
   zeros): in BOUND ONLY and CHECK, whose walks read no table, none is. A row says traced
   only 8 frames after the slot's first recorded build, while every build
   since was recorded and the last is under 7 frames old, so no list still
   to run traces stale or freed memory. A row is traced only while its slot
   holds a whole build (by the CPU's path, or on the card with its pass's
   verdict whole): a slot holding the veto, or a card build before its
   verdict, gets zeros, and its walks run unassisted, exactly as the
   console's. A slot vetoed on the CPU's path holds the veto's top level
   alone, one box: its trace was cheap, one box test ending at 0, and
   settled nothing. The costly trace was a card build whose verdict came
   in missing: its real instances plus a per-record veto box for each
   record naming none of ours. The logs indicate those traces are what ran
   ON 3-12 times slower than emulated (the world's top levels, some 1044
   instances with some 64 per-record veto boxes each; the same programs
   took 0.4-16 ms emulated and 20-240 ms in ON). A card build before its
   verdict may be whole, so leaving its row out delays, by up to the
   verdict's lag, a trace that could have bounded and guided. One gap
   remains: a slot whose last verdict was whole keeps it for a newer card
   build until that build's own verdict, so a build that turns out missing
   is still traced, veto boxes and all, for those few frames. In the CHECK
   modes the walks with no row count as with no slot, not vetoed. The
   stats line says how many walk dispatches ran with a row left out (`with
   a slot's row left out for its veto or a pending verdict N`).
6. **Memory**, made on a worker of its own (`victory-rt-memory`) from
   device creation, never waited for by the title: pools of 64 MiB (16 at
   first, another asked for below 256 MiB free or when short, up to 8 GiB),
   8 scratch regions of 64 MiB at first (the whole ring grows together when
   one overflows) and 8 instance regions,
   the slots, the veto and, in ON and CHECK GUIDED only (`rt::guides`), the
   leaf tables' 64 MiB, and the card's ring of records (8 regions of 4 MiB,
   32 MiB of card memory, and 64 KiB of verdict cells in mappable card
   memory, made on the first top level built on the card). The records'
   pages are named as an extent by the builder's hook
   (`structure_extent` for each top level laid out as an array), so they
   get a place however long the top level is. Memory is freed 8
   frames late; a structure is let go for room only once no top level has
   named it for 8 frames, built ones before statics.

### Why a top level is vetoed: the missing bottom levels

`StructureMap::lookup` answers, for an instance that can be hit and names
no bottom level of ours, why (`rt::Missing`): **not yet named** (ours is
there, its `named_from` still to come: one moved, or, counted apart, a
retried static), **inside another** (nothing of ours begins at the address,
but ours for a structure below it reaches over it: a copy or an offset into
one we did not alias), **refused** (our last build for it was refused, by
reason), **never built** (none of these: never built for us, or let go
since). `patch_instances` counts each cause, and the stats line's veto
reasons give them as averages over the vetoed top levels:

    bottom levels missing X (I instances each: not yet named N (retried R), inside another A,
    refused F (no copy a, no room b, ...), never built B)

The clauses that say why they are missing, on the same line: `updates over
nothing U a frame` (the title's updates that found nothing of ours at their
address; about 39 a frame before the extent fix, now about 0), `room short a
frame: scratch s, pool p` (builds refused for room, by what ran short; 0
after world entry), `compacted from nothing F (waiting w, refused r, none n)
a frame` (compactions whose source held nothing of ours: a build waited
there and moved, a refusal was carried to the destination, or neither),
`waiting W (of the title's builds T)` (T the title's own builds that waited
for room), `(unsized u)` after `aliased` (compactions whose size did not
read, ours at the source moved by its own length) and after `dropped`
(those with nothing of ours at the source: ours let go at both ends, the
compacted-size race), `trimmed T a frame
(compactions cut to their source C)` (ours cut short where a structure put
in begins instead of being dropped, and compactions keyed no longer than
ours at their source). Bottom levels whose cluster stream does not read or
check, whose indices name past their vertices, or that the decode pass
found wrong (below), are counted under `refused a frame` as `stream`. The
bottom clause ends with the decode pass's own: `decoded a frame: streams S,
plain indices P, positions Q (M MiB), checked on the CPU C MiB in T ms, let
go by the card's verdict F, held for it H, no room R`.

### Compressed geometry

Read off the triangle loaders of the title's builder library (its build
and its update loader read alike), and checked against the headers a run
of the missing trace said (`rt_decode.rs` describes it word by word):

- **Index format 53 is a cluster stream.** A 12-byte header (the groups G
  in bits 0-16 of dword 0, the triangles T, the entries E of the entry
  table), G groups of 16 bytes (a group's first entry is the low 16 bits of
  its dword 1, with bit 14 of its dword 0 as bit 16), T dwords a triangle
  (three 7-bit entries of its group, the group in bits 21-31), then the
  entry table of 16-bit vertex indices.
- **Bit 15 of the stride is a winding flip**: every format steps by the
  stride's low 15 bits, and a stream's triangles with the bit set have
  their first and third vertex swapped. Run F's 0x8008 is a stride of 8,
  flipped.
- **Vertex format 16 is a quantized position.** 32 bytes before vertex 0
  hold a base (three floats), an order (dword) and a scale (three floats);
  a vertex is two dwords holding 24, 24 and 16 bits; a coordinate is the
  bits times the scale, rounded, plus the base, rounded (the build loader's
  two operations are not fused); order 0 swaps x and z, order 1 gives (y,
  z, x).

Until this was read off the library, every v6/i53 bottom level of ours was
built from the stream's bytes taken as plain 16-bit indices, and the v16
ones were refused for their stride.

Now every indexed geometry, and every quantized one, is built from what a
compute pass writes into card memory of ours (the decode ring, a 16 MiB
region a frame to begin with, made twice as large when one runs out, up to
256 MiB), recorded in the same list after the barrier that orders our
builds after the title's work and before the builds: 32-bit indices for a
stream or for plain 16- or 32-bit ones, and three floats 12 bytes apart for
quantized positions. The CPU reads a stream's header and its groups,
through the fault-safe reader, when the bottom level is planned; the
stream is refused (`stream`) when those do not read or do not check (the
groups 1 to 2048, three indices a triangle as the description counts them,
an entry table of at least one entry that every group's first entry lies
in and no longer than a triangle could reach). It then reads the rest of
the stream, or the plain indices, and checks every triangle as the pass
will: one that names a group the stream has not, an entry past its table or
a vertex past the vertex count refuses the bottom level (`stream`), at the
builder's call, so its top levels get the veto. (The pass's verdict comes 8
frames late, and a top level can name the bottom level before then: a
triangle written as vertex 0 alone is a hole the title's structure has not,
where a walk of ours could end at a miss, or take a bound, where the
title's would hit.) The pass reads the stream,
the indices and the positions where the host copies of title memory hold
them, each read inside the range planned for it (so inside what the
submission brings up to date), and checks every index it writes against
the geometry's vertex count: a triangle that names a group the stream has
not, an entry past its table or a vertex past the vertex count is written
as vertex 0 alone, and the bottom level's verdict cell is told. No build of
ours is handed an index past its vertices, so none reads past its copy;
plain indices go through the pass for that alone. The pass reads the copies
as shader resources, the state the builds read them in (a copy holds a
whole title buffer: a stream and vertices built from as they lie can share
one), and is set up once a call's builds, its items over one copy that lie
side by side in the instance ring dispatched together. After the CPU's check,
the pass only finds anything for bytes that changed between the builder's
call and the submission, when the card's copy is taken. A bottom level
whose cell said anything is let go when its verdict is read, 8 frames on
(`HOLD`), and so is every structure that build went into (a compaction's
move, a clone's copy) and every later build at its address (the title
builds most bottom levels again every frame, so what stands there by then
is always newer than the build the verdict is of); the slots that named
them are not traced until built again, and they are counted as `stream`.
The address is marked: every build there from then on is held back from
the top levels (`held for it`) until its own verdict has been read, and the
mark goes at the first clean one. What the walks saw of a bottom level so
let go, in between, was memory-safe but not the title's: there the veto's
guarantee does not hold, for at most those 8 frames, and only for bytes
that changed after the call.

The pass is checked against a reference on the CPU, on the card, word for
word (`rt_decode.rs`'s tests, over a stream of our own encoder, plain
indices and the three orders). What is not checked: the update loader's
multiply and add are ones its compiler was allowed to fuse, so where the
title's updates of quantized geometry differ from its builds by a rounding,
ours are built as its builds are.

The other veto reasons are the build's own refusals; `instances` is a top
level whose count is 0 or above the slot's 32,768, `not in upload` one whose
records are not inside one of the list's upload allocations and could not
be built on the card either (`upload::block`, `rt::records_in_upload`; the
first is logged once with its address, bytes, what `upload::block` answered
and why the card path refused), and `short records` one whose records were
not all patched (none read, or fewer than its count for want of room in the
instance ring, or a pass whose counts were not a whole number of lists).
The runs of 2026-11-28 said `instances` for all three, before they were told
apart.

A top level built on the card is counted when it is made, and by what it was
when its pass has run, up to 8 frames later (the stats line's clause `on the
card N a frame (I instances each; verdicts up to 8 frames late; not run X,
no copy at the build Y)`): the verdicts come in as whole, bottom levels
missing (by the causes above) or a veto reason. `not run` is a cell whose
list had not run when it was read; `no copy at the build` a top level whose
records had no place on the card when its pass was recorded (a veto was built
instead, counted as `no copy`). A card-built slot assists a walk (the
`hardware (bound)` label) only once its verdict said whole.

### Unchanged updates (`VICTORY_RT_UNCHANGED_UPDATES=1`, off)

Most bottom levels the title builds a frame are updates, and each update read
and checked its whole index stream on the CPU at the builder's call, then asked
the driver for sizes it had already given for the structure it updates. With
the switch on (read once, `rt.rs` `mirror::made`), an update of ours of the
same shape and flags (`bottom_how` says `Update`) is planned from the check of
the build it follows, and takes that build's sizes:

- The check is kept per geometry with the title address it read, the range it
  read (the stream whole, or the plain indices), what it found, the frame, and
  the write-watch asking taken just BEFORE the read (`Entry::checked`; a number
  `watch::writes` returned is already allocated, so every write after the read
  is noted above it). It is
  reused only when the description names the same address, format, counts, flip
  and vertex count, no page of that range was found written by an asking after
  the one kept (`untouched_since`; the answer has to be of a later asking, and
  a page found by the kept asking itself was written before the read), no submission not
  yet copied back has declared shader writes there (`Shadow::writes_pending_in`),
  and no shader write landed there in a frame since (`watch::landed_lately`).
- Never for an address the card's verdict marked (`decode::marked`: its next
  build is held back until its own verdict is read), never for a geometry whose
  positions are decoded, and never when the memory is not write-watched (no
  asking kept).
- The card's decode pass is still recorded for every update and its verdict
  still read: it is the backstop for bytes that change after the call. With the
  journal answering from a submission's one asking (`watch::ask_ahead`), a title
  write after that asking is not yet in it, as for every host copy's refresh;
  the window is the one the decode paragraph above already names.
- The sizes are the ones DXR gave the structure updated (`Entry::sizes`):
  `Signature::same` already demands every input they depend on.

The stats line's decode clause gains `kept checks N, kept size answers M`
(geometries and updates a frame). With the switch off nothing is kept or read
differently. The effect on the title's threads is not measured yet.

### Which addresses are missing (`VICTORY_RT_MISSING_TRACE=1`, off)

The counts above say how many instances lack a bottom level, not which
addresses those are. `VICTORY_RT_MISSING_TRACE=1` (read once; off it costs
one relaxed load at each place that notes; `rt_missing.rs`) keeps a history
of what the title did and says the addresses one by one, each line beginning
`rt missing trace:` and each address said once.

The history: a ring of the last 65,536 builder events (bottom levels built,
updated, unpacked, retried, top levels with their records, copies with what
became of ours, the title's unpacking calls as the interposer saw them, ours
let go and why, and the extents the builder's calls named when they are new
or changed) and one of the last 16,384 of the title's frees and allocations,
each with its frame; and an index of every title address a builder event
began at (up to 262,144), with its first and last frame, its kinds and its
longest length, so an address touched long before the ring's reach is still
known.

What is said:

- `never built #N A: named by record i of n at R in fF (records ...);
  record id .. mask .. flags .. contribution .. translation (x, y, z)
  scale row lengths (..); ours below ..; ours above ..; waiting static over
  it ..`, then `never built A memory: builder extent ..; packed static header
  ..; upload block ..; title buffers ..; card page ..; first bytes [..]` and
  `never built A history: ever began over it: ..; within 1 MiB: events ..,
  addresses ever ..; events over it (k, the last m listed): [kind fF
  start+len from other+len outcome] ...`. For the first 64 addresses, from
  the records the CPU patches (`in upload memory, as patched`) and from a
  read on the CPU of the records the card's pass patches (`read on the CPU
  for the card's pass, top level T`: title memory as the title's CPU sees it; what a
  shader of the title wrote there may not be in it).
- `inside another #N A: in ours for S (..) at offset O; ...`, with the
  memory line and the history of both A and S. For the first 32.
- `compressed #N D (L bytes): geometry g of n: flags .. stride .. (step s,
  flip f); words [14 dwords]`, then `compressed D stream at I: groups ..
  triangles .. entries .. (B bytes); triangle 0 ..` (the stream's header
  and its first triangle decoded on the CPU as the pass decodes it; or
  `refused as ..`), or `compressed D plain indices at I: triangle 0 ..`,
  and for quantized positions `compressed D positions: base (..) order ..
  scale (..); v: (x, y, z); ...` (that triangle's three positions). For the
  first 16 bottom levels with a cluster stream or quantized positions.
- In the histories, `[trim fF A+L from S+M ours cut short, kept]`: ours at
  A cut to L bytes instead of being let go, S what begins inside it.

The first run of the old trace said what the wide strides were: stride
0x8008, vertex format 16, index format 53, and index and vertex bytes that
are not plain indices or floats (they read as a packed header: counts,
offsets). That was the title's own compressed geometry, decoded since
("Compressed geometry", above).

### The instance order

DXR's `InstanceIndex` of a hit is the title's own record index: the records
go over record i to place i, and a top level is built whole only when every
record was patched and no instance that can be hit lacks a bottom level
(`top_as`); otherwise the slot holds the veto. The guided walk also proves
it on the card, ray by ray: the title's instance nodes are 128 bytes each
from the header's dword 13 on, and the `CommittedInstanceIndex`th must name
itself (its dword 28, the second half's dword 12). A hit whose node does not
is not guided, and counts as `INSTANCE_BAD` in check guided. (The plan of
8c1286e left whole walks out because the console's order could not be
confirmed without a run; built this way, nothing is assumed of that order,
only that the title's nodes stand in the order of its records, which the
check tests.)

### The tables of the title's leaves (`rt_leaves.rs`)

For every triangle the card can hit in a bottom level of ours, by DXR's
geometry and primitive index, the node of the title's own structure that
holds it. In one buffer of 64 MiB (`LEAF_TABLE_BYTES`, default heap) at
256-byte steps (`STRUCTURE_ALIGN`):

```text
dword 0                      g, the bottom level's geometries
dwords 1 .. g + 1            prefix[i], the triangles of the geometries before i (prefix[g] all)
dword 2 + g + prefix[G] + P  geometry G, primitive P: the title's kind-0 pointer of the
                             triangle node that holds it, as its box nodes store it, or
                             NO_LEAF (0xffff_ffff)
```

A pair's second triangle has its first's entry: after triangle 0 of a pair
the title's walk tests `pointer | 1` itself, so a pointer to triangle 1
would pass over the title's own pair logic. Our instance record's
contribution is the table's byte offset over 256, or `NO_LEAVES`
(0xff_ffff) for none.

The pass: after each builder call our bottom levels are built in (and
after a compaction or clone of the title's, `mirror::refill`), one pass is
recorded into the same title list, after the title's own work: one
dispatch fills every table of the call (`g`, the prefix, `NO_LEAF` for
every entry); then, after a barrier, one dispatch for each pair of
title-memory copies the call's structures lie in (the copy with a
structure's header, the copy with a page of its leaves) reads the header's
element count (dword 3) and the elements' offset (dword 13), and each
leaf's geometry and primitive indices (dwords 12-14), and writes its
entries. The title's structures are read where its builder wrote them, in
title memory by address on the card (`memory::card_pages`, through the
directory the shaders use); nothing is refreshed, because the title's CPU
never writes them. The CPU writes only the pass's job list, some 32 bytes
a 64 KiB page of a structure and 4 a geometry, into this frame's region of
the instance ring. An update keeps its table without a pass; a table moves
with ours when its memory is reused and is let go with it. A table whose
pass was not recorded (no room for its job list, or a list that records
nowhere) is taken from ours at once and let go (`leaves::unfilled`), so the
next build there, an update included, makes and fills one anew instead of
keeping memory nobody filled. Written and read as a raw UAV, as the copies
of title memory are: the one state the buffer is promoted to in a
submission serves the pass and the walks, and the pass's closing UAV
barrier orders them. Only ON, CHECK GUIDED and the three native modes make
tables and record the pass; BOUND ONLY and CHECK build none, so their `hw
bottom` time is the builds alone. In the native modes the buffer is
`SEAL_BYTES` longer, after the tables (see "The seal").

A table can be stale (its memory held another table until its pass runs)
or have entries left at `NO_LEAF` (a page with no copy when the pass ran),
so a walk checks every entry against the bottom level and the node it
names: the node must be one of the bottom level's elements (from its
header's dword 13, fewer than dword 3 of them, on a 64-byte step, the
pass's own test), and its dword 12 bits 31:8 the geometry, and dword 13 the
primitive, or dword 14 with the pair bit (0x80 in dword 12). A bottom level
with a geometry that asks its any-hit code once (Direct3D's
NO_DUPLICATE_ANYHIT_INVOCATION, flag 2) gets no table, and a walk whose
hit is in an instance with no table is not guided, only bound: a decline
there would have the bounded walk test the triangle a second time, which
that flag forbids (without it Direct3D allows a second candidate). The
bottom stats line ends with `; leaves a frame: built X, unread X, no room
X, not triangles X, any-hit once X`.

### What the walks do

In `crates/victory-shader/src/emit/walks.rs`, `lower.rs`, `intersect.rs`
and `guide.rs` (whose module documentation has the state tables):

- A program's walks are found before it is lowered (the two shapes above,
  on the lane's own control flow). One not recognised is refused with a
  reason and stays emulated, as is one whose lowering fails.
- **The trace.** At a node test in world space the node's title address is
  matched against the slot table. Once per walk and ray the walk traces
  that slot's DXR top level inline: every instance (mask 0xFF), every
  triangle committed as found (FORCE_OPAQUE), no face culled, from 0 to the
  ray's extent; the veto committed at 0. A ray whose origin or direction is
  not finite, whose direction is zero or whose extent is not above 0 is not
  traced (the native modes' lane walks trace differently: "The native walk").
  Outside the check modes the rows are read once a walk, at its
  root; a walk with no row, or whose ray cannot be traced, is marked
  unassisted, and its later node tests, the bottom levels' too, read only
  the lane's slot and start.
- **The bound** (every mode but OFF). A triangle hit at `t` gives the walk
  a start, `t - t/4096 - 1/1024` (`bvh::hw_start`). Its box tests, the
  bottom levels' too, take it as their floor instead of 0, with the title's
  own entry distances, so the same children are kept in the same order; its
  triangle tests are untouched. The wave walks' bottom levels read the
  start their top level's trace left; they never trace.
- **The miss end** (ON, CHECK GUIDED; lane and wave walks). A trace that
  committed nothing tells the lane so (`walk_guide`, `bvh::GUIDE_MISS`),
  and each of its box tests, top level and bottom, then enters no child and
  reads no node word (`bvh::boxes_guided`): the title's own code sees a ray
  that misses every box, nothing is pushed, and its walk ends at its root.
  In the wave shape a lane told of a miss answers four `NONE` for the
  wave's node, as a ray that misses its boxes does, and the wave walks on
  for the other lanes. The walk's resets let it go. This is what makes the
  hit-or-miss programs (the shadow traces, the irradiance cache's shadow
  ray) cheap where most rays reach the sky. The one known exception is a
  ray exactly on a mesh's outer border, which the console's test counts as
  a hit and DXR's does not (`emit/rayquery_tests.rs`); CHECK's `on a miss`
  counts those.
- **The guided lane walk** (ON, CHECK GUIDED; lane walks only). At the
  walk's first trace (only that one: a later one, at the root come back
  to, could set the walk going round), a triangle hit is checked against
  the title's own top level (`Lower::hw_guide`): the walk is at the
  header's root (dword 12); the instance node of `CommittedInstanceIndex`
  (the header's dword 13 plus 128 bytes an instance, `bvh::instance_child`,
  inside what a 32-bit pointer names) says it is that one in dword 28; the
  header, the instance and its second half have copies. The walk keeps the
  card's `t`, the root, the instance's pointer (kind 6), its bottom level's
  root (dword 14 & 0x3FFF_FFFF, on the base of dword 15 in 256-byte units)
  and the leaf: the entry of (`CommittedGeometryIndex`,
  `CommittedPrimitiveIndex`) in the table its contribution names
  (`bvh::leaf_word`), checked against the node. Its box tests then go by
  `bvh::guide_box`, the hit's end being `hw_end(t) = t + t/4096 + 1/1024`:

  ```text
  NONE                            the title's box test from the start (the bound)
  MISS                            no child: the walk ends
  ROOT at the root                [instance, root, NONE, NONE], no node read: the title enters
                                  the instance itself (its mask, transform) and pushes the root
  INSTANCE at the bottom root     [leaf, NONE, NONE, NONE]: the title tests its own leaf;
                                  without one its box test capped at the hit's end (Capped)
  INSIDE elsewhere                the box test capped at the hit's end
  INSTANCE or INSIDE at the root  the title's extent below the one the walk was guided with
                                  (a commit shortens it) and at the hit's end or nearer
                                  (bvh::arrived): no child, DONE, the walk over; else NONE,
                                  the bounded walk from here
  DONE                            no child
  ```

  A hit the title's own code declines (an instance its mask or culling
  skips, a triangle its candidate block lets through, a ray on the border
  between two triangles) shows back at the root as an extent past the
  hit's end, and the rest is the bounded walk from the root. That is right
  because the card's trace is of a superset of what the title's walk can
  hit (every instance, every triangle opaque, nothing culled), so no hit of
  the title's is nearer than the start. A program that takes the first hit
  it finds ends at its own commit. A trace whose hit does not check out
  leaves the walk bounded. Programs with guided walks log
  `hardware (guided)`: the title's own loop still runs the node tests the
  card hands it, so this is not yet the whole nest on one RayQuery.
- **Fallbacks, in order.** No leaf: the bottom level boxed in to the hit's
  end (Capped). A decline: the bounded walk from the root. A hit that does
  not check out, and every wave walk's hit: the bound. No row, a held or
  stale row, an untraceable ray: the title's walk as it was. A walk not
  recognised: emulated.
- **The result is the title's own.** The card only chooses which nodes the
  title's code is handed. Every node it is handed is tested by the title's
  instruction as emulated (the float operations of `bvh.rs`, in the same
  order), and the title's own code runs its pair logic, its candidate block,
  its commit and its hit kind (`den > 0 ? 0xFE : 0xFF`, flipped by the
  instance's facing flag) and writes the registers the nest's exit reads.
  So the distance, barycentrics, facing, instance node and triangle node
  the shading reads are the title's bit for bit; DXR's `t`, barycentrics
  and face are never written into the title's registers, and how dword 15
  orders a triangle's vertices does not enter the result. The one way the
  guided walk can part from the whole walk is ending at the root on a hit
  at the card's (within the slack) while the title's whole walk would have
  found one nearer, in another instance, within that same slack: check
  guided's `LATE_COMMIT` counts it.
- The wave walks are not guided (their top level is walked by the whole
  wave): they get the miss end and the bound.
- Bound at dispatch (`draw.rs`): our table and views, or a table of no
  slots (nothing traces, the walk is as before) while the memory is not
  ready, the structures were turned off or the heap has no run free.

### The native walk (`VICTORY_RT_HW=native`, `native-card`, `check-native`)

`crates/victory-shader/src/emit/native.rs`, with `bvh::native_box` and
`bvh::native_triangle` as its reference (the tests run both and compare
them value for value). Everything below is what the code does; nothing in
it has run in the game yet (see "Not yet measured" at the end of this
section).

The guided lane walk above asks the card where the nearest hit is. The
native walk asks it for every triangle the ray crosses, one at a time, and
lets the title's own loop decide each. The title's lane walk is one loop
around one node test: a box test answers up to four child pointers, the
title takes the first, pushes the others, and takes a triangle before a box.
A pointer of kind 6 (an instance) is answered all ones by the node test and
the title enters the instance itself (its mask test, its transform, the
bottom level's root). So the walk is steered by the answers of its box tests
alone:

1. The first box test of a walk looks the node up in the slot table's rows
   (as the other walks do), reads the slot's word of the seal ("The seal"
   below) and, if the row holds the node, the word says whole with the row's
   start and the ray is finite, traces the top level's structure once with a
   second ray query made with `FORCE_NON_OPAQUE`: the card commits nothing by
   itself, every triangle the ray crosses is a candidate at a `Proceed`.
   Mask 0xFF (or the walk's own with `VICTORY_RT_HW_MASK=1` outside `check-native`), no ray flags, from 0 to the extent the title tests boxes to.
2. Each candidate is resolved against the title's own top level with the
   loads and checks the guided walk makes for a committed hit
   (`Lower::hw_resolve`, on the candidate's accessors): the title's instance
   pointer, the top root's pointer, the bottom root's address and pointer,
   and the leaf. It is then handed to the title as the answer of its box
   tests: the instance at the top root, the leaf at the bottom root.
3. The title's own mask test, transform, culling, opacity rule, candidate
   block and commit run on what it is handed and decide. No lane of such a
   walk tests a box of the title's tree.
4. When the title's extent shortened since the hand-over, at the candidate's
   end or nearer (`bvh::arrived`), the card is told
   (`CommitNonOpaqueTriangleHit`) and `Proceed` runs again. A commit that is
   not passed on only costs rounds; one passed on wrongly would hide nearer
   triangles.
5. A walk ends on the card only when `Proceed` returns false. A miss is never
   inferred from anything else.

A candidate the title declines costs its own rounds, never a walk. A walk the
card cannot drive (no row, a slot the seal does not call whole, a ray the card
cannot be given, a procedural candidate, a candidate that does not resolve to
a leaf of the title's) becomes the title's own walk from the origin, as every
lane walk is with the switch off.

The wave walks (the shadow traces, the shared visibility buffer, the screen
probes' binning, the distant shadows) are not driven. They keep what the
guided modes give them, the miss end and the bound, and are traced only where
the seal says their slot is whole: a wave walk whose row holds its node and
whose slot word does not say whole runs as the console's and is counted
`NOT_WHOLE`, once.

What a lane keeps, per lane, as private globals made in the entry block:
`walk_nat_state` (below), `walk_nat_cur` (the instance the title is inside),
`walk_nat_skip` (the instance it declined last: one is remembered, so two
declined in turn cost the rounds of each), `walk_nat_index` (the waiting
candidate's instance), `walk_nat_bottom` (the bottom root's pointer as the
title pushes it), `walk_nat_head_lo/hi` (the top level's header address, the
row's start) and `walk_nat_tri_lo/hi` (the handed leaf's node, with the half
or'ed into the low dword). It shares with the guided walk the leaves' view,
the extent at hand-over, the roots, the instance and the leaf. A new walk's
reset stores `START` and clears the instance, the declined instance and the
handed leaf.

#### The lane's states (`bvh::NAT_*`)

| value | name | meaning |
|---|---|---|
| 0 | `START` | the walk was reset and has tested no node |
| 1 | `TOP` | a candidate is waiting; the title is on its way back to the top root |
| 2 | `ENTER` | the candidate's instance was handed over at the top root |
| 3 | `LEAF` | the candidate's leaf was handed over at the bottom root |
| 4 | `DONE` | the card has no more candidates |
| 5 | `OWN` | the title's own walk, untouched, from the origin |
| 6 | `AFTER` | `check-native` only: the driven walk is done and the title's own walk runs on to be counted |

#### The box test

"The step" is `Proceed` in a loop: false is no candidate; true and procedural
is an anomaly; true and the candidate's instance equals the lane's `skip` is
`Proceed` again; else the candidate is resolved. A node that is both roots
counts as the top root. Where the tested node is (the top root kept at the
trace, the bottom root kept at the last resolve, or elsewhere) is worked out
from the variables as they were on entry.

| state | node | what the card does | answer | next state |
|---|---|---|---|---|
| `START` | any | the rows, the seal and the ray as above; trace once; the step | not traced: the title's box test; anomaly: the title's box test; no candidate: four `NONE` (`check-native`: the title's box test); candidate: `[instance, root pointer, NONE, NONE]` | `OWN` / `OWN` / `DONE` (`AFTER`) / `ENTER` |
| `TOP` | top root | nothing | `[instance, root pointer, NONE, NONE]` | `ENTER` |
| `ENTER` | bottom root | nothing | `[leaf, bottom pointer, NONE, NONE]`; the lane keeps the candidate's instance as the one it is inside and the ray's extent as the extent at hand-over | `LEAF` |
| `ENTER` | top root | the title would not enter the instance: `skip` is its index, then the step | as `LEAF` at the top root | |
| `LEAF` | bottom root | if `bvh::arrived(extent, extent at hand-over, hw_end(candidate t))`: commit; then the step | a candidate of the instance the title is inside: `[leaf, bottom pointer, NONE, NONE]`, extent at hand-over kept again; any other candidate, none, or an anomaly: four `NONE` | `LEAF` / `TOP` / `DONE` / `OWN` |
| `LEAF` | top root | the same commit test, then the step | candidate: `[instance, root pointer, NONE, NONE]`; none: four `NONE` (`check-native`: the title's box test); anomaly: the title's box test | `ENTER` / `DONE` (`AFTER`) / `OWN` |
| `DONE` | top root | nothing | four `NONE` (`check-native`: the title's box test) | `DONE` (`AFTER`) |
| `DONE` | elsewhere | nothing | four `NONE` | `DONE` |
| `OWN`, `AFTER` | any | nothing | the title's box test from the origin | same |
| `TOP`, `ENTER`, `LEAF` | a node not in the rows above | nothing | the title's box test (counted `NAT_OWN`) | `OWN` |

#### The triangle test

| state | node | answer |
|---|---|---|
| `START`, `OWN`, `AFTER` | any | the title's own test |
| `LEAF` | the handed leaf's node, the half the card presented | `native`, `check-native`: the title's own test. `native-card`: `(s*t, s, s*u, s*v)` as float bits, with `t` = `CandidateTriangleRayT`, `(u, v)` = `CandidateTriangleBarycentrics`, `s` = +1.0 for `CandidateTriangleFrontFace`, else -1.0 |
| `TOP`, `ENTER`, `LEAF`, `DONE` | any other | `bvh::MISS` |

Kinds 6 and 7 never reach either table: the node test answers them all ones
before the branches, as it does in every mode.

The tables hold kind-0 entries and the title tests the second triangle of a
pair itself after the first, so the half the card did not present is answered
a miss. If the ray crosses both halves the card presents two candidates and
each is handed over on its own, so each triangle runs the title's candidate
block exactly once.

`native-card` is separate because its numbers have not been compared with the
title's in a run. The title's denominator is positive for what DXR calls front
facing in an instance without the counter-clockwise flag, and dividing by plus
or minus 1.0 is exact, so t, I and J would be the card's bits; I and J weigh
the triangle's second and third vertices as DXR's barycentrics do. Both rest on
`check-guided`'s `FACING_OFF` and `UV_OFF`, which no run has read. `native`
hands the title's own test the same leaf and does not depend on them.

A walk the title ends itself (a program that accepts its first hit) just stops
asking. The query is left as it is; the next walk's reset starts over.

#### The mask, `VICTORY_RT_HW_MASK=1` (off by default, read once with `asked_for!`)

The switch is for the native modes alone: with one of them it or's
`RAY_QUERY_MASKED` (0x100) into the mode word the translator is told
(`walks_asked`; the word keys the shader cache), and in every other mode it is
dropped. The walks pass (`walks::WalkMask`) recognises the mask a walk's own
code tests an instance's node against: `Literal` (a byte in the top eight bits
of a literal), `Scalar` (the low byte of a scalar that was shifted left by 24)
or `All` (not recognised: every instance). `Lower::nat_mask` (native.rs) gives
the trace that mask in `native` and `native-card` when the word has 0x100
(a literal's byte, a scalar's low byte, else 0xFF), and 0xFF otherwise.
`check-native` always traces with 0xFF, so the title's own mask test decides
while the mask is being proved; it counts `MASK_WRONG` (an instance the title
entered that the recognised mask would have hidden) only when the mask was
asked for, through the lane's `hidden` variable. Without the switch,
`check-native` emits no `MASK_WRONG` count and it reads 0.

#### What a driven walk costs (derived, not measured)

Rounds: an instance run is 3 node tests (the top root, the instance node, the
closing bottom root), a candidate is 2 (its leaf and the bottom root; 3 when
it is the second half of a pair), and one closes at the top root: `2c + 3k + 1`
for c candidates and k instance runs a walk. A miss is 1. The title's own walk
of the same ray is the emulated R, about 40 to 80 node tests by a guess that
no log has measured, so a driven walk takes fewer rounds while c stays below
about 20 to 38, and halves the memory accesses while c stays below about 6 to
11. c and k are in no log yet; `leaf given` over `native` and `rounds` over
`native` in a `check-native` run measure them. `ROUNDS` does not hold that
total: it leaves out the walk's first test (in `START`) and every
instance-node test, entered or declined, so it is about 2c + 2k + d for d
declines a traced walk, and 0 for a miss (a decline costs the top root, its
instance node, which is not counted, and the top root again in `ENTER`). The
total is (`rounds` + `entered` + `declined instance`) over `native`, plus 1,
which is the check line's own `(r a walk)`.

#### Not yet measured

- Every number above, the card's time, and the picture.
- That the title, given `[leaf, bottom pointer, NONE, NONE]` at a bottom root,
  tests the leaf first and comes back to the bottom root with the ray still in
  the instance's space, in every lane walk. Only `[instance, root pointer]` at
  the top root and `[leaf]` alone at the bottom root have run in the game (the
  guided walk). `NAT_OWN` and `NATIVE_LOST` show a walk where it does not hold.
- That the driver presents every triangle in range of a `FORCE_NON_OPAQUE`
  query exactly once (the card test checks it on two triangles), and what a
  `Proceed` costs when every triangle is a candidate.
- That no instance sets a counter-clockwise front face (`native-card`'s sign).
- Candidate order under the capped counter of the visibility-buffer trace.
- Whether the title's CPU reads anything the trace programs write.

### The seal (`rt_seal.rs`, the native modes)

In the guided modes the CPU decides which top levels may be traced: a slot's
row waits for its trust and its late verdict, `stale` takes it back when a
bottom level it names is built again, and the verdict of the records pass is
read back up to `HOLD` frames late. The native modes move that decision to the
card, in the order the title's lists run. Every bottom level of ours has an id
and a generation, every build, move, copy and let go of one is an item of a
small pass recorded at its place in the title's list, and the records pass
writes a slot's word whole only when each record that can be hit names a bottom
level sealed with the generation the lookup table's tag carries. The CPU
writes the rows the walks look a top level up by and never reads the seal.

#### Where the bytes are

On the card, in the leaf tables' buffer, after the tables: the buffer is made
`SEAL_BYTES` (1 MiB) longer in the native modes (`leaves::make_with`), and the
seal begins at byte `LEAF_TABLE_BYTES` (64 MiB), which is `RT_SEAL_AT` in the
translator (a `const` assertion in `rt.rs` holds the two equal, and the slot's
size). The allocator's pool and every table offset are as they were; the
walks' one view of that buffer (`RT_LEAF_VIEW`) reaches it. Written by passes,
read by passes and walks, never by the CPU.

```text
seal byte 0      slot words, 16 slots x 16 bytes: [whole, start low, start high, frame]
seal byte 4096   bottom words, 65,536 ids x 8 bytes: [generation, named_by]
```

- A bottom level of ours has a seal id (1 to 65,535; 0 is none) and a 16-bit
  generation (never 0). A build that is not an update in place takes the id's
  next generation; an update in place keeps id and generation.
  `mirror::made` gives a rebuilt entry the id of the one it replaces (same
  title start); else a new one. No id left: `seal` stays 0, the bottom level
  is never sealed and its records read as not ours (counted).
- `tag = id | generation << 16` rides in word 7 of the lookup table's row
  (`StructureMap::card_table(frame, true)`; it was 0). In the native modes
  every row of ours is `OURS` whatever `named_from` says: the seal answers
  "not yet" on the card, in list order.
- A bottom word equals a generation only after a pass that ran after that
  build's decode pass and found its decode cell clean.
- `named_by` is one bit a slot: the slots whose last records pass named that
  bottom level.
- A slot word says whole (1) only between its row item and the first thing
  that takes it back: a record that can be hit and names nothing sealed, or a
  bottom item of a bottom level the slot named.

The bottom words rely on the buffer starting as the card gives new memory
(zeros: Direct3D says so for a committed resource made without the
not-zeroed flag) until an id's first item. The slot words do not, once a row
item ran. Not seen on the card in a run.

#### The items and the pass

An item is four dwords in root constants (`Item::words`). The pass is
`rt_seal.rs`'s `card` module: one dispatch takes up to 13 items (`ITEMS`, 56
root constants and two root UAVs, 60 of the 64 dwords Direct3D allows), a group
each, one thread. No memory is taken to record it, so recording cannot fail for
room, and an item is never lost to a full ring.

| kind | dword 0 | dword 1 | dword 2 | dword 3 |
|---|---|---|---|---|
| `Bottom` (1) | 1 | id | generation (0 lets it go) | the decode cell's byte, or `NO_CELL` |
| `Copy` (2) | 2 | id, source id in the high half | generation, source generation in the high half | 0 |
| `Row` (3) | 3, slot in bits 8 to 15, whole in bit 16 | start low | start high | frame |

- `Bottom`: the id's word is set to the generation if the decode cell is clean
  (or there is none), else to 0; every slot in its `named_by` is taken back
  (word 0 cleared) and the bits cleared, whether or not the generation changed.
  An id of 0 is ignored.
- `Copy`: as `Bottom`, sealed with its generation only if the source id's word
  holds the source generation.
- `Row`: writes the slot's four words (whole, start, frame). A slot at or past
  `SLOTS` is ignored.

`seal::card::record` records the bottom and copy items first, in dispatches of
up to 13 with a UAV barrier after each, then the row items the same way, so a
row is written after every clear of its call. The groups of a dispatch run in
no order, so `plan` starts a new dispatch where an item touches a word an
earlier one of the same dispatch touches; the words come out as if the items
ran one after the other (`reference`, the tests' model of the pass), and for
one id given twice in a call the last item wins.

#### The records pass in the native modes

`rt_records.rs` compiles its pass twice from one text: `source(native)` writes
`#define NATIVE 0` or `1` before the body, and the body holds `#if NATIVE` at
the places that differ. With 0 every line is what it was. With 1 the root
signature gains the seal (`UAV(u4)`) and two constants (`slot` and a spare),
`named()` also reads the row's tag, and the veto's box is compiled out. A
record that names no bottom level goes over as it is. One that names a row of
ours whose tag's id and generation the seal holds is written with our address
and contribution and sets the slot's bit in that bottom level's `named_by`. Any
other record that names a bottom level (id or generation 0, a generation the
seal does not hold, a row not ours, an address not in the table) is written as
never hit, and if it can be hit (its mask byte is not 0) the slot's word is
cleared and the missing count and its cause are counted. The verdict cell and
the named bits are written as before: the CPU still reads them, late, for the
stats line and for which bottom levels are idle, and decides nothing with them
in the native modes.

#### The host

- **The rows the walks read.** `TopSlots::table_native(frame)`: a row `[start
  low, start high, len, 1]` for a slot that is `tied`, whose last recorded
  build was made on the card, whose `trusted_from` is not `UNTRUSTED`, and
  that was built less than `HOLD - 1` (7) frames ago. Kept: `trusted_from`
  is lost for a build that was not recorded or a spoiled address, and the seal
  cannot see a build that never ran; and the age, the one rule left between a
  slot and a bottom level let go without a seal item (free again `HOLD`
  frames on). It costs help only for a top level the title has not built for
  seven frames. Not waited for, against `TopSlots::table`: `trusted_from`
  (the slot word carries the start the walk compares), `stale` (every bottom
  item takes the slots that named it back, in list order) and the late verdict.
  `ROWS_LEFT_OUT` is never set in these modes (`publish` skips it), so the
  stats line's "row left out" count reads 0. A row only says where a top level
  may be looked for; the slot's word on the card, compared with the row's
  start in the walk, says whether it may be traced.
- **Copies.** A compaction that moved ours under a new title address
  (`sealed_moved`) records a `Copy` item with the entry's own id and generation
  as both target and source: the pass seals it only if it is sealed now, so a
  build whose decode cell said wrong stays unsealed instead of being sealed
  clean by a move. A clone gets a new id and generation and a `Copy` item
  naming its source's, recorded after the clone itself. Both go through
  `card::seal_hw` at that place of the title's list.
- **Let go.** `mirror::let_go` is where every entry that leaves the map ends.
  In the native modes it queues a `Bottom` item of generation 0 for the next
  call's seal pass and gives the id back (free again `HOLD` frames on, as the
  memory is). Queued items go ahead of the next call's own, so an id given out
  again is sealed last.
- **Top levels not built on the card.** A top level built from records in
  upload memory or cloned from the veto gets a `Row` item with whole false.
  It is never traced in the native modes, and its walks run as the console's.
- **The passes' failure.** If the seal's pass, the records pass's native
  variant or the seal's memory cannot be made, no slot word is ever set, no
  walk traces and every walk runs as the console's; it is said once and a call
  is recorded as in the older modes (`native_ready`).
- `waits_ok` in `structures_built_hw` is false for `native` and `native-card`
  as for `on`: they do not count a difference either, so a refused build stays
  refused.

#### The order in one builder call (`card::record_native`)

All in one closure at the call's place in the title's list, so no walk runs
between its steps:

1. A global UAV barrier, after the title's own writes.
2. The decode pass of every bottom level that has one; the decode ring to the
   read state.
3. The bottom builds. A UAV barrier.
4. The leaves' pass.
5. Where the title's records now are, for each card top level. One with no
   place on the card is the veto's clone, and its row item says not whole.
6. The seal pass: the bottom items (let go since the last call, then this
   call's builds and updates), a barrier, the row items, a barrier.
7. The records pass of each card top level, with the seal bound and its slot;
   the card ring to the read state.
8. The top builds (or the veto's clone). A UAV barrier.
9. The rings back to the common state.

In the older order the records pass runs first (before the decode passes and
the bottom builds), and the leaves' pass runs last, after the top builds and
the rings, in `structures_hw`. In the native order the leaves' pass runs at
step 4, before the seal and the top builds, and the records pass must come
after the seal pass, which must come after the builds' decode pass. `record`'s three parts (the records pass, the
decode pass and the builds) are functions called in the old order by `record`
and in this one by `record_native`. A walk recorded between a refit and the
next build of the top level that names it finds its slot not whole and runs as
the console's; today's CPU rule gives the same. The order the title records a
frame in (refits and builds, then top builds, then the walks) is assumed, not
seen.

#### Invariants the walks rest on

- No top level build in the native modes names a bottom level whose seal word
  is not its row's generation.
- No walk traces a slot whose word is not 1 with the row's start.
- A slot whose word is 1 holds no veto box.
- Nothing of ours waits on the title's threads: the seal pass takes no lock the
  builds do not already take and maps no memory.

#### What the CPU can read back

Nothing changes for the title: a walk stores only into the title's own
registers, and the seal, the leaf tables and the query are never visible to it.
Our CPU reads the records pass's verdict cell and the decode cells up to `HOLD`
frames late, as before; in the native modes they feed the stats line, the idle
count and `take_decoded`, and decide nothing about what is traced.

#### The seal's line

`victory_gpu::rt_seal_said(frames)` (`seal::said`) prints, a frame, `seal a
frame: sealed S, refused R, let go L, rows whole W, rows not whole O, ids out
N` and takes the counts back to zero; it is empty outside the native modes.
The builder's stats line appends it as `; seal a frame: ...` (`seal_part`, in
`bvh_builder.rs`), and `victory_gpu::rt_native()` (`native_on`) tells the
builder whether the native modes are on.

### What the log says

Each translation's line says where its walks run (`ray_tracing=` none,
`hardware (bound), N walks`, `hardware (guided), N walks` or `hardware
(guided G, bound B), N walks`, or emulated and why); guided are the lane
walks in ON and CHECK GUIDED, kept in the shader cache as `[3, (guided <<
16) | walks]` (`[1, walks]` with none guided, as before). The device line
says `host ray tracing: tier T, hardware walks B`. The ten-second line (`ray
tracing (VICTORY_RT_HW), per frame ...`, or the end of the
`VICTORY_BVH_STATS` line) gives the card's time by kind, ours as `hw
bottom` and `hw top`, and the trace time by program (`#` and the last 15
digits of its hash), each stamped apart: a dispatch given our slots while
some traced row holds a top level built whole carries `CALL_STAMP_ASSISTED`
(bit 63), and `CALL_STAMP_WHOLE` (bit 62) too when every walk of its program
is guided, `CALL_STAMP_MIXED` (bit 61) when only some are; the line says
`hardware (guided)`, `hardware (guided and bound)`, `hardware (bound)` for
the assisted bit alone, `emulated` for none (the table of no slots, or rows
all held, stale or left out for the veto; the guided bits alone are not believed,
`bvh_builder::stamp_how`). Program keys clear all three bits. Then the hardware
clause: bottom levels built, updated, refused by reason, statics, copies,
memory held, the leaves; top levels whole or vetoed by reason, the missing
bottom levels by cause; slots; walk dispatches bound to the slots or to
none, and how many of them ran with a vetoed slot's row left out.

In the native modes the stage-time line names the mode (`RTX CORES (NATIVE)`,
`(NATIVE CARD)`, `(CHECK NATIVE)`), and the seal's pass, the records pass's
native variant and the seal's memory warn once if one could not be made. The
device line, the translation lines and the stamp text are as they are for the
other modes. The stamp text says `hardware (native)`, or `hardware (native and
bound)` where bound walks are among them; the seal's clause is on the builder's
stats line, and the native check line follows "The check modes".

### The check modes

CHECK, CHECK GUIDED and CHECK NATIVE count by program into a buffer of
mapped card memory held for the run (root UAV u251, 31 counts of 64 bits a
program, 248 bytes, 256 places: 62 KiB; `emit/shader.rs` `rt_count`), added
up over the wave and added once a wave. They are never zeroed: every ten
seconds the CPU reads them where they lie and takes away the last read.
Neither ON, BOUND, NATIVE, NATIVE CARD nor off emits or binds any of it.

| # | count | what | must be |
|---|---|---|---|
| 0 | `TRACED` | traces of a slot | |
| 1 | `MISSED` | of those, nothing committed | |
| 2 | `VETOED` | of those, the veto's box | |
| 3 | `CANDIDATES` | the title's own triangle hits short of the extent | |
| 4 | `BEFORE_BOUND` | of those, nearer than the start the bound would give | 0 |
| 5 | `ON_MISS` | of those, in a walk whose trace missed: what the miss end loses (border rays; read in CHECK: in CHECK GUIDED those walks end, so it is 0 by construction) | a small part of the hits |
| 6 | `UNASSISTED` | walks whose first world test found no slot | |
| 7 | `SLOT_CHANGES` | traces of another slot within one walk | 0 |
| 8 | `GUIDED` | lane walks' first traces whose hit checked out, in an instance with a table | |
| 9 | `INSTANCE_BAD` | first traces that hit and did not check out (dword 28, the root, the pointer's range, a page with no copy) | 0 |
| 10 | `LEAF_REFUSED` | guided walks with no leaf to hand over | |
| 11 | `ENTERED` | guided walks at the bottom level's root first | |
| 12 | `LEAF_GIVEN` | of those, handed the leaf | |
| 13 | `REVISIT_DONE` | back at the root with the title's hit at the card's | |
| 14 | `DECLINED_INSTANCE` | the instance given up with no box test in it (mask, culling, or the root taken before the instance) | |
| 15 | `DECLINED_TRIANGLE` | back from inside the instance with no hit at the card's (candidate block, culling, an edge) | |
| 16 | `LATE_COMMIT` | done walks whose extent later falls below its value at done (once a walk): a nearer hit ending would have lost | 0 |
| 17 | `LATE_CANDIDATE` | the title's hits short of the extent once done: work an ended walk skips | 0 for a program that commits its nearest hit |
| 18 | `LEAF_TESTED` | the title's tests of the card's triangle in the leaf handed over, and again in the bounded walk after a decline (past `LEAF_GIVEN`: the candidate block ran twice for it) | |
| 19 | `T_OFF` | of those, a distance off the card's by more than the slack (`bvh::hit_t_off`) | near 0 |
| 20 | `UV_OFF` | barycentrics further than 1/1024 from the card's (`bvh::uv_off`) | near 0 |
| 21 | `FACING_OFF` | a face the title's winding and the card's disagree on (`bvh::facing_off`) | near 0 |
| 22 | `VISITS` | node tests of guided walks until done or declined | under 10 a walk |
| 23 | `LONG` | guided walks past 64 node tests (`bvh::LONG_WALK`): a loop through the root handed back, or the title's restart | 0 |
| 24 | `NATIVE` | lane walks the card drove: traced with the native query | |
| 25 | `COMMITS` | commits passed on to the card: the title's extent shortened at a candidate it was handed, at `bvh::arrived` | |
| 26 | `NAT_OWN` | lanes that left the driven walk after its trace (an anomaly, or a node they were not sent to): the title's own walk ran on from the origin | near 0 |
| 27 | `MASK_WRONG` | instances the title entered that the recognised mask would have hidden (counted only with `VICTORY_RT_HW_MASK=1`) | 0 |
| 28 | `ROUNDS` | box and triangle tests of a driven walk in `TOP`, `ENTER`, `LEAF` or `DONE`: the tests past the first; instance nodes not counted | |
| 29 | `NOT_WHOLE` | walks whose row held the node and whose slot word did not say whole (a wave walk once, at its first world test): they run as the console's | |
| 30 | `NATIVE_LOST` | in `AFTER`, the title's own hits short of the extent: an upper bound of what the driven walk lost (the title's walk meets again the triangles it was handed) | a small part of `leaf given` |

In CHECK the walks trace as the bound does but never begin past the origin
and do not end on a miss: counts 0-7. In CHECK GUIDED they are guided as
in ON, but a walk that is done goes on as the title's own box tests from
the root, its extent the title's hit, so the rest of the whole walk runs
behind the guided one and whatever it finds is what ending would have
lost; counts 8-23 are its own (seven values a lane, in check guided only).
`VISITS` and `LONG` count only the guided part (states ROOT, INSTANCE,
INSIDE), so `VISITS / GUIDED` is what ON pays a walk. `T_OFF`, `UV_OFF` and
`FACING_OFF` compare the card's attributes, kept at the guided trace, with
the title's at its test of the same triangle: not what makes the result
right (the title's own test is), but the evidence for the dword-15 vertex
order and the facing convention. `FACING_OFF` reads no instance flags (no
RayQuery call does): an instance with `TRIANGLE_FRONT_COUNTERCLOCKWISE`
would count off on every hit, and the title's records seen set only 0x08
and 0x09. On the card (the test
`check_guided_counts_a_guided_walk_the_titles_on_the_card`) the title's
convention, a positive denominator for a clockwise triangle, matched
`CommittedTriangleFrontFace`, and its I and J matched DXR's barycentrics.

CHECK NATIVE drives the lane walks as NATIVE does and goes on past their
end: once the card has no more candidates and the title is back at the top
root, the walk becomes the title's own from the origin (`AFTER`), and what it
finds short of the extent is `NATIVE_LOST`. Counts 24-30 are its own. Of the
older counts the driven lane walk writes only `UNASSISTED` (a walk the card
could not drive, counted once), `ENTERED` (an instance the title entered:
the first leaf of an instance run handed at the bottom root), `LEAF_GIVEN`
(every leaf handed, the first of a run included) and `DECLINED_INSTANCE`
(an instance the title would not enter); it has no guided state, so `GUIDED`,
`VISITS` and the rest stay 0 for it. The wave walks count as they do in the
guided modes, with `NOT_WHOLE` added. The same fields are on `RtCheck`
(`native`, `commits`, `nat_own`, `mask_wrong`, `rounds`, `not_whole`,
`native_lost`), filled by `RtCheck::of`.

What to read in a check-native run, per program, once one exists:
`leaf given` over `native` is c and `entered` over `native` is k (the
candidates and instance runs a walk, which the cost estimate in "The native
walk" rests on); `rounds` over `native` is what a driven walk pays less its first test and its
instance-node tests (the line's `(r a walk)` is already the total, `1 + (rounds
+ entered + declined) / native`, with nothing to add); `nat own`
near 0 says the title's loop did what the walk's steering assumed;
`native lost` over `leaf given` is what the border rays and the card's
order lose; `not whole` over `native + unassisted` is an upper bound of the seal's share,
not the lane walks' share: `native` is the lane walks the card traced;
`unassisted` is every walk, lane or wave, whose first world test found no slot
or a slot not whole (`not whole` included); wave walks that traced are in
neither.

One line a program, every ten seconds:

    ray tracing hardware check #key: traced T (missed M, vetoed V), walks with no slot U;
    the title's hits C, before the bound B (x of them), on a miss O (y of them); slot changes in a walk S;
    guided G (instance bad I, no leaf L), entered E (leaf given F), done D, declined X instance and Y triangle
    (z of the guided); after done nearer commits N, hits H; the card's triangle tested K (t off a, uv off b,
    facing off c); visits W (w a walk), long Q

For a program that commits its nearest hit, a guided walk equal to the
title's whole walk shows as nearer commits and hits after done 0, done
plus the two declines equal to the walks guided, instance bad 0 and long
0.

The native check line is `native_said` in `bvh_builder.rs`, printed after
`check_said` when `native` is not 0:

    ray tracing native check #key: native N (not whole W, no slot U); instances entered E, declined X;
    leaves handed F (f a walk), commits C; rounds R (r a walk); left to the title's own walk O;
    lost at most L (l of the handed); mask wrong M

The parts "a walk" are over `native` (1 for none): `f` is leaves handed over
`native`, and `r` is `1 + (rounds + entered + declined) / native`. The lost
part is over `leaf given` (1 for none). `no slot U` is `UNASSISTED`.

### Measured (2026-11-28)

Four runs of the release build at 2953722 (the guided lane walk, before
CHECK GUIDED's counts), 1440, DLSS performance, no frame generation,
windowed, `VICTORY_WARMUP_RESTART=0`, the crews' fast set of switches, the
same restored save, the F1 settings file moved aside (it is applied over
`--set`); means over the last 24 frame lines:

| run | frame | card | traces |
|---|---|---|---|
| ON | 79.9 ms | 51.9 ms | 46.0 ms |
| BOUND | 77.5 | 35.8 | 45.8 |
| emulated (`VICTORY_RT_NATIVE=1` alone) | 42.7 | | 12.6 |
| rays off | 28.2 | | |

**These do not measure the card's walks.** In every run all five world top
levels got the veto for `instances` (`top built 5.0 a frame, whole 0.0 (0
instances each), vetoed 5.0 (instances 5.0)`; walk dispatches bound to the
slots 0.0, to none 16.0), so every program said `emulated`: nothing was
traced, guided or ended, and ON against BOUND is noise around the same
emulated walks. What they show is what the switch costs with nothing to
show for it: some 35 ms a frame over emulated, `hw bottom` 1.9 to 3.5 ms of
it, and trace programs' time about four times as high. The leaves were
built (26 to 37 tables a frame, none unread, none without room). Without
the fast set ON ended twice with an access violation in the title's own
code (a write to 0), 76 and 154 s into the world while it was still
streaming and no slot was bound yet; the same address is in older
native-path logs from before this work, and BOUND survived one such run of
240 s. An earlier log of the owner's
(`victory-nvidia-play-20261128-100348-4400`) had one top level whole a
frame and 4 of 5 vetoed for missing bottom levels, some 330 instances each:
the cycle of item 2 above, fixed since and not run in the world yet.

Run of 2026-11-28 20:22 UTC (12:22 Pacific, log
`victory-nvidia-play-20261128-202249-43676`): about 2 vetoed world top levels
a frame, 467 to 820 instances missing each: inside another 91 to 169, refused
for stride 39 to 109, refused for room 39 to 117, never built 283 to 433.
About 57 bottom updates a frame by the title but ours updated 18 and built
43 fresh (rebuilt 0): some 39 of its updates found nothing of ours, because
an update was keyed by the fresh build's size and dropped the compacted
structure packed behind it. Trace 27 to 50 ms, 12 to 17 fps. Not run since
the fixes above; what it should show is in the clauses above (inside
another 0, stride 0 outside ON, room about 0, updated 55 to 60 a frame).
A whole top level also needs `not yet named` and `never built` at 0, which
these fixes do not promise: a retried or moved build is named only `HOLD`
frames on, and an unsized compaction leaves no extent at its destination, so
the next in-place update there is keyed by the fresh size again and restarts
the chain for a frame or two. Before the next run, count not yet named by
origin (moved against retried) and updates over nothing whose destination
had an unsized compaction, to see which cause keeps the veto up.

### Open

- **Records on the card**: the world's top levels were `not in upload` in
  the runs above, so none assisted a walk. They are now read on the card
  with the per-record veto; the first verdict is most likely `bottom levels
  missing` (4 of 5 top levels in the owner's earlier log, some 330 instances
  each), and the clause `on the card` with the per-cause breakdown says
  which. Labels on card-built slots follow the verdict, up to 8 frames
  late. Limits: with any top level built on the card nothing is let go for
  room at the 8 GiB cap (every structure is noted as named; warned once);
  every bottom-level rebuild leaves each slot built since untraced until its
  next top build; a frame whose record pages have no place yet is `no copy
  at the build` for that top level.
- Then, in the world: a CHECK GUIDED run read program by program against
  the "must be" column (with the decline share per program), a CHECK run
  for `on a miss`, and ON against BOUND, emulated and rays off on the same
  scene, after the first run's translations settle.
- Whether the statics can be mirrored at all: their geometry has to read as
  Direct3D's (`statics ... plausible P, unread U` on the `VICTORY_BVH_STATS`
  line, which runs without `VICTORY_RT_HW`). A top level that names a
  static we lack is vetoed (`bottom levels missing`, refused or never
  built).
- A bottom level of ours built again, moved or written over (a copy, a
  top level built in its memory) leaves every slot whose last build named
  it untraced until the next build into that slot is recorded, so a walk
  never meets the old geometry; a title that rebuilds a bottom level
  without the top level over it runs those walks emulated meanwhile. A top
  level built where another slot's stood spoils that slot at once. Ours
  whose own build may not have run yet (a retried static, one moved) is
  never cloned before its `named_from`, and a retried static's memory is
  neither updated nor built over before its hold.
- A triangle grazing a mesh's border nearer than the card's hit could be
  passed by the bound; CHECK's `before the bound` counts it.
- The native modes, all of it, in the order of the runs they need
  (`scripts\play-nvidia.ps1 -More @{ ... }`, still at the calm spot and
  the heavy spot): first `check-native` with `VICTORY_RT_UNCHANGED_UPDATES=1`
  as the builds go, to read the counts above (c, k, rounds, `nat own`, `native
  lost`, `not whole`) against what the cost estimate assumed; then `native`
  against `on` and `bound` on the same scene for the frame and the trace by
  program; then `native-card` after `check-guided`'s `facing off` and `uv off`
  have been read. None of these has been run.

## Known gaps

- The card's walks (`VICTORY_RT_HW`), what is left out:
  - The trace is of every instance and every triangle as opaque (mask 0xFF, or the recognised one with `VICTORY_RT_HW_MASK=1` in native and native-card,
    FORCE_OPAQUE, no culling), not with the title's ray mask and cull
    flags: it has to be a superset of what the title's walk can hit for a
    miss to end the walk and the guide to be right. Where a masked-out or
    alpha-tested triangle is nearest for most rays, every one of them
    declines and pays the guide and the bounded walk, more than BOUND; the
    decline counts of CHECK GUIDED and ON against BOUND per program are
    what show it.
  - The title's candidate block is not run by the card (no
    CANDIDATE_NON_OPAQUE_TRIANGLE loop): the guided walk hands the title the
    leaf and the title's own block decides. A triangle it lets go sends the
    walk on bounded from the root, where that triangle is tested again, so a
    block with side effects runs twice for it. Direct3D allows that unless
    the geometry asks its any-hit code once (flag 2), and such a bottom
    level gets no table and is not guided; CHECK GUIDED's `LEAF_TESTED`
    past `LEAF_GIVEN` counts the second tests. `CS_Primary_GatherVBuffer`'s
    stores nothing; collision's has not been read.
  - Wave walks (the shadow traces, the shared visibility buffer, the
    screen probes' binning, the distant shadows) are not guided: their top
    level is walked by the whole wave. They get the miss end and the bound.
  - Only a walk's first trace guides; the title's own order of the two
    children it is handed at the root (the instance first, the root pushed)
    is not verified in the game: taken the other way round the walk falls
    back to the bounded walk, right but slow (`declined instance` near
    `guided`).
  - The walks are not lowered to one RayQuery with their exit registers
    written: the IR is SSA with phis per block, and an edge from the walk's
    reset to its exit would need every value of the nest used past it
    repaired. The guided walk gets the title's own result instead, and is
    said as `guided` (not whole) on every line for that reason.
  - The `instances` veto of every world top level in the runs of
    2026-11-28, and the frame time measured with the card's walks running,
    are open ("The card's ray tracing cores", "Open").
- The native walk (`VICTORY_RT_HW=native`, `native-card`, `check-native`),
  what it gives up. None of it is measured:
  - A ray exactly on a mesh's outer border: the console's test counts it, DXR
    gives the edge to one triangle or none. `ON_MISS` counts them in the old
    check mode, `NATIVE_LOST` in check native; it must stay a small part of the
    hits.
  - Candidate order is the card's, not the title's: equal distances resolve as
    the card orders them, and the visibility-buffer trace's capped counter may
    stop on other candidates. Only rays with more candidates than the cap.
  - A commit within 1.8e-7 of another: the card's t stands for the title's
    when it is passed on (`bvh::arrived`'s slack is the guided walk's,
    `HW_START_SLACK` and `HW_START_NEAR`).
  - After an anomaly the title's own walk tests the triangles it was handed
    again (`NAT_OWN`, which must be near 0 in a run). A geometry that asks its
    any-hit code once has no table and is never handed: its candidate is an
    anomaly and the lane goes to the title's own walk.
  - `native-card` only: t, I and J to the card's last bit, and the face of an
    instance that sets counter-clockwise front (`T_OFF`, `UV_OFF`,
    `FACING_OFF` of check guided).
  - Not narrowed: the trace is of every instance and every triangle as
    non-opaque candidates, so each triangle the title's own rules decline
    costs its rounds. The walk's own instance mask on the trace is switched
    (`VICTORY_RT_HW_MASK`, native and native-card only); culling and opacity are not on the
    trace at all.
  - A top level built from records in upload memory, or cloned from the veto,
    is never whole in these modes: its walks run as the console's.
  - A top level the title has not built for seven frames (`HOLD - 1`) loses
    its row and so its help.
  - Wave walks are not driven (the guided walk's gap, above).
- Dynamic structures overlap each other (8 of 65 good in run light-10, 48 of
  275 in light-15). Part of the cause, run light-11's trace (`VICTORY_BVH_TRACE=1`): the title asks for a new
  structure's compacted size, reads it one or two frames later without looking
  whether it is there, takes memory of that size and has the structure copied
  into it. Our submissions land up to two frames late; the title read what the
  slot held before, another structure's size, and the copy wrote over the
  neighbours. Waiting for a submission that asks (`VICTORY_BVH_SIZES_WAIT=1`)
  did not mend it and costs some 20 ms a frame (light-15): the title asks in
  every frame, and what it read was as old as before. Open. Still open
  on 11-27: the size written early did not close it ("The size written
  early", above), a build that names no size slot now lets go of its
  address's old one (fc48f9c), and F still lost 155 to 570 accesses a frame
  below 4 GiB. fc48f9c let go of the slot at in-place updates as well (F made
  64 a frame, each naming none), so a compaction that came after one found
  no size and its copy held the 4 MiB guess: 64 pages a copy, one likely part
  of F's pages and losses. Updates in place keep their slot now; F's run is
  to be made again on that.
  Upstream's notes on the same slot: with
  `VICTORY_THIN` the title's submit calls return at once
  (`VICTORY_ASYNC_SUBMIT`) and the title runs up to a frame ahead of our
  submitting thread, so a wait there comes after the title has read the slot;
  the slot is reused by the next frame's asking, and the title reads it in
  the same frame. Holding the title at its present did not change it;
  holding its submit of the asking list until the size had landed gave up
  (30-150 ms): the asking submission is not sent while the title is held,
  and it runs behind the frame before on the one host queue (runs of
  2026-11-28, RTX 5080, the summary line of `VICTORY_BVH_TRACE`: hundreds of
  copies landing on others right after loading and at cutscene changes, next
  to none in a steady scene).
- Dynamic structures could overlap each other (8 of 65 good in run light-10,
  48 of 275 in light-15): the title asks for a new structure's compacted
  size, reads it one or two frames later without looking whether it is there,
  takes memory of that size and has the structure copied into it. Our
  submissions land late, so it could read another structure's size. With
  `VICTORY_BVH_SIZE_ANSWER` (upstream's, on there unless `0`; on this fork
  only with `1`, since our own builder interposer writes the size slots), the builder's prebuild and
  batched-build methods are watched and its own maximum size for those inputs
  is in the slot when the title reads it. A slot that holds such an answer
  keeps it against the builder's late store until the title asks for another
  kind of information there. Waiting for a submission that asks
  (`VICTORY_BVH_SIZES_WAIT=1`) did not mend it and cost some 20 ms a frame
  (light-15).
- What a structure that was written over says of its size sent the builder's
  copy of it through gigabytes of other structures; bounded now
  (`VICTORY_BVH_BOUNDS`). Pages touched that are not there: 2,500 a frame
  before, 90 after (the dorm).
- The card's time in the dorm with the builder (timing run light-13, title's
  commands 84 ms): `CopyForBVHUpdate` 13.3 ms in 63 dispatches (before the
  bound), traces 24 ms (`RaytraceVBuffer` 7.9, screen probes 6.4, irradiance
  cache 3.5, primary probes 2.3, shadows 1.6).
- Captures made on 2026-11-25 (builder on or off) hang the card in a replay
  (cause unknown; do not try). Not retried with `VICTORY_RT_NATIVE=1`.
- Five shadow-mask trace programs do not translate (a structure's address out
  of a descriptor picked from the heap by a computed index: the host would have
  to give a table of addresses by slot). The title did not create them in any
  run so far.
- An access to a page that is not there is lost (a read gives zero, a store is
  dropped). Pages are kept for the run, except those only a packed structure
  has, up to 49,152 (3 GiB, `MOST` in `memory.rs`); past it others read
  zeros. In F the pages went from 12,271 at world entry to 47,958 in 61 s and
  the cap was reached 70 s into the world ("no more pages are taken"); B took
  5,319 pages a minute, C 2,779, and neither flattened in its 65 to 75 s.
  There was no fifteen-minute run. Since then a page is also given back when
  the title frees or decommits the memory under it (its `VirtualFree`, at the
  next frame's first look; "pages given back" on the memory line). Not run
  yet: whether the title's frees are what keeps the count growing is for the
  next run's line to show.
- The native path's picture was not compared with anything in these runs:
  the logs say what was built and traced, not whether the light is right. No
  21:9 or 32:9 run with it reached the world.
- Not publicly documented, and assumed: the instruction's rounding, the order
  of two boxes entered at the same distance, and the result for a ray exactly
  through an edge.

## Without rays: the stand-in (`crates/victory-gpu/src/ambient.rs`)

Without structures every ray misses. The title's program that resolves the
diffuse light of its screen probes (`CS_ScreenProbes_TemporalResolve_*`, list
184 of a frame) then leaves the sky's light outdoors, nothing indoors, and in
blocks of tiles what the probes' memory held. `VICTORY_AMBIENT=<share>` raises
it to an estimate right after that program: the title keeps, for its own screen
traces, the light visible surfaces send out (`CS_CacheScreenSpaceRadiance`,
1280x720, the frame before); its mean in 64x36 cells is gathered at 160x90
points, each cell weighted by the share of the surroundings it covers, as a
directional value; each pixel takes it between the points by depth, with its
normal and a shade in creases. So level and tint follow the hour, the room and
its lamps. What the program left counts up to four times the estimate.

Where it can be put, and the crease shade, are beloooo's (VIctory-Belobug-AMD
06031237, 4f45ab88, cd9f78ce); `VICTORY_AMBIENT=constant:<level>` is that
fork's constant.

| variable | does |
|---|---|
| `VICTORY_AMBIENT=<share>` | the estimate, 1 all of it (unset: the title's own) |
| `VICTORY_AMBIENT=constant:<level>` | the same light everywhere |
| `VICTORY_AMBIENT_SHADE=<strength>,<metres>` | the creases (1,0.6) |
| `VICTORY_AMBIENT_AIR=<multiple>` | what the air scatters is bounded by a multiple of the light around (off: the brown veil in the day room stays with it, light-14) |

It is off while the builder runs.

## Where to look

- `crates/victory-shader/src/bvh.rs`: the reference for the node test.
- `crates/victory-shader/src/emit/lower.rs`: the lowering of the two
  instructions and of memory by address (`Lower::memory`).
- `crates/victory-shader/src/resource.rs`: address tracking for descriptors
  and raw addresses.
- `crates/victory-gpu/src/pipeline.rs`, `draw.rs`: the builder rule and the
  host side of root views and title memory; `draw.rs` also binds the hardware
  walks' slot table, views and check counts.
- `crates/victory-gpu/src/rt.rs`: the hardware's structures, slots, memory
  and check counts (`VICTORY_RT_HW`); `rt_leaves.rs`: the tables of the
  title's leaves and their pass; `rt_records.rs`: the pass over a top
  level's records on the card, its lookup table and verdicts, and its
  native variant; `rt_seal.rs`: the seal's ids, items, pass and counts.
- `crates/victory-hle/src/modules/bvh_builder.rs`: the title's seven
  builder calls, the stats line and the hooks that mirror them.
- `crates/victory-shader/src/emit/walks.rs`: the walks found;
  `emit/intersect.rs` (its module documentation): the bound and check mode
  in the lowered walks; `emit/guide.rs`: the miss end, the guided lane walk
  and check guided; `bvh.rs`: their pure pieces (`guide_box`,
  `guide_counted`, `hw_start`, `hw_end`, `leaf_word`), tested.
  `emit/native.rs`: the driven lane walk of the native modes, with
  `bvh.rs`'s `native_box`, `native_triangle` and `arrived` as its reference.
