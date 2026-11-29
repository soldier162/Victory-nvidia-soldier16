# HDR output

Off unless `VICTORY_HDR=1`. With it, on a display that has Windows HDR on, the
swap chain is HDR10: R10G10B10A2 buffers in DXGI's colour space 12
(`G2084_NONE_P2020`: the SMPTE ST 2084 curve, called PQ, on Rec.2020
primaries, full range), with HDR10's static metadata made from the display's
own numbers. On a display without it the run is SDR, as without the switch,
and says why. Code: `crates/victory-gpu/src/hdr.rs` (the state and the
numbers), `compose.rs` (the shader that converts), `host.rs`
(`present_planes_with`, `presenter`), and the answer the title gets in
`crates/victory-hle/src/modules/display.rs`.

## HDR10, and why not HDR10+

HDR10+ is HDR10 with dynamic metadata: a tone curve and luminance figures for
each scene, made by analysing the finished picture (offline for a film, by a
player or a television's own processing for video). It is carried in a video
signal from players and streaming boxes to televisions.

A D3D12/DXGI swap chain can set a colour space and send HDR10's static
metadata (`SetHDRMetaData` with `DXGI_HDR_METADATA_TYPE_HDR10`: the
primaries, the white point, the mastering luminances, the content and
frame-average light levels). DXGI's headers name an HDR10+ metadata type
too, but the per-scene figures it would carry have to be made from the
picture, scene by scene, and the title makes none: there is nothing to put
in it. So what is sent is HDR10. Windows composes it, and the display
tone-maps the HDR10 signal to
what its panel can show, as it does for every other HDR10 source. The F1
menu says the same in one line: "HDR10+ NEEDS PER-SCENE METADATA THE GAME
DOES NOT MAKE".

## The two questions that decide every frame

Two things are not the same thing and are decided apart:

1. **What the title was told at the start.** The title asks the system's HDR
   query (`try_enable_hdr` in the HLE display module) a few times in its first
   seconds. It is told HDR is on (result 1, with the display's minimum, peak
   and full-frame nits written into its info struct) when `VICTORY_HDR=1`, the
   display reports HDR10 at the start and `VICTORY_HDR_TITLE` is not 0. It is
   then the title that renders HDR: its own tone curve, to the nits it was
   handed, and its interface at its own white. Otherwise it is told disabled
   (result 2) and renders SDR. This is read once (`hdr::title`) and never
   changes in a run: the title sets up its picture by it.
2. **What the output is now.** Whether our swap chain is HDR10 right now
   (`hdr::output_hdr10`). It starts as the display at the start, the swap
   chain's own answer to `CheckColorSpaceSupport` and `SetColorSpace1` has the
   last word, and it follows the display the window is on (below).

| the title was told | the output is | what each present does |
|---|---|---|
| HDR | HDR10 | one plane already PQ on a 10-bit format: copied untouched into the back buffer. Anything else (an interface plane, an SDR or scRGB plane): converted to PQ on Rec.2020 by the composer, blended in linear light |
| SDR | HDR10 | converted to PQ by the composer: the SDR picture placed at paper white |
| HDR | SDR (refused, display left HDR, or `VICTORY_HDR_OUTPUT=sdr`) | converted down by the composer into an 8-bit chain: the title's HDR light back to Rec.709, paper white on SDR white, the shoulder on its HDR planes, a 2.2 curve. PQ codes are never shown as SDR |
| SDR | SDR | the plain SDR path, every part of it as in a run without the switch |

The fourth row is also every run without `VICTORY_HDR=1`: nothing in
`hdr.rs` does anything then but answer "no".

## Does the title render HDR itself?

Yes, it has an HDR mode of its own: it asks the system's HDR query and takes
the display's nits from it, as on the console. Until 2026-11-27 this layer
answered that query with 0 for "on". 0 is "unknown" in the public result enum
(unknown 0, enabled 1, disabled 2), what a title gets from a failed query,
and in all five runs that answered it on the owner's HDR10 display the title
went on presenting one 8-bit plane it called SDR (format 28, colour space 0):
the layer put that SDR picture at paper white in the HDR10 chain, so the
picture was right but was never HDR (see `docs/bug-journal.md`). It is now
answered 1, so the title is told HDR is on.

That the title then renders HDR has not been seen in a run yet (below). Two
log lines will show it: "HDR: the title presents ..." with a 10-bit format
(24) or float (10) and colour space 12 or 1, and "display modes asked for
format N", which says whether the title, told HDR, goes on to look for an HDR
display mode by format. Once the title is told HDR, the mode list answers in
the format asked for, as DXGI's does (`dxgi::modes`); told SDR, it answers
format 0 whatever is asked, as before. An HDR mode of the title's own
is worth more than any inverse tone mapping of its SDR picture, so none is
done: told SDR, its picture is placed at paper white as it is.

## The order of the two planes

When told HDR the title has been seen (upstream PR #1727) to present its SDR
interface as the first plane and its HDR10 scene as the second. The composer
puts the second plane over the first, so the scene would cover the interface.
At the entry of `Host::present_planes_at` (reached from `present_planes_with`),
once both planes' spaces are known, `hdr::scene_second(base, over)` is true
when the second plane is PQ or scRGB and the first is gamma 2.2 or linear paper
white; the call then starts over once with the planes, their places and their
colour-space words swapped. The swapped order does not match again. The swap
chain takes the scene plane's size, so the interface is resampled to it.
Test: `the_hdr_scene_goes_under_an_sdr_interface_presented_first`. This order
has not been seen in one of our runs yet.

## How a plane's colour space is read

The title states a colour space for each plane in its present call (a
`DXGI_COLOR_SPACE_TYPE` word, read in `queue.rs` at the retail plane struct's
72-byte stride). That word decides (`hdr::plane_space`), as on the console:

- an `_SRGB` view (format 29 or 91) is sampled already linear, whatever the
  word says;
- 12 is PQ on Rec.2020; 14 (studio range PQ) is read as full range, and that is
  warned once;
- 1 is linear scRGB (1.0 = 80 nits);
- 0 and 2 are SDR, gamma 2.2 on Rec.709, on any format;
- any other word (a way in that has no word gives `UNKNOWN_SPACE`,
  4294967295): the format decides. Float (9, 10, 26) is scRGB; 10-bit
  (23 to 25) is PQ from a title told HDR and SDR from one told SDR; the rest is
  SDR.

The format never overrules a stated word. The one pair that would mean the
word is read from the wrong place is a title told HDR presenting a 10-bit or
float plane it calls SDR. That is warned once ("HDR: the title was told HDR
and presents a format N plane it calls SDR (colour space W); read as it
says"), and if a run shows it, the fix is the field's offset in `queue.rs`
(the stride is proven by two-plane Series S runs; the word's offset follows
the public struct's field order), not a guess in `plane_space`. The older
24-byte single-plane present call has no word at that place, so a 10-bit
plane from it may be read as SDR and give that warning: the same fix.

## Where the numbers come from

- **The curve:** SMPTE ST 2084's constants, written as the standard writes
  them (m1 = 2610/16384, m2 = 2523/4096 x 128, c1 = 3424/4096,
  c2 = 2413/4096 x 32, c3 = 2392/4096 x 32), in `hdr.rs` and in the shader.
  Pinned by `hdr::tests::pq_matches_st_2084` (the standard's table of nits and
  10-bit codes, both directions) and `pq_ends_and_order`.
- **The matrices:** linear Rec.709 to Rec.2020 and back, worked out from the
  two sets of primaries and D65, seven digits. Pinned by
  `hdr::tests::gamut_matrices_follow_from_the_primaries` (the test derives
  them from the CIE xy values) and, for the shader's copy, by
  `compose::shader_tests::the_matrices_are_the_reference_ones`.
- **The metadata:** Rec.2020 primaries and D65 in units of 0.00002
  (red 35400, 14600; green 8500, 39850; blue 6550, 2300; white 15635, 16450),
  pinned by `hdr::tests::metadata_is_rec_2020_and_d65`. Mastering luminances,
  content peak and frame average are the display's own reported minimum, peak
  and full-frame nits. The metadata describes the content: the title renders
  for the nits it was told at the start, so it is not sent again when the
  window moves to another HDR display.
- **Paper white:** where SDR content sits on the HDR10 output. 203 nits by
  default, the HDR reference white of ITU-R BT.2408; `VICTORY_HDR_WHITE`
  from 80 to 1000; never above the peak the display reported (a white above it
  would put all SDR content on the panel's clip), and a reported peak under 80
  is not believed below 80. Windows' own SDR white slider is not read. Pinned
  by `hdr::tests::paper_white_is_held_to_the_peak` and `paper_white_word`
  (203 nits is 10-bit PQ code 592 to 595).
- **The shoulder:** on the way down to an SDR output, BT.2408 puts HDR
  reference white on SDR white, so the title's HDR light is divided by paper
  white. Up to 0.75 of SDR white (`SDR_KNEE`) a value stands as it is; above
  it the rest of the range is approached and never reached, so highlights keep
  their order below white instead of all being cut at it. Paper white itself
  lands at 0.908, 8-bit code 244. It touches planes decoded from HDR spaces
  (PQ and scRGB) only: an 8-bit interface over an HDR scene keeps its exact
  colours and its white stays 255. Pinned by `hdr::tests::shoulder_shape`,
  `compose::shader_tests::the_curve_and_the_knee_stand_as_the_standard_writes_them`,
  and on the card by `compose::tests::converts_hdr_down_to_sdr_on_gpu`,
  `encodes_sdr_white_as_paper_white_pq_on_gpu` and
  `keeps_scrgb_colours_outside_rec709_on_gpu` (diagnostics builds).
- scRGB keeps its colours outside Rec.709: its negative channels are real
  colours until the matrix has run, and only what is still negative in
  Rec.2020 is cut.

What the paper white sets depends on the first question. With the title told
SDR it sets the whole picture. Once the title renders HDR itself it sets only
our F1/F3 text and any plane the title states as SDR (an SDR interface plane,
an intro video); the title's own HDR picture and interface are at the white
the title chose. Our text is drawn at paper white only while the output is
HDR10 (`host/font.rs`): a full-code white on a PQ chain would be 10,000 nits.

## Switches, the F1 menu and the launcher

| switch | F1 row | meaning |
|---|---|---|
| `VICTORY_HDR=1` | HDR10 OUTPUT | HDR10 output on a display with Windows HDR on; anything but exactly 1 is off |
| `VICTORY_HDR_WHITE=<nits>` | HDR PAPER WHITE (NITS): 203 (unset), 80, 100, 120, 160, 250, 300, 400 | paper white, 80 to 1000, held to the display's peak |
| `VICTORY_HDR_TITLE=0` | HDR PICTURE: THE GAME RENDERS HDR (unset), SDR PLACED IN HDR10 (0) | 0 tells the title SDR and places its SDR picture at paper white, as every build before 2026-11-27 did; anything else lets the title render HDR |
| `VICTORY_HDR_OUTPUT=sdr` | none (a test switch) | keeps the swap chain SDR on an HDR10 display while the title is still told HDR, so the way down (what a refusal leads to) can be run on the owner's display |

All of them apply at the next start: the title asks about HDR at its start and
sets up its picture by the answer, and each is read once. While one of the
three HDR rows is picked in F1, the lines under the list say what this run's
output is now and why (HDR10 with its peak and white, the display not in HDR,
the swap chain refused, the window on an SDR display, kept SDR by the test
switch), what the game renders, and the HDR10+ line. The notice at the top of
the picture early in a run says the same in two lines.

The launcher: `victory play --hdr` sets `VICTORY_HDR=1`, `--hdr-white N`
(80 to 1000) sets `VICTORY_HDR_WHITE`. In `victory play` a value the F1 menu
saved goes over those two, and `--set` over both. `PLAY.cmd` asks for HDR10
in its step 7 and then for the white level, and removes those two from the
F1 menu's saved file before it starts, so there the launcher's choice wins
(the HDR PICTURE row is kept as F1 saved it). It passes `--hdr-white` only
for a white other than the default 203, so the HDR10 line names a default
white as coming from "the default", not from `VICTORY_HDR_WHITE`. SAVE AND RESTART in F1
(and the warm-up's restart) start again with every launcher option that was
given (`VICTORY_MENU_ARGS`), `--hdr` and `--hdr-white` among them; before,
only the exe was kept and HDR went off at a restart. `--set` is not carried
over.

## The log lines to read

At the start, once each:

- "HDR: primary output colour space 12 (10 bits), A to B nits, C full frame:
  HDR10 on" (or "not HDR10, it stays SDR ... switch Windows HDR on for this
  display"): what the display at desktop point (0,0) reported, read before
  the title has a window.
- "HDR: the title is told HDR (VICTORY_HDR_TITLE is not 0) and renders HDR
  itself, for A to B nits, C full frame", or "... told SDR
  (VICTORY_HDR_TITLE=0); its SDR picture is placed at paper white, N nits",
  or "... told SDR, because the output is not HDR10".
- "HDR mode: the title was told enabled (1)" or "... disabled (2), SDR
  presentation": once for every time the title asks, which is several times
  a run.
- "display modes asked for format N": each format the title asks the mode
  list for (24 is R10G10B10A2, 10 is 16-bit float).
- "HDR: swap chain set to HDR10 (G2084, P2020), mastering A to B nits, content
  peak C, frame average D, paper white N nits (VICTORY_HDR_WHITE | the
  default[, held to the display's peak])".
- "HDR: the window is on \\.\DISPLAYn at (x, y), W by H, colour space N (B
  bits), A to B nits, C full frame: HDR10 | not HDR10": once per swap chain,
  the display the window is really on.
- "HDR: the title presents N planes, colour spaces X and Y (4294967295:
  unreadable), formats F and G", then "HDR: read as A and B (the title was
  told HDR | SDR)": the first eight distinct layouts. These two say what the
  title stated and how it was shown.
- "HDR: the title presents its SDR interface first and its HDR scene second;
  the scene goes to the bottom": once, when the planes are swapped.
- "display output: ..." once per path: "converting one plane to HDR10",
  "compositing two planes (overlay active)", "converting the title's HDR
  picture to SDR (the output is not HDR10)", "the title's HDR10 plane is
  copied untouched".

When something is not as asked:

- warn "HDR10 refused by this swap chain (why): the output stays SDR and the
  title's picture is converted down": latched for the run.
- "HDR: the output is kept SDR (VICTORY_HDR_OUTPUT=sdr) although the display
  is HDR10; the title's HDR picture is converted down".
- "HDR: the display the window is on no longer reports HDR10 (...): the
  output falls back to SDR; ..." and "... reports HDR10 again (...): the
  output returns to HDR10; ...", each with "HDR: swap chain set back to SDR
  (G22, P709)" or the HDR10 line. A flip-flop shows as these lines repeating.
- "HDR: this display reports HDR10 now; the title was told SDR at the start,
  start again for HDR": a run that started SDR stays SDR. When the window is
  on another display than the one at desktop point (0,0) (the one the start
  reads, and where a new start opens the window), the line says instead that
  the display at (0,0) is not in HDR and HDR needs that display in HDR, or
  this one made the main display, then a new start.
- warn "HDR: the swap chain is G2084/P2020 but the HDR10 metadata was refused":
  the colour space is set; the display tone-maps without our numbers.
- warn "HDR: the title presents a format N plane in studio range PQ (colour
  space 14); read as full range", and the "calls SDR" warning above.
- warn "HDR10 output cannot convert these planes; nothing shown".

## DLSS and frame generation

DLSS Super Resolution's HDR flag (`color_buffers_hdr`) is about its input: the
title's scene colour, which is linear HDR light before the title's own tone
curve, whatever the output is. It comes from the title's FidelityFX context
flags (`FFX_HIGH_DYNAMIC_RANGE`) and does not depend on `VICTORY_HDR`; the
upscaling runs inside the title's frame, before our present sees it.

DLSS Frame Generation works on our present, so it sees the back buffer. It
takes the 10-bit HDR10 chain (R10G10B10A2 in colour space 12), which
Streamline's guide supports; a 16-bit float scRGB chain it does not (status
4, "HDR format"), which is why the HDR output is HDR10 and never scRGB. The
"DLSS Frame Generation switched" and "first frame with depth and motion
vectors tagged" lines carry `back_format`, `hdr10` and, in words, what was
tagged as the colour without the interface. If its status gains the HDR
format bit on an HDR10 chain, a warning names the format and colour space:
"DLSS Frame Generation refuses this back buffer's format or colour space".

The colour without the interface (hudless) must be in the back buffer's
colour space, because frame generation compares the two pixel by pixel. When
the title's single PQ plane is copied untouched it is, and it is tagged as
before. When the composer converts the planes (an interface plane, an SDR
picture placed at paper white, the way down to SDR), the title's planes are
in its space and the back buffer in ours, so they are not tagged. In their
place the host puts the scene without the interface through the same
conversion, with no interface plane, into a texture of the back buffer's size
and format (one for each back buffer, `ConvertedHudless` in `host.rs`): the
scene plane on Series S, the copy taken in front of the interface composite
on Series X. That texture is the hudless for DLSS-G (no interface plane is
tagged then; the hudless alone is a whole input) and for FSR 3. It is made
only while frame generation is on: with the chain ready and F1 having it off,
nothing reads it, and it would be a second full-size composite every frame.
The Series X copy is used only when its view format is the plane's own: the
copy is made in the swap chain's family of the presented format, which folds
_SRGB into plain UNORM (read without the sRGB decode the plane's view has)
and the 16-bit UNORM, UINT and SNORM planes into half floats, so for those
none is given (warned once: "the copy without the interface is not in the
plane's view format"), never one decoded in a space it is not in. The lines say
"tagged: the scene without the interface, converted by the HDR output ..."
and "HDR output: frame generation's colour without the interface is the
scene converted as the back buffer is". Only when no copy was taken that
frame (Series X), its format does not fit or the texture could not be made
is none given, and the
line says "not tagged: the HDR output converts the planes ...". The proxy swap
chain Streamline makes when frame generation is on is made from the same
description (R10G10B10A2 on HDR10), and the colour space and metadata are set
through it; whether it forwards the metadata call is not known, so a refusal
there is only warned. With the send thread on nothing changes here: the
chain, its format and its colour space are decided under the presenter's lock.

`victory upscaler-check --present` with `VICTORY_HDR=1` on an HDR10 display
presents an untouched 10-bit PQ plane with a PQ hudless, and its result line
ends with " (HDR10 back buffer)" or " (HDR10 was asked but the output is
SDR)": frame generation on HDR10 can be checked without the title.

## Full screen, other displays and aspect ratios

Full screen is a borderless window (`VICTORY_FULLSCREEN`), never DXGI's
exclusive mode: with `VICTORY_HDR=1` Alt+Enter is closed on every chain
(`DXGI_MWA_NO_ALT_ENTER` on the plain and FidelityFX chains, as on the
Streamline one), so exclusive full screen is never entered behind the
chain's back. Without the switch the plain and FidelityFX chains keep DXGI's
Alt+Enter as before. Windows composes the
HDR10 chain on the desktop either way.

The start's probe reads the display at desktop point (0,0) before the window
exists. Once the window is there, the output follows the display it is on
(`hdr::Follow`): on the first present and every 32nd after, it asks whether
DXGI's outputs changed and which monitor the window is on, and only when one
of those changed are the outputs read again. When that display stops reporting
HDR10 (Windows HDR switched off for it, the window moved to an SDR display)
the output falls back to SDR, the colour space set back before the buffers
change; a title told HDR is converted down from then on. When it reports HDR10
again, the output returns to HDR10, for a run that started in HDR10. An HDR10
chain left on an SDR display would be shown far too bright.

The output's aspect does not change any of this: 16:9, 21:9 and 32:9 swap
chains take the same paths, the interface is kept 16:9 in the middle by the
same composer under HDR, and which display is picked is pinned by
`hdr::tests::the_window_output_is_picked` with a 32:9, a 16:9 and a 21:9
display side by side.

## Saved frames and dumps

`VICTORY_CAPTURE` (diagnostics builds) saves frames from a 10-bit back buffer
too (they were refused as "not 8-bit color"). A PQ frame is saved as the SDR
output would show it: the ST 2084 curve undone, Rec.2020 to Rec.709, divided
by paper white, the shoulder, a 2.2 curve; so an interface white comes out at
about 244, not as raw PQ codes. The black-frame probe reads 10-bit planes:
black below PQ code 64 (0.1 nit), or below 32 for a 10-bit plane that is not
PQ. Pinned by `capture::tests::ten_bit_pq_words_become_what_the_sdr_output_shows`,
`ten_bit_words_that_are_not_pq_keep_their_top_bits` and
`black_frames_are_told_on_ten_bit_planes`. `VICTORY_DUMP_TARGETS` writes the
title's own render targets in their own formats and is not changed by HDR.

## What ran, and what did not

In the game, before this work: five runs on 2026-11-27 with `VICTORY_HDR=1`
on the owner's display (5120x1440, Windows HDR on). Each logged the display
as colour space 12, 10 bits, 0.01 to 400 nits, 160 full frame; "swap chain set
to HDR10 (G2084, P2020), mastering 0.01 to 400 nits, content peak 400, frame
average 160"; "HDR mode: enabled" with those nits (the answer was 0); and one
plane, colour space 0, format 28, converted to HDR10. That is what showed the
title stayed SDR when answered 0.

Since: compiled and tested only. `cargo test` for victory-gpu, victory-hle and
victory pass apart from two known failures in `indirect::tests` that are not
about HDR; the compose shader's GPU tests ran on the RTX 5090 in a diagnostics
build; the launcher's white-level input was run in cmd.exe against 14 sample
inputs. Not run in the game yet: the title answered 1 (whether it then
renders HDR, and what it presents), the refusal and `VICTORY_HDR_OUTPUT=sdr`
way down, frame generation and FSR 3 on the HDR10 chain, `upscaler-check`
with HDR, a restart from F1 keeping `--hdr`, and saved frames under HDR.
Deliberately not run, because each changes the owner's desktop: switching
Windows HDR off and on during a run (Win+Alt+B), moving the window to another
display, and a borderless start over the owner's screen.

Not run by the crews either, by the owner's word on the game lock ("no games,
the owner tests merged builds themselves"). The first `VICTORY_HDR=1` run of
a merged build settles the default (the title told HDR): its log should hold
"HDR mode: the title was told enabled (1)", "display modes asked for format
N", "HDR: the title presents ... formats" and how each plane was read, one
"display output:" line, and with frame generation on, "DLSS Frame Generation
switched ... hdr10=true colour_without_interface=..." with no "refuses this
back buffer" warning. If the title still presents format 28 in colour space
0 after being told HDR, it does not render HDR on the host, and
`VICTORY_HDR_TITLE=0` (its SDR picture placed at paper white) shows the same
picture with less work.
