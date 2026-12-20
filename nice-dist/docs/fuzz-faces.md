# Fuzz circuits in Nice Dist

Nice Dist carries three fuzz circuits beside its overdrives, each modeled from
published analyses and part lists rather than from any manufacturer's material:
**Small Bluff** (a 1970s American silicon four-transistor clipping circuit),
**Shit Face** (a two-germanium-transistor pedal) and **Fizz Tune** (a
three-germanium 1.5 V fuzz). Small Bluff and Shit Face are modeled; Fizz Tune's
section will follow with its model. None of these circuits, names or parts is
affiliated with, sponsored or endorsed by any manufacturer; the panel names are
ours and identify our models, and the hardware names appear only to say what
inspired them — see the [shared inspiration notes](../../docs/plugin-inspiration.md).

## Small Bluff — host index 7, settings number 8

Small Bluff models the signal path of the 1970s American four-NPN clipping
circuit as its published analyses describe it. The parts below are the values
published analyses stamp on that circuit's boards: the [live Electrosmash
Big Muff Pi analysis](https://electrosmash.mas-effects.com/big-muff-pi-analysis.html),
the [Gerald's Guitars Ge BOM](https://fergison.net/guitars/GGsGuitars/BOM/Big%20Muff/Ge-BOM-Rev-B.html)
and [Big Muff Page's version list](https://bigmuffpage.com/Big_Muff_Pi_versions.html).
The circuit reference is published; the realization is ours.

### The path

```
in ──C1 1µ──┐ R1 39k to the bias chain
            │
        booster (published gain 9.6) ──R9 10k──R11 100k── sustain pot (B, 10k series)
            │  C10 470p across R9                      │
            │                                          │
        clipping stage 1 (published gain 26) ──C4 100n──R19 9.8k──
            │  1µF series, antiparallel pair                    │
            │  across 470k, at the stage output          clipping stage 2
            │                                          (published gain 30)
            └── C13 100n ── tone network ── out ──C 10µ── volume pot (A) ── out jack
                                                  R23 1M load   1M to next box
```

Four inverting transistor stages with the published mid-band gains of 9.6, 26,
30 and 4.5. The two middle stages clip: each one's 1 µF coupling capacitor sits
in series from the collector to the next stage, with an antiparallel switching
diode pair across a 470 k resistor from that capacitor's far end to ground.
Under signal the capacitor rides at the junction's own voltage, so a junction
conduction level *V* hard-limits the collector to about ±(*V* + *I*·470 k) —
roughly ±0.6 V for a silicon junction. Gain past the limit goes to output
current, exactly as the published description says, which is why the box's
sustain knob holds up long after the linear gain would have run out of rail.

### What is modeled

- **The clipping stages are the circuit, not a waveshaper.** Each stage is an
  inverting gain block whose output meets the diode network; the junction
  voltage is solved each sub-sample by Newton iteration on
  `g·v − k·vᵢ − 2·I_S·sinh((v_b − k·v)/nV_T) = 0`, with the trapezoidal
  capacitor companion carried inside the solve. The junctions are solved in
  their sub-threshold branch, which is why small signals see the published
  26 and 30 exactly: at zero bias the diode pair is a dead 8.9 MΩ and the
  470 k shunt is the only load.
- **The booster's lag** — C10's 470 pF across R9's 10 k — is stamped at the
  published parts' own corner, 720 Hz. The published description puts the
  booster's corner nearer 1.2 kHz; that figure includes the transistor's own
  capacitance, which this model does not carry. The tone network rolls off
  above a few kilohertz anyway, so the difference is inaudible through the box.
- **The tone network is the published stack**: a 4 n treble shunt into the
  pot's top end with 22 k holding that node down, a 10 n bass coupling into
  the pot's bottom end, 39 k from the wiper to ground, all behind the second
  clipping stage's 15 k ∥ 470 k collector resistance, feeding the recovery
  stage through C13's 100 n. It is solved as a modified-nodal network with the
  same trapezoidal companions as every other circuit in this plugin. Its two
  published corner frequencies, ≈408 Hz and ≈1.8 kHz, leave the hole around a
  kilohertz that this box is named for; the pot pans between the two paths and
  cannot fill it in.
- **The sustain pot is wired as published**: the wiper feeds the first
  clipping stage through R11's 10 k in series, and even at full clockwise
  wiper the stage's full 26 is not all wanted, so the model keeps the
  published 1 k wiper resistance in the path. Both pot halves keep a declared
  contact floor (`CONTACT`, 0.1 Ω) so the network is never singular.
- **The recovery stage, output capacitor and volume pot** are the published
  4.5, 10 µ into the volume pot's 100 k A-taper, with 1 M of pot load and a
  1 M external load — the same 1 M assumption every other model here makes.

### What is not

The transistor bias points are the published voltages, not solved from the
resistor chain; base spreading and Early resistances are not modeled, so the
stiff-buffered stage Thevenin resistances (1 k + 10 k out of the sustain pot,
9.8 k into the second stage) are approximations — and deliberately a little
more bottom-end roll-off than a real stage's low output impedance, traded
against not modeling the 220 µF and 33 µF supply decoupling. C10's 470 p is
stamped straight across R9 rather than folded through the transistor. Germanium
input-stage versions (the "Ram's Head" and earlier boxes) are a different parts
set and are not what this model is. Noise, the true 0.63 µF supply droop and
"muff sag", switch noise and current draw are out, as they are for every model
in this plugin. The diodes are the same nominal silicon pair used everywhere
here (I_S = 2.52 nA, nV_T = 45 mV) — the real box uses 1N914s. All of this
makes Small Bluff a circuit-derived model inspired by the published circuit,
not a measurement of any particular pedal and no claim to sound identical to
one.

### Witnesses

- `small_signal_matches_independent_complex_nodal_reference` — model 7's
  settled low-level responses at 375/1500/6000 Hz and three knob settings are
  checked against `tests/reference/ac_reference.py`, which solves the same
  path in complex frequency with bilinear substitutions and no shared code.
- `the_passive_stack_scoops_as_the_sources_describe` — the stamped network's
  own wiper transfer dips near its published corners, deep at the middle and
  dissolving into a tilt at the pot's ends.
- `the_tone_pot_notches_where_the_filters_cross` and `the_passband_is_the_
  narrow_window_the_parts_carve` — through the whole box, the 1 kHz hole is
  at least 3 dB below either end of the knob, and 5 kHz is some five decades
  under 300 Hz at noon — the booster lag plus the stack, as published.
- `the_diodes_hold_the_clipping_stages_and_sustain_squares` — each stage's
  output sits under 0.8 V, and a quiet input squares up as sustain rises
  (third-to-first harmonic more than doubles).
- `level_zero_mutes_and_finite_inputs_stay_finite` — within the declared pot
  contact floor and the declared ±3 V model rails, for extreme knobs against
  ±3 V inputs.

The published analyses' own gain figures (9.6 / 26 / 30 / 4.5) are reproduced
by the linear witness by construction: the model's stages are stamped to them
and the reference re-derives the whole path from those stamps plus the parts.

## Shit Face — host index 6, settings number 7

Shit Face models the signal path of the 1960s two-germanium-transistor fuzz as
its published analyses describe it: Mitchell A. Buchanan's walkthrough of the
circuit's technology
([archived at the Internet Archive](https://web.archive.org/web/2020/http://www.geofex.com/Article_Folders/fuzzface/fftech.htm)),
the Electrosmash circuit analysis
([archived here](https://web.archive.org/web/2022/https://www.electrosmash.com/fuzz-face))
and the General Guitar Gadgets FF5 germanium parts list
([PDF](https://generalguitargadgets.com/pdf/ggg_ff5_pnp_bom.pdf)). The circuit
reference is published; the realization, the words and the solver are ours, and
no drawing or artwork of any original box is reproduced here.

### The path

```
in ──C1 2.2µ──┬───────────── Q1 base ── Q1 (Ge, emitter at ground)
              │  R4 100k ──────┘              collector ──┐ 33k to +9 at this node
              │  (from Q2's emitter)                       │
              │                    Q2 base ──┘ Q2 (Ge) emitter ── FUZZ pot 1k ── GND
              │                                          │    C2 20µ, wiper to GND
              │                    collector ── 8k2 ── OUT node ── 470 to +9
              └──────────────────────────────────────────┘
OUT ──C3 10n── volume pot 500k (wiper to jack) ── 1M assumed load
```

One declared reading: the published bias tables and the published 8.67 kΩ AC
collector load pin the tap resistor between the output node and the positive
rail — which is AC ground through the battery — and that is the reading this
module takes; some reprints draw that leg to ground, and no drawing is being
reproduced either way.

Two transistors and eleven parts. Nothing is decoupled from anything else:
Q1's base has no path but the input capacitor and R4, so the pair's entire
working point is one simultaneous equation — the published collector voltages
(a little over half a volt at the first transistor, about half the nine-volt
rail at the second) are not stamped into this model the way Small Bluff's
gains are; they fall out of the solve, which is the model's first witness.

### What is modeled

- **The pair as one system.** Q1's base, the shared collector/base node, Q2's
  emitter and Q2's collector are four unknowns solved every sub-sample by
  damped Newton — analytic Jacobian, half-volt step limits, and a step that
  halves whenever the residual grows, the many-variable cousin of the
  bracketed scalar solves used elsewhere in this plugin. Both junctions of
  both transistors appear in every other transistor's node equation, so there
  is no honest way to stage this circuit, and none is attempted.
- **The transistors are the published Ebers-Moll pair**: saturation currents
  85.8 nA and 120.8 nA, β 85 then 120, reverse β 20, nV_T = 25.85 mV — the
  published SPICE facts of the germanium pair. The reverse β is what makes
  saturation a behavior rather than a clamp: when the collector junction goes
  forward, the reverse diode conducts, and the hard clip this box is known
  for arrives with the soft edge the analyses describe.
- **The FUZZ pot is the AC degeneration it physically is.** C2 hangs on the
  wiper, so the wiper leg carries only the capacitor's current; the emitter
  sees the pot's unbypassed upper fraction, exactly — at audio rate nearly
  all of it, at rest none of it. That frequency split, not a gain knob, is
  what the FUZZ control is.
- **The volume knob is an ordinary pot behind an ordinary capacitor.** The
  bias witness proves the transistors do not notice it, and the tone witness
  shows where the bass actually lives. The famous "cleanup from the guitar's
  volume knob" is the guitar's pot working against this box's input
  impedance; that impedance (roughly 350 Ω — as published, and it emerges
  from the equations rather than from a stamped value) is modeled, the
  guitar's own filter is not, as nowhere in this plugin.
- **TONE is the output capacitor.** The box itself has no tone control, so
  the plugin's third knob carries the one axis the modding literature agrees
  on: C3 from the stock 10 nF to the celebrated 100 nF. The witness shows
  sixty hertz climbing while the upper midband does not move at all.
- **The silicon-build table** (330 Ω tap resistor, the house nominal silicon
  junction at the published high-β output pairing, 100 nF stock capacitor) is
  compiled into the model under the test configuration and held to the same
  bias and asymmetry witnesses; the panel presents the germanium build, and
  a build selector is a later follow-up, not this model.
- **The INPUT selector — a declared, anachronistic pad.** A third field
  beside the model and oversampling pills puts an 8.2 kΩ series, 1 kΩ shunt
  L-pad in front of C1; the original box had no such switch. It is here
  because the box was scaled for a bare germanium pickup and a modern
  player feeds it everything else, and the modern reissues of exactly this
  kind of fuzz ship the sensitivity switch for exactly that reason. The
  parts are declared, not period-correct; the pad stands in front of C1, so
  C1 blocks its DC and the bias witness proves the quiescent point does not
  move by a single bit. The divider alone is a ninth (about −19 dB); into
  the box's own published few-hundred-ohm input impedance the pad's 891 Ω of
  output impedance joins the divider and the whole thing measures about
  twenty-sevenfold — roughly −29 dB — flat across the note band, with the
  sixty-hertz end dimmed least because C1 charges through the pad's
  impedance instead of the source's, pulling the input corner down and
  filling part of the famous hole. With the pad the jack is loaded by
  roughly 8.5 kΩ instead of a few hundred ohms. Every other circuit on the
  panel reads the selector and ignores it, bit for bit.

### What is not

Germanium's temperature drift and leakage — the real box's notorious tuning
instability — is out; the devices sit at their published table values. So are
noise, battery sag, switch noise and the pop of a battery clip, all as
everywhere in this plugin. The transistors carry no base spreading resistance
or explicit capacitance; the only frequency behavior between the input
capacitor and the output tap is what resistors, capacitors and the junction
equations produce. A driven stage's interaction with a real guitar's cable and
pot is the guitar's model, not this one. All of this makes Shit Face a
circuit-derived model inspired by the published circuit, not a measurement of
any particular pedal and no claim to sound identical to one.

### Witnesses

- `small_signal_matches_independent_complex_nodal_reference` — model 6's
  settled low-level responses at 375/1500/6000 Hz across the FUZZ pot are
  checked against `tests/reference/ac_reference.py`, which solves the bias by
  its own Newton pass and the small signal by its own nodal stamping, with no
  shared code. (It found a real error in the reference's reverse-junction
  slope; the witness caught it at two hundred times too small.) Since the
  pad, the same table carries nine pad rows, stamped in the reference as the
  divider's Thevenin companion; matching them found a real error on the
  Rust side — the solver's picoampere stop sat above the padded witness
  signal itself and froze the nodes near the previous sample, so the loop
  now takes at least one step on any tick that moved anything.
- `the_pad_cannot_reach_past_the_input_capacitor` — from bare jack to pad,
  every rest node arrives at the same bits and silence stays silence; the
  declared deviation's DC-blindness proof.
- `the_pad_dims_the_box_by_the_divider_it_claims` — between two hundred
  hertz and six, dimmed between twenty and thirty-fivefold, and the bass
  hole measured shallower with the pad in, as the Thevenin algebra says it
  must be.
- `the_pad_buys_the_loud_note_headroom` — the note that squares the bare
  box away stays linear through the pad, by the odd-order tell.
- `the_pad_touches_only_the_boxes_built_for_a_bare_pickup` — every other
  circuit answers the selector bit for bit with what it answered the jack.
- `the_pair_biases_where_the_published_analyses_measure_it` — both device
  tables settle at rest with the first collector under two volts and the
  second near half the rail, in the active region, before any note arrives.
- `the_box_starts_where_the_battery_leaves_it` — construction solves the
  open-capacitor point and charges the companions to it, so the first silent
  sample is already the settled bias; a hundred thousand later samples do not
  move it.
- `a_quiet_note_is_bent_and_a_loud_one_is_chopped` — the reputation witness:
  one knob setting, whisper-level even-order asymmetry, playing-level square,
  an order of magnitude apart.
- `the_two_builds_share_a_quiet_voice_and_differ_when_driven` — the silicon
  table matches the germanium one at whisper level and separates from it in
  odd-order content when driven, exactly the published difference in the
  output pair's β.
- `the_fuzz_pot_raises_the_gain_as_it_frees_the_emitter`,
  `the_tone_knob_adds_bass_and_touches_nothing_else`,
  `the_volume_knob_turns_the_real_pot` and
  `the_volume_knob_never_moves_the_bias` — the three controls' declared laws,
  each monotone where it should be and inert where physics says it must be.
- `finite_inputs_stay_finite_and_muted_output_is_quiet` — within the declared
  pot contact floor and ±3 V, both builds, four thousand samples.
