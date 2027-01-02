# Fuzz circuits in Nice Dist

Nice Dist carries three fuzz circuits beside its overdrives, each modeled from
published analyses and part lists rather than from any manufacturer's material:
**Small Bluff** (a 1970s American silicon four-transistor clipping circuit),
**Shit Face** (a two-germanium-transistor pedal) and **Fizz Tune** (a
three-germanium 1.5 V fuzz). All three are modeled, each with the section
below. None of these circuits, names or parts is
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
- **The silicon-build table ships.** The published silicon reprint of the
  same netlist (330 Ω tap resistor, the house nominal silicon junction at
  the published high-β output pairing, 100 nF stock capacitor) is compiled
  in beside the first-release germanium table and held to the same bias and
  asymmetry witnesses, and the panel's TRANSISTOR field — a fourth field,
  shown only on this box — picks which one it wears. One of the reprint's
  stock parts is the celebrated capacitor the TONE knob carries as a mod on
  the germanium build, so on silicon that knob's expression has no range
  left, and the panel leaves the dial off there by the same honesty that
  took the other dead dials off; the parameter goes on existing for the
  host and for presets, unread, exactly as the other dead dials do.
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
  panel reads the selector and runs its share at the jack — the buffered
  seven have no pad position, because a buffered jack gives an L-pad
  nothing to load.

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
- `the_input_selector_reaches_every_box_at_its_own_input` — the two
  bare-pickup boxes answer the pad with their own divider's arithmetic;
  every buffered jack, met with the pad's saved number, crosswalks to the
  bare ninth and answers with exactly its ninetieth of the energy.
- `the_clean_cuts_answer_the_bare_box_with_the_scaled_track` — on the
  buffered seven, a cut answers a hot track with bit for bit what the
  un-cut box answers a track scaled by the same share: the scale is the
  whole attenuator there, and it is one multiplication nowhere hidden.
- `the_build_choice_reaches_only_the_face` — the one model with two tables
  answers them differently; every other model is one circuit with one table
  and answers the pick bit for bit with what it answered the default with.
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
- `the_silicon_build_ships_where_the_germanium_tone_knob_ends` — on the
  silicon table every TONE position is bit-identical to the knob at nothing:
  the output-capacitor mod is the reprint's stock part, which is why the
  panel leaves the dial off the silicon Face.
- `the_fuzz_pot_raises_the_gain_as_it_frees_the_emitter`,
  `the_tone_knob_adds_bass_and_touches_nothing_else`,
  `the_volume_knob_turns_the_real_pot` and
  `the_volume_knob_never_moves_the_bias` — the three controls' declared laws,
  each monotone where it should be and inert where physics says it must be.
- `finite_inputs_stay_finite_and_muted_output_is_quiet` — within the declared
  pot contact floor and ±3 V, both builds, four thousand samples.

## Fizz Tune — host index 8, settings number 9

Fizz Tune models the signal path of the early Gibson/Maestro Fuzz-Tone boxes,
the first fuzz ever sold, as four third-party documents describe it: the
inventors' own patent ([US 3,213,181](https://patents.google.com/patent/US3213181A/en)),
which carries the topology and the bias mechanism; a bench repair write-up of
a 1966 FZ1-A ([Coda Effects](https://www.coda-effects.com/2016/12/vintage-maestro-fuzz-tone-fz1-1966.html)),
which reads the FZ1-A's actual parts; a traced repair log of a 1962 FZ-1
([Rothstein Guitars](http://guitar-mod.com/rg_pedal_maestro_repair.html)),
which reports what the box measures when it works; and a schematic compilation
by [David Morrin](https://sites.google.com/site/davidmorrinoldsite/home/trouble/troubleeffects/maestro-fuzz-tone),
whose traced unit corrections this model follows where it prints different
values. The circuit reference is published; the realization, the words and the
solver are ours, and no drawing or artwork of any original box is reproduced
here.

### The path

```
in ──jack── R 100k ──C1 10n── Q1 base ── 1M ── gnd
             Q1 (Ge) follower: emitter ── 10k ── gnd, collector ── rail
                └──C2 1µ── Q2 base ── 2.2k ──┬── 22k ── gnd
                                             │   FUZZ pot 50k bridges the 22k
                                             └── 470k ── rail
                Q2 collector ── 10k ── rail ──C3 1µ── Q3 base ── 10k ── gnd
                Q3 collector ── 10k ── rail ──C4 10n── plate
             plate ── 56k ── gnd ┃ plate ─ top ─ pot 500k ─ bottom ─ gnd
             wiper ── cable 1n (declared) ── 1M assumed load ── out

rail: one 1.5 V cell, 100 Ω declared internal resistance recovering in 0.15 s
```

Three germanium PNPs on a single AA cell, solved with the house's mirrored
convention — NPN-oriented junctions on a positive rail, the identical
arithmetic the Shit Face module runs — so every published voltage below reads
as a magnitude. The remarkable thing, which every source independently
insists on, is that no stage has a base bias network in the ordinary sense.
Q1's base leans on a 1M to ground; Q3's base bleeds through a 10k; Q2's base
chain drains nearly everything the injection resistor supplies. With ideal
transistors every stage sits stone cold off, and the traced repair log says
exactly that: the box absolutely requires very leaky transistors. The
collector leakage of each stage *is* its bias — Q1's against its 1M is even
printed in the patent — and the gate that made the box famous, quiet notes
staying small and hard notes exploding, is then not an algorithm here any
more than it was in the box. It is three stages being walked across their own
exponential curves by the note itself.

### What is modeled

- **The leakage-set working point is solved, not stamped.** Six unknowns —
  the three base/emitter pairs' difference junctions plus the second and
  third collectors — solve every sub-sample by the damped Newton pass the
  Shit Face module also runs, with the trapezoidal capacitor companions
  carried inside the solve. Construction iterates the cell's rest droop as a
  fixed point, so the first silent sample is already the settled box. The
  published rest readings the repair log reports — a follower, a second
  collector a hair off the rail, an output base at the toe of its
  exponential — are the model's first witness, not its input.
- **The patent netlist wearing the FZ1-A's published deltas**: one 1.5 V
  cell where the FZ-1 had two 1.5 V ones, 1 µF coupling capacitors where it
  had 20 µF, 10k for the second collector resistor where it had 1.5k, and
  the 10n output capacitor the bench teardown reads. The 56k shunt across
  the volume pot, the 50k attack pot bridging the 22k leg of Q2's base
  chain, the follower's 10k emitter resistor and the 100k input resistor are
  patent parts, confirmed on the traced boards.
- **The 470k is a declared reading.** The patent's drawing prints the
  injection resistor as 470 Ω; Morrin's traced units correct it to 470k,
  and this model follows the traced reading because the printed value would
  park Q2 far outside the rest the repair logs measure. Stated here because
  a reprint disagrees with the model on its face.
- **The device table is declared, and it is the fitted part.**
  Microamp-class junction saturation (2.0/0.8 µA), per-slot reverse leaks
  (0.7/0.5/6 µA), β 85/120/85, nV_T = 25.85 mV. Leakage *is* bias here, so
  unlike every other model in this plugin — whose bias is resistor-set and
  cares little about the saturation current — this table is the model's most
  fitted part, and it says so on its header. The third slot's 6 µA leak is
  what lifts the output base onto the exponential the whole box lives on,
  and it is exactly this slot's transistor the old repair logs tell
  technicians to test for; the second slot's lower `is` follows the patent's
  own near-cutoff second collector, the higher-beta half of the published
  pair resting at a quarter of its neighbours' current.
- **FUZZ is the attack pot it physically is**: a linear-taper 50k bridging
  the 22k leg of Q2's base chain, no more and no less. The witness shows the
  working point and the small signal walking monotonically across the whole
  knob; the reference re-derives the knob's chain contribution from the
  stamped parts.
- **TONE moves nothing, witnessed.** The original box has no tone control,
  so the plugin's third knob connects to no part in this circuit, and the
  witness proves sample-for-sample equality at every knob position. The box
  does have a voice at the bottom end — it lives in C1's 10n, C4's 10n and
  the cable's capacitance, and a separate witness shows the bass starving at
  exactly those capacitors.
- **The cell is one state variable, declared**: 100 Ω of internal resistance
  recovering through 0.15 s. Hard strumming sags the rail and rests let it
  breathe, witnessed both ways; the clipped plateau is held never to breach
  the sagged cell. Both values are declared, not measured.
- **The output chain** is the 10n output capacitor into the 56k-shunted 500k
  volume pot, and then the declared 1 nF of built-in cable into the plugin's
  usual 1 M load. The box shipped with a cable — its tiny 10n was designed
  to pair with that cable's capacitance — and this model assumes 1 nF, a
  value no source states, precisely because the bass response rides on it.
  Plate, wiper and cable fold to closed form at the collector; the
  small-signal reference proves the fold's whole arithmetic end to end.
- **The INPUT selector** is the same declared 8.2k/1k L-pad the Shit Face
  module carries. Into that sibling's published few-hundred-ohm input the
  pad is a twenty-seventh; into this follower's published megohm it is the
  divider and little else, a ninth — which is what its witness measures, on
  its own reference rows. Every other circuit on the panel reads the
  selector and runs its share at the jack; the buffered seven carry no pad
  position, because a buffered jack gives an L-pad nothing to load.
- **The full-attack panel is bounded, and the bound is arithmetic.** A player
  asked why a hot track cut to `−19 dB` reads nearly unity on this box even
  with FUZZ and VOLUME maxed. The published rest point answers for it: a
  collector resting near a 1.5 V cell behind the stamped 10k load carries a
  few tens of microamperes, and those microamperes over 25.85 mV are all the
  gm the box will ever have. The ceiling those parts allow is the 6.4× (16 dB)
  jack-to-out at 1.5 kHz the reference stamps for exactly those knobs, rows
  the fixture now carries, and the plateau the output chain allows is about
  half a volt RMS at full VOLUME. A box with a half-volt ceiling and 16 dB of
  gain squares at roughly a tenth of a volt at the jack — a modern
  humbucker's hardest attack, the very ruler the `−19 dB` position is named
  for, is where this box reaches full; a 39 mV cut track sits under it, and
  what the meter reads is the crawl the gate is famous for. The loudness the
  Face and the Muff hand out at those knobs is not this circuit's to give,
  and no leakage-table trim changes that: the bound follows from the stamped
  loads and the published rest point, not from the fitted part.

### What is not

Germanium's temperature drift and aging leakage — the real box's tuning
instability — is out; the devices sit at their declared table. Noise, switch
pop, battery exhaustion and current draw are out, as everywhere in this
plugin. The transistors carry no base spreading resistance and no charge
storage, so whatever high-frequency softening the real 2N2613/2N2614s add
beyond the stamped capacitors is not here. The built-in cable is one declared
1 nF lump, not a distributed line, and the amplifier's input stage that the
real cable terminated in is the amplifier's model, not this one. A real
guitar's pickup working against a megohm input is the guitar's model, as
nowhere in this plugin. All of this makes Fizz Tune a circuit-derived model
inspired by the published circuit, not a measurement of any particular pedal
and no claim to sound identical to one.

### Witnesses

- `small_signal_matches_independent_complex_nodal_reference` — model 8's
  settled low-level responses at 375/1500/6000 Hz, three knob settings, bare
  and padded, against `tests/reference/ac_reference.py`, which solves the
  same leakage bias by its own Newton pass and its own cell fixed point and
  stamps the small signal as its own nine-node complex solve — six device
  nodes, plate, wiper, and the live rail — with no shared code. It matched
  the module to a few parts per million on every bare row and all but the
  quietest padded ones, where the picoampere solve threshold rides a
  1e-7-volt signal; on the way it found one real error on each side of the
  wall: the module's
  folded output chain carried the cable's stored charge into the collector's
  load with the sign opposite its own committed recursion — invisible at
  rest, where that history is zero, and only 0.2% — and the reference's rail
  row had the sag equation's right-hand terms negated against the explicit
  per-sample relaxation the model performs.
- `the_box_arrives_where_its_leaky_transistors_leave_it` — the bias witness:
  every node inside the rails, the follower's base parked by leakage in the
  patent's lower part of the cell, the second stage near cutoff with its
  collector within ten percent of the rail as the patent prints it, and
  every stage carrying the current it could only get from its own leakage.
- `a_quiet_note_stays_quiet_and_a_loud_note_fuzzes` — the gate: the
  reputation, from the leakage bias and nothing else.
- `the_fuzz_pot_walks_the_bias_monotonically` and
  `the_level_knob_shunts_the_output_like_the_volume_pot_does` — the two live
  controls' declared laws.
- `the_tone_knob_moves_nothing_the_pedal_never_had` — bit-for-bit equality
  at every TONE position.
- `the_bass_starves_at_the_caps_that_make_the_tone` — the bottom end rolls
  off at the stamped capacitors, wherever the knobs sit.
- `the_plateau_never_breaches_the_cell` and
  `loud_bursts_sag_the_cell_and_rests_let_it_breathe` — the hard edge snaps
  in a sample, and the declared cell takes the hits and recovers, with
  nothing ever crossing the sagged rail.
- `the_pad_is_the_divider_the_megohm_input_allows` — about a ninth, flat
  across the note band, as the megohm says it must be.
- `finite_inputs_stay_finite_and_silence_keeps_silence` — every knob corner
  rings down to silence within two seconds of the last input.
- `the_solved_stages_keep_the_audio_rate_budget` — the release-build
  wall-clock witness, held to the same 25 µs per sample as the solved
  siblings.
