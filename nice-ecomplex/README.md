# Nice Brain Lag Tube

An original single-head tape-delay approximation with a tube-style front end,
speed-linked modulation, feedback tone filtering and an always-present dry path.
It is not presented as a reproduction of a particular commercial device.

**Current state: the sound is in, the panel is drawn, and the division
between the known and the chosen is in the open.** `dsp.rs` runs the whole
path — the saturating tube-style front end the input enters at unity, the
drum with its speed-coupled wow, the single head, the tone stage in the
feedback loop, and the wet/dry mix — with a test for each claim it makes and
an allocation witness over the block and over a sweep of every control.
Every number that is not a quoted fact about the machine carries a label,
**A-1** through
**A-7**, in the source and in this file, so a reader can tell the known
shape ("slower tape, longer delay, deeper wow") from this model's tape
range (A-1) at a glance. `TODO.md` keeps the list of what a machine on a
bench would settle; until then those labels are the crate's honest debts.
The repository rule is *measure, never speculate*, and where there is
nothing to measure, the next best thing is to write down which numbers were
chosen rather than found.

Like its siblings, plugin and application are one codebase: the same
`Plugin::process` and the same editor run in both. Only the answer to "who
owns the audio and the numbers" changes.

## Design and limits

This implementation has no verified commercial counterpart. The Binson
Echorec is mentioned only as early related work in the reference notes, not as
an implemented model. No external reference is claimed retroactively. The DSP
is unchanged; its A-1 through A-7 assumptions describe our design choices.
See the shared [inspiration and references](../docs/plugin-inspiration.md).

| Label | The assumption | Why it is needed |
|-------|----------------|------------------|
| **A-1** | Delay range 40 ms – 3 s on an exponential taper | The real range came from the installed loop length and the motor's speed range; only a service sheet could say more. |
| **A-2** | Drum reference speed 5 Hz at the fastest setting, wow rate tracking the drum as it slows | The direction (same motor, slower drum, slower wow) is the machine's design; the rate is chosen. |
| **A-3** | Flutter depth 0.8 ms at the fastest setting, growing toward ≈ 3.17 ms at the slowest | A constant physical wobble is a bigger share of a longer delay window as the tape slows; the magnitude is chosen. |
| **A-4** | The loop reaches unity gain at ≈ 0.75 of Recount and the model stops at 1.15×, with a feedback-path soft limiter standing in for the machine's clipping | Self-oscillation at high Recount is common description; the threshold is this model's. |
| **A-5** | The repeat band is one low-pass (300 Hz–12 kHz, exponential, under Timbre) over one fixed 90 Hz high-pass, both in the feedback path | The machine's tone stage is a real circuit; one-pole filters are this model's shorthand for it. |
| **A-6** | The front-end curve `x·(1+g)/(1+g·\|x\|)` with `g = Color² × 6`; the input reaches the stage at unity, with no trim in front of it | The tube stage softening and soft-clipping when driven is the reputation; the curve and its drive span are chosen. |
| **A-7** | The wet taper `Echo Volume² × 1.2` | A perceptually even knob with a little more level at the top. The dry beside it is machine behaviour, not an assumption: it never fades out. |

## Controls

Five parameters — the machine's knobs less its two input trims, which this
model deliberately does not carry, plus one honest addition:

| Parameter | Range | What it does |
|-----------|-------|--------------|
| `color` "Color" | float 0–1 | **Not a panel control.** This model's knob for how hard the tube stage is driven — and since the input itself enters the stage at unity, its only input level control. Zero is clean; more softens the peaks (A-6). |
| `delay_time` "Time" | float 0–1 | Tape speed: slower = longer. The knob is linear; the seconds it means are exponential (A-1), and slowing it deepens and slows the wow (A-2, A-3). |
| `recount` "Recount" | float 0–1 | Repeat count; the loop passes unity near three quarters of the travel (A-4) and past there it runs away, finite, as a real loop does. |
| `timbre` "Timbre" | float 0–1 | The tone of the repeats — the low-pass every pass through the loop goes through (A-5). |
| `echo_volume` "Volume" | float 0–1 | The level of the repeats against the dry, **which is always present**. The machine has no wet/dry crossfade and no dry-kill, and neither has this model (A-7). |

Ctrl-Z takes the last thing you did back, Ctrl-Shift-Z puts it again; on macOS
the Command key answers for Control. The two arrows beside the settings cog do
the same two things for a pointer, and an arrow is dim when there is nothing
that way to take. One act is one step: a drag along a dial, however far it
went, and a run of wheel notches on one dial, are each a single step back to
where the dial was before you touched it. What the record holds is the panel's
five dials and nothing else — not the window's size, not which device the app
is listening to — and it is kept in memory only, so a new window starts with
nothing to undo.

### Where the controls sit on a fresh instance

The input reaches the tube stage at unity — there is no trim in front of it,
so a hot input arrives exactly as hot as the player made it — and Color sits
low at 0.2 for the same reason the trims once sat near their clean edge:
audible warmth, no distortion a player did not ask for. Color is now the
only road to drive, the one knob that decides how hard the tube works (A-6).
Delay
Time 0.5 centres the exponential range at its geometric mean, ≈ 350 ms —
"medium" on a machine whose whole charm is that its delays live where tape
lives. Recount 0.4 sits deliberately under the A-4 crossover: a first
listen should hear repeats *decay*, and the howling quarter of the knob
stays for whoever reaches for it. Timbre 0.5, Echo Volume 0.5. There is no
factory preset for a 1964 tape echo; every number here is this model's
taste, and a test pins them so the plugin and the model can never disagree
about the factory sound.

## Build

At the workspace root:

```sh
cargo xtask bundle nice-ecomplex --release
```

That is the bundling command — `cargo build` does not produce a plugin. It
lands `Nice Ecomplex.clap` and `Nice Ecomplex.vst3` in `target/bundled/`, with the
font licences inside the VST3 and beside the CLAP (a CLAP is deliberately
one file, so its licence text travels next to it). No `RUSTFLAGS` are
needed: nothing in this crate's graph refuses rustc's default x86-64
baseline. On Windows, the workspace `.cargo/config.toml` adds `+crt-static`
to the MSVC target, so build a distributable with `$env:RUSTFLAGS = ""`
first and load it in a host before trusting it either way.

## Standalone

```sh
cargo run -p nice-ecomplex --features standalone
cargo run -p nice-ecomplex --features standalone -- --list-devices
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
nice-nam, nice-tuner, nice-wah, nice-phase, nice-pi-face, nice-echo and the
rack show, so device names, rates and buffer choices mean one thing across the
workspace. `--list-devices` prints what the current backend sees and exits.

Settings are `nice-ecomplex-settings.ron`: the audio choices, the window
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
cargo test -p nice-ecomplex
cargo test -p nice-ecomplex --features standalone
```

The interface is what the scaffold could promise before there was sound,
and it still does: that the host sees exactly the five parameters
promised, that the factory state is the resting place `dsp` itself names,
that publishing leaves the cells saying what the transport runs on, that a
saved move seeds the audio thread and a control never moved keeps the
plugin's own default, that the settings file round-trips, that the meter
counts channels and samples in the right order, that every control has a
caption, a tip and a slot of its own and that the view reaches every
parameter the host sees, that the layout stays inside the window at every
size, that a block and a sweep of every control cost the allocator nothing
(`tests/no_alloc.rs`, which links without nice-plug for that reason and
carries no `cfg`, so it runs on Windows too).

The tape path is asked with rulers rather than tuned by ear and then
described — measured arrivals, measured spectra, measured loop gain —
against arithmetic the model has no standing to dispute:

* the Delay Time knob spans exactly the A-1 range on the exponential
  taper, to the millisecond the assumption names;
* slower tape wobbles deeper *and* more slowly — A-2 and A-3 measured at
  both ends of the knob, one drum under both numbers;
* a burst arrives once, after exactly the selected delay, with nothing in
  front of it;
* **Echo Volume at zero leaves the dry bit-identical** — the dry path is
  always present, and a test says so at the bit level, because "there is
  no dry-kill on this machine" is a fact, not a taste;
* past the A-4 crossover the loop runs away but stays finite — the soft
  limiter stands in for the machine's clipping, and nothing reaches `inf`
  or `NaN` at any knob combination;
* Color softens a hot input and passes small signals clean (A-6), and a
  darker Timbre measurably thins the repeats (A-5 as behaviour);
* the fixed 90 Hz high-pass is a tilt, not a mute — low frequencies come
  back around, they do not vanish;
* the machine is mono end to end: the DSP's only entry is one mono lane,
  the only audio layout the plugin offers is one mono in and one mono out,
  and the standalone host folds the captured stereo frame at its edge and
  duplicates the answer back onto the device — width is the host's work,
  not the tape's.

What none of that tests is the seven named assumptions — the range, the
drum's rate, the flutter's depth, the crossover, the tone stage's
shorthand, the front-end curve and its drive span, the wet taper. No test
can check an assumption against a
document that does not state it; those belong to `TODO.md`, and they are
what an afternoon with the machine and a bench would retire.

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

The displayed product name is **Nice Brain Lag Tube**. The `nice-ecomplex`
package, plugin IDs, settings filename and legacy `Nice Ecomplex` bundle
filename remain stable for existing projects and rack paths.

Undo grouping, queued shortcuts, drag cancellation and save-error behavior follow
the [shared history policy](../nice-common/README.md#undo-and-redo). Separate drags
remain separate steps; wheel runs expire after 350 ms without another notch.
