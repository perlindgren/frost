//! Fizz Tune: inspired by the Gibson/Maestro Fuzz-Tone FZ1-A, the second
//! production run of the first fuzz ever sold. The parts and the published
//! behaviour come from third-party documents — the inventors' own patent
//! (US 3,213,181), a bench repair write-up of a 1966 FZ1-A (Coda Effects), a
//! traced repair log of a 1962 FZ-1 (Rothstein Guitars), and a schematic
//! compilation by David Morrin, all linked with their limits in
//! `docs/fuzz-faces.md`. Nothing of the original drawings is reproduced
//! here; this module is our own model.
//!
//! The circuit is three germanium PNP transistors on a single 1.5 V cell,
//! and the remarkable thing about it — the thing every source independently
//! insists on — is that none of its stages has a base bias network in the
//! ordinary sense. Q1 is a follower whose base leans on a 1M resistor to
//! ground; Q3's base bleeds through a 10k to ground; Q2's base chain drains
//! nearly everything the patent's (corrected to 470k per Morrin's traced
//! units, a declared reading) injection resistor supplies. With ideal
//! transistors every stage sits stone cold off, and the traced repair logs
//! say exactly that: the box "absolutely requires very leaky transistors."
//! The collector leakage of each stage *is* its bias. Q1's against its 1M
//! is even printed in the patent — a base at −1.5 V on a 3.1 V cell means
//! a microamp and a half walking through that megohm — and this module
//! declares its junctions' reverse saturation at that documented class.
//! The gate that made the box famous, quiet notes staying small and hard
//! notes exploding, is then not an algorithm here any more than it was in
//! the box: it is three stages being walked across their own exponential
//! curves by the note itself.
//!
//! The house wiring mirrors the originals about ground — they are PNP on a
//! negative rail; this module solves NPN-oriented junctions on a positive
//! one, the identical arithmetic the Shit Face module runs — so every
//! published voltage below reads as a magnitude. The netlist is the patent's
//! wearing the FZ1-A's published deltas: one 1.5 V cell where the FZ-1 had
//! two, 1µF coupling capacitors where it had 20µF, 10k for the second
//! collector resistor where it had 1.5k, and the 10n output capacitor the
//! bench teardown reads against the FZ-1's 3.3n. The 56k shunt across the
//! volume pot, the 50k attack pot bridging the 22k leg of Q2's base chain,
//! and the follower's 10k emitter resistor are patent parts, confirmed on
//! the traced boards.
//!
//! Three things here are declared, because no source states them plainly.
//! The devices: the FZ1-A's 2N2613/2N2614 pair runs on a declared
//! germanium table of its own — microamp-class junction saturation, which
//! germanium really is, and per-slot reverse leaks, because "very leaky
//! transistors" was never one current but each slot's own. Leakage is bias
//! here, so those leaks are the model's most fitted part. The cell: one AA
//! is one state variable, an internal resistance recovering through a time
//! constant, so hard strumming sags the rail and rests let it breathe; the
//! values are declared, not measured. And the load: the box shipped with a
//! built-in cable into an amplifier and its tiny 10n output capacitor was
//! designed to pair with that cable's capacitance — this model assumes 1 nF
//! into the plugin's usual 1M, which `docs/fuzz-faces.md` states in plain
//! words because the bass response rides on it.

use super::*;

const RAIL: f64 = 1.5; // one AA cell, the 1965 redesign's single battery
const LOAD: f64 = 1_000_000.0; // the external load every model assumes
const CABLE: f64 = 1e-9; // declared: the built-in cable's capacitance
const VOLUME: f64 = 500_000.0; // the volume pot, shunting the output
const SHUNT: f64 = 56_000.0; // its patent differentiator resistor, in parallel
const FUZZ: f64 = 50_000.0; // the attack pot, across the 22k leg
const BLEED: f64 = 1_000_000.0; // Q1's base to ground: the whole of its bias
const FIRST_LOAD: f64 = 10_000.0; // the follower's emitter resistor
const COUPLE: f64 = 1e-6; // 1 µF between stages (was 20 µF on 3 V)
const CHAIN_TOP: f64 = 2_200.0; // Q2's base chain, the leg never bridged
const CHAIN_TAP: f64 = 22_000.0; // the leg the FUZZ pot bridges
const INJECT: f64 = 470_000.0; // rail to Q2's base: the patent's temperature
// resistor, whose printed 470 Ω Morrin's traced units correct to 470k — the
// declared reading this model follows, stated in the attribution doc.
const SECOND_LOAD: f64 = 10_000.0; // Q2's collector, raised from 1.5k for 1.5 V
const THIRD_BLEED: f64 = 10_000.0; // Q3's base to ground: leakage sets its toe
const THIRD_LOAD: f64 = 10_000.0; // Q3's collector, the patent's 10k
const SERIES: f64 = 100_000.0; // the patent's input resistor, behind the jack
const INPUT_CAP: f64 = 10e-9; // C1: the first bass cut, per the teardown
const OUTPUT_CAP: f64 = 10e-9; // C4: deliberately tiny, the bass cut lives here
const CELL: f64 = 100.0; // declared cell resistance — see the header
const CELL_RECOVERY: f64 = 0.15; // declared: seconds for the cell to recover
/// The declared devices. Germanium surface-leakage transistors run junction
/// saturation currents in the microamp class — five orders above the
/// silicon table this plugin publishes for its op-amp boxes and two above
/// the sibling fuzz's fitted germanium pair, whose resistor-set bias cares
/// only weakly what `is` is as long as it lands the junctions near their
/// published volts. This box's bias IS the junction currents, so it declares
/// its own table: a microamp-class saturation for the 2N2613/2N2614 pair,
/// the beta's published ranges for those types, and per-slot reverse
/// leaks, because a repair log's "very leaky transistors, absolutely
/// required" was never one current but each slot's own hunt:
/// [`FIRST_LEAK`] parks the follower's base on its 1M at the patent's
/// documented fraction of the cell; [`SECOND_LEAK`] is nearly beside the
/// point since the 470k does that slot's biasing; and [`THIRD_LEAK`] is the
/// big one — six microamps across the third stage's 10k is what lifts its
/// base onto the exponential the whole box lives on, and it is exactly this
/// slot's transistor the old repair logs tell technicians to test for.
/// The second slot's `is` is the table's odd one out, and it has to be:
/// the patent prints that stage near cutoff, its collector a hair off the
/// rail, so the higher-beta half of the pair runs a resting current a
/// quarter of its neighbours'. Leakage is bias here, so these numbers are
/// the model's most fitted part, stated as such in the attribution doc.
const FIRST_IS: f64 = 2.0e-6;
const SECOND_IS: f64 = 0.8e-6;
const FIRST_LEAK: f64 = 0.7e-6;
const SECOND_LEAK: f64 = 0.5e-6;
const THIRD_LEAK: f64 = 6.0e-6;
const NVT: f64 = 0.025_85;

/// The pad, identical to the Shit Face module's: the sensitivity switch the
/// modern reissues of this kind of box carry, an 8k2 series, 1k shunt L-pad
/// in front of the input capacitor. Into the sibling box's published
/// few-hundred-ohm input that pad is a twenty-seventh; into this follower's
/// published megohm it is the divider and little else, a ninth.
const PAD_SERIES: f64 = 8_200.0;
const PAD_SHUNT: f64 = 1_000.0;

/// A capacitor's trapezoidal companion between two nodes, the same algebra
/// `Network` stamps and the Shit Face module keeps; small and explicit
/// because these nodes live in the Newton system rather than the matrix.
#[derive(Clone, Copy)]
struct Link {
    conductance: f64,
    history: f64,
}

impl Link {
    fn new(rate: f64, cap: f64) -> Self {
        Self {
            conductance: 2.0 * rate * cap,
            history: 0.0,
        }
    }
    /// Advance the companion one sample at the settled node pair: the new
    /// history is minus twice the step's charge plus the old history.
    fn commit(&mut self, from: f64, to: f64) {
        self.history = -2.0 * self.conductance * (from - to) - self.history;
    }
    /// Advance the companion of a capacitor in series with a resistor to
    /// ground — this box's output cable into its load. The pair is one
    /// branch through the intermediate node the load holds at the loop's
    /// own voltage, so it carries the divided current, and committing the
    /// bare pair instead writes history the loop will never carry: a slow
    /// lie that compounds once per sample.
    fn commit_series(&mut self, node: f64, resistance: f64) {
        let current =
            (self.conductance * node + self.history) / (1.0 + self.conductance * resistance);
        self.history -= 2.0 * current;
    }
}

/// One transistor in the house orientation, the Shit Face module's exact
/// Ebers-Moll shape: the house convention mirrors the historical drawings'
/// signs but keeps the arithmetic the sibling module already solves, so an
/// emitter sits at or near ground, a collector hangs from the rail through
/// its load, and a junction conducts when its base-side argument goes
/// positive. With the rail positive, the reverse-biased base-collector
/// junction of a stage leaks current *out* of the base terminal, into the
/// base's external resistors, at the reverse junction's own saturation
/// current — and in a box with no bias network that is the whole of the
/// engine: every resistor hanging off a base turns that leakage into the
/// stage's bias voltage. Where the Shit Face module derives its (much
/// smaller) reverse saturation from a published reverse beta, this module
/// declares it outright at the leaky class the repair logs insist on. The
/// ratio is inverted between the two boxes on purpose: the Face's bias
/// loop wants quiet junctions and this box would be dead without leaky
/// ones, and a junction leaky enough to bias the stages is also a poor
/// reverse transistor — which is half of why this box squares so hard.
#[derive(Clone, Copy)]
struct Junction {
    is: f64,
    beta: f64,
    nvt: f64,
    back: f64,
}

impl Junction {
    /// The published exponential with a clamp on its argument: the coupling
    /// capacitors can kick volts onto a base in one sub-sample, and an
    /// unguarded exponent is infinity. The clamp is there for Newton
    /// iterates that stray, never for a settled solution.
    fn exponential(self, v: f64) -> f64 {
        (v / self.nvt).clamp(-30.0, 26.0).exp()
    }
    /// Base and collector currents *entering* the transistor at those
    /// terminals, at the base-emitter and base-collector voltages. A
    /// reverse-biased collector makes the base current negative — out of
    /// the transistor, into the base's external resistor — which is the
    /// leakage the header describes.
    fn currents(self, vbe: f64, vbc: f64) -> (f64, f64) {
        let forward = self.exponential(vbe) - 1.0;
        let reverse = self.exponential(vbc) - 1.0;
        (
            self.is / self.beta * forward + self.back * reverse,
            self.is * (forward - reverse) - self.back * reverse,
        )
    }
    /// The fused evaluation the Newton path runs: base and collector
    /// currents *and* the Jacobian slopes, off one pair of exponentials
    /// where the split `currents` and `slopes` would each compute the same
    /// two. The arithmetic here is `currents`' and `slopes`' term for term,
    /// so a fused eval is bit-identical to the two at the same voltages —
    /// the `bit_identical` witness below holds it to exactly that.
    fn eval(self, vbe: f64, vbc: f64) -> (f64, f64, Slopes) {
        let forward_exp = self.exponential(vbe);
        let reverse_exp = self.exponential(vbc);
        let forward = forward_exp - 1.0;
        let reverse = reverse_exp - 1.0;
        (
            self.is / self.beta * forward + self.back * reverse,
            self.is * (forward - reverse) - self.back * reverse,
            Slopes {
                base_forward: self.is / self.beta * forward_exp / self.nvt,
                base_reverse: self.back * reverse_exp / self.nvt,
                collector_forward: self.is * forward_exp / self.nvt,
                collector_reverse: -(self.is + self.back) * reverse_exp / self.nvt,
            },
        )
    }
    /// How those currents move: each one's slope against the emitter-side
    /// and the collector-side junction voltage. The shipped solver reads the
    /// same slopes out of `eval`; this split form is the frozen reference the
    /// bit-identity witness checks `eval` against, so it lives only in tests.
    #[cfg(test)]
    fn slopes(self, vbe: f64, vbc: f64) -> Slopes {
        Slopes {
            base_forward: self.is / self.beta * self.exponential(vbe) / self.nvt,
            base_reverse: self.back * self.exponential(vbc) / self.nvt,
            collector_forward: self.is * self.exponential(vbe) / self.nvt,
            collector_reverse: -(self.is + self.back) * self.exponential(vbc) / self.nvt,
        }
    }
}

#[derive(Clone, Copy)]
struct Slopes {
    base_forward: f64,
    base_reverse: f64,
    collector_forward: f64,
    collector_reverse: f64,
}

#[derive(Clone)]
pub(super) struct Fz1 {
    rate: f64,
    fuzz: f64,
    level: f64,
    /// The pad as a source transformation, exactly as the Shit Face module
    /// keeps it: the input reaches C1 at `pad_share` of the jack's voltage,
    /// behind `pad_z` of source impedance. Guitar is one and zero, and the
    /// unpadded box runs the bit-identical arithmetic.
    pad_share: f64,
    pad_z: f64,
    input: Link,
    first: Link,
    second: Link,
    output: Link,
    cable: Link,
    // The last settled solution, the Newton system's first guess.
    base: f64,
    follower: f64,
    second_base: f64,
    second_collector: f64,
    third_base: f64,
    collector: f64,
    /// The cell: how far the rail is drooping. One state variable,
    /// declared — see the header.
    sag: f64,
}

impl Fz1 {
    pub(super) fn new(rate: f64, controls: [f64; 3], pad: Pad) -> Self {
        let (pad_share, pad_z) = match pad {
            Pad::Guitar => (1.0, 0.0),
            Pad::Pad => (
                PAD_SHUNT / (PAD_SERIES + PAD_SHUNT),
                PAD_SERIES * PAD_SHUNT / (PAD_SERIES + PAD_SHUNT),
            ),
        };
        let mut this = Self {
            rate,
            fuzz: 0.5,
            level: 0.5,
            pad_share,
            pad_z,
            input: Link::new(rate, INPUT_CAP),
            first: Link::new(rate, COUPLE),
            second: Link::new(rate, COUPLE),
            output: Link::new(rate, OUTPUT_CAP),
            cable: Link::new(rate, CABLE),
            base: 0.5,
            follower: 0.3,
            second_base: 0.05,
            second_collector: 1.4,
            third_base: 0.015,
            collector: 1.45,
            sag: 0.0,
        };
        this.tune(controls);
        // The box arrives already powered: with the capacitors open-circuit
        // the three stages have one DC operating point — leakage-biased, as
        // the sources insist — and the companions start charged to it. A
        // real box charges through its coupling network over a second of
        // swell; this model declines to wait that out and starts where it
        // ends.
        this.energise();
        this
    }

    /// One open-circuit Newton pass for the DC point — iterated once
    /// against the droop that point itself draws — then the capacitor
    /// companions are written to sit at it carrying no current. The second
    /// and third passes exist because a box that has been powered for a
    /// minute has already spent its resting draw on the cell: solving
    /// against a rail no real cell would hold leaves the droop gliding
    /// through every small-signal measurement for half a second as a slow
    /// gain drift, and a Fuzz-Tone arrives at neither.
    fn energise(&mut self) {
        let mut u = [
            self.base,
            self.follower,
            self.second_base,
            self.second_collector,
            self.third_base,
            self.collector,
        ];
        for _ in 0..3 {
            let mut context = self.dc();
            context.rail -= self.sag;
            newton(&context, &mut u);
            self.sag = (context.first.currents(u[0] - u[1], u[0] - context.rail).1
                + (context.rail - u[3]) * SECOND_LOAD.recip()
                + (context.rail - u[5]) * THIRD_LOAD.recip()
                + (context.rail - u[2]) * INJECT.recip())
                * CELL;
        }
        let [
            base,
            follower,
            second_base,
            second_collector,
            third_base,
            collector,
        ] = u;
        self.input.history = self.input.conductance * base;
        self.first.history = -self.first.conductance * (follower - second_base);
        self.second.history = -self.second.conductance * (second_collector - third_base);
        // The output capacitor blocks the collector's rest voltage from a
        // chain that rests at ground, and the cable's capacitor rests at
        // zero too: both companions hold their nodes' charge at zero
        // current.
        self.output.history = -self.output.conductance * collector;
        self.cable.history = 0.0;
        self.base = base;
        self.follower = follower;
        self.second_base = second_base;
        self.second_collector = second_collector;
        self.third_base = third_base;
        self.collector = collector;
    }

    pub(super) fn tune(&mut self, [fuzz, _tone, level]: [f64; 3]) {
        // The box has no tone control at all — the patent's tone network
        // never reached the production pedal — so this plugin's second knob
        // is dead here, the OH-1's precedent, witnessed below.
        self.fuzz = fuzz;
        self.level = level;
    }

    pub(super) fn tick(&mut self, x: f64) -> f64 {
        let context = self.context(self.pad_share * x, self.sag);
        let mut u = [
            self.base,
            self.follower,
            self.second_base,
            self.second_collector,
            self.third_base,
            self.collector,
        ];
        newton(&context, &mut u);

        // The output chain is resistor-and-capacitor only — the output
        // capacitor to the 56k shunt and the volume pot, the wiper facing
        // the assumed cable into the assumed load — so it folds to one
        // conductance and one source at the collector node, and the plate,
        // the wiper and the jack voltage read back in closed form.
        let fold = context.fold;
        let collector = u[5];
        let plate = fold.plate(collector);
        let wiper = fold.wiper(plate);
        let signal = fold.signal(wiper);

        // The cell gives back what it took: the droop chases the drawn
        // current through the declared recovery, clamped well short of a
        // rail nobody can drain that far. The draw is the sum of what the
        // rail feeds: the follower's own collector leg (it hangs straight
        // off the cell), the two collector loads, and the injection
        // resistor.
        let rail = context.rail;
        let drawn = context.first.currents(u[0] - u[1], u[0] - rail).1
            + (rail - u[3]) * SECOND_LOAD.recip()
            + (rail - u[5]) * THIRD_LOAD.recip()
            + (rail - u[2]) * INJECT.recip();
        self.sag = (self.sag + (drawn * CELL - self.sag) / (self.rate * CELL_RECOVERY))
            .clamp(-0.5 * RAIL, 0.5 * RAIL);

        // Commit the companions against the settled nodes. The pad's own
        // terminal commits the input capacitor: the divider's terminal
        // sags by the very current the capacitor carried, and with neither
        // pad nor patent resistor in the way this is the jack, exactly.
        let node =
            context.x - (self.pad_z + SERIES) * (context.in_g * (context.x - u[0]) + context.in_h);
        self.input.commit(node, u[0]);
        self.first.commit(u[1], u[2]);
        self.second.commit(u[3], u[4]);
        self.output.commit(collector, plate);
        self.cable.commit_series(wiper, LOAD);
        self.base = u[0];
        self.follower = u[1];
        self.second_base = u[2];
        self.second_collector = u[3];
        self.third_base = u[4];
        self.collector = u[5];
        signal
    }

    /// The open-circuit DC point: the same passives and devices, but every
    /// capacitor solved as an open circuit — which is the only honest DC
    /// world this box has. Solved with the companions live instead, their
    /// near-ohmic trapezoidal conductances would dwarf the microamp leakage
    /// that biases everything and pin the coupled nodes together; this was
    /// the first operating point this module ever found, and it was wrong.
    fn dc(&self) -> Context {
        let mut context = self.context(0.0, 0.0);
        context.in_g = 0.0;
        context.in_h = 0.0;
        context.couple_one = 0.0;
        context.one_h = 0.0;
        context.couple_two = 0.0;
        context.two_h = 0.0;
        // The output capacitor blocks the load chain from the collector's
        // rest voltage entirely.
        context.fold = Fold::BLOCKED;
        context
    }

    /// This sample's folded passives and devices: the pad's and the patent
    /// resistor's series algebra in front of the input capacitor, the FUZZ
    /// pot bridging its leg, and the rail drooped to wherever the cell has
    /// reached.
    fn context(&self, drive: f64, sag: f64) -> Context {
        let pot = (FUZZ * self.fuzz).max(CONTACT);
        let chain = CHAIN_TOP + CHAIN_TAP * pot / (CHAIN_TAP + pot);
        // The pad, if on, and the patent's input resistor are both in
        // series with the capacitor's companion: one bigger resistor, one
        // dimmer history, one quieter drive — and the six-node system
        // below never learns either exists.
        let z = self.pad_z + SERIES;
        let load = 1.0 + z * self.input.conductance;
        Context {
            x: drive,
            rail: RAIL - sag,
            in_g: self.input.conductance / load,
            in_h: self.input.history / load,
            bleed: BLEED.recip(),
            first_load: FIRST_LOAD.recip(),
            couple_one: self.first.conductance,
            one_h: self.first.history,
            chain: chain.recip(),
            inject: INJECT.recip(),
            second_load: SECOND_LOAD.recip(),
            couple_two: self.second.conductance,
            two_h: self.second.history,
            third_bleed: THIRD_BLEED.recip(),
            third_load: THIRD_LOAD.recip(),
            fold: Fold::new(
                &self.output,
                &self.cable,
                (VOLUME * (1.0 - self.level)).max(CONTACT).recip(),
                (VOLUME * self.level).max(CONTACT).recip(),
            ),
            first: Junction {
                is: FIRST_IS,
                beta: 85.0,
                nvt: NVT,
                back: FIRST_LEAK,
            },
            second: Junction {
                is: SECOND_IS,
                beta: 120.0,
                nvt: NVT,
                back: SECOND_LEAK,
            },
            third: Junction {
                is: FIRST_IS,
                beta: 85.0,
                nvt: NVT,
                back: THIRD_LEAK,
            },
        }
    }
}

/// The output chain folded: the output capacitor into the 56k shunt and the
/// pot's two legs, the wiper facing the assumed cable (a series capacitor-
/// companion and resistor — the pad's own exact fold) into the assumed
/// load. At the collector node the whole chain is `at` of conductance
/// against `-source` of history; `plate` and `wiper` read the chain back.
#[derive(Clone, Copy)]
struct Fold {
    at: f64,
    source: f64,
    plate_g: f64,
    plate_h: f64,
    top: f64,
    wiper_total: f64,
    /// The cable companion's history, scaled through the series brace: the
    /// Norton source the wiper sees, and the term the load voltage removes.
    history: f64,
    effective: f64,
}

impl Fold {
    /// The same chain seen as an open circuit: what the collector's DC
    /// world looks like through a blocking capacitor.
    const BLOCKED: Self = Self {
        at: 0.0,
        source: 0.0,
        plate_g: 0.0,
        plate_h: 0.0,
        top: 0.0,
        wiper_total: 1.0,
        history: 0.0,
        effective: 0.0,
    };

    fn new(cap: &Link, cable: &Link, top: f64, bottom: f64) -> Self {
        let g = cap.conductance;
        let brace = 1.0 + cable.conductance * LOAD;
        let effective = cable.conductance / brace;
        let history = cable.history / brace;
        let wiper_total = top + bottom + effective;
        // The plate's own load: the shunt, the pot's top leg, and that leg
        // minus what the wiper node feeds back into it.
        let escape = SHUNT.recip() + top - top * top / wiper_total;
        let total = g + escape;
        Self {
            at: g * escape / total,
            // Substituting the plate's and wiper's settled voltages into
            // the capacitor's branch current carries the cable's stored
            // charge onto the collector with the same sign the plate's
            // own history term carries: both of them push the capacitor's
            // far plate, and the collector current is what pays for it.
            source: -(cap.history * escape / total + g * top * history / (wiper_total * total)),
            plate_g: g / total,
            plate_h: (cap.history - top * history / wiper_total) / total,
            top,
            wiper_total,
            history,
            effective,
        }
    }
    fn plate(&self, collector: f64) -> f64 {
        self.plate_g * collector + self.plate_h
    }
    /// The wiper divides the plate's leg against the bottom leg, and the
    /// cable's Norton source subtracts from it: the load pulls the wiper
    /// the way its own stored charge points.
    fn wiper(&self, plate: f64) -> f64 {
        (self.top * plate - self.history) / self.wiper_total
    }
    fn signal(&self, wiper: f64) -> f64 {
        (self.effective * wiper + self.history) * LOAD
    }
}

/// One sample's worth of folded passives, handed to the residual and its
/// Jacobian so neither recomputes the pot algebra.
#[derive(Clone, Copy)]
struct Context {
    x: f64,
    rail: f64,
    in_g: f64,
    in_h: f64,
    bleed: f64,
    first_load: f64,
    couple_one: f64,
    one_h: f64,
    chain: f64,
    inject: f64,
    second_load: f64,
    couple_two: f64,
    two_h: f64,
    third_bleed: f64,
    third_load: f64,
    fold: Fold,
    first: Junction,
    second: Junction,
    third: Junction,
}

impl Context {
    /// The fused Newton evaluation: the residual vector `f` and the Jacobian
    /// `j` at the same node vector `u`, off one pass over the three
    /// junctions. This is `nodes` and `jacobian` composed — the same currents
    /// fill `f`, the same slopes fill `j` — but the junction exponentials are
    /// computed once and shared, where the split methods would each compute
    /// them. The `bit_identical` witness holds it to `nodes` plus `jacobian`
    /// exactly; the frozen reference below is what it is checked against.
    fn eval(&self, u: [f64; 6], f: &mut [f64; 6], j: &mut [[f64; 6]; 6]) -> f64 {
        let [
            base,
            follower,
            second_base,
            second_collector,
            third_base,
            collector,
        ] = u;
        let (q1_ib, q1_ic, q1) = self.first.eval(base - follower, base - self.rail);
        let (q2_ib, q2_ic, q2) = self
            .second
            .eval(second_base, second_base - second_collector);
        let (q3_ib, q3_ic, q3) = self.third.eval(third_base, third_base - collector);
        // The residual, exactly `nodes`.
        let in_flow = self.in_g * (self.x - base) + self.in_h;
        f[0] = -in_flow + q1_ib + base * self.bleed;
        f[1] = -(q1_ib + q1_ic)
            + follower * self.first_load
            + self.couple_one * (follower - second_base)
            + self.one_h;
        f[2] = self.couple_one * (second_base - follower) - self.one_h
            + second_base * self.chain
            + (second_base - self.rail) * self.inject
            + q2_ib;
        f[3] = q2_ic
            + (second_collector - self.rail) * self.second_load
            + self.couple_two * (second_collector - third_base)
            + self.two_h;
        f[4] = self.couple_two * (third_base - second_collector) - self.two_h
            + third_base * self.third_bleed
            + q3_ib;
        f[5] = q3_ic + (collector - self.rail) * self.third_load + self.fold.at * collector
            - self.fold.source;
        // The Jacobian, exactly `jacobian`.
        j[0] = [
            self.in_g + self.bleed + q1.base_forward + q1.base_reverse,
            -q1.base_forward,
            0.0,
            0.0,
            0.0,
            0.0,
        ];
        j[1] = [
            -(q1.base_forward + q1.base_reverse + q1.collector_forward + q1.collector_reverse),
            q1.base_forward + q1.collector_forward + self.first_load + self.couple_one,
            -self.couple_one,
            0.0,
            0.0,
            0.0,
        ];
        j[2] = [
            0.0,
            -self.couple_one,
            self.couple_one + self.chain + self.inject + q2.base_forward + q2.base_reverse,
            -q2.base_reverse,
            0.0,
            0.0,
        ];
        j[3] = [
            0.0,
            0.0,
            q2.collector_forward + q2.collector_reverse,
            self.second_load - q2.collector_reverse + self.couple_two,
            -self.couple_two,
            0.0,
        ];
        j[4] = [
            0.0,
            0.0,
            0.0,
            -self.couple_two,
            self.couple_two + self.third_bleed + q3.base_forward + q3.base_reverse,
            -q3.base_reverse,
        ];
        j[5] = [
            0.0,
            0.0,
            0.0,
            0.0,
            q3.collector_forward + q3.collector_reverse,
            self.third_load - q3.collector_reverse + self.fold.at,
        ];
        f.iter().fold(0.0f64, |a, e| a.max(e.abs()))
    }
    /// Worst absolute current imbalance across the six nodes, writing the
    /// residuals into `f`. The nodes, in order: Q1's base, Q1's emitter,
    /// Q2's base, Q2's collector, Q3's base, Q3's collector. The shipped
    /// solver fills `f` and `j` together in `eval`; this split form is the
    /// frozen reference the bit-identity witness checks `eval` against.
    #[cfg(test)]
    fn nodes(&self, u: [f64; 6], f: &mut [f64; 6]) -> f64 {
        let [
            base,
            follower,
            second_base,
            second_collector,
            third_base,
            collector,
        ] = u;
        let q1 = self.first.currents(base - follower, base - self.rail);
        let q2 = self
            .second
            .currents(second_base, second_base - second_collector);
        let q3 = self.third.currents(third_base, third_base - collector);
        let in_flow = self.in_g * (self.x - base) + self.in_h;
        f[0] = -in_flow + q1.0 + base * self.bleed;
        f[1] = -(q1.0 + q1.1)
            + follower * self.first_load
            + self.couple_one * (follower - second_base)
            + self.one_h;
        f[2] = self.couple_one * (second_base - follower) - self.one_h
            + second_base * self.chain
            + (second_base - self.rail) * self.inject
            + q2.0;
        f[3] = q2.1
            + (second_collector - self.rail) * self.second_load
            + self.couple_two * (second_collector - third_base)
            + self.two_h;
        f[4] = self.couple_two * (third_base - second_collector) - self.two_h
            + third_base * self.third_bleed
            + q3.0;
        f[5] = q3.1 + (collector - self.rail) * self.third_load + self.fold.at * collector
            - self.fold.source;
        f.iter().fold(0.0f64, |a, e| a.max(e.abs()))
    }

    /// The Jacobian alone, at the node vector `u`. The shipped solver reads
    /// the same entries out of `eval`; this split form is the frozen
    /// reference the bit-identity witness checks `eval` against, so it
    /// lives only in tests.
    #[cfg(test)]
    fn jacobian(&self, u: [f64; 6], j: &mut [[f64; 6]; 6]) {
        let [
            base,
            follower,
            second_base,
            second_collector,
            third_base,
            collector,
        ] = u;
        let q1 = self.first.slopes(base - follower, base - self.rail);
        let q2 = self
            .second
            .slopes(second_base, second_base - second_collector);
        let q3 = self.third.slopes(third_base, third_base - collector);
        // Q1's base: the input companion and the 1M bleed, and its own
        // junction — the bleed and the leakage are the whole of its bias.
        j[0] = [
            self.in_g + self.bleed + q1.base_forward + q1.base_reverse,
            -q1.base_forward,
            0.0,
            0.0,
            0.0,
            0.0,
        ];
        // Q1's emitter: its emitter current out through the transistor's
        // own two currents, the 10k to ground, and the first coupling
        // capacitor. The collector hangs off the rail, whose slope is
        // folded into the base's by the mirrored orientation.
        j[1] = [
            -(q1.base_forward + q1.base_reverse + q1.collector_forward + q1.collector_reverse),
            q1.base_forward + q1.collector_forward + self.first_load + self.couple_one,
            -self.couple_one,
            0.0,
            0.0,
            0.0,
        ];
        // Q2's base: the coupling capacitor, the chain to ground, the
        // injection from the rail, and its base current. The emitter is
        // the box's ground itself, so its junction voltages ride the base.
        j[2] = [
            0.0,
            -self.couple_one,
            self.couple_one + self.chain + self.inject + q2.base_forward + q2.base_reverse,
            -q2.base_reverse,
            0.0,
            0.0,
        ];
        // Q2's collector: its collector current, the 10k to the rail, and
        // the second coupling capacitor.
        j[3] = [
            0.0,
            0.0,
            q2.collector_forward + q2.collector_reverse,
            self.second_load - q2.collector_reverse + self.couple_two,
            -self.couple_two,
            0.0,
        ];
        // Q3's base: the coupling capacitor, the 10k bleed, and its base
        // current — the toe of the exponential the whole box lives on.
        j[4] = [
            0.0,
            0.0,
            0.0,
            -self.couple_two,
            self.couple_two + self.third_bleed + q3.base_forward + q3.base_reverse,
            -q3.base_reverse,
        ];
        // Q3's collector: its collector current, the 10k to the rail, and
        // the folded output chain, which follows this node at `at`.
        j[5] = [
            0.0,
            0.0,
            0.0,
            0.0,
            q3.collector_forward + q3.collector_reverse,
            self.third_load - q3.collector_reverse + self.fold.at,
        ];
    }
}

/// The damped Newton pass: no node may move further than half a volt at
/// once, and any step that grows the worst residual is halved until it
/// doesn't — the same shape the Shit Face module's pass has, including the
/// rule that a tick which moved anything takes at least one step, whatever
/// the picoampere threshold says about where it started.
///
/// The thirty-two is a time guard, not a bound the circuit computes: what
/// holds by construction is that every accepted step strictly decreases the
/// worst node mismatch and that a stalled pass exits early, so each sample
/// pays a bounded number of bounded passes. Measured at full drive, a
/// sample asks for two to four; a handful of samples after each hard edge
/// crawls through the guard in the zero-slope country around the clamped
/// exponentials, giving up a picoampere threshold it cannot reach while a
/// junction sits clamped — worse case a hundredth of a milliampere of
/// node mismatch, a millivolt or two on a collector, which the next
/// sample's warm start keeps from accumulating. Deepening the guard does
/// not fix that floor — a hundred and twenty-eight stalls at the same
/// place for four times the price — and no witness, output or otherwise,
/// can see the difference.
fn newton(context: &Context, u: &mut [f64; 6]) {
    let mut f = [0.0; 6];
    let mut j = [[0.0; 6]; 6];
    let mut residual = context.eval(*u, &mut f, &mut j);
    if residual == 0.0 {
        return;
    }
    for pass in 0..32 {
        if pass > 0 && residual < 1e-12 {
            break;
        }
        // The residual and the Jacobian are one evaluation at the current
        // u — the initial eval above, or the accepted trial's eval below,
        // whichever put u here — so the pass pays for one sweep of the
        // junction exponentials where the split `nodes` plus `jacobian`
        // paid two. `solve6` consumes `j`, but an accepted trial's eval
        // replaces it before the next pass reads it again.
        let rhs = [-f[0], -f[1], -f[2], -f[3], -f[4], -f[5]];
        let Some(step) = solve6(&mut j, rhs) else {
            break;
        };
        // A step with an infinite component would scale by zero gain to
        // exactly NaN, and every comparison below would silently admit it.
        if !step.iter().all(|s| s.is_finite()) {
            break;
        }
        let mut gain = (0.5 / step.iter().map(|s| s.abs()).fold(1e-9, f64::max)).min(1.0);
        let mut trial = *u;
        let mut best = [0.0; 6];
        let mut best_j = [[0.0; 6]; 6];
        for slot in 0..6 {
            trial[slot] = u[slot] + gain * step[slot];
        }
        let mut improved = context.eval(trial, &mut best, &mut best_j);
        for _ in 0..8 {
            if improved <= residual {
                break;
            }
            gain *= 0.5;
            for slot in 0..6 {
                trial[slot] = u[slot] + gain * step[slot];
            }
            improved = context.eval(trial, &mut best, &mut best_j);
        }
        // NaN fails `improved <= residual` at every one of the halvings
        // above, and a plain `improved > residual` would then be false of
        // it too — the poison would be accepted. Tested explicitly, the
        // guard says "only a proven decrease is a step".
        if improved > residual || improved.is_nan() {
            break;
        }
        *u = trial;
        // The trial's residuals and slopes are this point's; carrying the
        // previous point's forward would send the next step's right-hand
        // side stale, and the pass would wander instead of converging.
        f = best;
        j = best_j;
        residual = improved;
    }
}

/// A 6×6 linear solve by Gauss-Jordan with partial pivoting; `None` on a
/// pivot small enough that the system has gone singular.
fn solve6(a: &mut [[f64; 6]; 6], b: [f64; 6]) -> Option<[f64; 6]> {
    let mut x = b;
    for column in 0..6 {
        let mut pivot = column;
        for row in column + 1..6 {
            if a[row][column].abs() > a[pivot][column].abs() {
                pivot = row;
            }
        }
        if a[pivot][column].abs() < 1e-15 {
            return None;
        }
        a.swap(column, pivot);
        x.swap(column, pivot);
        let inverse = a[column][column].recip();
        for value in a[column].iter_mut() {
            *value *= inverse;
        }
        x[column] *= inverse;
        for row in 0..6 {
            if row != column && a[row][column] != 0.0 {
                let factor = a[row][column];
                for slot in 0..6 {
                    a[row][slot] -= factor * a[column][slot];
                }
                x[row] -= factor * x[column];
            }
        }
    }
    Some(x)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Small-signal gain at one frequency, measured over a whole number of
    /// periods of the very tone being ticked — the leak-free rule the
    /// harmonics helper below keeps, which this helper first forgot: with a
    /// partial period at the window's edges, leakage turned this box's
    /// published ninth into a fifth in the witness, and its bass cut
    /// inside-out. The tone is quantised to a whole number of samples per
    /// period rather than the window to a whole number of approximate ones,
    /// a hertz or two off the asked-for frequency.
    fn gain(controls: [f64; 3], pad: Pad, frequency: f64) -> f64 {
        let mut fuzz = Fz1::new(384_000.0, controls, pad);
        let period = (384_000.0 / frequency).round() as usize;
        let cycles = (16_384 / period).max(2);
        let window = period * cycles;
        let (mut re, mut im) = (0.0, 0.0);
        for i in 0..window * 2 {
            let phase = std::f64::consts::TAU * i as f64 / period as f64;
            let y = fuzz.tick(1e-4 * phase.cos());
            if i >= window {
                re += y * phase.cos();
                im -= y * phase.sin();
            }
        }
        re.hypot(im) * 2.0 / window as f64 / 1e-4
    }

    /// The fundamental's amplitude and the odd and even harmonic
    /// amplitudes relative to it, at one knob setting and one input level,
    /// measured through a window of a whole number of periods — the
    /// leak-free rule the gain helper shares. The fundamental is reported
    /// outright because this box has settings that are legitimately almost
    /// silent — the starved end of the FUZZ pot — and a silent box is a
    /// ratio of zero over zero, not a flat-sounding one: witnesses about
    /// ratios must be read alongside the level, and one below says so.
    fn harmonics(controls: [f64; 3], amplitude: f64) -> (f64, f64, f64) {
        let mut fuzz = Fz1::new(384_000.0, controls, Pad::Guitar);
        let mut re = [0.0; 3];
        let mut im = [0.0; 3];
        for i in 0..16_384 {
            let phase = std::f64::consts::TAU * 400.0 * i as f64 / 384_000.0;
            let y = fuzz.tick(amplitude * phase.sin());
            if i >= 16_384 - 7_680 {
                for (order, slot) in [1.0, 2.0, 3.0].into_iter().zip(0..3) {
                    re[slot] += y * (phase * order).cos();
                    im[slot] -= y * (phase * order).sin();
                }
            }
        }
        let magnitude = |slot: usize| re[slot].hypot(im[slot]) * 2.0 / 7_680.0;
        let fundamental = magnitude(0).max(1e-30);
        (
            fundamental,
            magnitude(1) / fundamental,
            magnitude(2) / fundamental,
        )
    }

    #[test]
    fn the_box_arrives_where_its_leaky_transistors_leave_it() {
        let fuzz = Fz1::new(384_000.0, [0.5, 0.5, 0.7], Pad::Guitar);
        // Every node inside the rails, and the output capacitor's rest
        // charge means the jack rests at zero.
        for node in [
            fuzz.base,
            fuzz.follower,
            fuzz.second_base,
            fuzz.second_collector,
            fuzz.third_base,
            fuzz.collector,
        ] {
            assert!(node > 0.0 && node < RAIL, "{node} is outside the cell");
        }
        // The follower's leakage-parked base: the patent prints its Q1 base
        // below mid-cell on the two-cell box, and a declared leakage on a
        // half-sized cell parks ours in the lower third — a leakage-biased
        // follower keeps its headroom above its base, which is where this
        // cell's entire rail is.
        assert!(
            fuzz.base > 0.15 * RAIL && fuzz.base < 0.75 * RAIL,
            "base at {}",
            fuzz.base
        );
        // And the patent's other printed point: the second stage near
        // cutoff, its collector close to the rail.
        assert!(
            fuzz.second_collector > 0.9 * RAIL,
            "second collector at {}",
            fuzz.second_collector
        );
        // None of it came from a bias ladder. Every stage carries current it
        // could only get from its own leakage — which is what the traced
        // repair logs say the box requires.
        let context = fuzz.context(0.0, fuzz.sag);
        let u = [
            fuzz.base,
            fuzz.follower,
            fuzz.second_base,
            fuzz.second_collector,
            fuzz.third_base,
            fuzz.collector,
        ];
        let q1 = context.first.currents(u[0] - u[1], u[0] - context.rail);
        let q2 = context.second.currents(u[2], u[2] - u[3]);
        let q3 = context.third.currents(u[4], u[4] - u[5]);
        assert!(q1.0 + q1.1 > 1e-6, "the follower carries nothing");
        assert!(q2.0 + q2.1 > 1e-7, "the second stage carries nothing");
        assert!(q3.0 + q3.1 > 1e-7, "the third stage carries nothing");
        // The residual at rest is a solver artifact, not a node fighting.
        let mut f = [0.0; 6];
        assert!(context.nodes(u, &mut f) < 1e-9);
    }

    #[test]
    fn a_quiet_note_stays_quiet_and_a_loud_note_fuzzes() {
        // The thesis of the box, at one knob setting: the same FUZZ that
        // leaves a whisper nearly linear turns a shout into a third-heavy
        // square — because the bias rides the junction toe and the note
        // itself walks it. This is the gate, emerging, not scripted: the
        // shout also gets through an order of magnitude better, which is
        // what a gate is.
        for fuzz in [0.4, 0.7, 1.0] {
            let (quiet_level, _, quiet_odd) = harmonics([fuzz, 0.5, 0.9], 1e-3);
            let (loud_level, _, loud_odd) = harmonics([fuzz, 0.5, 0.9], 0.1);
            assert!(
                quiet_odd < 0.12,
                "fuzz {fuzz}: the whisper was already squared: {quiet_odd}"
            );
            assert!(
                loud_odd > 0.15,
                "fuzz {fuzz}: the shout stayed clean: {loud_odd}"
            );
            assert!(
                loud_level > 10.0 * quiet_level,
                "fuzz {fuzz}: no gate, shout {loud_level} against whisper {quiet_level}"
            );
        }
    }

    #[test]
    fn the_fuzz_pot_walks_the_bias_monotonically() {
        // From a quarter turn up, harder settings only ever square harder;
        // the starved end below them is quiet by construction — the pot
        // bridges Q2's chain leg, and unwedged the stage starves. Which is
        // half the gate: this box's volume knob never muted it, its fuzz
        // knob could nearly.
        let shout = |fuzz| harmonics([fuzz, 0.5, 0.9], 0.05);
        let mut previous = 0.0;
        for fuzz in [0.25, 0.5, 0.75, 1.0] {
            let odd = shout(fuzz).2;
            assert!(
                odd >= 0.8 * previous,
                "fuzz {fuzz} squared less than before: {odd} vs {previous}"
            );
            previous = odd;
        }
        // And the hard end really squares: third well above a tenth.
        assert!(shout(1.0).2 > 0.1, "{}", shout(1.0).2);
        // And the starved end really is quiet: the same shout gets barely
        // a fourth of the fundamental through a starved chain as at full
        // FUZZ. The real box's repair notes agree the position is merely
        // quiet, never silent: the 470k still feeds that base.
        let (starved, _, _) = shout(0.0);
        let (fed, _, _) = shout(1.0);
        assert!(
            starved < 0.25 * fed,
            "the starved chain still passed {starved} against {fed}"
        );
    }

    #[test]
    fn the_plateau_never_breaches_the_cell() {
        let mut fuzz = Fz1::new(384_000.0, [1.0, 0.5, 1.0], Pad::Guitar);
        // Two kilohertz, where the tiny output capacitor still lets a
        // plateau stand: the box's documented thinness lives below this,
        // and its square lives at exactly this kind of note. Let the
        // coupling network settle around the tone before judging it.
        for i in 0..76_800 {
            let phase = std::f64::consts::TAU * 2_000.0 * i as f64 / 384_000.0;
            assert!(fuzz.tick(0.3 * phase.sin()).is_finite());
        }
        let mut peak = 0.0f64;
        let mut snap = 0.0f64;
        let mut previous = 0.0f64;
        let samples = 18_432; // ninety-six whole periods
        for i in 0..samples {
            let phase = std::f64::consts::TAU * 2_000.0 * i as f64 / 384_000.0;
            let y = fuzz.tick(0.3 * phase.sin());
            if i > 0 {
                snap = snap.max((y - previous).abs());
            }
            previous = y;
            peak = peak.max(y.abs());
        }
        // No diode, no rail clamp, nothing but charge: the hard ceiling is
        // what the interstage capacitor can kick — a full cell's swing
        // shared with the collector's own capacitances, never quite two
        // cells' worth. A plateau that outran even that would be a solver
        // failure, not a Fuzz-Tone.
        assert!(peak < 2.0 * RAIL, "the plateau outran the cell: {peak}");
        assert!(peak > 0.05, "the box is too quiet to square: {peak}");
        // Squared off means edges a sine cannot make: this note's own
        // slope at this frequency is three hundredths of its peak per
        // sample, and the clipping stages owe the witness an edge two
        // orders steeper than the waveform's own gentlest ask — the
        // transition snap every Fuzz-Tone recording has.
        assert!(
            snap > 0.3 * peak,
            "no hard edge: one sample ever moved {snap}, peak was {peak}"
        );
    }

    #[test]
    fn the_bass_starves_at_the_caps_that_make_the_tone() {
        // 10n into the 56k-and-pot load, the 1µF interstage capacitors, and
        // the assumed cable: the design's documented starvation an octave
        // and a half down, with the upper mids the surviving voice.
        let at = |f| gain([0.7, 0.5, 1.0], Pad::Guitar, f);
        let (low, mid) = (at(80.0), at(800.0));
        assert!(
            low < 0.5 * mid,
            "80 Hz at {low} against 800 at {mid}: no starvation"
        );
        assert!(at(2_500.0) > mid, "the tone lives nowhere");
    }

    #[test]
    fn loud_bursts_sag_the_cell_and_rests_let_it_breathe() {
        let mut fuzz = Fz1::new(384_000.0, [1.0, 0.5, 1.0], Pad::Guitar);
        let mut burst_peaks = Vec::new();
        for burst in 0..6 {
            let mut peak = 0.0f64;
            for i in 0..19_200 {
                let phase = std::f64::consts::TAU * 200.0 * i as f64 / 384_000.0;
                peak = peak.max(fuzz.tick(0.3 * phase.sin()).abs());
            }
            burst_peaks.push(peak);
            if burst < 5 {
                for _ in 0..3_840 {
                    let _ = fuzz.tick(0.0);
                }
            }
        }
        // The first strum is the loudest, and the cell droops measurably
        // under repeated hits with only a blink of rest between.
        assert!(
            burst_peaks[0] > burst_peaks[5] * 1.005,
            "no sag in six bursts: {burst_peaks:?}"
        );
        // And a long rest brings it back.
        for _ in 0..192_000 {
            let _ = fuzz.tick(0.0);
        }
        let mut peak = 0.0f64;
        for i in 0..19_200 {
            let phase = std::f64::consts::TAU * 200.0 * i as f64 / 384_000.0;
            peak = peak.max(fuzz.tick(0.3 * phase.sin()).abs());
        }
        assert!(
            peak > burst_peaks[5] * 1.002,
            "the cell never recovered: {peak} after resting"
        );
    }

    #[test]
    fn the_tone_knob_moves_nothing_the_pedal_never_had() {
        // The patent's tone network never reached the production box, and
        // this plugin's second knob is bound to do nothing here — the
        // OH-1's dead-tone witness, reborn at 1.5 volts: bit for bit.
        let mut low = Fz1::new(384_000.0, [0.7, 0.0, 0.8], Pad::Guitar);
        let mut high = Fz1::new(384_000.0, [0.7, 1.0, 0.8], Pad::Guitar);
        for i in 0..7_680 {
            let phase = std::f64::consts::TAU * 300.0 * i as f64 / 384_000.0;
            let x = 0.02 * phase.sin();
            assert_eq!(low.tick(x).to_bits(), high.tick(x).to_bits(), "{i}");
        }
    }

    #[test]
    fn the_pad_is_the_divider_the_megohm_input_allows() {
        // Into the sibling box's few-hundred-ohm input the same pad is a
        // twenty-seventh; into the follower's published megohm it is the
        // divider and little else: a ninth. And the selector's DC blindness
        // holds here too — C1 blocks the pad from every junction in the box.
        let at = |pad, f| gain([0.7, 0.5, 1.0], pad, f);
        for f in [300.0, 1_000.0, 3_000.0] {
            let dimmed = at(Pad::Guitar, f) / at(Pad::Pad, f);
            assert!(
                dimmed > 8.0 && dimmed < 10.5,
                "{f}: dimmed by {dimmed}, asked for a ninth"
            );
        }
        let mut guitar = Fz1::new(384_000.0, [0.7, 0.5, 0.9], Pad::Guitar);
        let mut padded = Fz1::new(384_000.0, [0.7, 0.5, 0.9], Pad::Pad);
        for _ in 0..38_400 {
            let a = guitar.tick(0.0);
            let b = padded.tick(0.0);
            assert!(a.abs() < 1e-6 && b.abs() < 1e-6);
        }
        // C1 blocks the pad from every junction in the box, and the two
        // selectors' DC states agree — to within the solver's last bits,
        // which is as far as arithmetic travels once the folded source
        // pair's rounding differs between a 100k and a 100k-and-891
        // series leg. Bit-for-bit equality was this witness's first ask
        // and a rounding artifact it fell to; the physical claim is that
        // no node moved in any way a component could notice.
        for (guitar, padded) in [
            (guitar.base, padded.base),
            (guitar.follower, padded.follower),
            (guitar.second_base, padded.second_base),
            (guitar.second_collector, padded.second_collector),
            (guitar.third_base, padded.third_base),
            (guitar.collector, padded.collector),
        ] {
            assert!((guitar - padded).abs() < 1e-12, "{guitar} against {padded}");
        }
    }

    #[test]
    fn the_level_knob_shunts_the_output_like_the_volume_pot_does() {
        let quiet = gain([0.7, 0.5, 0.0], Pad::Guitar, 1_000.0);
        let loud = gain([0.7, 0.5, 1.0], Pad::Guitar, 1_000.0);
        assert!(quiet < 0.02 * loud, "{quiet} against {loud}");
        // Wide open this is a live gain stage, not a pad: the historical
        // box drove an amplifier's input from a guitar's own wrist.
        assert!(
            loud > 1.0,
            "wide open the box should at least swing: {loud}"
        );
    }

    #[test]
    fn finite_inputs_stay_finite_and_silence_keeps_silence() {
        for controls in [
            [0.0, 0.0, 0.0],
            [1.0, 1.0, 1.0],
            [0.5, 0.5, 0.0],
            [1.0, 0.0, 1.0],
        ] {
            let mut fuzz = Fz1::new(96_000.0, controls, Pad::Pad);
            for i in 0..9_600 {
                let t = i as f64 / 9_600.0;
                let x = 3.0 * (t * 9_600.0 * 17.0).sin() * (t * 9_600.0 * 0.37).cos();
                assert!(fuzz.tick(x).is_finite(), "{controls:?} at {i}");
            }
            // Two seconds of silence: the megohm-and-microfarad network's
            // slowest corners have to have bled the slam away by then.
            // First a tenth of a second just to ring down — the last
            // sample of the slam is still leaving the box — then two full
            // seconds of silence, by which the megohm-and-microfarad
            // network's slowest corners have to have bled it away.
            for _ in 0..9_600 {
                assert!(fuzz.tick(0.0).is_finite());
            }
            for slot in 0..192_000 {
                let y = fuzz.tick(0.0);
                assert!(
                    y.is_finite() && y.abs() < 1e-3,
                    "{controls:?} still ringing {y} at {slot}"
                );
            }
        }
    }

    #[test]
    #[ignore = "wall-clock timing: run with --release"]
    fn the_solved_stages_keep_the_audio_rate_budget() {
        // Six coupled nodes and a damped Newton pass every sample. The
        // cost is the pass count, and the pass count is worst where the
        // state crosses the junctions' exponentials most often - a full
        // square at maximum fuzz, which stays the hardest drive however
        // loud the input gets, because a fully clipped stage sits still
        // and is easy. A release build must keep the box inside the same
        // twenty-five microseconds the solved siblings are held to.
        let mut fuzz = Fz1::new(48_000.0, [1.0, 0.5, 0.7], Pad::Guitar);
        let start = std::time::Instant::now();
        for i in 0..48_000 {
            fuzz.tick(if i % 96 < 48 { 1.0 } else { -1.0 });
        }
        let micros = start.elapsed().as_micros() as f64 / 48_000.0;
        eprintln!("{micros:.2} us per sample");
        assert!(micros < 25.0, "{micros} us per sample");
    }

    /// A deterministic drive that visits the solver's hard country: gated
    /// bursts of a full-scale two-tone slam with rests between, so every
    /// burst onset throws the warm start off the settled path and the cell
    /// sags and recovers underneath. The golden witness and the bit-identity
    /// probes below all drive through here.
    fn golden_drive(i: usize) -> f64 {
        let t = i as f64;
        let burst = (t / 700.0).sin() > 0.0;
        if burst {
            0.5 * ((t * 0.037).sin() + 0.3 * (t * 0.11).cos())
        } else {
            0.0
        }
    }

    /// The original solver exactly as it ran before the fused eval went
    /// in: `nodes` and `jacobian` evaluated separately at every point, the
    /// Jacobian rebuilt from scratch each pass. Frozen verbatim — the
    /// bit-identity witness below holds the shipped `newton` to this
    /// trajectory, and this is the only copy of the split walk left.
    #[cfg(test)]
    fn newton_split_reference(context: &Context, u: &mut [f64; 6]) {
        let mut f = [0.0; 6];
        let mut residual = context.nodes(*u, &mut f);
        if residual == 0.0 {
            return;
        }
        for pass in 0..32 {
            if pass > 0 && residual < 1e-12 {
                break;
            }
            let mut j = [[0.0; 6]; 6];
            context.jacobian(*u, &mut j);
            let rhs = [-f[0], -f[1], -f[2], -f[3], -f[4], -f[5]];
            let Some(step) = solve6(&mut j, rhs) else {
                break;
            };
            if !step.iter().all(|s| s.is_finite()) {
                break;
            }
            let mut gain = (0.5 / step.iter().map(|s| s.abs()).fold(1e-9, f64::max)).min(1.0);
            let mut trial = *u;
            let mut best = [0.0; 6];
            for slot in 0..6 {
                trial[slot] = u[slot] + gain * step[slot];
            }
            let mut improved = context.nodes(trial, &mut best);
            for _ in 0..8 {
                if improved <= residual {
                    break;
                }
                gain *= 0.5;
                for slot in 0..6 {
                    trial[slot] = u[slot] + gain * step[slot];
                }
                improved = context.nodes(trial, &mut best);
            }
            if improved > residual || improved.is_nan() {
                break;
            }
            *u = trial;
            f = best;
            residual = improved;
        }
    }

    /// The fused eval — the optimization — must be bit-identical to the
    /// split `nodes` plus `jacobian` it replaced: the same exponentials
    /// shared, the same term order kept, every f64 the same bits. Swept
    /// across rest, hard drive, a sagging cell, and node vectors that
    /// stray into the clamp's country, over a deterministic LCG so the
    /// witness never leans on the clock or the platform's randomness.
    #[test]
    fn the_fused_eval_matches_the_split_evaluation_bit_for_bit() {
        let fuzz = Fz1::new(384_000.0, [1.0, 0.5, 0.9], Pad::Guitar);
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let mut next = || {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (state >> 11) as f64 / (1u64 << 53) as f64
        };
        for (drive, sag) in [(0.0, 0.0), (0.9, 0.0), (0.5, 0.7), (1.0, 0.3)] {
            let context = fuzz.context(drive, sag);
            let starts = [
                [0.5, 0.3, 0.05, 1.2, -0.2, 0.9],
                [-2.0, -1.5, -3.0, 2.5, -2.5, 3.0],
                [40.0, -40.0, 40.0, -40.0, 40.0, -40.0],
            ];
            let points = starts.into_iter().chain((0..16).map(|_| {
                [
                    next() * 10.0 - 5.0,
                    next() * 10.0 - 5.0,
                    next() * 10.0 - 5.0,
                    next() * 10.0 - 5.0,
                    next() * 10.0 - 5.0,
                    next() * 10.0 - 5.0,
                ]
            }));
            for u in points {
                let mut f_fused = [0.0; 6];
                let mut j_fused = [[0.0; 6]; 6];
                let worst_fused = context.eval(u, &mut f_fused, &mut j_fused);
                let mut f_split = [0.0; 6];
                let worst_split = context.nodes(u, &mut f_split);
                let mut j_split = [[0.0; 6]; 6];
                context.jacobian(u, &mut j_split);
                assert_eq!(
                    worst_fused.to_bits(),
                    worst_split.to_bits(),
                    "worst at {u:?}, drive {drive}"
                );
                for slot in 0..6 {
                    assert_eq!(
                        f_fused[slot].to_bits(),
                        f_split[slot].to_bits(),
                        "residual {slot} at {u:?}, drive {drive}"
                    );
                }
                for row in 0..6 {
                    for col in 0..6 {
                        assert_eq!(
                            j_fused[row][col].to_bits(),
                            j_split[row][col].to_bits(),
                            "jacobian [{row}][{col}] at {u:?}, drive {drive}"
                        );
                    }
                }
            }
        }
    }

    /// The shipped Newton pass and the frozen split reference must walk
    /// the same nodes to the same solution, bit for bit: the fused eval
    /// may reorganize how the arithmetic is delivered, never its results.
    /// The starts span the warm-start default, a cold zero guess, a
    /// moderate offset, and a point thrown into the clamp country.
    #[test]
    fn the_newton_pass_walks_exactly_where_the_split_reference_walks() {
        let fuzz = Fz1::new(384_000.0, [1.0, 0.5, 0.9], Pad::Guitar);
        let starts = [
            [0.5, 0.3, 0.05, 1.2, -0.2, 0.9],
            [0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            [-1.5, 1.5, -1.0, 1.4, -1.2, 1.6],
            [40.0, -40.0, 40.0, -40.0, 40.0, -40.0],
        ];
        let mut moved = 0;
        let mut converged = 0;
        for (drive, sag) in [(0.0, 0.0), (0.9, 0.0), (0.5, 0.7)] {
            let context = fuzz.context(drive, sag);
            for &start in &starts {
                let mut shipped = start;
                let mut reference = start;
                newton(&context, &mut shipped);
                newton_split_reference(&context, &mut reference);
                for slot in 0..6 {
                    assert_eq!(
                        shipped[slot].to_bits(),
                        reference[slot].to_bits(),
                        "slot {slot} diverged from {start:?} at drive {drive}"
                    );
                }
                if shipped != start {
                    moved += 1;
                }
                let mut f = [0.0; 6];
                if context.nodes(shipped, &mut f) < 1e-9 {
                    converged += 1;
                }
            }
        }
        // The witness has teeth only if the pass actually walked and
        // actually settled somewhere: a both-stuck comparison would pass
        // any two solvers.
        assert!(moved > 0, "no start moved: the walk proves nothing");
        assert!(converged > 0, "nothing converged: the walk proves nothing");
    }

    /// The end-to-end witness: 8,192 samples of the hard gated drive,
    /// hashed. The constants are the bits the pre-optimization solver
    /// produced — captured from the original split pass before the fused
    /// eval went in. Any drift in the solver's arithmetic, its pass count,
    /// or its accepted steps shows up here as a different hash.
    #[test]
    fn the_golden_drive_still_hashes_to_the_pre_optimization_bits() {
        let mut fuzz = Fz1::new(384_000.0, [1.0, 0.5, 0.9], Pad::Guitar);
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        let mut mix = 0x9e37_79b9_7f4a_7c15u64;
        for i in 0..8_192 {
            let bits = fuzz.tick(golden_drive(i)).to_bits();
            hash ^= bits;
            hash = hash.wrapping_mul(0x0100_0000_01b3);
            mix = (mix ^ bits).wrapping_mul(0x9e37_79b9_7f4a_7c15);
            mix ^= mix >> 29;
        }
        assert_eq!(hash, 0xeb83f1dbaf06f58c, "the golden hash drifted");
        assert_eq!(mix, 0x981085d51ff9ee69, "the golden mix drifted");
    }

    /// A/B timing instrument, not a witness: it prints, it asserts
    /// nothing. Records one faithful chain of the per-sample problems —
    /// context and warm start, exactly the sequence `tick` sees, sag
    /// included — then times the shipped `newton` and the frozen split
    /// reference on those identical problems, alternating which goes
    /// first each round so clock drift lands on both equally. Run with
    /// `--release --ignored --nocapture`.
    #[test]
    #[ignore = "A/B timing instrument: run with --release --ignored"]
    fn the_solver_ab_against_the_split_reference() {
        let record = |controls: [f64; 3], drive: fn(f64) -> f64| {
            let fuzz = Fz1::new(384_000.0, controls, Pad::Guitar);
            let mut u = [
                fuzz.base,
                fuzz.follower,
                fuzz.second_base,
                fuzz.second_collector,
                fuzz.third_base,
                fuzz.collector,
            ];
            let mut sag = fuzz.sag;
            let mut recorded = Vec::with_capacity(8_192);
            for i in 0..8_192 {
                let context = fuzz.context(drive(i as f64), sag);
                recorded.push((context, u));
                newton(&context, &mut u);
                let drawn = context.first.currents(u[0] - u[1], u[0] - context.rail).1
                    + (context.rail - u[3]) * SECOND_LOAD.recip()
                    + (context.rail - u[5]) * THIRD_LOAD.recip()
                    + (context.rail - u[2]) * INJECT.recip();
                sag = (sag + (drawn * CELL - sag) / (384_000.0 * CELL_RECOVERY))
                    .clamp(-0.5 * RAIL, 0.5 * RAIL);
            }
            recorded
        };
        let musical = record([1.0, 0.5, 0.9], |i| {
            0.5 * ((i * 0.037).sin() + 0.3 * (i * 0.11).cos())
        });
        let grind = record([1.0, 0.5, 1.0], |i| {
            if (i / 768.0).sin() > 0.0 { 1.0 } else { -1.0 }
        });
        for (name, problems) in [("musical", &musical), ("grind", &grind)] {
            for round in 0..9 {
                let (first, second) = if round % 2 == 0 {
                    (
                        newton as fn(&Context, &mut [f64; 6]),
                        newton_split_reference as fn(&Context, &mut [f64; 6]),
                    )
                } else {
                    (
                        newton_split_reference as fn(&Context, &mut [f64; 6]),
                        newton as fn(&Context, &mut [f64; 6]),
                    )
                };
                let mut times = [0.0; 2];
                for (slot, solver) in [first, second].into_iter().enumerate() {
                    let start = std::time::Instant::now();
                    for (context, warm) in problems {
                        let mut w = *warm;
                        std::hint::black_box(context);
                        solver(context, &mut w);
                        std::hint::black_box(w);
                    }
                    times[slot] = start.elapsed().as_secs_f64() / problems.len() as f64 * 1e6;
                }
                eprintln!(
                    "{name} round {round}: A {:.3} us/sample, B {:.3} us/sample",
                    times[0], times[1]
                );
            }
        }
    }
}
