# Nice Dist

Independent overdrive/distortion approximations with a Frost editor, CLAP/VST3
exports and a standalone application. Models are **BS808**, **BS9**, **OH-1**,
**SH-1**, **CAT**, **Clone**, **Small Bluff**, **Shit Face** and **Fizz Tune**.
They are inspired by the TS808, TS9, OD-1, SD-1, RAT, Klon Centaur, the classic
American silicon fuzz, the classic two-germanium fuzz and the first fuzz ever
sold, a three-germanium 1.5 V box, respectively; no manufacturer
affiliation or endorsement is claimed. The
OS selector controls oversampling, and the INPUT selector dims the jack on
every box: the two boxes built for a bare pickup switch a declared physical
pad in front of their input capacitor (≈−30 dB into Shit Face's low input,
about a ninth into Fizz Tune's megohm) beside its clean cuts, while the
buffered seven take the selector's clean shares alone — a resistor has
nothing to load at a 1 MΩ input — so their dropdown reads `0 dB`, `−19 dB`,
`−23 dB`: unity, and the transient peaks a modern humbucker and a single
coil actually deliver. The TRANSISTOR selector is shown only on Shit
Face, which is documented in two transistor tables — the first-release
germanium teardown and the published silicon reprint of the same netlist —
and picks which one the box wears; the silicon reprint carries the output-
capacitor mod the TONE knob stands for on germanium as its stock part, so
that dial is not drawn there either. Dials a model's circuit does not wire - the
OD-1 revision's tone and the Fuzz Tune's tone — are not drawn at all, and
every dial and every selector field the panel shows carries a per-model
tooltip saying what that control does in that circuit.
See [inspiration, references and limits](../docs/plugin-inspiration.md).

Model indices, parameter IDs and numeric saved settings are unchanged, with
the two exceptions the selector fields themselves are: the host IDs `pad` and
`build` and the standalone settings fields of the same names came in with
them, and a state or file that predates one reads it as its first position —
guitar input, germanium build. Historical
names below identify reference hardware or earlier benchmark rows. Old host-text
labels remain accepted on input; current output labels use the names above.

8x is the default. Model/quality changes fade down over 64 host samples before
reinitializing the circuit and resampler, then fade up over 64 samples. Controls
are smoothed over approximately 10 ms, with network coefficients updated every
16 host samples. These paths and reset neither allocate nor free heap storage.
The box is mono — one signal through one circuit — and so is this model: a
single mono input enters the circuit and a single mono output leaves; folding
a stereo signal down, or widening the answer back out, is the host's work,
not the pedal's. One circuit runs at the selected oversampling rate, and
there is no second lane with state of its own.
The saved model indices remain unchanged; SH-1 retains index 2 (standalone number 3).

The host receives a constant 32-sample latency in every mode (0.667 ms at 48 kHz).
Off adds an explicit 32-sample delay; the linear-phase up/down FIRs contribute
that delay at 2x/4x/8x. This keeps parallel rack branches aligned when quality
changes without requiring host latency renegotiation. The FIR implementation is
provided by `nice-common::oversample`; Clone retains its own
existing latency/switching policy.

Ctrl-Z takes the last thing you did back, Ctrl-Shift-Z puts it again; on macOS
the Command key answers for Control. The two arrows beside the settings cog do the
same two things for a pointer, and an arrow is dim when there is nothing that way
to take. One act is one step: a drag across a knob, however far it went, and a run
of wheel notches on one knob, are each a single step back to where the knob was
before you touched it, while every click on the model pill, the OS pill, the
INPUT pill and the TRANSISTOR pill is a step of its own. What the record holds
is these three knobs and
those four pills and nothing else — not the window's size, not which device the app is
listening to — and it is kept in memory only, so a new window starts with nothing
to undo.

## Models and references

The TS808/TS9 nominal signal path follows the buffered [Pedal Parts TS808/TS9 schematic](https://pedalparts.co.uk/docs/ToobScreamer.pdf):

- 22 nF input coupling and 510 kohm bias load, then the input follower and
  1 uF/10 kohm coupling into the noninverting clipper.
- 4.7 kohm/47 nF grounding branch, 51 kohm plus 500 kohm Drive feedback,
  a symmetric silicon-diode pair and 51 pF feedback capacitance. The feedback
  voltage is solved with a bounded Newton/bisection method, retaining the
  capacitor histories; this is not a waveshaper after a fixed linear gain.
- The connected active Tone network, including both 220 nF capacitors,
  20 kohm tone pot and second op-amp feedback. Level loading and its coupling
  capacitors are solved as a network rather than an isolated output multiplier.
- TS808 output: 100 ohm series resistor and 10 kohm shunt. TS9: 470 ohm and
  100 kohm. Both retain the 10 uF output capacitor and assume a 1 Mohm external
  load. [BYOC's build guide](https://byocelectronics.com/808instructions.pdf)
  independently documents the resistor substitutions.

The SD-1 follows the [BOSS March 3, 1981 service schematic](https://www.synfo.nl/servicemanuals/Boss/BOSS_SD-1_SERVICE_NOTES.pdf),
not the Waza Custom mode or the DS-1 distortion pedal:

- 47 nF/10 kohm/470 kohm input coupling, then 18 nF/100 kohm coupling into
  the clipper; 4.7 kohm/47 nF in its grounding branch.
- 33 kohm plus a linear 1 Mohm Drive pot. There is no TS-style 51 pF feedback
  capacitor. Two silicon diodes conduct for positive output-minus-input voltage,
  one for negative voltage. Each branch is solved as a series-diode string.
- 10 kohm into the tone stage, an 18 nF shunt, a 20 kohm tone pot, and a
  27 nF/470 ohm wiper branch. The op-amp feedback is 10 kohm in parallel
  with 10 nF. Capacitor histories are retained while enforcing the ideal
  op-amp voltage constraint separately from output-node KCL.
- 1 uF coupling, 4.7 kohm series, linear 10 kohm Level pot; a 22 kohm series/
  22 kohm shunt before 47 nF coupling into the output buffer's 1 Mohm bias
  load. Output coupling is 1 uF through 1 kohm into 100 kohm, plus the same
  assumed 1 Mohm external load.

Capacitors use trapezoidal companion models. The TS audio pot positions use a
square-law approximation; SD-1 Drive/Level follow the service schematic's linear
pots. Tone uses a linear approximation to the physical W taper for all models.
The input sample convention is one volt per full-scale sample. Buffers are
ideal unity followers with symmetric +/-3 V limiting around the 4.5 V bias;
op-amps use ideal feedback with the same approximate output rails. Finite beta,
transistor loading/output impedance, op-amp bandwidth/slew/saturation recovery,
noise, power-supply dynamics and JFET bypass switching are not modeled. The
silicon diode pair uses a nominal Shockley fit (Is=2.52 nA, nVt=45 mV), not a
measurement of a particular pedal. These approximations make this a nominal
circuit-derived model, not a claim of measured hardware identity.

HWV2 is not implemented. Its documented additional output boost is insufficient
information to reconstruct its complete circuit accurately.

## Build and validation

```sh
cargo run -p nice-dist --release --features standalone
cargo xtask bundle nice-dist --release --features standalone
cargo test -p nice-dist --features standalone
cargo run -p nice-dist --release --example cost
```

Bundles are `target/bundled/Nice Dist.clap` and
`target/bundled/Nice Dist.vst3`. CLAP ID: `com.frost.nice-dist`;
VST3 class ID: `NiceDistPlugin01`. The workspace bundler signs and verifies
completed macOS bundles after installing license resources.

`tests/reference/ac_reference.py` independently solves the linearized circuit
in complex frequency using the bilinear frequency substitution. Its CSV is
checked against settled, low-level time-domain responses at several drive/tone
positions and frequencies for all eight solver models (Clone is instead checked
against the project-owned Clone DSP). Additional tests cover nonlinear
Kirchhoff residuals, distortion, level attenuation, folded-harmonic suppression,
reset equivalence, invalid inputs, rate/quality switching,
allocation-free processing/reset and the actual plugin block adapter. The alias
test is a targeted 9 kHz/21 kHz probe, not a full-band alias-free guarantee.
The 9 kHz probe measured 22.9 dB less normalized folded 21 kHz energy at 8x
than Off on the current build. On this aarch64 macOS host, stable-control stereo
processing at 48 kHz measured about 1.4% of a core Off, 3.5% at 2x, 6.8% at 4x
and 14.4% at 8x. These are host-specific measurements, not scheduling guarantees.
They were taken against the two-lane stereo model that preceded the mono one;
the box now runs one circuit per block instead of one per lane, so the figures
stand here as history rather than current cost.
A later run with the SD-1 model added measured about 11.1% of one core at
8x for SD-1, versus 13.6-13.8% for the TS models on this host. The cost example
now reports all nine models.
The benchmark prints best-of-three mono DSP costs with stable controls; it
does not measure the GUI, device transport or worst-case scheduling.

## 64-frame stereo compute-time comparison

Run `cargo run -p nice-dist --release --example block_cost` to reproduce.
Raw results are in [`measurements/block_cost_64_8x.csv`](measurements/block_cost_64_8x.csv).
Measured on the current aarch64 macOS desktop on 2026-11-19: 48 kHz, 8x,
64 stereo frames per block, all controls at 0.5, a 750 Hz sine of peak 0.3
with opposite-polarity channels. These runs predate the box's move to mono and
describe the two-lane stereo model they measured. After 512 warm-up blocks, 8,192 blocks per model
were individually timed with a monotonic clock. The deadline is 1,333.33 us.

| Model | Minimum | Median | 95th percentile | 99th percentile | Maximum | Median / budget |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| TS808 | 178.208 us | 207.459 us | 317.125 us | 583.750 us | 4,874.209 us | 15.559% |
| TS9 | 178.000 us | 207.416 us | 241.083 us | 447.958 us | 3,951.750 us | 15.556% |
| SD-1 | 146.167 us | 168.333 us | 354.375 us | 515.917 us | 4,832.959 us | 12.625% |

This includes the DSP control update once per block and output stores. It excludes
plugin metering, device transport and GUI work. Controls remain stable, so it does
not measure coefficient retuning or model/quality transitions. Wall-clock timing
also includes any interruptions to the benchmark thread; the outlier causes were
not profiled. The measured maxima exceed the deadline, so these figures are not
a claim of guaranteed real-time operation. Model order, desktop load and CPU
frequency can affect comparisons, especially the upper percentiles.

## Folded-energy comparison

Measured with `cargo run -p nice-dist --release --example folded_energy`
on 2026-11-19; the RAT rows joined on 2027-01-02 against the current model,
the same run reconfirming the older rows to printed precision (it now spells
their labels BS808/BS9, where the log keeps the names they were written
under). Raw amplitudes and powers are recorded in
[`measurements/folded_energy.csv`](measurements/folded_energy.csv).

The stimulus is a coherent 9 kHz sine, peak 0.7 (the model convention is volts),
at 48 kHz; Drive and Tone are 1.0 and Level is 0.8. After 32,768 settling samples,
32,768 output samples are measured with coherent single-bin DFTs. Combined
folded power is `(A3k^2 + A15k^2 + A21k^2) / 2`, in output sample-units squared.
The dBc column is `10 log10(folded_power / fundamental_power)`; more negative
means less folded energy relative to the 9 kHz fundamental.

| Model | Oversampling | Folded power | Folded energy (dBc) | Reduction versus Off |
| --- | --- | ---: | ---: | ---: |
| TS808 | Off | 1.927010e-03 | -13.472 | 0.000 dB |
| TS808 | 2x | 1.146706e-04 | -26.479 | 13.007 dB |
| TS808 | 4x | 5.078794e-05 | -30.181 | 16.709 dB |
| TS808 | 8x | 2.497681e-06 | -43.313 | 29.841 dB |
| TS9 | Off | 1.945959e-03 | -13.472 | 0.000 dB |
| TS9 | 2x | 1.157982e-04 | -26.479 | 13.007 dB |
| TS9 | 4x | 5.128740e-05 | -30.181 | 16.709 dB |
| TS9 | 8x | 2.522240e-06 | -43.313 | 29.841 dB |
| CAT | Off | 1.635986e-04 | -2.112 | 0.000 dB |
| CAT | 2x | 3.769493e-05 | -8.917 | 6.806 dB |
| CAT | 4x | 2.411564e-06 | -21.298 | 19.187 dB |
| CAT | 8x | 7.684919e-07 | -26.329 | 24.217 dB |

These are the summed visible folded odd-harmonic bins for this particular
symmetric circuit/stimulus. Harmonics folding onto the fundamental cannot be
separated and are excluded, as are even-harmonic bins, DC and noise. This is not
an integrated broadband measurement or a physical-pedal comparison. SD-1 is
excluded from this TS-only probe because its asymmetric clipper adds even
harmonics that require a different measurement interpretation. The almost
identical normalized figures are expected here: only the linear output network
differs between models, and its frequency response is nearly flat at these bins.

The RAT reads worst on the dBc scale and that needs the whole table read, not
the column: its tiny 9 kHz fundamental (0.023 V, where the TS808 answers 0.33)
is the harshest possible denominator, and in absolute folded power the RAT at
8x is actually a third of the TS808's at 8x. What the rows do say is that the
full square wave is where oversampling earns its keep: with the rate off, the
RAT's folded bins sit near its own fundamental — that is the fizz a player
hears as noise — and 8x takes them down 24 dB from there. Of the nine models
this is the one whose digital sound depends most on the Oversampling row;
4x and 8x are the listening settings, which is why 8x is the default.

The earlier 22.9 dB result measured only the folded 21 kHz bin; this combined-bin
metric is different. Individual bins need not improve monotonically: the CSV
records about -45.9 dBc at 2x and -43.5 dBc at 4x for 21 kHz, while combined
folded energy improves at every step. Aliased harmonics can add or cancel in a
particular bin, so neither one tone nor one bin establishes full-band behavior.

Host parameters are saved by the host. Standalone preferences, audio settings
and window geometry use `nice-dist-settings.ron` and nice-common's shared
audio panel, transport and atomic persistence. Audio device configuration belongs
to the host in hosted instances.

The application denies unsafe code. Native calls stay in the existing thin
project-owned wrappers; optional Windows placement uses the `unsafe` feature.
No third-party dependency sources or versions were changed.

### OD-1 revision

OD-1 follows the [December 26, 1980 BOSS service schematic](https://www.synfo.nl/servicemanuals/Boss/BOSS_OD-1_SERVICE_NOTES.pdf)
(dual-op-amp revision), not the earlier quad-op-amp version. It shares the
asymmetric clipping stage with SD-1, but uses a 1k input resistor, 4.7nF
clipping-stage coupling capacitor, and an inverting 10k/10k, 18nF fixed
low-pass stage. Its level wiper feeds the 47nF/1M buffer coupling without
the SD-1's 22k/22k divider. Tone has no effect in OD-1 mode.
Existing host model indices and saved settings numbers remain unchanged;
OD-1 is appended as host index 3 / standalone number 4. The selector displays
TS808, TS9, OD-1, SD-1, RAT. The same ideal-buffer and nominal-diode limitations apply.
Historical benchmark tables above predate OD-1; no OD-1 performance result is claimed.

### Classic silicon RAT

RAT uses a separate circuit path based on the stock settings of the
[Aion Helios RAT2 reconstruction](https://aionfx.com/app/files/docs/helios_legacy_documentation.pdf):
22nF input coupling, 1M bias, 1k/1nF RF filter; 100k Distortion with
100pF feedback and 47 ohm/2.2uF plus 560 ohm/4.7uF grounding branches;
4.7uF output coupling and 1k into symmetric silicon diodes to ground;
100k Filter plus 1.5k and 3.3nF, then 22nF into a 1M buffer input;
ideal unity JFET buffer, 1uF coupling and 100k Volume into a 1M external load.
Optional Sweep, alternate clipping and Softness modifications are not included.

The LM308 is approximated by a dominant pole (nominal 100k DC gain,
1MHz gain-bandwidth), 0.3V/us slew limit and +/-3V output swing around
mid-supply. The bandwidth and slew figures are listed in
[TI's LM110 comparison table](https://www.ti.com/jp/lit/pdf/snoa684).
These are modelling assumptions, not measurements of an LM308 at 9V.
The pole uses backward Euler for stability; passive capacitors use trapezoidal
companions. When the amplifier limits, feedback capacitor states are updated
from the constrained output. Diode clipping includes the downstream RC loading
through a scalar Thevenin reduction, rather than a fixed voltage clamp.
No detailed input protection, output impedance, saturation recovery, JFET
nonlinearity, noise or supply dynamics are modelled. This is not a calibrated
hardware or manufacturer SPICE emulation.

The GUI labels become Distortion / Filter / Volume in RAT mode. Filter turns
clockwise to remove treble. Host parameter IDs remain drive/tone/level, preserving
existing automation and saved states. RAT is host index 4 / settings number 5.
All previous model numbers remain unchanged. The 32-sample latency is unchanged;
the audio layout is now mono in, mono out, as stated above.
Processing and switching remain allocation-free and safe Rust.
Independent complex-response fixtures include the finite amplifier pole and
loaded clipping/filter network; tests also check slew/rails, recovery, filter
orientation, mute, reset and saved selections. Physical listening/measurement
and a dedicated RAT alias-energy comparison remain outstanding.

A subsequent release run of `block_cost` with all six models (same 64-frame,
48kHz, stereo, 8x configuration and stable mid-position controls) measured:

| Model | Median block | p95 block | Median share of block deadline |
|---|---:|---:|---:|
| TS808 | 178.209 us | 198.459 us | 13.366% |
| TS9 | 178.250 us | 201.375 us | 13.369% |
| OD-1 | 140.417 us | 158.584 us | 10.531% |
| SD-1 | 148.584 us | 166.958 us | 11.144% |
| RAT | 167.333 us | 188.667 us | 12.550% |

Raw data: `measurements/block_cost_64_8x_five_models.csv`. These are local
wall-clock measurements, not worst-case realtime guarantees. Compare models
within this run; scheduling and machine conditions differ from earlier tables.

### Clone family model

Nice Dist replaces the provisional Lube Screecher package and plugin identity.
Run `cargo run -p nice-dist --release --features standalone`.
Its bundles are Nice Dist.clap / Nice Dist.vst3; settings are now
`nice-dist-settings.ron`. Provisional Lube Screecher host states and settings files
are not automatically migrated to this renamed plugin.

The Clone model uses the project-owned Centaur circuit in `nice-common::clone_drive`. There is one circuit
implementation, not a copied model or a nested plugin. Its Gain / Treble / Output
controls map to the existing drive / tone / level parameter IDs. Existing Nice Dist
model numbers remain unchanged; Clone is host index 5 / settings number 6.
The family engine provides smoothing, switching and oversampling once. Nice Dist
retains fixed 32-sample latency, including an explicit delay with oversampling Off;
the original standalone Clone had zero latency in Off mode. A regression
checks identical fixed-control samples against the existing Clone DSP after that
latency alignment. See [Clone's circuit documentation](docs/clone-circuit.md)
for component values, reference measurements and modelling limitations.
The separate Nice Clone package is retired; Clone remains model 5 in Nice Dist.
Historical timing tables above predate this sixth model.

### Small Bluff fuzz model

Small Bluff is inspired by the classic American silicon four-transistor fuzz;
the name, like the others, identifies our model and no manufacturer's product,
and no affiliation or endorsement is claimed. It is host index 7 / settings
number 8; its knobs are captioned SUSTAIN / TONE / VOLUME over the same
drive / tone / level parameter IDs, so existing automation and saved states of
the other models are untouched. Like every other model here it runs at the
selected oversampling rate — its clipping stages are solved at the
oversampling rate's own clock, not with a fixed-angle shaper — and switching
to or from it fades and reinitializes exactly like the others.

It models the published circuit: four inverting stages with the published
gains (9.6, 26, 30, 4.5), two of them clipping through a 1 µF series capacitor
with an antiparallel diode pair across 470 k, so conduction level sets a hard
collector limit near ±0.6 V and gain beyond it becomes output current —
sustain without rail-limited dynamics. The tone control is the published
stack: one linear pot panning between a 4 n/22 k low-pass leg and a 10 n/39 k
bass leg, solved as a loaded network behind the clipping stage's real
collector resistance; its two published corners leave the mid scoop the
circuit is known for, which the knob pans between but cannot dial flat. The
junctions are solved as sub-threshold diodes (zero-bias branch conductance
2·I_S/nV_T), which is what lets the small-signal gains stay exactly published.
Circuit values, modelling choices and limitations, including what the
published sources disagree on, are laid out in
[fuzz-faces.md](docs/fuzz-faces.md). The independent Python fixture covers its
linear response; witnesses cover the scoop, the clamp, sustain-into-squares,
mute, reset and allocation-free running. The two circuits that complete this
family — Shit Face and Fizz Tune — follow below.

### Shit Face fuzz model

Shit Face is inspired by the classic two-germanium-transistor fuzz; the name,
like the others, identifies our model and no manufacturer's product, and no
affiliation or endorsement is claimed. It is host index 6 / settings number 7;
its knobs are captioned FUZZ / TONE / VOLUME over the same drive / tone / level
parameter IDs, and like every other model it runs at the selected oversampling
rate — its four-node transistor system is solved at the oversampling rate's own
clock — and switching to or from it fades and reinitializes exactly like the
others.

Unlike Small Bluff, nothing about its working point is stamped: two published
germanium devices and eleven passive parts are solved as one simultaneous
system every sub-sample, and the published rest voltages — first collector a
little over half a volt, second near half the nine-volt rail — fall out of the
solve as its first witness. The reverse beta of the published device tables is
what turns clipping into junction behavior with a soft edge; the FUZZ pot is
modeled as the frequency-splitting emitter degeneration it physically is; the
volume knob is an ordinary pot whose bias-independence is witnessed, with the
box's famously low input impedance emerging from the equations; and the TONE
knob carries the modding literature's one agreed axis — the output capacitor,
ten to a hundred nanofarads, witnessed lifting bass while the midband stands
still. The published silicon-build table is compiled in beside the germanium
one and held to the same witnesses, and the panel's TRANSISTOR field picks
which table the box wears; a witness holds every other model bit-for-bit
indifferent to the pick, and another sees that the silicon table ships the
celebrated capacitor as stock — there the knob's mod is already in the box,
so the panel leaves the dial off. Sources, the declared
readings and the limits are laid out in
[fuzz-faces.md](docs/fuzz-faces.md); the independent Python fixture covers its
linear response, and it is allocation-free and within the audio-rate solve
budget like its siblings.

Because this is the one model here that solves rather than evaluates, it also
says what the solving costs: two hidden, non-automatable parameters, `Solver
load` (Newton steps per tick, smoothed over about half a second) and `Solver
peak` (the worst tick, held two seconds after it was paid), both normalized
against the solver's own 32-step cap. They are telemetry, not controls — no
lane, no panel control, and re-stated by the next audio block — and they
travel the way a nested rack's published widths do, so a host that knows the
names can read them with an ordinary parameter query. Nice Rack does exactly
that, and wears the answer on its header load line; every other model here
answers zero, which is that line's cue to keep quiet.

### Fizz Tune fuzz model

Fizz Tune is inspired by the first fuzz ever sold, a three-germanium 1.5 V
box; the name, like the others, identifies our model and no manufacturer's
product, and no affiliation or endorsement is claimed. It is host index 8 /
settings number 9; its knobs are captioned FUZZ / TONE / VOLUME over the same
drive / tone / level parameter IDs, and like every other model it runs at the
selected oversampling rate — its six-node leakage-set system is solved at the
oversampling rate's own clock — and switching to or from it fades and
reinitializes exactly like the others.

It models the inventors' patent circuit wearing the later model's published
part deltas: three germanium stages on one cell, none of them biased by a
network in the ordinary sense. The collector leakage of each stage is its
bias — the repair literature's "absolutely requires very leaky transistors"
is the circuit description, not a fault — so the working point is not a
stamped voltage but a solved fixed point, the cell's own rest droop included.
The famous gate, quiet notes staying small and hard notes exploding, is then
not an algorithm: it is three stages being walked across their own
exponential curves by the note itself. FUZZ is the attack pot bridging a leg
of the second stage's base chain, witnessed walking the bias monotonically;
TONE is wired to nothing, because the box had no tone control, and a witness
holds the knob bit-for-bit inert for exactly that reason; the bass starves at
the two 10 n capacitors and the declared 1 nF built-in cable the tiny output
capacitor was designed to pair with; and the declared cell sags under hard
strums and recovers at rest, its clipped plateau never breaching the sagged
rail. Sources, the declared readings and the device table — the model's most
fitted part, and stated as such — are laid out in
[fuzz-faces.md](docs/fuzz-faces.md); the independent Python fixture covers its
linear response including the live rail cell by cell, and it is
allocation-free and within the audio-rate solve budget like its siblings.

The INPUT pill is a declared anachronism in the same open spirit as the
readings above: an 8.2k series, 1k shunt pad in front of the input
capacitor, like the sensitivity switch the modern reissues of these fuzzes
carry. Neither original box had such a part. In both it sits behind C1's DC
block, so the transistors' rest point is the same bits either way. Into the
two-germanium box's published few-hundred-ohm input the pad is the ≈−30 dB
dimming the panel states, with its bass hole partly filled by the pad's own
impedance; into the follower-box's published megohm the divider is nearly
whole, about a ninth, and its witness measures exactly that. The witnesses
prove both levels, and hold every box — these two included — to the
arithmetic its own input owes the selector.

## The INPUT selector as an attenuator

A sample of 1.0 is one volt at the jack, and a track recorded hot arrives at
a volt-scale the pickup never delivers: hardest attacks ride at 0.05–0.2 V
against the model's full scale. The INPUT selector closes that gap on every
box, and it says which of two different things it is doing. On the two
germanium boxes the dropdown reads `0 dB · −19 dB · −29 dB · PAD`: the bare
jack, the pad's own two numbers delivered behind no resistance at all, and
the physical L-pad with its 891 Ω of output impedance and its bass corner —
the last position is a circuit fact, witnessed at each box's published
input, not a trim. On the buffered seven — the screamers, the OD-1, the
RAT, the Clone, the Small Bluff — the dropdown reads `0 dB · −19 dB · −23 dB`:
unity and two clean shares, a ninth and a fourteen, delivered at zero ohms.
There is no PAD position there because a buffered jack gives an L-pad
nothing to load; a resistor in front of a 1 MΩ input is theater, and this
panel does not build theater.

The two cuts are the transient classes a full-scale track stands in for:
`−19 dB` lands a modern humbucker's hardest attack (0.11 V), and `−23 dB` a
single coil's (0.07 V). A saved choice is a number, not a row: a PAD
crosswalked from a fuzz to a buffered box runs as the bare ninth the fuzz
tooltips already promise, a `−29 dB` met by a buffered box as its `−23 dB`,
and a `−23 dB` met by a fuzz as its `−19 dB`. The witnesses: each clean cut
must answer a hot track with exactly what the un-cut box answers a track
scaled by the same share — every sample, every frequency, bit for bit —
which is the one claim a stateless scale makes, and it is witnessed alone,
with the fuzzes' pad levels held by their own arithmetic witnesses as ever.

One consequence is worth knowing before it sounds like a fault. The selector
dims the jack, not the loudness, and a box pinned at its clipper ceiling
barely notices. The RAT's clipper sits behind so much inverting gain that
anything above a few millivolts at the jack is already full square wave:
measured at noon knobs, its output holds 0.120 V RMS from 30 mV at the jack
up to a full volt, and the `−19 dB` position moves it by a tenth of a dB
while dimming the TS808 by six to eight. So cutting a hot track can make the
RAT the loudest box on the panel — the cut did not raise it, it lowered
everyone whose output still tracks the picking hand. A real RAT behaves the
same way, which is why its players balance with the volume knob, not the
guitar; the plateau, its indifference to the cuts, and that reversal are all
held by a witness. The germanium boxes answer a cut with their own physics
rather than a clean scale: a hot raw track sags the Face's declared cell and
gates it, so at noon knobs a measured `−19 dB` came back *louder* still
(+2 dB) — the documented gate at work, not the selector failing. Fizz Tune
answers the same cut from the other side of its own gate: the cut lands a
typical hot track near 40 mV on its megohm input, on the ramp where its
declared rule is that quiet notes stay small, so it sits about 5 dB under the
pinned Face and Muff until the FUZZ knob — witnessed to walk the bias — and
the picking hand walk it up. That is the gate the patent printed doing in the
plugin what made the real Fuzz-Tone the one of the three that demands to be
played hard. Across boxes, then, the selector evens the drive sensation at
each jack, and panel loudness remains the Level and volume knobs' work, as it
always was.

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
