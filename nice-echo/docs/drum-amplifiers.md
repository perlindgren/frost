# Drum amplifier model and simulations

These are predictions from the code, not measurements of an Echorec. The input
and output models replace the previous generic biased transfer curves. They
use resistor/capacitor values from the supplied circuit references and a
reduced ECC83 current law. The original unit's complete gain staging, valve
variation and parasitic capacitances are not established. Input grid current
is now represented by a published measured fit, rather than omitted.
The record amplifier remains an approximate valve curve; magnetic saturation
and hysteresis are deliberately absent.

## References and limits

- [Binson Echorec manual (PDF, hosted by Effectrode)](https://www.effectrode.com/wp-content/uploads/2018/08/binson_echorec_manual.pdf):
  additional operating/control reference, linked only.

- [Effectrode's circuit discussion](https://www.effectrode.com/knowledge-base/binson-echorec-schematic/):
  reference for circuit topology and component values only.
- [Dempwolf and Zölzer, DAFx-2011](https://www.dafx.de/paper-archive/2011/Papers/76_e.pdf):
  equation 11/table 1, measured grid-current law and RSD-1 sample coefficients.
- [JJ ECC83S manufacturer data](https://www.jj-electronic.com/images/stories/product/preamplifying_tubes/pdf/ecc83s.pdf):
  nominal valve operating point and local derivatives.

No reference-site prose, diagrams, photographs, scans or source code are
redistributed. The implementation, graphs and this explanation are independently
written. The downloaded references in `.worktree` are not release assets.

## DC audit (29 November 2026)

The supply and component connections were retraced in the supplied drawings.
Node 3 is the **160 V DC rail**, not a transformer winding label. The output
plate connects directly to it; the input plate connects through 100 kOhm.
At DC the coupling capacitors are open circuits. The follower grid returns
through 1 MOhm to the junction of the 1.5 kOhm and 47 kOhm cathode resistors.
With negligible grid current, its DC equations are:

```text
Ik = Vk / 48.5k
Vg = Vk * 47 / 48.5
Vgk = -Vk * 1.5 / 48.5
Vpk = 160 - Vk
Ik = Ia(Vpk, Vgk)
```

An [original Binson Echorec drawing hosted by Tyler Grund](https://tylergrund.com/binson/images/Binson_Echorec_T6F-A_Schematic.pdf)
also shows the 160 V rail and the 80 V input-plate / 150 V output-cathode
annotations. Its host labels it T6F-A; it is a cross-check of those particular
connections and annotations, not proof that every component is identical to
T7E. In particular, its follower includes an additional bootstrap capacitor.
No scan or crop is included in this repository or distribution.

**The output annotation is electrically inconsistent with that network and
an ECC83:** Vk = 150 V implies Ik = 3.093 mA, Vgk = -4.639 V and Vpk = 10 V.
The [Philips ECC83 manufacturer data, January 1970, pp. 5–6](https://www.drtube.com/datasheets/ecc83-philips1970.pdf)
shows the valve is effectively cut off at that combination, rather than
conducting 3 mA. Our reduced law also predicts cutoff. This is not a matter of
adjusting the audio-to-volts calibration. The drawing does not establish a
physically consistent 150 V operating point; we cannot establish the intended
correction from these sources and do not silently replace its rail or resistor
values.

**The input now solves grid-leak bias.** We independently implement the
published smooth grid-current law for the RSD-1 measured 12AX7 sample from
Dempwolf/Zölzer. With current directed into the grid:

```text
softplus(x) = max(x,0) + log1p(exp(-abs(x)))
Ig(Vgk) = 0.0006177 * (softplus(9.901*Vgk)/9.901)^1.314 + 8.025e-8 A
DC: Vg / 1M + Ig(Vg) = 0
```

This gives **Vg = -0.359109 V**, Ig = 0.359109 microamp. The existing reduced
plate law then gives **67.791 V** at the plate, rather than the previous
zero-grid assumption's 46.138 V. No coefficient was tuned to the marked 80 V.
Other measured samples in the paper give different grid biases; this is one
representative tube, not a universal ECC83 calibration. The measured grid-law
range covers -5 to +3 V; stronger positive-grid drive is extrapolation. The
paper's small current offset is retained as published, including its
numerical-stability role. This is a hybrid model: the existing JJ-fitted plate
law remains in place, rather than substituting the paper's complete tube model.

With an ideal low-impedance source, the 47 nF input coupling capacitor obeys:

```text
C*d(Vg - Vin)/dt + Vg/R + Ig(Vg) = 0
backward Euler:
Vg[n] + dt/C*(Vg[n]/R + Ig(Vg[n])) = Vg[n-1] + Vin[n] - Vin[n-1]
```

The monotone inverse is prepared as an immutable lookup table for each internal
sample rate at activation. Audio processing only interpolates it and updates
the capacitor state. Oversampling changes select among precomputed tables;
there is no iterative solver, mutex, allocation or deallocation in processing.
Tables are shared through a bounded cache used **only during preparation**.
Reset initializes the capacitor at its quiescent charge, avoiding an artificial
bias-settling transient. Overdrive changes that charge and produces a recovery
transient; the input is no longer a memoryless waveshaper plus a linear filter.

The input source calibration is still 1 V peak per normalized full-scale before
the coupling capacitor. The 47 kOhm jack resistor is a shunt, not a grid-stopper
resistor. Source impedance is not specified by these drawings; an ideal driver
is an explicit assumption. Pickup loading, Miller capacitance and physical
interface calibration therefore remain outside this reduced model.

The reduced current law was cross-checked against a second printed Philips
point (p. 2): 100 V plate, -1 V grid, 0.5 mA. It predicts approximately 0.497 mA;
the original fitted point is 250 V, -2 V, 1.2 mA. The characteristic plots support
the order of magnitude of the calculated zero-grid input and follower bias,
but agreement at those two points is **not** a fit of the entire curve family
or a validation of grid current.

The result is a solved, explicitly approximate grid-leak-biased input and
self-biased follower under the documented rail. Real hardware is not required
to obtain these nominal operating points. The output annotation remains
inconsistent, and the input plate law and grid-current law represent different
reference tubes; this does not establish a faithful T7E reproduction. Supply sag/ripple would additionally
require all stages' currents and the transformer/rectifier characteristics;
the current simulation holds the labelled 160 V rail fixed.

The analysis example writes `operating-point-check.txt` with these calculations
and `operating-points.csv`; the plot script renders `operating-points.pdf/svg`.

## Electrical model

The fitted nominal point is 1.2 mA at plate-to-cathode voltage 250 V and grid-to-
cathode voltage −2 V, with transconductance 1.6 mS and amplification factor 100.
An independently implemented space-charge law uses exponent 1.5. Its effective
voltage offset is fitted to that point and its first derivatives; the low-plate
knee tends to zero current at zero plate voltage. This does not fit the entire
manufacturer characteristic family.

The input stage has a grounded cathode and 100 kOhm plate resistor to 160 V;
a 500 kOhm AC load is an explicit assumption. The numerical load-line solution
provides the asymmetric transfer. Input coupling uses 47 nF and 1 MOhm; plate
coupling uses 47 nF with the assumed 500 kOhm load.

The output stage is a cathode follower. Its DC cathode return is 1.5 kOhm plus
47 kOhm; the 1 MOhm grid return goes to their junction. The DC solution includes
that divider. AC output loading is assumed to be 47 kOhm. Its 10 nF input
coupling uses the bootstrapped small-signal grid-return impedance; output
coupling is 270 nF into 47 kOhm. Reactive loading and the bootstrap are reduced
small-signal equivalents rather than a full transient circuit solution.

| Prediction | Input common-cathode | Output follower |
|---|---:|---:|
| DC plate / cathode | 67.791 V plate | 34.840 V cathode |
| DC grid | -0.359 V | 33.762 V |
| Mid-band small-signal voltage gain | −54.980 | +0.96055 |
| Magnitude gain | +34.804 dB | −0.350 dB |

The follower is intentionally much more linear than the input amplifier. Its
negative swing eventually becomes current-limited by the cathode/output loads;
it is not modelled as a second high-gain common-cathode distortion stage.

Prepared transfer tables are shared immutably between instances. The audio
thread interpolates them; it does not run iterative operating-point solvers.
Tests bound interpolation error against the direct solver.

## Selectable input models

The **Input Tube** selector exposes 0 Simple, 1 Grid-leak (default), and 2 Full.
Simple restores the earlier zero-grid-bias transfer and matched linear 47 nF /
1 MOhm input high-pass. Grid-leak is the hybrid model described above. Full
uses the RSD-1 measured cathode/grid laws from equations 10–12 of the same
paper, independently implemented with its table-1 coefficients:

```text
Ik = 0.002242 * (softplus(3.40*(Vpk/103.2 + Vgk))/3.40)^1.26
Ia = max(Ik - Ig, 0)
```

The input plate current is multiplied by `1-exp(-max(Vpk,0)/5)` to approach
zero at zero plate voltage. That low-voltage boundary extension and clamping
of negative plate current are ours; the paper itself identifies poor accuracy
below 20 V. Full retains the same measured grid current and capacitor equation
as Grid-leak. It removes the mixing of the JJ-fitted plate law with the RSD-1
grid law, but omits parasitic electrode capacitances and source impedance,
and does not reconstruct the remaining Echorec stages. “Full” refers to the
measured static plate/grid characteristic pair, not a full hardware simulation.

| Input model | Grid DC | Plate DC | Plate small-signal gain |
|---|---:|---:|---:|
| Simple | 0 V | 46.138 V | -56.666 V/V |
| Grid-leak | -0.359 V | 67.791 V | -54.980 V/V |
| Full | -0.359 V | 76.809 V | -61.197 V/V |

The 76.8 V result is closer to the drawing's 80 V annotation without using it
as a fitting target. It still represents one measured reference tube, not proof
of the valve installed in the original unit. Output bias remains unchanged.

Prepared plate curves are shared. All three small input paths stay warm;
automation slews their weights with a 2 ms time constant and then snaps tiny
residual weights to zero. This preserves capacitor history and avoids a tail
reset, an abrupt waveshaper switch or denormal crossfade weights. The fixed
extra work is three interpolations/coupling filters; the measured current
laws and root solvers remain outside audio processing. The default Grid-leak
path's steady output remains the same as before adding this selector.

`input-model-operating-points.csv`, `input-model-transfer.csv`, and
`input-model-wave.csv` are produced by the analysis example. The waveform
comparison uses a 1 V peak, 1 kHz sine after steady-state warm-up; outputs have
small-signal gain compensation. The transfer plot shows physical grid excursion
and plate voltage, without claiming the dynamic circuit is memoryless.

## Digital level calibration

The input-stage calibration is **1 V peak at the coupling-capacitor input per digital full-scale**
after Input Control. The input model's physical small-signal gain is compensated
when returning to normalized DSP units; the transfer and distortion plots show
its uncompensated electrical gain. This also maintains the plugin's overall
small-signal polarity through the approximate intervening mixer stages.

The output-grid calibration is **20 V peak per normalized full-scale**; cathode
AC volts are scaled back by that same factor. Those voltage-to-digital mappings
are declared choices, not a measured calibration of an audio interface or the
original trimmers. Input Control retains the plugin's 0–4 gain range, unity at
its midpoint. The complete original control/trimmer network is not reconstructed.

Consequently a normalized full-scale signal at the output-stage input already
represents about 20 V peak at its grid. The earlier conversational suggestion
that nominal digital levels could not drive this stage into distortion was
incorrect for this implementation. That mapping is independent of the final
output trim, and neither mapping is an established original-unit calibration.

Internal floating-point audio is not clamped at ±1. Tube load lines and the
record-valve approximation supply their intended saturation. Output can exceed
full scale: use downstream trim/headroom before integer conversion or a DAC.
Transfer-table domains are ±8 V at the input grid and ±200 V at the follower
grid excursion; outside them the prepared endpoint saturation is retained.
The implicit input-coupling lookup covers ±32 V of per-sample excitation, a
numerical domain limit well above nominal drive, not a ±1 audio clamp.

## Oversampling and latency

`Drum Oversampling` offers Off, 2x, 4x and 8x, defaulting to 8x. Host values use
the shared order 0/1/2/3; standalone `drum_oversampling` stores factors 1/2/4/8,
matching Nice Dist's settings convention. UI edits, undo and host automation use
one shared value. Tape retains its own controls and is not internally upsampled.

The complete Drum processing loop runs at the selected internal rate, including
the input, record and output nonlinear stages. It reuses
`nice_common::oversample::{Resampler, Oversampling, fir}`. Filters are prepared
outside processing. Delay memory is reserved for 8x at activation; changing the
factor allocates/frees nothing, updates the active delay length and clears the
old state under a 64-host-sample fade out/in. Changing factor therefore clears
the echo tail. The response remains expressed in host-time milliseconds.

Reported group delay is **32 host samples** for every factor, including Off.
Tape receives a matching 32-sample output delay so selecting the model or factor
does not change the host's compensation requirement. This is 0.667 ms at 48 kHz,
independent of the audio block size. A host can compensate this latency; it is
separate from the deliberate audible echo time and processing CPU budget.

## Reproduce the plots

```sh
cargo run -p nice-echo --release --example drum_analysis -- target/drum-analysis
python3 nice-echo/tools/plot_drum_analysis.py target/drum-analysis
```

The plot tool uses NumPy and ReportLab from an analysis environment. They are
not plugin/workspace dependencies. It writes vector PDF/SVG figures. On macOS,
PNG previews can be made with the built-in converter:

```sh
sips -s format png target/drum-analysis/amplifiers.pdf --out target/drum-analysis/amplifiers.png
sips -s format png target/drum-analysis/oversampling.pdf --out target/drum-analysis/oversampling.png
```

The Rust example exports the actual production stage models and complete Drum
DSP to CSV. Plots show static voltage transfer, simulated small-signal frequency
response, and 1 kHz THD through harmonic ten. The complete-DSP alias fixture uses
48 kHz, a coherent 13.5 kHz sine at 0.9 peak, no selected echo heads and sufficient
warm-up. Its third harmonic folds to 7.5 kHz at 1x. This fixture demonstrates
alias rejection rather than total distortion, a broad worst-case guarantee or
hardware similarity. In this fixture 2x/4x/8x approach the same numerical floor;
that does not establish their equivalence for other signals or drive settings.

## Timeline memory and reset

The rhythm/tempo extension supports a maximum 18-second last-head delay
(20 BPM, dotted whole note). Delay storage is reserved once at activation for
8x, including wow margin: approximately 27.7 MB at 48 kHz or 110.8 MB at
192 kHz per instance. This is a deliberate memory cost of supporting all
combinations without audio-thread allocation. A logical sample-age boundary
clears the ring in O(1); old samples cannot return after a reset or rate change.
Read positions use f64 so long buffers retain sub-sample interpolation at high
rates. The timeline has no effect on Tape's controls or DSP beyond the already
documented common 32-sample latency.

## Level-indicator pickoff

The indicator follows the input-mixer output (new input plus feedback), ahead
of the modeled record-stage filtering and valve curve. In the complete reference
drawing the mixer 5B output feeds the T3 / 3B / OA81 / EM81 detector path before
record amplifier 6A. Wet Volume and the final output mix cannot change this
reading directly, while recirculating feedback can. The digital envelope and
phosphor display remain reduced approximations with declared attack/release
and sensitivity, rather than an electrically calibrated detector simulation.
