# Nice Phase

A phase shifter in the shape of the pedal that named the effect: first-order
allpass sections chained, a modulator walking their corner
frequency up and down an octave-and-a-half of rail — the wave's shape and the
rail's law both selectable, a sine on a logarithmic travel by default — and the
shifted copy rejoined with the dry at the summer's equal split — the place
where a chain at −360° per section cancels holes into the mids and sails
everything else through untouched. The selector chooses how many sections the
output is summed after — 2, 4, 6 or 10, labelled 45°, 90°, 135° and 225°, four
sections by default — and
a switch decides whether the block era's feedback resistor closes the loop.
The notches are not fitted curves;
their arithmetic is exact, and the test suite measures them to it.

The plugin and the standalone application are one codebase: the same
`Plugin::process` and the same editor run in both, as in nice-wah,
nice-nam and nice-tuner. Only the answer to "who owns the audio and the
numbers" changes.

## Build

At the workspace root:

```sh
cargo xtask bundle nice-phase --release
```

Bundles land in `target/bundled/` as `Nice Phase.clap` and `Nice Phase.vst3`.
Loading it in nice-rack is a separate question: the rack's saved graph stores
**absolute** bundle paths, so a rebuild only reaches the rack if it writes the
tree that graph names. `docs/rack-baseview-migration.md` records that this
branch builds with `CARGO_TARGET_DIR` set to `target/agent-build` for exactly
that reason, so a plain `cargo xtask bundle` into `target/bundled/` leaves the
rack showing whatever it loaded before:

```sh
CARGO_TARGET_DIR=target/agent-build cargo xtask bundle -p nice-phase --release
```
No `RUSTFLAGS` are needed: like nice-wah, nothing in this crate's graph
refuses rustc's default x86-64 baseline. On Windows, the workspace
`.cargo/config.toml` adds `+crt-static` to the MSVC target — a plugin loaded
into someone's host generally should not carry its own C runtime, so build a
distributable there with `$env:RUSTFLAGS = ""` first, and load it in a host
before trusting it.

Rust 1.99+ (edition 2024).

## Standalone

```sh
cargo run -p nice-phase --features standalone
cargo run -p nice-phase --features standalone -- --list-devices
```

The binary is an app-owned host: nice-plug's own standalone wrapper is
neither built nor patched. The device transport is `nice_common::audio_io`
— ASIO on Windows, cpal's hosts and JACK elsewhere, the same opener the rack
runs — and the audio settings page behind the corner cog is the same panel
nice-nam, nice-tuner, nice-wah and the rack show, so device names, rates and
buffer choices mean one thing across the workspace. `--list-devices` prints what the current
backend sees and exits, without a window and without opening anything.

Settings are `nice-phase-settings.ron` in the working directory: the audio
choices, the window geometry, and every knob the player last left the
filter on. A refused device change rolls the app back to the last pair of
streams that opened and says so in the view; the `DROPS` counter under the
cog counts capture-side overruns.

Without a host the editor owns the parameters: nice-plug's `FloatParam` has
no public setter outside a host's `GuiContext`, so in standalone the shared
cells the audio thread reads *are* the truth, written straight from drags,
wheel notches, the four stage plates and the three switches. In a host the same
writes ride
`ParamSetter`, and a mirror keeps the cells a frame behind the parameters,
so automation stays the authority and the filter still reads one place.

## The controls

| Parameter | Range | What it is |
| --- | --- | --- |
| SPEED | 0.05–20 Hz | The modulator's rate. At 0 — its bottom — the sweep freezes wherever it stood. |
| MODE | 4 positions | How many allpass sections the output is summed after: 2, 4, 6, 10 — labelled 45°, 90°, 135°, 225°. |
| FEEDBACK | OFF / ON | Whether the summer's wire back into the phase network is closed, and with it the resonant whoosh. |
| LFO | SINE / TRI | What walks the rail: a sine's tangent, or the constant slew of a charge-and-discharge oscillator. |
| SWEEP | LOG / LINEAR | How a position maps onto the rail: equal *ratios* of hertz, or equal *steps* of them. |
| DEPTH | 0–100% | How far the summer leans toward the chain. At 0 the dry passes bit for bit. |
| MIX | 0–100% | The blend after the phaser. At 0 the output is flat and unity. |
| OUT | ±12 dB | Output trim, after everything. |

Every one is a plain parameter: automation, modulation and the editor all
read and write the same numbers, and the view is redrawn from the
parameters every frame, so host automation visibly moves the knobs. The
MODE knob snaps to whole positions under the drag and the wheel, and a host
that rides it between them morphs the tap instead; the rail
between the meters shows where the sweep is, where its cancellation
holes actually sit right now (the green ticks, as many as the position has),
and the rail's ends.

LFO and SWEEP are the two axes this box refuses to guess a hardware answer
for. The owner's read of the circuit is that its oscillator charges and
discharges a capacitor — a ramp, not the sine this plugin shipped with — and a
JFET's own frequency equation points at a rail of equal *hertz* rather than
equal *ratios*; neither claim has been checked against a schematic or a capture
by anyone here, and nobody has printed the sweep's mapping either. So both
questions get a switch instead of an opinion, and the defaults are the two
positions this plugin has always run: `DECISIONS.md` §10. Each axis slews like
everything else, so a flip walks from one curve to the other rather than
clicking.

Ctrl-Z takes the last thing you did back, Ctrl-Shift-Z puts it again; on macOS
the Command key answers for Control. The two arrows at the panel's bottom-right
corner — in the app they stand just left of the cog — do the same two things for
a pointer, and an arrow is dim when there is nothing that way to take. One act
is one step: a drag over a knob, however far it went, and a run of wheel notches
on one knob, are each a single step back to where that knob stood before you
touched it, while every click on a stage plate or a switch plate is a step of
its own — a click has positions and no travel. A turn of the MODE knob folds as
a drag does,
because a turn crosses the names under the hand. A knob wound out of its own
value and back leaves no step at all, and the record holds the eight parameters
and nothing else — not the window's size, not which device the app is listening
to — kept in memory only, so a new window starts with nothing to undo.

## The positions

All four share one sweep — 100 Hz to 1.6 kHz of stage frequency. No
setting plate of the machine this models ever printed a different range;
the published analyses agree, and a table that disagreed would be inventing
hardware. The switch is the same story on the other axis: it is a switch, not
a fifth name.

| Selector | Labelled | Notches | What it chases |
| --- | --- | --- | --- |
| 2 sections | 45° | 1 | Half the chain: one wide hole, sailing the mids. |
| 4 sections | 90° | 2 | The mellow original: two open notches, all headroom. |
| 6 sections | 135° | 3 | The same arithmetic one step past the hardware. |
| 10 sections | 225° | 5 | The whole chain doubled: five holes, the tightest sweep on offer. |

With FEEDBACK ON, each of those holes is partly filled and the band around it
blooms — the "whoosh" a later-era board is known for. The two numbers together
are what the old five named settings differed by, which is why they are
parameters now: a model of a SCRIPT, BLOCK or EVH machine is a preset that
says "four sections, wire open" or "four sections, wire closed", and a host
can automate either half. No manufacturer makes, sponsors or endorses these
plugins, and no legal clearance is implied by any of our labels.

The label is this family's *naming* arithmetic, not a reading: it is 45° per
notch, extrapolated from the two names the pedal shipped with ('45 was two
sections, '90 was four). The phase one section actually reaches at its chain's
first cancellation is 180°/`n` — 90°, 45°, 30°, 18° — and it *falls* as
sections are added. `angle_deg` is the label, and
`the_labelled_angle_is_not_the_physical_one` keeps the two from being confused.
The 6- and 10-section taps are the model reaching past the four-section
hardware, which the header says out loud; the tests hold all five of the
ten-section chain's cancellations to the same exact arithmetic as the rest.

Every number that *could* be measured from published circuit
analyses is: the notches-per-sections physics is exact, and the
feedback's effect at the stage frequency has a closed form the tests assert
to the thousandth. The numbers nobody ever published are labelled where
they sit: the 100–1.6 kHz ends are a modelled guess at "the low end of the
travel, the top short of an air band" (a common mid-70s resistor value
places the notches' rest position near 58 Hz and 340 Hz, which the bottom
end of our rail matches), and the feedback ratio 0.25 is taste, not
measurement. `TODO.md` keeps the ledger.

## How it sounds, mechanically

Each section is the analog phase splitter's exact digital twin:
`H = (a + z⁻¹)/(1 + a z⁻¹)`, `a = (t − 1)/(t + 1)`, `t = tan(π fc/fs)` —
a bilinear-warped first-order allpass, constant unity gain at every
frequency, its phase at warped frequency g being −2·atan(g/t). Four of
them sum their phase, and where the chain totals −180° or −540° — at
`fc · tan 22.5°` and `fc · tan 67.5°` in warped frequency — the summer's
two halves meet out of phase and cancel. Two sections cover only −180°
once, at the stage frequency itself. `a` never leaves the unit circle for
any positive fc, so the filter cannot ring without the feedback wire, and
the feedback wire itself closes through a one-sample register, which caps
its loop gain under 1: it cannot run away either.

The mode parameter is continuous underneath its four positions, and a move
crossfades stages *and* feedback on the same 20 ms slew — the widest move the
panel offers blends a four-stage chain's output with a ten-stage chain's, sample
by sample, which is click-free because every tap point is unity-gain at every
frequency. The two curve switches ride that same slew: the modulator's position
is the two shapes' crossfade and the rail's mapping is the two laws', blended in
the logarithm so a flip walks from one curve to the other instead of stepping.
Both blends short-circuit at their ends, so a box settled on either position
computes the plain curve bit for bit and only the walk pays for the choice.
Coefficients are computed per block and blended per sample;
nothing inside the sample loop touches an atomic, and
`tests/no_alloc.rs` proves the allocator never sees a block, an
automation move, or a stage or switch move.

The feedback wire samples the block-era resistor's *function*, not its
literal wiring: the wet chain's output, one sample late, joins the
network's input. Closed inside the wet path, it leaves both invariants
whole — DEPTH 0 is the dry signal bit for bit and MIX 0 is flat whatever
the mode or any of the switches. At the stage frequency a chain arrives back at
−90·n°, so a multiple of 360° (four sections here) means the loop is positive
and blooms to 0.5 + 0.5/(1−fb) ≈ +1.3 dB at
fb = 0.25, while an odd multiple of 180° (two, six and ten sections) means the
stage frequency *is* one of the chain's notches, and the loop is negative and
fills it to exactly 0.5·fb/(1+fb) = 0.1. Both numbers are in the test
suite for every position, and both are the reason a closed switch rings without
whistling.

## Tests

```sh
cargo test -p nice-phase
cargo test -p nice-phase --features standalone
```

The filter tests ask acoustics: a Goertzel bin answers "how loud does a
pure tone come out" exactly, and the assertions are the circuit's identity
— every position's notches at their tan-ratios (one hole for two sections,
five for ten, each one measured silent by a pure tone), the sweep walking a
fixed probe
from open air to null, and each position's gain at its own stage frequency
matching the closed form its tap implies (unity for the open four, 1.167 for
the ringed four, null for the open two, six and ten, 0.1 for their ringed
neighbours). Two more keep the model honest about itself:
`the_labelled_angle_is_not_the_physical_one` holds the panel's 45°/90°/135°/225°
apart from the 90°/45°/30°/18° a section really reaches, and
`every_position_walks_the_same_rail` fails the moment a position is given a
sweep of its own. `tests/no_alloc.rs` is the audio thread's witness; it
deliberately links without nice-plug, whose debug allocator and the
counter's allocator cannot share a binary. The standalone tests need no
hardware: the pump moves ring buffers through a real plugin instance, the
settings file round-trips — including a file written before a switch existed,
which must read as "never stored" rather than as an error — and the dummy
backend resolves to exactly the silence it promises.

The editor/window bridge is shared in [nice-plugin](../nice-plugin/README.md).
Plugin-specific view construction lives in `src/editor.rs`; standalone
activation follows the shared activate/reset sequence.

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
