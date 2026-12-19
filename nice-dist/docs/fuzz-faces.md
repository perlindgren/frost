# Fuzz circuits in Nice Dist

Nice Dist carries three fuzz circuits beside its overdrives, each modeled from
published analyses and part lists rather than from any manufacturer's material:
**Small Bluff** (a 1970s American silicon four-transistor clipping circuit),
**Shit Face** (a two-germanium-transistor pedal) and **Fizz Tune** (a
three-germanium 1.5 V fuzz). Only Small Bluff is implemented so far; this
document will grow with the others. None of these circuits, names or parts is
affiliated with, sponsored or endorsed by any manufacturer; the panel names are
ours and identify our models, and the hardware names appear only to say what
inspired them — see the [shared inspiration notes](../../docs/plugin-inspiration.md).

## Small Bluff — host index 6, settings number 7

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
