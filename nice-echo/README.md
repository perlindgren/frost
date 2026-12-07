# Nice Echo

The top-row **Type** dropdown selects **Tape** (RE-201-inspired three-head
tape delay with spring reverb) or **Drum** (Echorec-inspired four-head magnetic
drum). Both use the same mono CLAP/VST3 plugin and standalone application.
These are independent approximations, with no manufacturer affiliation.

Tape retains all existing parameter IDs and defaults. The new `echo_type`
parameter is 0 for Tape (including older sessions) and 1 for Drum. Standalone
saves it as `echo_type` in `nice-echo-settings.ron`. Switching type clears the
previous tail without allocating; mode changes within a type keep the tail.
Nice Ecomplex and the separate Nice Clone plugin are retired. Their saved plugin
instances are not automatically migrated; Clone remains a Nice Dist model.

## Drum model

The reference is the Echorec T7E. The [Effectrode technical article](https://www.effectrode.com/knowledge-base/binson-echorec-schematic/)
identifies the valve input/record path, cathode-follower output, head-switch
combinations, and level-indicator circuitry. It is a linked reference only:
no article text, diagrams, scans or artwork are included in this repository or
its releases. The code and explanatory text here are independently written.
The model is schematic-informed, not a calibrated circuit simulation.
The [Binson Echorec manual (PDF, hosted by Effectrode)](https://www.effectrode.com/wp-content/uploads/2018/08/binson_echorec_manual.pdf)
is an additional operating/control reference; the PDF is linked, not bundled.

The Drum main row follows the original control order, left to right:
**Input Control**, **Length of Swell**, **Volume**, the tube **Level** indicator,
**Bass/Treble**, a three-position **Echo / Rep / Swell** dial, and the
twelve-position **Selector Switch**. Continuous controls are dials rather than
slider rows; double-click a dial to bring it back to the middle of its range, as
one undo step — the tempo field included, where the middle of 20 to 400 BPM would
be 210, so a double click there goes to the machine's own **100 BPM** instead.
The function dial uses three detents; the head selector uses twelve.
Drag or wheel either rotary to select its position; a drag is one undo step.
Double-click a rotary to send it home: the Selector Switch to **position 4**, the
fourth head alone for a single delay tap, and the Echo / Rep / Swell dial to
**Repeat**. The column switches keep their own rule — a click there means the
next position, so a double click there is two of those.
The load list's last row is **Default**, and it is a way back rather than a
preset: the drum machine starts from **position 4** (one head, one tap) and the
**Full** tube model, with **8×** oversampling and **Modern** style, and the tape
machine starts as it was built. Only the machine being looked at is reset, so the
other one's controls keep their numbers instead of moving out of sight, and the
panel says what the reset chose: `Nice Echo - Default - INPUT TUBE Full,
SELECTOR SWITCH 4`.
Echo disables repeat feedback, Repeat enables it, and Swell blends selected
heads with all-head diffusion.

What the machine just did - an undo step, a saved, loaded or merely selected
preset, an audio device that refused - is said once, wherever the player can
read it. The standalone owns its window, so those words ride its title after
the kept preset's name (`Nice Echo - Drum Classic 2 - Saved preset Drum Classic
2`). A hosted panel has no title of its own to wear, so it offers the same words
to the host; a rack of ours wears them on the frame above the editor and the
panel says nothing more. Any other host has no use for the offer, and then the
panel draws the words itself, amber at the right-hand end of the band between the
kept preset's name and the controls under it. It is shrunk to fit rather than cut
short, and it is cleared by leaving the settings page.

The digital emulation choices **Input Tube**, **Oversampling** and **Style** are compact
dropdowns on the top row. Their values still use the same host parameters,
standalone settings and undo path as before.
There is no spring reverb or spring-volume control in Drum.
**Modern** (the default, including older saved projects) keeps the editable tap
lane, BPM and rhythm controls. **Classic** hides those controls and fixes the
four nominal tap times at **75, 150, 225 and 300 ms**, with unity tap gains.
The head selector, tube stages, tone and swell controls remain available.
Modern timing/gain settings are retained when switching to Classic and restored
when switching back; Style itself is a saved, automatable, undoable parameter.

The Modern timeline below Switch extends the fixed-speed vintage reference. Its
default **100 BPM / 1/8** gives a 300 ms last tap: the four heads initially read
at **75, 150, 225 and 300 ms**. Rhythm values are fractions of a 4/4 bar, with
straight, dotted (`.`) and triplet (`t`) variants from 1/1 through 1/16.

Drag a tap vertically to set its gain (±6 dB), horizontally to move its timing.
Tap four instead stretches the complete timeline by changing tempo; the other
heads retain their relative positions. Fixed ticks mark the nominal 25%, 50% and 75% positions. Double-click
resets a tap to 0 dB and its nominal position; tap four restores **300 ms**
by resetting tempo to **100 BPM** and rhythm to **1/8** as one undo step.
The other heads retain their relative timing positions. The lane writes its own
numbers — each head's number, its milliseconds and its gain — one and a half
times the size of the captions around it, so they read across a rack; its zero
reads **0 ms** on the milliseconds row.
Clicking a fader (or its number) toggles its head; right-click also toggles.
Dragging does not toggle. Positive gain is green, negative gain amber, and
0 dB is neutral; disabled heads are dim. The tempo field accepts a typed BPM or
mouse-wheel adjustment; the adjacent dropdown selects the rhythm. Both sit on the top row, immediately to the right of Style. The time
lane spans from the center of Input Control to the center of Selector Switch. Edits use
host parameters in plugins and are persisted immediately in standalone, with
one undo step for a complete two-dimensional drag.

The original three channel buttons enable the shared effect for the corresponding
physical input/output socket pairs; an unselected channel passes dry (manual,
operating instructions 5 and 13). They are separate from playback-head selection.
Our mono plugin models one such effect path rather than three hardware I/O pairs.

The faders replace the separate head-enable buttons.
The rotary pointer follows any matching switch position. An unmatched mask
shows **Custom**, with neither pointer nor lit detent; all-off shows **Off**.
In Swell mode the extra diffuse component still includes all heads independently
of Switch. The four-bit mask is the sole stored head selection, so the faders,
host automation, undo and restored state agree.

Drum uses its own saved parameters: `drum_input`, `drum_swell`, `drum_volume`,
`drum_tone`, `drum_tempo`, `drum_division`, `drum_gain_1` through
`drum_gain_4`, `drum_position_1` through `drum_position_3`,
`drum_selector` (Echo 0 / Repeat 1 / Swell 2), and
`drum_heads` (bits 0–3 enable heads 1–4), and `drum_oversampling`
(standalone factors 1/2/4/8, with 8x default). Tape parameters keep their existing IDs;
switching type does not overwrite the other model's control positions. Standalone
stores the tap arrays as `drum_tap_gain_db` and `drum_tap_positions`.

The input and cathode-follower output stages now use reduced-order ECC83
load-line models, with physical RC coupling and explicit voltage calibration.
The record stage remains a valve-style approximation; magnetic saturation is
not implemented. Input grid-leak bias and coupling-capacitor charging use a published measured
grid-current law. The chosen representative tube predicts about -0.359 V at
the input grid and 67.8 V at its plate; it is not calibrated to a particular
original unit. The output DC annotation conflicts with the drawn circuit. See the [amplifier model, assumptions,
measurements and plot commands](docs/drum-amplifiers.md).

**Input Tube** selects three stages (also available to automation and saved as
`drum_input_model` in standalone settings):

- **Simple (0):** earlier zero-grid-bias plate law and linear input coupling.
- **Grid-leak (1, default):** the same plate law with measured grid current,
  calculated bias and dynamic input-capacitor charging.
- **Full (2):** measured RSD-1 plate and grid characteristics together, plus
  the same dynamic coupling. This is a characteristic model, not a complete
  parasitic/full-unit simulation.

All retain normalized small-signal gain for comparison. Changes crossfade
input paths without clearing the echo tail or changing latency. The output
and record stages are shared and unaffected by this selector.

**Oversampling** offers Off, 2x, 4x and 8x using the same FIR resampler as Nice
Dist. Drum's complete processing loop runs at the elevated rate; allocation-free
factor changes fade and clear the old tail. Both Tape and Drum report a fixed
32-host-sample latency, including Off, to keep host compensation stable.
Internal samples may exceed ±1; use output headroom before the final device.

The green **Level** eye monitors the input mixer (new input plus feedback),
before the record amplifier, its filtering, wet Volume and final dry/wet sum.
This matches the reference mixer-to-T3/3B detector connection. It uses an 8 ms
attack and 250 ms release. Its glow and fan closure saturate monotonically as
level rises. This is an original drawing inspired by an EM81 indicator, not
copied artwork. Its calibration is a display choice; it is not a dBFS meter or
a measured reproduction of a particular unit's detector/trimmer setting.
Input/output dBFS meters sit near the bottom in both models, with a scaled
margin below their labels. Modern and Tape preserve a 620:264 aspect ratio;
Classic uses 620:192, preserving control sizes while removing the tap lane.
Changing style requests a height change at the same width through Baseview's
host resize callback (or directly for standalone). The host controls the final
outer window size. Classic's meters retain the bottom margin and sit below the
dials with the clearance Modern leaves below its taps. The standalone audio
settings page temporarily expands to the normal height.
Default width is 900. Standalone restores saved widths and adjusts height to
match the current style. Minimum width is 620; the main
view scales with height as well as width so a short window remains usable.
Controls, text, toolbar icons and their hit areas grow proportionally beyond
the default size, preserving the minimum layout's proportions.
On macOS, maximized/full-screen windows keep the rectangle supplied by the OS,
in both standalone and hosted editors. Controls and toolbar share a scale based
on the limiting dimension; additional space spreads the rows rather than
forcing the window wider. Style changes leave maximized bounds intact. Restoring
a normal window restores its aspect constraint. Normal standalone resizing is
also bounded by the screen's available content area. The native state queries
live in our safe macOS wrapper; no dependency source is changed.
Hosted resize negotiation applies the aspect constraint once, without choosing
an axis from the asynchronously resized child window. Repeated requests return
the same size, including after screen-bound clamping.
Control geometry and meter-label measurements are cached until the window size
or model/style changes; parameter readouts and meters remain live.
Hosts such as Nice Rack restore their own editor sizes: resize a previously
saved tall editor once after reloading the plugin; the host remembers it.

## Tape model

An independent tape delay inspired by the **Roland RE-201 Space Echo** as a CLAP/VST3 plugin: a tape
loop with one record head and three playback heads, a spring reverb tank
riding beside it, and the machine's twelve-position mode selector that
decides which heads and whether the spring reach the output. Wow and
flutter live in the transport, saturation lives in the record path, and the
tone stack shapes what comes back. *Nice Echo* is this crate's own name;
"Roland RE-201 Space Echo" is the name of the machine being modelled, used
here only to say what the subject is — the repository rule is that brand
names never become our product names.

**Current state: the sound is in, the panel is drawn, and the division
between the known and the chosen is in the open.** `dsp.rs` runs the whole
tape path — transport, heads with distance-dependent HF loss, the
saturating record path, the spring tank, tone, and the three output trims —
with a test for each claim it makes and an allocation witness over every
mode and every control. The quotes that anchor it are below, and every
number that is *not* one of those quotes carries a label, **A-1** through
**A-12**, in the source and in this file, so a reader can tell the quoted
law ("the slower the tape, the longer the delay") from this model's tape
speeds (A-3) at a glance. `TODO.md` keeps the list of what a tape machine
on a bench would settle; until then those labels are the crate's honest
debts. The repository rule is *measure, never speculate*, and where there
is nothing to measure, the next best thing is to write down which numbers
were chosen rather than found.

Like its siblings, plugin and application are one codebase: the same
`Plugin::process` and the same editor run in both. Only the answer to "who
owns the audio and the numbers" changes.

## What the original is

From *Inside a Space Echo* (Red Bull Music Academy, archived at
<http://web.archive.org/web/20190912173023/https://daily.redbullmusicacademy.com/specials/2016-inside-a-space-echo/>),
which is the walk-through this model leans on hardest: the mode selector is
a "combination of three playback heads and the spring reverb unit,
achieving 12 different echo variations", and it "includes a reverb only
mode"; the repeat rate works by "varying the tape speed… the slower the
tape, the longer the delay"; Intensity sets the repeat count and "high
intensity levels allow for the echo to self-oscillate"; the Reverb Volume
works "at mode selections between 5 and 11 and reverb only"; on the
echo/normal switch, "echo" means the input is echoed 100 %; and the machine
runs a free "tape loop", which "cuts down on tape wear and playback speed
irregularities" — the last being the source's own reason for this model's
deliberately modest wow and flutter (A-5).

From the RE-101/RE-201 Service Notes
(<http://manuals.fdiskc.com/flat/Roland%20RE-101%20&%20RE-201%20Service%20Manual.pdf>):
the output jack is specified at −15 dBm (H), −23 dBm (M) and −35 dBm (L) —
8 dB from H to M and 20 dB from H to L, which is exactly what
`dsp::OUTPUT_TRIM_DB` carries. The absolute dBm figures say what the jack
delivers into its rated load; what travels into a modern interface is
whatever the host does with it, so the numbers enter the DSP as relative
trims only. The same manual specifies the INSTRUMENT input at −24 dBm into
16 kΩ; this model does not build an input gain stage, so that figure is
cited for completeness and modelled not at all.

Wikipedia (<https://en.wikipedia.org/wiki/Roland_Space_Echo>) is the
reference for the machine's identity — a Roland box combining tape delay
and spring reverb, the sound half a generation of records is built on.

**What neither source gives is a delay time, a head spacing, a wow-and-
flutter figure, a hiss level or a self-oscillation threshold.** Everything
in `dsp.rs` that rests on such a number carries one of the labels below —
the same labels appear in the source beside the constants themselves, and
the rule is that a named assumption is worth more than a smoothed-over one:

| Label | The assumption | Why it is needed |
|-------|----------------|------------------|
| **A-1** | Head taps at 110 / 220 / 330 ms at the slowest tape speed | Anchored to the commonly-cited "up to ~340 ms" figure; no service document states a spacing. |
| **A-2** | The three heads are equally spaced | Nothing states the spacing pattern. |
| **A-3** | Repeat Rate spans tape speeds 1.0× to 3.25× (fastest taps ≈ 34 / 68 / 102 ms) | The sources give the direction of travel, never the range. |
| **A-4** | The twelve-position mode table below | Twelve positions and a spring-only position are quoted; the wiring of the other eleven is this model's, stated so it can be argued with. |
| **A-5** | Wow 0.6 Hz ±0.25 ms, flutter 6.1 Hz ±0.03 ms | No figure exists to quote; the free-running loop is the sources' own argument for a steady transport. |
| **A-6** | The spring tank's exact topology (input low-pass, short pre-delay, four parallel damped combs of unequal length each low-passing its own feedback, summed into a tail low-pass, fed in parallel) | "Spring reverb unit" is all the sources say; the damped comb is the standard block and every figure in it is this model's. An earlier tank used the all-pass maths inherited from nice-phase; TODO.md carries that history. |
| **A-7** | NORMAL = dry + echo; ECHO = dry gone, 100 % echo | Which integer means which position is this model's reading of the quote. |
| **A-8** | Per-head two-pole HF loss at 9 / 6 / 4 kHz | Duller with distance is a fact of tape heads; the corners are chosen. |
| **A-9** | A deterministic ±1.5e-4 bias noise in the record path, breathing ±40 % across the wow cycle | No hiss figure exists; and a noise-free digital loop makes silence a fixed point that re-records itself forever — the model needs *some* floor to stay alive. The breath depth is as much this model's as the level it modulates. |
| **A-10** | Intensity crosses unity loop gain at ≈ 0.74 of its travel | Self-oscillation at high settings is quoted; the threshold is this model's. |
| **A-11** | Tape wear: one minutes-long wander — wow depth ±35 %, tap spacing ±0.3 %, each head's HF corner ±8 %, the three heads at different points of the cycle | The walk-through's wear list (worn oxide, stretched loops) says loops tire; nobody has measured how far, so the spans are ours. |
| **A-12** | The record corner slides 18 kHz → 4 kHz as drive rises, on a ≈ 21 ms one-pole envelope of the pre-saturation level | Driven tape losing HF is lore, not a quote; corners and time constant are this model's. |

## Controls

Nine parameters, exactly as the host sees them:

| Parameter | Type | Range | What it does |
|-----------|------|-------|--------------|
| Mode | stepped, 0–11, labelled "1"–"12" | twelve positions | Which heads and whether the spring reach the output (A-4 table below). Panel number = integer + 1, pinned by a test. |
| Repeat Rate | float 0–1 | 0 = slowest tape = longest delay | The quoted law: slower tape, longer delay. Slew-limited, and the smear on the way is the trick the control is *for*. |
| Intensity | float 0–1 | | Repeat count; top quarter self-oscillates (A-10). |
| Echo Volume | float 0–1 | | How much echo in the output. |
| Reverb Volume | float 0–1 | | How much spring, on the positions that have the spring in — "between 5 and 11 and reverb only", as the walk-through puts it. |
| Treble | float 0–1 | centred = passthrough | One of the two tone knobs. |
| Bass | float 0–1 | centred = passthrough | The other. |
| Echo Switch | stepped, 0–1, "Normal"/"Echo" | | ECHO is the 100 %-echo position (A-7). |
| Output Level | stepped, 0–2, "H"/"M"/"L" | 0 / −8 / −20 dB | The service manual's output jacks. |

Ctrl-Z takes the last thing you did back, Ctrl-Shift-Z puts it again; on macOS
the Command key answers for Control. The two arrows just left of the settings
cog do the same two things for a pointer, and an arrow is dim when there is
nothing that way to take. One act is one step: a drag across a knob, however far
it went, a run of wheel notches on one knob, and a turn of the Mode knob across
its detents are each a single step back to where that control was before you
touched it, while every click on Echo Switch or Output Level is a step of its
own — those two have positions and no travel to fold. The record holds these
nine values and nothing else, and it lives in memory only: a standalone launch
still seeds from the settings file, but it starts with nothing to undo.

### Where the controls sit on a fresh instance

Mode "11" — all three heads and the spring, the widest position the dial
has, so the factory sound has both effects in it and both knobs audible.
Repeat Rate 0.45, the weakest number here: the sources never give a taper,
so this is "medium" on a linear span, rounded to what the evidence
supports. Intensity 0.4, deliberately under the A-10 crossover — a first
listen should hear repeats *decay*, and the howling quarter sits at the top
of the knob for whoever wants it. Echo Volume 0.5, Reverb Volume 0.3, both
tone knobs centred, Echo Switch on NORMAL (the machine's playing position
is not 100 % wet), Output Level H.

## The twelve positions

The mode selector, as this model wires it (**A-4** — the quoted facts are
that there are twelve positions, that they combine the three heads and the
spring, and that one position is the spring alone; the spring appearing
from position 5 upward is the walk-through's "between 5 and 11 and reverb
only"):

| Panel | Selection | | Panel | Selection |
|-------|-----------|-|-------|-----------|
| 1 | head 1 | | 7 | head 3 + spring |
| 2 | head 2 | | 8 | heads 1+2 + spring |
| 3 | head 3 | | 9 | heads 2+3 + spring |
| 4 | heads 1+2+3 | | 10 | heads 1+3 + spring |
| 5 | head 1 + spring | | 11 | heads 1+2+3 + spring |
| 6 | head 2 + spring | | 12 | spring only |

The feedback around the loop is the sum of the *selected* heads — the mixer
the table describes — so switching from "1" to "4" does not just add
arrivals, it changes how much of the echo is re-recorded.

The face shows the same sentence under its mode knob — `heads 1+2 + spring` —
and builds it from the mask the mixer itself reads rather than from a second
table, so the caption and the sound have no way to disagree.

## Build

At the workspace root:

```sh
cargo xtask bundle nice-echo --release
```

That is the bundling command — `cargo build` does not produce a plugin. It
lands `Nice Echo.clap` and `Nice Echo.vst3` in `target/bundled/`, with the
font licences inside the VST3 and beside the CLAP (a CLAP is deliberately
one file, so its licence text travels next to it). No `RUSTFLAGS` are
needed: unlike nice-nam, nothing in this crate's graph refuses rustc's
default x86-64 baseline. On Windows, the workspace `.cargo/config.toml`
adds `+crt-static` to the MSVC target, so build a distributable with
`$env:RUSTFLAGS = ""` first and load it in a host before trusting it either
way.

## Standalone

```sh
cargo run -p nice-echo --features standalone
cargo run -p nice-echo --features standalone -- --list-devices
```

On Windows in a confined sandbox one more variable is needed: a `TEMP`/`TMP`
inside the tree for the linker. Nothing else. ASIO is `azo`, which declares the
ASIO COM interfaces in Rust, so there is no SDK to unpack and no
`CPAL_ASIO_DIR` to point at one — `.cargo/config.toml` says why the repository
sets nothing.

The binary is an app-owned host — nice-plug's own standalone wrapper is
neither built nor patched. The device transport is `nice_common::audio_io`,
the same opener the rack runs (ASIO on Windows, cpal's hosts elsewhere), and
the audio settings page behind the corner cog is the same shared panel
nice-nam, nice-tuner, nice-wah, nice-phase, nice-pi-face and the rack show, so
device
names, rates and buffer choices mean one thing across the workspace.
`--list-devices` prints what the current backend sees and exits.

Settings are `nice-echo-settings.ron`: the audio choices, the window
geometry, and every control the player last moved — `None` for a control
never touched, so the file records moves rather than restating the plugin.
A refused device change rolls back to the last pair of streams that opened
and says so in the view; the `DROPS` counter under the cog counts
capture-side overruns.

Without a host the editor owns the parameters: nice-plug gives a parameter
no public setter outside a host's `GuiContext`, so in standalone the shared
cells the audio thread reads *are* the truth. In a host the same writes
ride `ParamSetter` and `process()` mirrors the parameters into the cells
each block, so automation stays the authority and the tape path still reads
one place.

## Tests

```sh
cargo test -p nice-echo
cargo test -p nice-echo --features standalone
```

The interface is what the scaffold could promise before there was sound,
and it still does: that the host sees exactly the nine parameters promised,
that every switch offers exactly the positions its labels claim — and that
typing a label back means what the host's own parser says it means, because
the registered parser and the test call the same function — that the panel
number is always the integer plus one, that the factory state is a
configuration the sources actually describe, that a saved move seeds the
audio thread and a control never moved keeps the plugin's own default, that
the settings file round-trips, that the meter counts channels and samples
in the right order, that the pump moves frames through a real plugin
instance without adding or losing anything, and that a block and a sweep of
every control cost the allocator nothing (`tests/no_alloc.rs`, which links
without nice-plug for that reason and carries no `cfg`, so it runs on
Windows too).

The tape path is asked with rulers rather than tuned by ear and then
described — measured arrivals, measured spectra, measured loop gain —
against arithmetic the model has no standing to dispute:

* the mode table the README ships *is* the table the DSP runs, twelve
  positions, spring admitted from panel 5 upward, panel 12 the spring
  alone — and automation outside the selector clamps to it;
* the caption under the mode knob is that same table read back in words: a
  caption names a head exactly when its mask routes that head, and says
  "spring" exactly when its mask routes the spring;
* slower tape is longer delay for every head, the slowest taps sit exactly
  on the A-1 anchors, and the knob's span is exactly the A-3 ratio;
* a burst arrives at each selected head at its tap time and at no
  unselected one — three heads selected, three arrivals heard;
* heads get duller the farther the tape has travelled (A-8 as behaviour:
  the same noise through each head's pole, wiggles measured);
* Intensity adds repeats, full Intensity outlives the input — the quoted
  self-oscillation — and the loop gain crosses unity near the A-10 point;
* the spring waits out its pre-delay before it answers, rings down
  treble-first as its combs damp, and smears without escaping its bound;
  position 12 is the spring alone, echo gone;
* the output steps are the service notes' numbers: −8 and −20 dB;
* the tone stack is a wire through when centred, rides the highs and the
  lows where the knobs say, and centred-plus-flat is bit-identical passthrough;
* the transport wobbles a little and no more — the wow and flutter sit
  inside their A-5 depths widened for the wear wander (A-11) and never wider;
* one minutes-long wander moves the whole transport: each head sees the
  whole cycle from its own phase, the peaks land decades apart, no step
  shudders, and the hiss floor breathes with the wow (A-9);
* the same noise through the record path comes back duller when pushed —
  the A-12 HF loss, measured as a treble-to-bass ratio at two levels;
* turning Repeat Rate smears the delay on the way instead of jumping, and
  the saturation is odd, bounded, and never lets the loop out of full scale;
* the box is mono: one tape, one spring, one input and one output — there
  is no second lane to disagree with, and width is the host's work.

What none of that tests is the twelve named assumptions — the spacing, the
speeds, the wiring of eleven mode positions, the transport's depths, the
tank's topology, the corners, the hiss floor and its breath, the crossover,
the wear cycle and its spans, the driven record corner. No test can
check an assumption against a document that does not state it; those
belong to `TODO.md`, and they are what an afternoon with a tape machine and
a bench would retire.

The editor/window bridge is shared in [nice-plugin](../nice-plugin/README.md).
Plugin-specific view construction lives in `src/editor.rs`; standalone
activation follows the shared activate/reset sequence.

The displayed product name is **Nice Echo**. The `nice-echo` package, plugin
IDs, settings filename and legacy `Nice Echo` bundle filename remain stable
so existing projects and rack paths still resolve.

## Inspiration and non-affiliation

These are independent frost projects, not products sponsored, approved or
endorsed by the manufacturers or authors of referenced equipment. Third-party
names identify sources and inspiration only; trademarks belong to their
respective owners. An "inspired by" description does not claim an exact circuit,
measured sonic match, or trademark clearance. See the shared
[inspiration and reference notes](../docs/plugin-inspiration.md).

Undo grouping, queued shortcuts, drag cancellation and save-error behavior follow
the [shared history policy](../nice-common/README.md#undo-and-redo). Separate drags
remain separate steps; wheel runs expire after 350 ms without another notch.
