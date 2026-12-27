# Three fuzz faces — work plan

Extend the model list from six boxes to nine with the three machines that
started the genre: the Dallas-Arbiter **Fuzz Face** (1966), the Electro-Harmonix
**Big Muff Pi** (1969), and the Gibson/Maestro **FZ-1 Fuzz-Tone** (1962).
This is the plan, written after schematic recon; nothing here is built yet.

## What the machine already is

`nice-dist` models circuits, not curves:

- `dsp.rs` owns a damped-summation `Network<SIZE, CAPS>` (MNA, bilinear caps,
  matrix factorized once per knob move), an ideal-op-amp `constraint_row`,
  one-pole `Filter`s, and `feedback_voltage` — a bracketed scalar Newton that
  solves a resistor-parallel-diode-string exactly. `Circuit` composes these
  into the four Tube-Screamer families; `Option` slots hand the whole tick to
  the RAT module (`dsp/cat.rs`) or the borrowed clone circuit.
- `Dist` wraps one circuit: oversampling (Off/2×/4×/8×), 64-sample crossfades
  on model and quality switches, 10 ms control smoothing, one signal in, one
  signal out, `1.0 = 1 V` calibration.
- Validation is two-ended: Rust witnesses (small-signal AC against an
  independent Python stdlib reference in `tests/reference/`, harmonic and
  bound tests, reset/finiteness sweeps over `Variant::ALL` × all rates × all
  factors, allocation-free tests) and honest attribution docs
  (`docs/clone-circuit.md` is the template; root `docs/plugin-inspiration.md`
  carries the shared non-affiliation text).

Every list the plugin shows is driven by `Variant::ALL`; the enum discriminant
is the saved numeric id, so **new variants append (6, 7, 8) and no old session
moves**. `ALL` display order is free — put the fuzz trio between CAT and Clone,
in birth order: FZ-1 (1962), Face (1966), Muff (1969). Clone stays last
(the list ends, as it does now, with the box that doesn't clip).

A panel consequence: these are the first models whose transistors need a
junction solver with *more than one* unknown per stage (the Face's pair is
direct-coupled) and the first whose rail voltage (1.5 V, 9 V) is part of the
sound rather than an assumption.

## Naming (settled 2026-12-20)

House law: the panel label evades the mark, `inspiration()` names the truth.

| enum | panel label | inspiration() |
|---|---|---|
| `Face = 6` | `Shit Face` | "Dallas-Arbiter Fuzz Face" |
| `Muff = 7` | `Small Bluff` | "Electro-Harmonix Big Muff Pi" |
| `Fz1 = 8` | `Fizz Tune` | "Gibson/Maestro FZ-1 Fuzz-Tone" |

Discriminants are assigned in `ALL` (display) order only insofar as they must
append: `Face = 6, Muff = 7, Fz1 = 8` by enum order; `ALL` =
`[Bs808, Bs9, Oh1, Sh1, Cat, Fz1, Face, Muff, Clone]`. The dropdown's row
order follows `ALL`; history/CLAP ids follow the discriminant. No
`parse_label` aliases are needed — these labels have never shipped. "Shit
Face" and "Small Bluff" are the widest items the model field and dropdown
have ever measured; `field_half_width` sizes both from the widest row, so
the law absorbs them.

Knob captions follow the per-model `Knob::label` law (Clone: GAIN/TREBLE/
OUTPUT; CAT: DISTORTION/FILTER/VOLUME):

- Small Bluff → `SUSTAIN / TONE / VOLUME` — all three are the real pot names.
- Shit Face → `FUZZ / TONE / VOLUME`; when its tone-law dropdown sits on
  *sweep*, the middle caption becomes `CAP` — the knob really is the tone
  cap then, and the caption should not lie.
- Fizz Tune → `FUZZ / TONE / VOLUME`, its Tone dead at the stock caps (the
  OH-1 precedent, protected by a witness: the box had two knobs).

History step words are untouched (`Knob::word` keeps speaking TS).

## Small Bluff — the Big Muff Pi — `dsp/muff.rs`

Circuit basis is **fully sourced** (ElectroSmash's archived v3 analysis, full
parts list; R.G. Keen's Big Muff page as second witness — site unreachable
today, refetch at implementation). American v3, 1976: four silicon NPN
common-emitter stages, a single-pot passive tone stack, 9 V.

Topology per the source, with the house translation:

1. **Input booster** — shunt-feedback CE: 39k in, 470k base-collector, 470k
   collector pull-up, 100Ω emitter, 470p Miller, 1µF coupling. Gain ≈ 9.6,
   LP pole ≈ 1.2 kHz. Linear stage: gain-from-parts + one-pole pair.
2. **Clipping stage 1** — sustain pot (100k, wiper through 1k isolation) into
   a second shunt-feedback CE: 10k in, 470k feedback *with a 1µF series
   capacitor and an antiparallel 1N914 pair across it*, 150Ω emitter, 10k
   collector, 470p Miller. Open-loop gain ≈ 26; the diode string, being in
   the feedback path with its own coupling cap, is the exact object
   `feedback_voltage` + `feedback_cap` already solve — one 1N914 junction per
   direction, silicon `IS`/`NVT` as in the TS path. Output limit ≈ ±0.65 V
   absolute.
3. **Clipping stage 2** — same, 15k collector, gain ≈ 30; this stage squares
   what stage 1 softened.
4. **Passive tone stack** — one 100k linear pot bridging an RC network
   (4.7n / 10n / 1µF caps, 22k / 47k resistors): a noon-notch at ~1 kHz the
   box cannot equalize out. House 5-node `Network` around a pot, like the TS
   tone section.
5. **Output stage** — plain CE, gain 15k/3.3k ≈ 4.5, flat; 100k volume pot
   with 1M load.

The signature is the band-limit: three Miller poles stack to ~60 dB/dec skirts
outside ~90 Hz–1.2 kHz, so the clipping happens to a narrowband wave. That
must be real in the model, and it is, because the parts are stamped, not
fitted.

The rest of the family is the same circuit wearing different values: the
Triangle (1969), Ram's Head (1973) and Green Russian (1990s) differ in
resistor/capacitor figures that shift gain and mid-scoop only. v3 is built
first; a second Muff version is a parts-table swap for later, not new
machinery.

Knob law: drive → SUSTAIN pot (0 = isolation only, 1 = full into the clip
stages), tone → tone stack, level → volume.

Witnesses:
- Small-signal AC against an extended `ac_reference.py` — the whole Muff is
  linear for a 1e-7 V probe (junctions at zero bias carry a stated small-
  signal conductance; the Python reference builds the full nodal system
  independently, stdlib only, as clone-drive does).
- Hard bound: with sustain at max, output never exceeds ≈ ±0.7 V however hard
  the input is driven (the absolute clamp is the point of the box).
- Band-limit: 6 kHz vs 400 Hz drive at equal input falls far more than 20 dB
  before the clip stages overdrive.
- Tone noon is a notch: 1 kHz energy at tone 0.5 is well below both ends.
- Sustain monotone in squareness (3rd/1st harmonic ratio).

## Shit Face — the Fuzz Face — `dsp/face.rs`

Circuit basis: Fuzz Central's Arbiter page (schematic scan; values to be
transcribed at implementation) cross-checked against R.G. Keen's *Technology
of the Fuzz Face* and the fuzzface.net traces. Wikipedia's design article
confirms the parts budget (two transistors, three caps, two pots) and,
importantly, the input-interaction behaviour we will *not* claim.

Skeleton (both builds are modelled — see the build dropdown below; each
states its canonical parts table):

- Input jack to Q1 base **direct** — no capacitor, no resistor. Q1 is an
  emitter follower whose emitter load *is* the VOLUME pot (1M audio taper to
  ground); Q1's own bias rides on the same node. Turning volume down shifts
  the operating point, which is why the box cleans up and compresses as it
  gets quieter — the behaviour no op-amp model reproduces and the reason this
  module exists.
- Q1 emitter drives Q2 base direct-coupled; the FUZZ pot (500k) sets the
  pair's bias from the rail; Q2 collector works into the collector load plus
  the tone cap (~0.1 µF) to the output cap (22 µF) into 1M.

Build variants (reported by the reference bundle, to verify against the scans
at transcription): the parts budget is eleven — two transistors, four
resistors, three capacitors, two pots. The 1966 original is PNP germanium
(NKT275/AC128/OC44-45) on **positive ground**; late-'60s silicon versions are
NPN on negative ground, reported as swapping the 470Ω collector resistor to
330Ω and flipping the electrolytics — the bundle's own thumbnail scans
disagree (470Ω vs 4.7k vs 1k), so the resistor table is transcribed from the
schematic images themselves, never from this line. Reported resistor family:
4.7k / 33k / 68k / 100k + the collector load; VOL 1M audio, FUZZ 500k. Both
builds are modelled as negative-ground mirrors (all house voltages are
negative-ground), each with its own transistor parts table and junction
physics.

Model: the two junctions and the pot node are one coupled pair of unknowns
solved per sample by the same bracketed Newton discipline as
`symmetric_feedback_voltage` (two-variable, deterministic, no matrix
refactor); everything passive around them is house `Network`/`Filter` with
transcribed values. Germanium junctions start from the house Ge fit already
documented in `clone-circuit.md` (0.35 V at 1 mA) with a nominal β per
datasheet — nominal device figures, stated as such, never a measured unit.
Q2's collector carries the rail: collector voltage = rail minus the collector
load × i_c, so the square-wave top and the volume-knob cleanup emerge from
the circuit.

Known limits to state in the doc: input is modelled as an ideal voltage
source (the box's famous low, signal-dependent input impedance — the pickup
interaction, the "volume-7 clean-up at the guitar" — is documented, not
modelled, as everywhere else in the family); germanium temperature drift,
bias-spread and battery sag are not modelled; audio-taper law is nominal.

### Two dropdowns, and only for this model

The user's decision: the Face gets **two dropdowns of its own**, shown on the
panel only while it is the current model:

- **Build** — `Germanium` / `Silicon`: the two historical boxes. Germanium:
  house Ge junction fit (0.35 V at 1 mA per `clone-circuit.md`) and the
  original parts table; Silicon: the silicon junctions the TS models already
  use and the silicon table (collector load swapped per the transcribed
  scan). The dropdown picks the table and the device physics, nothing else.
- **Tone law** — `Fixed` / `Sweep`: `Fixed` parks the tone cap at the stock
  value and the TONE knob does nothing (the OH-1 precedent, with the same
  equality witness: outputs equal at knob 0 and 1). `Sweep` rewires the same
  knob as the tone cap itself, interpolated between small and large stock
  values (order ~3 nF to 0.1 µF, endpoints from the transcribed table) —
  the documented mod axis, offered as a declared deviation, and the caption
  changes to `CAP` so the knob cannot lie.

The plumbing follows the OVERSAMPLING dropdown's every rule, which is the
house way for "a choice of positions with no travel":

- Two new enums in `nice-common` style next to `Oversampling` — local to
  nice-dist is fine (they are this machine's vocabulary): `FaceBuild`,
  `FaceTone` — each with `ALL`, `index`, `from_index`, `label`.
- Two new i32 parameters beside model and oversampling, hidden from the
  automation list exactly as oversampling is (they change circuit
  identity). Settings (`DistPreferences`) remember both, like oversampling;
  presets carry them like the model.
- `Step::Build { from, to }` and `Step::Voice { from, to }` join `Step::Model`
  and `Step::Quality` — positions with no travel, every click one act, step
  labels print `BUILD GE|SI` and `TONE FIXED|SWEEP`.
- `Dist::process`: a build change joins the model/quality **fade-and-rebuild
  rule** (down over 64 samples, rebuild at silence, up over 64) — it changes
  transistor physics and capacitor values, so it is a circuit rebuild, not a
  tune. The tone-law change is the same, since it rewires what a knob means.
- The header menus grow to four: the two new dropdowns draw with
  `draw_field`/`draw_dropdown` at `field_half_width`, only when
  `Variant::Face` is current — the same visibility rule the CAT-era
  per-model captions already use; and `menu_was_open` generalises to "any
  menu has the frame", so all four stay mutually exclusive for free and the
  cog closes all four.
- Layout: both fields sit in the header row beside MODEL and OVERSAMPLING
  when the model is Face; the row re-centres like every other header row.
  At nine models plus two fields the row is measured, not assumed — the
  existing geometry witnesses decide whether the Face pair stacks under the
  model row when the panel is narrow, and that rule gets a witness of its
  own before the commit is green.

Knob law: drive → FUZZ (bias pot), tone → dead at the stock cap or the cap
sweep per the dropdown, level → VOLUME pot.

Witnesses:
- Cleanup law: output at volume 0.2 is quieter and *less* harmonic than at
  volume 1.0 with fuzz fixed — the Face's namesake behaviour, monotone.
- Half-wave asymmetry grows with FUZZ (even/odd harmonic ratio moves),
  germanium soft-square at full fuzz.
- Operating point moves with VOLUME: DC/pulse response (slew of the output
  cap after a step) changes shape at the two pot ends — the bias and the
  load are the same part.
- Build switch mid-note crossfades: flipping Germanium↔Silicon on running
  signal shows no discontinuity over the fade window, and the two builds
  differ measurably (silicon squares harder at equal knobs — the design
  article's "harsher" claim, as a harmonic-ratio witness).
- Tone law: `Fixed` gives the OH-1-style equality of outputs at tone 0 vs 1;
  `Sweep` is monotone in the high-frequency content of a clipped wave as
  the cap grows.
- Bounds and finiteness at full fuzz with ±3 V input, both builds; the
  collector node never crosses the rail.

## Fizz Tune — the Maestro FZ1-A — `dsp/fz1.rs`

The last built. Circuit basis is now **bench-documented**: Coda Effects'
2016 repair write-up of a 1966 FZ1-A (photos, parts, stage-by-stage) —
https://www.coda-effects.com/2016/12/vintage-maestro-fuzz-tone-fz1-1966.html
— cross-checked against the patent (US3,213,181, figures to read at
implementation), David Morin's "all schematics of the FZ1" compilation
linked there, and Wikipedia's history. The teardown retires three
assumptions of this plan's first draft: **there are no clipping diodes
anywhere** (the fuzz is germanium stages rail-clipped at 1.5 V), **there is
no output transformer** (the band-shaping is coupling caps plus the
deliberately tiny 10n output cap working with the cable), and **there is no
tone control on the pedal at all** — the patent's tone network never reached
the production box.

Cathode's published reduction (transistor-level C# collection, parity tracker
2026-11) models the FZ-1A as a gain stage into a Face-style direct-coupled
pair on a 3 V rail with germanium PNPs, its Attack as input level plus the
pair's emitter pot, all values guessed. That is evidence the reduction is
defensible, not evidence for its values.

What the bench teardown shows, stage by stage (values as Coda reads them;
two reader corrections noted):

- **Rail and devices**: PNP germanium on a single AA — **1.5 V** — three
  2N2613/2N2614 (the 1962 FZ-1 proper: 2N270 trio on 3 V; commenters dispute
  the Motorola-vs-RCA date codes). Panel has two controls only — Volume and
  Attack, the latter translated "Fuzz".
- **Input stage**: 10n coupling cap (first bass cut) → 1M bleed to ground →
  **Q1 emitter-follower**, emitter straight to the rail, unity gain,
  impedance adaptation only → coupling electrolytic (20µF FZ-1, 1µF FZ1-A).
- **Saturation stage**: Q2 with its emitter **directly grounded** — no
  degeneration at all — into a high collector resistor (1.5k on the FZ-1,
  raised to 10k on the FZ1-A to compensate the lower rail). Base bias from
  an R4/R5/R6 chain with the **FUZZ pot wired as a variable resistor across
  R6**: clockwise, more base current, deeper hard saturation. (Reader
  reading puts R6 at 22k.) The gate is this bias sitting where the stage is
  almost off, and the drive crossing it — not an envelope gate, not diodes.
- **Output stage**: Q3, again emitter-grounded with a high collector
  resistor, saturating as well; **10n output coupling cap** — deliberately
  tiny, the bass cut lives here, and Coda notes a larger cap "really changes
  the character". The pedal shipped with a built-in cable into the amp, so
  the 10n series cap and the cable+amp capacitance were designed as a pair:
  the model must state a nominal assumed load (propose 1 nF into 1 M) and
  document the sensitivity. Volume pot shunts signal to ground; a reader
  puts that pot at 500k reverse audio.
- The version delta is one line: FZ-1 → FZ1-A = 3 V→1.5 V, 2N270→2N2614,
  20µF→1µF couplers, 1.5k→10k second collector. A second unit later is a
  parts swap, like the Muff versions.

Remaining value gaps to settle against Morin's compilation and the patent
figures at implementation: the full bias-chain resistor ladder (R4/R5/R6 +
pot values), Q1's collector load if any, and the coupling-cap complete list.

Planned model, as honest as each preceding layer:
- Q1's follower stamped as the real stage (its node equations are trivial —
  no reason to abstract it); Q2 and Q3 as house transistor junctions on the
  1.5 V rail, solved with the coupled bracketed Newton the Face module
  brings — this circuit wants it even more than the Face: Q2 driven into
  saturation and Q3 following it are exactly where the exponential
  collector law meets the rail. The gate emerges from bias, not from any
  envelope algorithm.
- Supply sag: one cell, no regulation; one state variable (rail droop under
  drawn current, recovering through an RC) so repeated hard hits sag and
  breathe. Declared design choice — the cell's internal resistance is not
  in the teardown.
- Tone knob: the pedal has no tone control (two knobs: Volume, Attack), and
  the patent's network is not in it. **Settled: Tone is dead at the stock
  caps** — OH-1/Face-precedent, with the equality witness. The sweep-cap
  idea now belongs to the Face's dropdown, where it is a real modded part;
  the Fizz Tune's caps are the pedal's voice and stay stock. (Its 10n +
  assumed 1 nF cable load remain stamped values, not a knob.)

Knob law: drive → FUZZ (bias across R6), tone → dead, level → VOL shunt pot.

Witnesses:
- Gating: a quiet note at high FUZZ stays small and near-clean; a loud note
  at the same setting squares hard — the harmonic ratio of the two is
  monotone in FUZZ (this test is the model's thesis).
- Starve: a train of loud bursts with rests shows measurable sag-then-
  recover burst-to-burst, converging back.
- Rail bound: with FUZZ at max the output plateau sits at the 1.5 V rail
  (in house volts: a stated fraction of the modelled rail), never above.
- Bass cut: 80 Hz vs 800 Hz at equal input shows the documented low-end
  starvation, and grows as the assumed cable load shrinks.
- Dead Tone: outputs equal at tone 0 and tone 1 (the OH-1 equality witness,
  reborn at 1.5 volts).
- Bound/finiteness/reset over ALL as usual.

The behaviour contract is fixed by the teardown; the only open value work is
the bias ladder. If Morin's compilation cannot pin it exactly, the ladder is
fitted to Coda's described behaviour (stage just off at minimum FUZZ, hard
saturation at maximum on 1.5 V) and declared fitted — the commit cannot
stall.

## Shared plumbing (one commit, before the three)

`Circuit` today carries `Option<cat::Cat>` and `Option<clone_drive::Circuit>`
plus the full TS machinery built even when unused. With five modules that
becomes an enum:

```rust
enum Bespoke { Cat(cat::Cat), Clone(...), Face(face::Face), Muff(muff::Muff), Fz1(fz1::Fz1) }
```

held as `Option<Bespoke>`, with `tune`/`tick` single match arms and the TS
path untouched. Structural only: the four TS variants stay bit-identical
(`ac.csv` + the clone bit-identity test), and the modules move out of `Circuit`
fields unchanged. Then per model: `controls.rs` (enum, `ALL`, `from_index`,
`from_number`, `label`, `inspiration`, naming-test tuple), `ui.rs`
(`Knob::label` branches; verify the settings model page and both dropdowns at
nine rows via the geometry witnesses — no exe launches), `tests/no_alloc.rs`
check its variant list, the root `README.md` sentence naming the dist models,
`nice-dist/README.md` (header inspired-by line and §Models and references),
`docs/plugin-inspiration.md` (table rows + family section), and the
attribution doc `nice-dist/docs/fuzz-faces.md` grown section by section in
the clone-circuit template (circuit basis and accuracy, what is
nominal/guessed, validation, sources, non-affiliation).

## IP posture (binding on every commit)

The house rule, restated here so no commit drifts from it: these are
independent projects **inspired by** historical circuits. Nothing may
suggest sponsorship, approval, endorsement, or a measured sonic match to any
manufacturer's unit. Concretely, per model commit:

- **No trademarks on the panel.** The UI speaks only `Shit Face / Small
  Bluff / Fizz Tune` (already trademark-evading, like BS808 and CAT). Real
  names appear only in `inspiration()` — the "inspired by" line — in the
  naming test, and in attribution documents, where they identify the
  reference hardware, nominally.
- **No schematic redistribution.** Values are facts transcribed for our own
  model; the docs link to the source documents and say explicitly that the
  originals are linked, not redistributed (the `clone-circuit.md` formula).
  No text, images or netlist files copied from any source into the repo.
- **Our words describe our model.** Module headers and docs state what our
  circuit does and what is nominal, guessed or fitted; agreement between our
  Rust and our Python reference "validates the implementation, not a
  particular hardware unit" — the existing sentence, reused.
- **No sonic-match or measurement claims.** No hardware was measured; the
  standard closing paragraph (`clone-circuit.md` §Inspiration and
  non-affiliation) closes the new attribution doc, and the root
  `docs/plugin-inspiration.md` table gains the three rows with their real
  sources named.
- **No third-party code.** The transistor solver, the modules and the
  Python references are written for this repo; prior published reductions
  (Cathode, R.G. Keen's analyses) informed the *approach* as cited
  literature, and no line of their code is incorporated — same sentence the
  clone doc writes about Chowdhury's thesis.

Touchpoints carrying the disclaimers: `nice-dist/README.md` header line and
§Models and references (extend the existing "inspired by …; no manufacturer
affiliation or endorsement is claimed" sentence with the three new pairs),
the root `README.md` line listing the dist models, the
`docs/plugin-inspiration.md` table + §Distortion family (new sub-entries),
and the new `nice-dist/docs/fuzz-faces.md`.

## Order of work

1. Plumbing: Bespoke refactor, bit-identical, existing gates green. (The
   Face's enums/parameters/settings/Step variants arrive with the Face
   commit, not here — the plumbing commit moves no behaviour.)
2. Small Bluff (values in hand — the straightforward one, and it lands the
   MFB junction-string reuse).
3. Shit Face (first transistor pair, the coupled-solver machinery, and the
   two per-model dropdowns with their fade-and-rebuild rule).
4. Fizz Tune (the 1.5 V design, last, on top of Face's solver).
5. Fleet: workspace/fmt/clippy both feature legs, `cargo xtask bundle` +
   `package-standalone`, strict-probe the three dist live slots, swap,
   hash-verify (rack may hold the CLAP — killing it is pre-authorized).

Each commit carries its module, its witnesses, its Python reference extension,
its labels, and its docs section; each stands alone green on `--features
standalone` as on the default leg.

## Decisions (settled 2026-12-20)

1. Panel labels: **Shit Face / Small Bluff / Fizz Tune** — the user's
   evasions, filed with pride beside BS808 and CAT. `inspiration()` keeps
   the true names; the README and docs name the sources as before.
2. Face tone: **both** — dead-zone and cap-sweep, as a per-model dropdown.
3. Face build: **both** — germanium and silicon, as a per-model dropdown.
4. Muff: American v3, Ram's-head differences noted, not modelled.
5. Fuzz-Tone: the **FZ1-A** (bench teardown, 1.5 V); the 1962 FZ-1 proper is
   the documented parts swap kept for later.
6. Fizz Tune's Tone: **dead** at the stock caps (OH-1 precedent, witness
   included). The sweep-cap idea lives on as the Face's dropdown, where a
   modded cap has physical meaning.

## Sources pinned during recon

- Big Muff Pi v3, full parts list + stage analysis:
  https://electrosmash.mas-effects.com/big-muff-pi-analysis.html
  (archive rescue of the original ElectroSmash article).
- R.G. Keen, *The Big Muff Page* — value cross-check, refetch at
  implementation (musicfromouter-space.net / mrotpc.com unreachable today).
- Fuzz Face history/design: https://en.wikipedia.org/wiki/Fuzz_Face ;
  schematic: Fuzz Central, http://fuzzcentral.ssguitar.com/fuzzface.php ;
  R.G. Keen, *Technology of the Fuzz Face*
  (http://www.geofex.com/Article_Folders/fuzzface/fffram.htm);
  https://fuzzface.net (both unreachable today; retry).
- Maestro FZ-1 history and transistor complements:
  https://en.wikipedia.org/wiki/Maestro_FZ-1_Fuzz-Tone
- Snoddy & Hobbs patent (the tone-network and gating claims):
  https://patents.google.com/patent/US3213181A/en (+ PDF).
- Cathode (Rikarin), *parity tracker* 2026-11 — precedent reduction of the
  FZ-1A (values declared guessed there):
  https://raw.githubusercontent.com/Rikarin/Cathode/master/docs/09-parity-tracker.md
- Coda Effects, *Vintage Maestro Fuzz-Tone FZ1-A (1966)* — bench teardown,
  stage-by-stage analysis, version deltas (confirmed 2026-12-20 via archive
  capture): https://www.coda-effects.com/2016/12/vintage-maestro-fuzz-tone-fz1-1966.html
  — its "to go further" links name David Morin's FZ1 schematic compilation
  and a Smallbear Electronics Fuzz-Tone post, both to pull at implementation.

### From the user's reference bundle (Gemini, 2026-12-19) - tier two

Not read at source tonight. Folded in above as *reported*, to verify during
the transcription steps. Its Big Muff and Face summaries agree with the
reached sources above. Two caveats earned: its Fuzz Face collector-resistor
claim contradicts its own embedded scans, and its thumbnail legends are OCR,
not evidence. The FZ1-A lead it named is now **confirmed** (see below) — the
link was right; my first check searched the blog's labels and missed a
date-archived post, and the "no Maestro posts" dismissal written into this
plan earlier was wrong. Leads from it still worth chasing at implementation:

- Rothstein Guitars — repair write-up of Vinnie Zummo's 1962 Maestro FZ-1,
  with a hand-drawn "original 1962 FZ-1 schematic" (rothsteinguitars.com;
  deep URL not resolved tonight, site live).
- diystompboxes threads: "Maestro FZ-1 transistors?" (topic 15953) and
  "maestro fuzztone (the satisfaction one)" (topic 34097 — the "Gez biasing
  notes" build thread). Bot-blocked tonight; retry with a browser session.
- A Fuzz Face analysis PDF (PNP Ge first-release focus) on Scribd
  (document 487378309) — unread tonight.
- The patent-schematic observation that common FZ-1 drawings drop a 470k and
  that some units carry Matsushita 2SB175 transistors (social-media sourced,
  lowest trust; check against the patent PDF).

## Implementation log

### 2026-12-21 — plumbing (`31bb74b`) and Small Bluff

The Bespoke refactor landed as `31bb74b` ("One circuit chooses its box instead
of wearing all of them"): `enum Circuit { Ts, Cat, Clone, Muff }` replaced the
`Option` fields; clone bit-identity and `ac.csv` witnesses proved the TS and
Clone paths moved untouched. Small Bluff is the commit in flight.

Corrections the build forced, recorded so the prose above reads as recon and
not as truth:

- **Tone stack**: the plan's "(4.7n/10n/1µF caps, 22k/47k)" first landed as a
  guessed three-capacitor bridge; a probe of its wiper transfer was monotone
  in the knob at 1 kHz — no scoop. The published two-path stack (4 n treble
  shunt + 22 k at the pot top, 10 n bass coupling at the bottom, 39 k wiper
  to ground, behind the clipping stage's 15k∥470k collector) dips exactly at
  the published corners and is what shipped. The 100 n coupling C13 is in
  front of the stack, not inside it.
- **Clip stage**: not the `feedback_voltage` object the plan guessed (that
  solver assumes a fixed Thevenin drive; here the cap's other side moves).
  `muff::ClipStage` solves `g·v − c − 2·IS·sinh((b−k·v)/NVT) = 0` by bracketed
  Newton with the trapezoidal companion inside the residual. Key physical
  point: at zero bias the pair's branch conductance is 2·IS/NVT (≈8.9 MΩ) and
  the series cap hides the stage behind it — that is *why* the published 26/30
  survive small signals, and the Python reference had to carry the same
  conductance to agree.
- **Booster pole**: the stamped 470k·470p gives 720 Hz, not the source's
  1.2 kHz (which folds in Cbe). Stamped at the parts, documented.
- **ac.csv regeneration**: Python 3.14 on Windows rewrote the LF CSV as CRLF
  and broke the Rust csv reader on the blank final row; the generator now
  pins `lineterminator='\n'` and `newline=''`.
- Witness floors are stated physics: the mute test asserts the declared
  `CONTACT` (0.1 Ω) pot floor against the declared ±3 V model rails, not an
  invented 1e-9.
- Sources that carried the values: electrosmash.mas-effects.com mirror
  (topology, gains, parts), ferguson.net Ge BOM (v3 resistor/capacitor
  complement), bigmuffpage.com versions page (v3 date/parts + Electrosmash
  summary). musicfromouter-space.net, geofex and fuzzface.net remained
  unreachable all session.

## Input pad (Shit Face) - implementation log

Requested as "a PAD toggle according to modern re-issues": a declared,
witnessed deviation, following the reissues' High/Low sensitivity switch
precedent, wired in front of C1 as an 8k2 series / 1k shunt L-pad
(Thevenin k = 1/9.2, z = 891 ohms). Pad-off reduces to the old code bit
for bit (k=1, z=0, division by 1+0*g exact).

Findings this leg produced, all fixed:

- **Newton's picoampere stop sat above the padded witness signal.** The
  AC witness drives 1e-7 V; through the pad the base node's whole AC
  current is ~2e-11 A, under the 1e-12 max-residual threshold, so the
  loop's entry test froze the nodes near the previous sample and the
  error was a third of the signal. Fixed as loop shape, not threshold
  size: a tick whose residual is not exactly nil takes at least one
  step, and the threshold keeps its meaning for the rest. Rust then
  matched the Python reference's pad rows (stamped there as the series
  RC companion y/(1+z*y)) to the witness tolerance.
- **The harmonics helper's window was 8.53 periods wide.** At 400 Hz on
  384k that leaks the fundamental into every harmonic bin; the leak
  floor (~0.005) was what the quiet-level build-comparison had been
  calling "near-indistinguishable". Window is now an integer 8 periods
  and the build test's bound was restated as the real physics (both
  builds under 2 % even-order at 1 mV, neither over 2.5x the other).
- The pad witness measures ~27x dimming (20-35x window 200-6k), not the
  divider's 9.2x, because the box's published few-hundred-ohm input Z
  joins the divider; the panel promise is written as ~-30 dB, which is
  what 27x is. The bass hole measures shallower with the pad in (C1
  charges through z + 1/Y instead of 1/Y alone).
- AC CSV grew an eighth field; only the nine new pad rows carry it and
  every older row's bytes are unchanged (verified by diff against the
  pre-change file).


## Fizz Tune leg (the ninth model)

The module landed whole: six-node leakage-biased Newton solve, folded output
chain, declared cell as a state variable, gate/fuzz/tone-dead/sag/bass/pad
witnesses, then the controls/ui/settings/dsp wiring and the pad witness's
Fz1 arm. The AC witness for model 8 then went on a hunt worth recording,
because it found one real error on each side of the wall:

- **The module's fold carried the cable's charge with the wrong sign.**
  `Fold::source` combined the output capacitor's history and the cable
  companion's through `escape/total` with opposite signs; substituting the
  folded plate and wiper into the capacitor's branch current shows both
  history terms push the far plate the same way. The closed form therefore
  disagreed with the module's own committed recursion wherever the cable's
  history moved — which is nowhere at rest (it is zero) and only 0.2% under
  audio signal, so every transient witness sailed past it. The AC witness
  could not. A z-domain statement of the module's own update laws, solved
  independently, agrees with the corrected module to ~1e-6.
- **The reference's rail row had the sag equation's right-hand side negated**
  and bilineared a pole the model relaxes explicitly per sample; it also
  stamped Q1's emitter-sum slope where the draw is the collector current.
  The corrected row, `(z-1)*RATE*0.15 + 1 + R*railloads` with collector
  slopes into the device columns, matches the live module to a few parts
  per million at 375 Hz. While fixing it, the leg also stepped on the
  reference's own shadowed `z` (the frequency variable rebound as the input
  series resistance three lines up) — renamed to `zin`, which is what made
  a mysteriously inert rail row honest again.
- **Linearity was exonerated by replica, twice over.** An exact Python
  replica of the recursion matched the Rust trajectory to 1e-12 before any
  of the above, and amplitude sweeps (1e-7..1e-5) showed the module-vs-matrix
  residual was amplitude-independent — circuit algebra, not the Newton
  threshold, which had taken an unearned blame earlier in the leg.
- CSV grew eighteen model-8 rows (nine bare, nine padded); rows 0-72 are
  byte-identical to the previous file (diff-verified). Timing witness joins
  the siblings': 1.66 us per sample at the hardest knob in release.
- Gates: nice-dist 61+43 tests green (3 timing witnesses ignored, all pass
  in release), clippy -D clean on all targets, workspace check clean with
  the x86-64-v3 RUSTFLAGS. Docs: fuzz-faces.md section (with the sources'
  limits and every declared value named), README model list/section/pad
  paragraphs, plugin-inspiration row, root README sentence.

## 2026-12-20 - panel honesty leg (27208e0)

- User ask: INPUT only where it counts, dead dials hidden, per-model
  tooltips on dials and INPUT. Found two dead dials, not one: the OH-1's
  tone (README: "Tone has no effect in OD-1 mode", fixed 18 nF low-pass
  per the 1980 service notes) alongside the Fizz Tune's.
- Knob::active + row rebuilt from active dials, centered, pitch kept
  (two dials at +/-130 fit are as far apart as three were at +/-260).
  Variant::wires_pad gates the INPUT field, its hover and its menu; the
  menu closes with the field if an undo'd model step takes the field
  away mid-menu (chords answer while menus are open). Pad parameter,
  settings numbering and preset picture untouched - choice rides on.
- Knob::hint(model) + pad_hint(model, pad): per-circuit tooltips, all
  copy checked against the module docs/witnesses before shipping; no
  trademarks beyond the existing inspiration table. New witnesses: pad
  field only on Face/Fz1; row never wears a dead dial, never fewer than
  two dials; every shown control has something to say. 64+43 green,
  clippy -D exit 0, fmt clean. Fleet NOT yet swapped (rack may be open;
  awaiting user).

## 2026-12-20 - silicon ships leg (TRANSISTOR field)

- User ask: make the Shit Face's germanium/silicon transistor build a panel
  dropdown. Build::SILICON loses its cfg(test); controls::Build joins Pad as
  the second declared pick; the Face reads the pick at construction, every
  other model bit-identically indifferent (the_build_choice_reaches_only_the_
  face mirrors the pad-routing witness).
- Touchpoints mirror the pad exactly: IntParam "build" (non-automatable,
  label round-trip), shared cell, publish, standalone seed, settings field
  (0-based like pad), Step::Build (every click its own act), capture/apply/
  default picture, param-id witness list now seven deep.
- Panel: TRANSISTOR field hangs under INPUT, NOT in the header chain - the
  corner witness's own generous arithmetic says a GERMANIUM box there reaches
  past the load icon's click box (284 vs 214 at the design size), so the
  measured row keeps its three fields. The band between the credit's line and
  the dial rings fits a field and little else (pill half is 12, the ring tops
  out at y_title-88 with the pitch-capped radius), so the caption rides
  beside the pill and the centre sits at y_title-55*fit;
  the_transistor_line_clears_the_credit_and_the_dials holds it, first witness
  of its kind to catch my geometry estimate wrong (I aimed for -54, then -100,
  before measuring).
- Panel honesty follows its own rule: the silicon reprint ships the 100 nF
  stock cap, so TONE's expression has no range left on that build
  (the_silicon_build_ships_where_the_germanium_tone_knob_ends - every silicon
  position bit-identical to the knob at nothing) and Knob::active now reads
  (model, build): the dial leaves the silicon Face's row like the other dead
  dials. Knob param, presets and host IDs unchanged; new build/pad fields
  missing read as first positions (README sentence amended to say so).
- 65+45 green, clippy -D exit 0, fmt clean; no_alloc leg now switches builds
  mid-block too. Fleet NOT swapped (rack state unknown).

## 2026-12-20 - the corner rides lighter (TRANSISTOR into the chain)

- User's own geometry answer to last leg's placement: move the field into
  the header line (A) and compact the icon cluster to make space (B) -
  cog stays exactly where the law puts it, space between icons halved.
- ICON_PITCH = 35 (family 28-on-42 -> this panel's 28-on-35, ink gap
  14 -> 7). Placement formula's anchor term takes the new pitch, so the
  redo holds its house position against the cog's target (witness holds
  the four-short stop to the bit) and the compaction happens left of the
  pair: undo/save/load step right, load's click box opens 21 design units.
- TRANSISTOR chains after INPUT with its caption above, a sibling again;
  the band witness retires with the placement it measured, and the corner
  witness's pill bounds tighten 10 -> 8 px/glyph (family metric is 7; the
  old bound over-bounded a four-field chain into failing a line that
  clears twice over in real ink - the tightening is stated in the witness
  comment, with the reason).
- 64+45 green, clippy -D, fmt clean. Fleet handoff from 75da057 is one
  commit stale now; re-copy on request.

## 2026-12-20 - the ledger learns the ring's fill and the solver's cost

- User's diagnosis question: bending a note on Shit Face at high oversampling
  sometimes cracks - suspect occasional block overruns the smoothed meters
  average away. Besides the solver stats, the stated main goal is the buffer
  fill at the end of the DSP chain: how close the chain came to feeding the
  device silence.
- Engine: per-slot windowed worst (recent/recent_since, one second, reopened
  by the block that proves the age), read as recent_worst(card) /
  graph_recent_worst, expiring with the same 250 ms freshness rule as a
  sample. Lifetime peak stays; this is the "lately" tense beside it.
- Transport: Monitor keeps the fill begin_block found (frames readable in the
  output ring), plus cushion(); Counters gain out_fill/out_worst/
  out_worst_at/out_cushion and note_output_fill, called from all three
  worker-path drains (cpal, ASIO Driver, jack). Window is 256 callbacks, aged
  on the transport's own block count, so a healed stall stops being quoted;
  a zero cushion means no monitor ever ran, which is a reader's cue to say
  nothing. Graphed road has no such ring and reports none.
- Face: newton answers the steps it paid (cap MAX_PASSES = 32, now published),
  Face counts ticks/steps/worst per window and spends them in take_solves;
  Dist smooths the windows into a ~0.5 s mean and a worst tick held 2 s, and
  the plugin says both on two hidden, non-automatable FloatParams ("Solver
  load"/"Solver peak"), normalized against the cap - the nested-width
  convention, with the crate's one `unsafe` stated at its door. Other models
  answer zero, which reads as silence.
- Rack: polls those names per card on a 250 ms beat (PUBLISHED_SOLVER_* and
  SOLVER_PASS_CAP beside the published widths), keeps the hardest card for
  the master, reads the ring through Runtime::output_fill; UiLoad stops
  weaving its own sentence and hands out UiLedger numbers instead.
- Layout: new gui/ledger.rs - Slots, one column per field reserved for its
  longest possible content, so digits move and the words beside them do not;
  the header load line and every row of the timing tooltips are drawn through
  it, left-aligned against the box edge, box height now per row count (the
  header box was clipping its last two lines before).
- Gates: nice-common 212+3 green (features ui,audio-io,asio-host; two new
  tests: the fill the block began with, the window's lowest), nice-dist
  67+47, nice-rack-engine 16+26, nice-rack 203. clippy -D clean, fmt clean.
  Fleet NOT built or swapped this leg.

## 2026-12-20 - the crack at the cap (why the meter stuck at 32)

- User's live A/B with last leg's telemetry: "without pad it peaks at like
  14, with pad it goes directly to 32", sticking seconds, audible spit on
  those same notes. First question was regression: replayed the pre-pad
  loop (62e0e07 worktree, lockstep A/B probes) and the two boxes agree to
  bit-identical nodes (gap 0.0e0) on the stalling tones - the pad did not
  cause this, it feeds the gate tones a ~891 ohm source that makes the
  Jacobian degenerate enough to expose it. The weakness is the module's
  own, from its first commit.
- Crawl anatomy, probe-proven: the shared-gain clamp gain =
  0.5/max|step| throttles ALL FOUR nodes to whatever the collector's
  legitimate ~0.9 V trapezoidal slew demands; once Q2 gates off mid-
  cutoff (collector at RAIL, emitter/collector residual rows equal and
  opposite) Newton is only linear - residual sheds 2-3% a pass - and the
  thirty-two step cap stops the tick mid-arithmetic. The nodes commit
  microseconds of current away from their equations about once a cycle:
  that IS the crack, and the meter's 2 s worst-hold is the stickiness.
  With the pad it is worse still: even the raw step grows the residual,
  the line search backtracks to x 2^-7 nearly every pass.
- The per-node half-volt leash (each node on its own 0.5 V, so a slewing
  collector stops holding settled nodes hostage) was implemented, measured
  and REJECTED: with the Jacobian near singular the leashed vector is no
  longer a descent direction, the backtracker throws ticks away at
  milliampere residuals, and a fuzz-0 whisper through the pad latched the
  box off - collector crept 4.71 -> 6.69 V, output read 8e-2 where the
  nodal reference wants silence. The shared clamp is the trust region
  that keeps the step inside the linearization; the leash breaks it.
- Fix is only the number: MAX_PASSES 32 -> 256, witness-driven. With the
  cap borrowed at a thousand, the measured tails - ge gate 1.2 kHz, line
  level through the pad, bend through the pad, at 384k and 768k - settle
  within 171 passes, none of twenty-one tones needed 256, run means
  never left 2.2. Exhaust-to-previous-solution is untouched as the
  residual safety; the old loop stays in the test module (newton_old,
  tick_old) so "it ran out" stays a measured claim.
- Rack travels with the pair: SOLVER_PASS_CAP 32.0 -> 256.0, peak column
  and tooltips widened for 3 digits. The constant and MAX_PASSES must
  ship together or every peak reads off by eight.
- Permanent witnesses: the_hard_tones_settle_inside_the_cap (three tones,
  no tick may run its steps out, the old capped loop must STILL exhaust
  on the gate note - honest about both halves);
  the_padded_box_never_latches_on_a_quiet_note (the rejected-leash probe
  promoted: fuzz-0 whisper through either input, 50 ms, nodes hold to
  1 mV, residuals to 1 nA). The budget witness grew a second leg: the
  pad's hardest drive at the 8x rate costs 0.61 us/tick against a 2.5 us
  budget (0.30 us/sample normal) - the marathons are rare enough to be
  rent-free.
- Gates: nice-dist 69+49, nice-rack 203, clippy -D both members, fmt
  clean, release budget witness run. Fleet rebuilt from the committed
  tree as Desktop\solver-cap-b2623f8: rack and dist together, one build
  so both halves agree on 256; checksums beside six artifacts, both
  exes smoke-tested at --list-devices.

## 2026-12-20 - the solver was right; the harness was lying

- The fix shipped green first time (4 failing tests, one honest
  convergence measurement, no solver change wanted), then the FLEET
  build turned into its own diagnosis. What the leashes were: a byte-
  identical pre-fix rack exe inside the post-fix bundle folder (it
  carried the 2-digit ledger string); a dist standalone exe that
  survived cargo clean -p and reappeared from target/release/deps with
  its old timestamp; and a bundle that copied an old dll despite
  reporting success. Defender's lnk{GUID}.tmp LNK1104 in %TEMP% poisoned
  link steps; redirecting TMP to target\linktmp cleared it on the first
  try, but the flake's residue is what the stale artifacts were made of.
- Two owner traps found the hard way: nice-rack.exe is owned by the
  nice-rack-standalone package (crates/standalone, [[bin]] name =
  "nice-rack"), not by -p nice-rack, and nice-dist-standalone.exe is a
  required-features bin - so the plugin builds never rebuilt either.
  Trust order proven on this box: content probes out of the binary (the
  ledger's "999 peak" literal settled fresh-vs-stale where hashes lied),
  clean-package rebuild reproduction (held for the CLAP/VST3 dlls, which
  reproduced their hashes exactly), then hashes - which prove nothing
  for exes, since /DEBUG embeds a PDB age that grows per relink. A
  handoff is verified when the probe says so, not when Finished says so.
- The cap's two numbers, rack and dist, ship as one artifact pair from
  one build in the same folder - which is exactly the discipline that
  caught this: the folder's rack half was one build behind its dist half
  until the probes said so.

## 2026-12-20 - the operator's 186 (256 was still a ceiling)

- Field report on solver-cap-b2623f8: padded, the meter reads up to 186
  and the crack is gone; unpadded it stays inside the old 32. Both
  readings are the fix behaving - 186 is exactly the population of
  ticks the old cap used to cut off mid-arithmetic, and the unpadded
  tones settle quadratically inside the low 40s. But the number said
  the cap's measured margin (lab worst 171) was a sample, not a tail.
- The tail, measured with the cap borrowed at 8192: fuzz x tone x level
  over a log frequency sweep, both rates, line into the pad and drive
  into the jack. The jack never asks for more than 42. The pad's
  marathons are rare and bimodal - four ticks in 3.6 s of sweeps, all
  in one fuzz-full setting near 117 Hz, each wanting over 1000, worst
  1173 - and they jumped from under 256 straight past 512: the first
  cap had been cutting exactly those ticks off (four exhausted per
  sweep in that region). Nothing reached even the borrowed cap.
- So: MAX_PASSES 2048 (1.7x the measured worst; 512 would still chop),
  rack's SOLVER_PASS_CAP travels with it, the ledger's peak column
  reserves four digits, and the budget witness's pad leg now drives
  the tail's own setting ([1.0 0.7 1.0]) - 0.42 us/tick, cheaper than
  the old leg's mean, because four marathons in millions of ticks are
  rent measured in the mean's rounding error. The witness story in the
  cap's doc says what was actually measured now, sample claims and all.
- Gates: 69+49 and 203 green, clippy -D, release budget witness by
  hand. Fleet rebuilt as solver-cap-2048-efcd460 (content probes only:
  the running rack had been locking its own build outputs - closing it
  released every stuck file).
- Loud tail, asked by the operator cracking a still-256 build by
  playing louder (explained on the spot: the >256 population, louder
  = more of it): amplitudes 3 to 14 V through pad and jack at the
  worst controls, cap borrowed at 16384. The tail SATURATES - pad
  worst 1173 at 3.0 V, 1259 at 4.5, then DOWN to 682-1033 from 6 to
  14 V (junctions steered hard leave the near-singular soft part
  behind); jack never asks past 175. Nothing, at any level, wanted
  2048. The cap's margin over the box's true worst demand is 1.6x and
  a reading of exactly 2048 is now a real alarm, not a likely event.

## 2026-12-20 late - the abandon: the bug that outlived every cap

- The operator cracked the 2048 build too, and this time the load
  path was verified first: the rack's cards come from absolute paths
  in nice-rack-settings.ron -> target\bundled\*.clap (the Desktop
  folders were never in the loop). The live pair WAS current, so the
  crack was real at 2048 - and the sine-tone model had no more
  answers, because loudness SATURATES the tail, it does not grow it.
- The music-shaped probe (seeded riff: saw attacks, decay, 15% scrap
  noise, random phrasing) found what sweeps could not. At pad 6V:
  worst 1348 steps, ZERO capped - and 4590 ticks per two seconds
  exiting above 100 uA of committed error. The pass meter had never
  been the whole truth: a tick can respect the cap and still commit
  the wrong numbers.
- The bug is the line search's veto in newton's tail: when eight
  halvings cannot improve, the loop RETURNED, committing the previous
  sample's nodes at whatever error the transient left behind. The
  line search is deterministic, so a point that refused its step
  refuses the identical step every following pass - the veto was
  standing still forever, thousands of samples a second under loud
  playing. The replay proved it: from the recorded warm starts,
  commit-instead-of-return converges EVERY tick to <1e-12 (worst
  1650 passes, 359 uphill commits inside one tick, no divergence).
- The repair is that commit, with the loop's doc rewritten to say
  why standing still is not an option. Tail re-measured after, cap
  borrowed at 8192: jack worst 180; pad 1323 of sine (3..14 V) and
  1486 of seeded music; every exit at the picoampere promise, zero
  cap hits. CAP STAYS 2048 - a third again over the deepest demand
  ever measured, with the population dense under 1500 and nothing
  above. The permanent witness
  `the_solver_commits_no_unsolved_sample_under_music` runs the
  seeded riff and asserts BOTH steps < cap AND exit residual < 1e-11
  on every tick - the test that would have caught this in week one.
- Cost, honestly: worst measured single tick ~820 us, and a brutal
  white-noise input packs ~22k passes (11.6 ms) into one 64-tick
  block. A marathon tick is an indivisible sub-millisecond stall;
  real playing is far milder than scrap-noise-per-sample, and the
  ring cushion is what absorbs what remains.
- Rack half, same evening: peak markers on every card's DSP bar, at
  the operator's ask - raw block load, house ballistics (instant
  catch, 1 s stick, fall, floored at the smoothed bar), RED once a
  block eats the whole budget. The ledger can now tell a CPU overrun
  (marker pinned red, solver peak calm) from a solver story from the
  stage. 207 rack tests green, clippy -D clean, IN card and master
  fed through the same code path.
## The cushion road (the field report that asked for frames, not seconds)

- The operator read the peak markers and reported the third story:
  solver numbers healthy, DSP peaks past half the frame budget,
  cracking beyond it. Correct solver, expensive arithmetic, and the
  graphed road - one ASIO device named both ways, the chain inside
  `bufferSwitch` - has no shock absorber: driver bookkeeping, DPC
  storms and solver marathons all spend one callback period, and any
  late visit is silence at the converter. The meter sees our span;
  the wind lives outside it. You cannot meter the wind. You can rig
  a sail.
- The transport grew a third road, owned by `nice-common` rather than
  the rack: `output_cushion`. On single-clock ASIO the settings page
  asks in BLOCKS instead of seconds - x1..x10, where x1 is the
  callback it always rode and x*m puts the chain on a thread of ours
  (TIME_CRITICAL, asked before a sample moves) with exactly m device
  blocks standing in the output ring. No Monitor, no resampler, no
  drift correction on this road: one clock reconciles nothing, the
  standing fill IS the latency, integer and chosen. A read-only
  Output latency row echoes the price: 64 frames at 48 kHz reads
  1.33 ms, x2 reads 2.67.
- The callback becomes a pure pump: silence until the ring stands at
  the chosen depth (pre-roll is not starvation and is never counted
  as one), then the queue's next frame; a dropout is only a dry
  ring, and the ledger's ring row now divides by the operator's own
  number. The capacity is an argument, not a guess - the worker's
  push-on-full is silent on every road, and a dropped frame would be
  a click INSIDE the cushion - so the ring is sized at 2x the cushion
  plus eight quanta: standing fill + a full stale-trim replay after
  a stall + a worker block + jitter, with margin. The witness fills
  the ring until it refuses and beats the worst burst by arithmetic.
  Freshness re-anchors to the cushion too: a stall's backlog skips to
  the present instead of replaying latency the dial does not show.
- The row is offered where the promise is kept and nowhere else: the
  eight apps whose transport forks in `audio_io::open` (rack + the
  seven standalones) show the dropdown; tuner and NAM, whose
  transports are their own, keep the elastic row and are never asked
  a question their app would ignore. The fork inside `open()` means
  the standalones honour the cushion without ever learning its name.
- Gates: nice-common 217 (+5 witnesses: pre-roll silence without
  blame, dropouts only when the cushion is gone, the never-full ring,
  the one-clock road probe, the page that swaps latency for cushion
  and echoes both prices), nice-rack 207, nice-plugin 32, every
  touched app's suite green, clippy -D and fmt clean across all
  twelve packages the change reaches.

## 2026-12-24 - the cut that pays in ones, and the tally that counts silences

- The cushion shipped with a measurement inside it that became a dial.
  Jack-fed, the Face settles in <=180 Newton passes; pad-fed, 1323
  on sine, 1486 on seeded riffs. The pad is not expensive arithmetic
  - it is two resistors: 891 ohms let the base's exponential
  modulate its own drive, and the same 891 give C1 a thirty-fold
  slower charging path, so the bias lags the playing and warm starts
  land further from the root. The headroom is wanted; the tax is
  that nothing in front of an exponential is free.
- The INPUT selector now reads 0 dB / -19 dB / -29 dB / PAD. The two
  cuts are the pad's own two numbers - a ninth, its bare divider,
  and a twenty-seventh, its measured dim into the Face at the mids -
  driven at ZERO output impedance, which the folded source pair
  spells as a scaled input and nothing else. Witnesses hold it
  exact: ratio equals share to better than a percent from 60 Hz to
  6 kHz (frequency-blind exactly where the pad is not), DC nodes
  unmoved, and the loud-note headroom witness now carries a third
  line - the same 10 mV note cannot tell which selector spent the
  dimming. History unmoved: PAD keeps its saved 1, cuts arrive as
  2 and 3, GUITAR and ASCII-hyphen texts still parse. A latent bug
  fell out on the way: the dropdown highlighted rows by the saved
  NUMBER, which only worked while the row table and the number
  table coincided; it reads its own list now.
- The cushion made the old question urgent: is the sail catching
  things? Frames were always counted (dropouts/gaps/overflows/
  stale) - how MUCH silence. The player's number is the TIMES: an
  xrun counter, one event per dry callback on every road - a
  graphed block whose input ran short, a worker block that drained
  its ring (the cushion counts the block at report time, so
  pre-roll silence is still never blamed), a driver-dropped block.
  It rides the END of the status sentence - title bar and hosted
  canvas line, one mouthful two mouths - padded to eight columns so
  the counter can count without shoving its own sentence sideways,
  and absent entirely with no transport open: no zero unearned.
- Gates: nice-common 217 (the pre-roll witness tallies one run per
  dry block however many frames it costs; the gap witness counts
  the block, not its four frames), nice-dist 72 lib / 75 standalone
  / 52 bin - new witnesses are the numeric-stability table and the
  exact shares at every frequency -, nice-rack 208 (the new one IS
  the fixed-width claim: 1 and 99,999,999 wear the same width),
  nice-plugin 32, clippy -D native + standalone clean, fmt clean.

## 2026-12-24 - nice-surg: the instruments before the ward

- The doctor question went four ways - a rack mode, a separate app, a
  library crate with the rack's cards as its first surface, a bench
  binary following the rack's serialized document - and the answer
  taken was the library first: a ratio claimed in a fuzz witness and a
  ratio drawn on a rack screen must be one number twice, not two
  numbers that happen to agree. Named `nice-surg` at the operator's
  steering, after the surgeon's tools and not after anybody's product.
- The crate is std-only by the pitch detector's rule and carries the
  whole-period law as its one design rule: a sine measured over a
  fraction of its period lies (this workspace has the scar - a
  published ninth read as a fifth), so `Tone` quantises to whole
  samples per period, paying rounding in hertz, and `Probe` sums only
  complete periods, retiring a period's slot as the window's next one
  reuses it - coherent by construction, running sums kept warm, the
  hot path allocation-free under the same counting-allocator witness
  `pitch` uses. `Harmonics` answers with thd/odd/even spelled the way
  the fuzz headroom witnesses spell them; `plan` lays out stops whose
  periods close and a level ladder of one constant ratio; `Impulse`
  catches a click to the sample. `db`/`gain` anchor at 1/9 = -19.085
  and 1/27 = -28.627, the selectors' own two numbers.
- The witnesses earned their keep during the writing, which is what
  they are for: the impulse tap had double-counted its crossing offset
  (the quiet-sample counter had already walked there), the phase
  witness nearly asserted a quarter-turn LATE as positive (it is the
  delay sign - negative, and that sign is what turns a phase plot into
  a latency readout), the seam witness nearly filled the same whole
  slice six times instead of walking it, and the author's arithmetic
  miscalculated 20*log10(27) as -28.634 when it is -28.627. The table
  the crate keeps: a declared tenth of third and twentieth of fifth
  arrive declared, and eight periods of crest followed by four of
  silence halve the answer to the sample bits.
- Registered where membership could go quiet: workspace members, the
  pre-commit clippy block, the pre-push suite line, the CI gate's
  clippy and test steps on both runners (no standalone twin - the
  crate declares no features, and an unknown feature is an error), and
  the planner's SUITES table, since a member no suite names does not
  get skipped, it gets the whole gate run instead. 16 witnesses green,
  clippy -D clean with and without the v3 flag (there is no engine
  under it to refuse the default), fmt clean, both hook scripts
  syntax-checked, gate.yml parsed.

## the ward: surg mode

- The lens hangs on the engine now: `PreparedRack` carries an
  `Audition` (`watching`/`feed`/`tap`, all `&self`), and the walk asks
  it around exactly one node's `process` — after the input trim and
  the cable-break, before the output trim — and never for a bypassed
  or paused card, because measuring the dry wire would report the
  routing, not the effect. Two witnesses in the engine's own file: the
  lens speaks at one mouth and no other (a ramp replaces the watched
  card's input and rides the line out; an idle lens changes nothing),
  and the bypass/pause refusal. `LiveAudio` gains the same passthrough
  as the wire meters, attach-before-install like its neighbours.
- `nice-rack/src/surg.rs` is the ward: a `Ward` that implements
  `Audition`, holds one `Mutex<Option<Session>>` of instruments, and
  publishes results into a fixed table of 24x5 slots of atomics — the
  road the meters ride. `watching` is two relaxed loads; everything
  else happens behind the lock the panel never holds while a block is
  running. Arming allocates (one probe per stop) and happens on the
  UI thread; every step after that runs through `Tone::retune`,
  `Probe::reset`, `Probe::read_into` and `Impulse::reset`, which the
  instrument crate now witnesses as allocation-free. A finished
  program lowers its own lens by state, so the card hears its wires
  again the block after its last step without anyone pressing Stop.
- What the witnesses caught on the way: a probe that watched aliased
  bins reported a dead straight line as sqrt(2) of distortion —
  `Probe::at` now clamps the orders to what fits under Nyquist and
  says so through `visible_orders`, and the ward takes its ratios
  over the watched bins only, because the spare tail of the reading
  array still carries the last stop's numbers. And a settle is four
  periods, not two seconds — the warm-up witness had to be rewritten
  to be shorter than the settle it tests, which is exactly the claim
  it makes.
- The ward rides every chain in `tick()` beside the wire table, and a
  chain rebuilt at a new rate retires the session rather than close
  periods of the wrong clock; the panel says so in amber. The GUI is
  one toolbar word (SURG, amber while a page, an aim or a session is
  up), a full-page panel in the settings page's idiom — chips for
  band/stops/ladder/click, the status line off the atomics, the
  rung-by-rung dB and THD table with `·` for unread and `—` for
  silent — and one canvas rule: while the aim is latched, the next
  card click wears the lens instead of opening its editor. Back
  lowers the lens; a card that leaves the rack takes the lens with it.
- The nice-plug `assert_process_allocs` law could not be witnessed
  inside nice-rack's own tests (two global allocators cannot join
  one), so the claim travels two ways: the instruments' hot paths are
  witnessed count-zero in `nice-surg`, and a live hosted rack crosses
  the plug assertion every block, which turns any allocating ward
  green-test-red on the spot.

## the phase switch: a meter's third hand

- The null-lane use case asked for a sign changer the operator can aim
  anywhere in the routing, and the rack had always kept its operations
  at terminals - trims live on meters, breaks live on stubs - so the
  inversion went to the same slot the trim's multiplier already rides:
  one bool in the engine's wire slot, folded into `WireLevels::gain`
  outside the sample loop, which makes flipping a lane's phase cost a
  block exactly what a gain of 1.0 costs, which is nothing.
- Per terminal, not per wire, because the user's word was that phase
  inversion is an operation, not a state: each end of a cable holds its
  own switch, both ends lit pass the truth, and where the flip happens
  is the operator's to choose. The rack remembers it keyed (card, side)
  beside the trims and the breaks, saves it to the file where the
  breaks live, restates it onto every chain, and Ctrl-Z takes it back
  like any other thing the operator did.
- The gesture is the middle button on a meter face - stub or opened
  track, card or jack - because the right hand's grammar was already
  full: wire breaks, meter bypasses, card pauses, and nothing had to
  be relearned. The readout says the operation as its own sign: the
  corner gains its `Ø`, one string for one state, printing alone at
  unity where the number falls blank. The stub itself first drew the
  inversion as a shape - the box flattened to a dash - and the user's
  verdict sent that back: the corner's `Ø` is already the whole
  sentence, and a stub with two shapes says one thing two ways.

## the canvas learns the idle hand

- Three gestures moved in one sitting, all of them the user's, all of
  them giving work to input that had none or had it badly. The wheel's
  bad habit was the sideways trip: a scroll over the rack threw the
  whole view left and right whether or not anyone meant to go there.
  The wheel now asks what stands under it - the stub, the opened track,
  or the corner readout, because the text field is the meter's and not
  the other way round - and a notch turns that wire's trim a tenth of a
  dB, the same number the drag turns and the corner prints. Over empty
  glass it keeps the one job it was good at, walking a rack taller than
  the window down the screen, and the sideways trip is gone.
- The trip belongs to the left button now, on the canvas itself: a
  press that grabs nothing - no card, no jack, no conversion circle,
  nothing in the toolbar's strip - holds the whole canvas and lets it
  travel from where the fingers already are, instead of steering by
  window edges like the card drag does. And a press that never travelled
  is a click on the canvas, so its twin within the same 350 ms the trim
  corner uses for its own double puts the view back at the rack's start.
- One witness, and it earned its keep before it passed: the first run
  failed on the `OUT` jack, because the legacy geometry clips a card
  that hangs off the right edge and the test's 496 px window hung the
  card well off it. `meter_under` was right and the testbed was too
  small - the same fact, stated as a bug in whichever one you trust.

## the circle that would not cut

- The lower-lane cables would not break, on either side, in every
  build tried - so the hit-test was lifted out of the structured
  canvas' paint into a `break_owner` that a test can hold, and the
  two-lane fork was asked point blank: card one and card two, input
  and output, middle of the run and both ends. Twelve clicks, twelve
  claimed wires, all green. The geometry was innocent twice over.
- What was guilty was a courtesy. Where the lanes differ in width the
  engine wires a conversion, and the conversion wears a circle seated
  at the middle of the short fork lead - exactly where a finger
  naturally points at a wire. The right button had always refused to
  break a wire under a circle, a rule written when circles only stood
  on long trunks nobody owned; on a 64 px lane lead the refused spot
  is the whole wire a person can see. Both roads now read the same
  way: the circle is a left-hand handle, and the right button cuts the
  cable beneath it, because the ring is drawn on the wire and not
  instead of it.
- The middle button learned the same lesson from the other side: the
  corner readout is the meter's own text, so the phase flip answers
  from it too. The wheel and the flip now ask the same question -
  `meter_under` - one definition of what it means to point at a meter.
- The screenshot said the real culprit at last, and it was neither the
  ring nor the geometry: `wire_open`, the one read behind the gap's
  drawing and the toggle's own memory, answered `not open` for every
  bypassed card and for every meter whose mirror was never born. The
  press claimed the wire and the rack recorded the break, and then the
  canvas was told the wire was whole - no gap, no amber, and every
  later right click opened the switch again into the same invisible
  state. It reads the mirror where one exists and the rack's record
  always behind it now, and a held break beside a bypassed card is
  seen, toggled, and true - which is what "held, not laundered" was
  always supposed to mean.
- And the operator overruled even that: "the problem is that the bypass
  is overriding." Right - a held-but-silent break is half a switch. The
  engine's contract flipped: bypass routes around the card's DSP and
  nothing else. The cable's trim, inversion and break belong to the
  wire, so they shape the dry route exactly as they shape the wet one;
  a bypassed card with a cut lead is silent, and the dry signal passes
  at the trim it was left at. The witness that had asserted the old
  courtesy ("bypass ignores the break") now asserts the new promise,
  and a new one plays the screenshot itself: wet at the trim, dry at
  the trim, silent under either break, whole again when the switches
  close. Only Pause excuses a trim, and it holds its arm silent
  anyway.
- The wheel overreach, ruled back: the operator never asked the wheel
  to walk the glass - the ask was a left press on empty ground dragging
  the canvas, in both directions. The wheel's fallback scroll is gone;
  over nothing it is silent, over a meter it trims, and that is the
  whole of it. The trip itself became a witnessed function,
  `canvas_drag`: the grab anchors the rack and the rack follows the
  pointer sideways and vertically at once, each direction clamped to
  where the content ends.
- The squeeze, ruled out: with a short window the rows used to compress
  from their 140 px of air down to 116 to cram the rack inside the
  band - a fitting rule written long before the canvas could be
  tripped, and the operator never asked the window to decide its
  layout. The spacing is now a property of the rack, not of the
  glass: fixed 140 px on both roads, witness included - the same
  three-lane fork framed tall and short keeps its air in both, and
  only `max_vertical` grows. What hangs below is drawn and clipped,
  not culled: the foot below the band is empty margin (the rack's
  words live in the title bar), so `visible` lets a card out whenever
  any part of it can still reach the drawable edge, and only the
  toolbar band above remains an edge nothing may cross. The question
  "did you deem clipping too expensive" has an honest answer: frost
  needs no permission for it - the framebuffer clips by itself - the
  old code simply never let a card reach the edge to be asked.
- The clipping then met the one thing that did live at the foot: the
  master IN/OUT meters and their numerals, which a hanging card walked
  straight across. The fix is an apron - an opaque band of the canvas'
  own colour drawn after every card, cable, stub and readout and
  before the meters ride up over it; frost draws at one z in call
  order, so the band is a scissor the canvas never had to own. Its
  line mirrors the hint text's clearance above the rack: the same
  18 px of air, once keeping the cards off the words that teach the
  drag, once keeping a clipped card off the words that name the
  meters. `visible` answers from the same line, so a card wholly
  behind the meters leaves the drawing and the clicks aimed at an
  unseen face with it.
- The apron then ate the master meters and walked the cables straight
  over the toolbar, and the reason was frost's own: every immediate draw
  is sorted by z before painting, so a mask that hides a card (z 0.1)
  must also hide the foot meters (z 0.05), and a mask under them cannot
  hide anything. Masks are dead; the clip moved to the source. Every
  shape the canvas paints now answers to a `Band` - floor at the apron
  line, ceil at the canvas top - and it answers in its own kind: a
  horizontal run whole or not at all, a riser cut to the glass, a box
  (card face, stub, meter track, every mark on it) drawn as the part of
  its height that survives, text standing only where its own line fits,
  circles gated to the whole. Cards, cables, stubs, meters, jacks and
  bypass detours alike, at both edges - and the clip asks before the
  click answers too, so no one toggles what the glass does not show.
  The band is `Geometry`'s own field, so both canvas roads carry it.
- And the band's rule corrected to the basic one the operator named:
  cull only what clipping leaves invisible. The first pass had `holds`
  - all-or-nothing - on cables, texts, marks, timing bars and corners,
  so a row an inch past the edge vanished instead of drawing the part
  the glass still saw. It is `sees` now: any overlap draws, only the
  wholly hidden leaves the frame - and the clicks answer the same
  overlap, so what is on the glass is on the mouse too.
- And the last whole-shape leaks closed after the operator's screenshot:
  a horizontal wire run is a box two px tall, so it answers the band as
  a box - clipped to the surviving height, culled only wholly gone - and
  the bypass polyline, the conversion pins and the corner's box clip the
  same way. The disc and the glyphs are frost's honest limits: no shape
  clips them, so they follow the rule's other half - whole whenever any
  part stands on the glass, gone only when the glass has them entirely.
- The screenshot's missing wire named the last culler: `visible` still
  kept the old all-or-nothing law at the top edge, so one pixel past
  the band deleted the card and the wire loop deleted its wiring -
  stubs left standing over a hole the width of a card. Fixed rows and
  a vertical trip made that edge reachable, so `visible` answers the
  band like every shape does: overlap keeps the card, its face, its
  wires and its clicks; only the wholly hidden leaves.
- The engine witness says it all: an inverted terminal hands its wire
  minus itself, the other end of the same cable keeps passing on, and
  both ends lit pass the truth - which is precisely the lane-pair
  arithmetic the null test will be built out of next, once the lens
  learns to aim at the IN and OUT jacks.
- And the last honest limits became honest clip instead: frost grew a
  real scissor for the shapes the source-side cut cannot reach. Every
  drawn variant of the frame carries a `clip` box now - the tilemap's
  view rect promoted to the whole enum - and `scissor_rect` cuts every
  box by it, so a glyph quad or a disc crossing the clip keeps the
  crossing to the pixel and a shape the clip empties leaves the frame
  whole. The canvas answers `push_clip(cx, cy, dx, dy)` / `pop_clip`,
  nested boxes intersecting and the stack draining with the frame, and
  a text block's clip rides every glyph it expands into. Committed in
  the engine alone (67c791e, five new witnesses). The rack hands it the
  band: a `banded(ctx, band, draw)` closure pushes the glass around the
  thirteen sites whose glyphs and discs could only be gated whole -
  IN/OUT names, io lines, card names, the × corner, the timing bars,
  the dB corner readout and field, the fork discs - and `sees` stays as
  the cheap cull in front of it, so the rule now holds at the pixel:
  clipped, never culled unless invisible.
- The run committed as a series, frost first: `67c791e` the clip stack,
  then `c736070` the instruments crate, `97cf336` the ward, `0e0fba1`
  the band at the source, `72b7ccf` the gestures, `0dd2cb5` the phase -
  each commit staged from hunk patches so the order compiles and gates
  green tip to tail (surg before the engine lens, band before the
  gestures that ride its glass, phase last because the wheel's meter
  answers its click). Not pushed. The rack exe built at 14:59 is this
  tree.
