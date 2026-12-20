//! Shit Face: inspired by the Dallas-Arbiter Fuzz Face. The parts and the
//! published operating points come from third-party circuit analyses — see
//! `docs/fuzz-faces.md` for every source and declared assumption. Nothing of
//! the original drawings is reproduced here; this module is our own model.
//!
//! The circuit is two transistors and eleven parts, and the two transistors
//! share their bias with each other, so they must be solved together. Q1 is
//! a grounded-emitter stage whose base arrives through the input capacitor
//! and nothing else — its entire DC bias is the 100k resistor from Q2's
//! emitter, which makes the pair's operating point one simultaneous equation,
//! not two staged ones. Q1's collector drives Q2's base directly; Q2's
//! emitter carries the FUZZ pot, and its bypass capacitor decides how much
//! of that pot still degenerates; Q2's collector works through the 8k2 and
//! the tap resistor (470 in the germanium table, 330 in the silicon one) to
//! ground, the pair's junction is the output tap, and the volume pot is an
//! ordinary pot behind the output capacitor. The published numbers this
//! module has to reproduce at rest: Q1's collector a little over half a volt,
//! Q2's collector about half the rail.
//!
//! Because both junctions of both transistors appear in each other's node
//! equations, the unknowns — Q1's base, the shared collector/base node, Q2's
//! emitter, Q2's collector — are one four-vector solved per sub-sample by
//! damped Newton: analytic Jacobian, step limits, and backtracking whenever
//! a step grows the residual, the multi-variable cousin of the bracketed
//! scalar solves elsewhere in this plugin.
use super::*;

const RAIL: f64 = 9.0; // the box runs on one nine-volt battery
const LOAD: f64 = 1_000_000.0; // the external load every model assumes
const VOLUME: f64 = 500_000.0; // the volume pot, as published
const FUZZ: f64 = 1_000.0; // the FUZZ pot, in Q2's emitter
const SPLIT: f64 = 8_200.0; // the collector's split load, collector side
const FEEDBACK: f64 = 100_000.0; // emitter to first base, the bias loop
const FIRST_LOAD: f64 = 33_000.0; // Q1's collector resistor
const INPUT_CAP: f64 = 2.2e-6; // C1, into a base with no other DC path
const BYPASS_CAP: f64 = 20e-6; // C2, across the FUZZ pot's lower leg

/// One build's parts and devices: the two historical boxes are the same
/// circuit wearing different values, exactly as the published write-ups
/// describe. The germanium table is the first-release teardown's; its two
/// transistors carry the published SPICE saturation currents and the
/// published low-then-high gain pairing. The silicon table is the published
/// silicon reprint: the same netlist with the collector tap resistor at 330,
/// and the same nominal silicon junction this plugin already uses for every
/// other diode and clipper, at the high published β of the silicon output
/// transistor — which is precisely why the silicon box squares harder.
#[derive(Clone, Copy)]
pub(super) struct Build {
    first_is: f64,
    second_is: f64,
    nvt: f64,
    first_beta: f64,
    second_beta: f64,
    tap: f64,
    stock_cap: f64,
}

impl Build {
    pub(super) const GERMANIUM: Self = Self {
        first_is: 85.8e-9,
        second_is: 120.8e-9,
        nvt: 0.025_85,
        first_beta: 85.0,
        second_beta: 120.0,
        tap: 470.0,
        stock_cap: 10e-9,
    };
    #[cfg(test)]
    pub(super) const SILICON: Self = Self {
        first_is: IS,
        second_is: IS,
        nvt: NVT,
        first_beta: 500.0,
        second_beta: 500.0,
        tap: 330.0,
        stock_cap: 100e-9,
    };
    /// The box has no tone control of its own, so this plugin's third knob
    /// carries the one axis the modding literature agrees the output
    /// capacitor is: from the germanium table's stock ten nanofarads up to
    /// the celebrated hundred, the box's bass edge. Half a turn is the
    /// capacitor; the caption stays TONE because that is what it does.
    pub(super) fn output_cap(self, tone: f64) -> f64 {
        self.stock_cap + tone * (100e-9 - self.stock_cap)
    }
}

/// A capacitor's trapezoidal companion between two nodes, the same algebra
/// `Network` stamps, kept small and explicit because these nodes live in the
/// Newton system rather than the matrix.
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
    /// Advance the companion one sample at the settled node pair, the same
    /// trapezoidal recurrence `Capacitor` keeps: the new history is minus
    /// twice the step's charge plus the old history.
    fn commit(&mut self, from: f64, to: f64) {
        self.history = -2.0 * self.conductance * (from - to) - self.history;
    }
}

/// One transistor of the published Ebers-Moll shape: forward and reverse
/// diodes sharing the collector, with a published reverse beta of 20 for the
/// germanium pair and the same ratio for the silicon one. Saturation is then
/// not a clamp but the reverse junction doing what junctions do, which is
/// what makes this box's hard clip the soft-edged one the analyses describe.
#[derive(Clone, Copy)]
struct Junction {
    is: f64,
    beta: f64,
    nvt: f64,
}

/// The published exponential with a clamp on its argument: the input cap can
/// kick volts onto a base in one sub-sample, and an unguarded exponent is
/// infinity. The clamp sits far above any conducting junction (26 thermal
/// volts is two thirds of a volt of silicon), so the model never sees it at
/// a settled solution — it is there for Newton iterates that stray.
impl Junction {
    fn exponential(self, v: f64) -> f64 {
        (v / self.nvt).clamp(-30.0, 26.0).exp()
    }
    /// Base and collector currents at the given junction voltages.
    fn currents(self, vbe: f64, vbc: f64) -> (f64, f64) {
        let back = self.is / 20.0;
        let forward = self.exponential(vbe) - 1.0;
        let reverse = self.exponential(vbc) - 1.0;
        (
            self.is / self.beta * forward + back * reverse,
            self.is * (forward - reverse) - back * reverse,
        )
    }
    /// How those currents move: each one's slope against the emitter-side
    /// and the collector-side junction voltage.
    fn slopes(self, vbe: f64, vbc: f64) -> Slopes {
        let back = self.is / 20.0;
        Slopes {
            base_forward: self.is / self.beta * self.exponential(vbe) / self.nvt,
            base_reverse: back * self.exponential(vbc) / self.nvt,
            collector_forward: self.is * self.exponential(vbe) / self.nvt,
            collector_reverse: -(self.is + back) * self.exponential(vbc) / self.nvt,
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
pub(super) struct Face {
    build: Build,
    rate: f64,
    fuzz: f64,
    level: f64,
    input: Link,
    bypass: Link,
    output: Link,
    // The last settled solution, the Newton system's first guess.
    base: f64,
    shared: f64,
    emitter: f64,
    collector: f64,
}

impl Face {
    pub(super) fn new(rate: f64, controls: [f64; 3]) -> Self {
        Self::with_build(rate, controls, Build::GERMANIUM)
    }

    pub(super) fn with_build(rate: f64, controls: [f64; 3], build: Build) -> Self {
        let mut this = Self {
            build,
            rate,
            fuzz: 0.5,
            level: 0.5,
            input: Link::new(rate, INPUT_CAP),
            bypass: Link::new(rate, BYPASS_CAP),
            output: Link::new(rate, build.stock_cap),
            base: 0.2,
            shared: 0.7,
            emitter: 0.5,
            collector: 4.5,
        };
        this.tune(controls);
        // The box arrives already powered: with the capacitors open-circuit
        // the pair has one DC operating point — the published one — and the
        // companions start charged to it. (A real box charges through the
        // bias loop's fraction of a second, the pop you hear dropping a
        // battery in; this model declines to wait out a quarter second of
        // silence and starts where that transient ends.)
        this.energise();
        this
    }

    /// One open-circuit Newton pass for the DC point, then the capacitor
    /// companions are written to sit at it carrying no current.
    fn energise(&mut self) {
        let top = (FUZZ * (1.0 - self.fuzz)).max(CONTACT);
        let bottom = (FUZZ * self.fuzz).max(CONTACT);
        let context = Context {
            x: 0.0,
            in_g: 0.0,
            in_h: 0.0,
            feedback: FEEDBACK.recip(),
            first_load: FIRST_LOAD.recip(),
            emitter_load: (top + bottom).recip(),
            wiper_source: 0.0,
            split: SPLIT.recip(),
            tap_g: self.build.tap.recip(),
            tap_total: SPLIT.recip() + self.build.tap.recip(),
            source: 0.0,
            first: Junction {
                is: self.build.first_is,
                beta: self.build.first_beta,
                nvt: self.build.nvt,
            },
            second: Junction {
                is: self.build.second_is,
                beta: self.build.second_beta,
                nvt: self.build.nvt,
            },
        };
        let mut u = [self.base, self.shared, self.emitter, self.collector];
        newton(&context, &mut u);
        let [base, shared, emitter, collector] = u;
        let _ = shared;
        let wiper = emitter * bottom.recip() / (top.recip() + bottom.recip());
        // With the output capacitor carrying no rest current, the split load
        // and its tap resistor are one series path from collector to rail.
        let tap = (collector * SPLIT.recip() + RAIL * self.build.tap.recip())
            / (SPLIT.recip() + self.build.tap.recip());
        self.input.history = self.input.conductance * base;
        self.bypass.history = -self.bypass.conductance * wiper;
        self.output.history = -self.output.conductance * tap;
        self.base = base;
        self.shared = shared;
        self.emitter = emitter;
        self.collector = collector;
    }

    pub(super) fn tune(&mut self, [fuzz, tone, level]: [f64; 3]) {
        self.fuzz = fuzz;
        self.level = level;
        // Only the companion's coefficient moves on a retune; the capacitor
        // histories survive, the same rule every `Filter` follows.
        self.output.conductance = 2.0 * self.rate * self.build.output_cap(tone);
    }

    pub(super) fn tick(&mut self, x: f64) -> f64 {
        // The FUZZ pot's wiper carries only the bypass capacitor, so the
        // emitter sees the unbypassed fraction of the track plus the
        // companion's history source as its load, exactly:
        // (E−W)/top = W/bottom + g·W + h folded to an emitter conductance
        // and a constant.
        let top = (FUZZ * (1.0 - self.fuzz)).max(CONTACT);
        let bottom = (FUZZ * self.fuzz).max(CONTACT);
        let top_g = top.recip();
        let wiper_total = top_g + bottom.recip() + self.bypass.conductance;
        let wiper_share = top_g / wiper_total;
        let emitter_load = top_g * (1.0 - wiper_share);
        let wiper_source = wiper_share * self.bypass.history;

        // The tap's neighbours are resistor-and-capacitor only: the output
        // capacitor into the volume pot's top, the pot's loaded lower half
        // to ground. They fold into a conductance on the tap and one history
        // source, and the tap follows the collector node in closed form.
        let wiper_top = (VOLUME * (1.0 - self.level)).max(CONTACT);
        let wiper_bottom = 1.0 / ((VOLUME * self.level).max(CONTACT).recip() + LOAD.recip());
        let volume_g = 1.0 / (wiper_top + wiper_bottom);
        let out_g = self.output.conductance;
        let fold = out_g * volume_g / (out_g + volume_g);
        let source = self.output.history * volume_g / (out_g + volume_g);
        let tap_g = self.build.tap.recip();
        let tap_total = SPLIT.recip() + tap_g + fold;

        let context = Context {
            x,
            in_g: self.input.conductance,
            in_h: self.input.history,
            feedback: FEEDBACK.recip(),
            first_load: FIRST_LOAD.recip(),
            emitter_load,
            wiper_source,
            split: SPLIT.recip(),
            tap_g,
            tap_total,
            source,
            first: Junction {
                is: self.build.first_is,
                beta: self.build.first_beta,
                nvt: self.build.nvt,
            },
            second: Junction {
                is: self.build.second_is,
                beta: self.build.second_beta,
                nvt: self.build.nvt,
            },
        };

        let mut u = [self.base, self.shared, self.emitter, self.collector];
        newton(&context, &mut u);

        // Commit the companions against the settled nodes, then read the
        // wiper through the same closed forms the pass used.
        let wiper = u[2] * wiper_share - self.bypass.history / wiper_total;
        let tap = (u[3] * SPLIT.recip() + RAIL * tap_g - source) / tap_total;
        let pot_top = (tap * out_g + self.output.history) / (out_g + volume_g);
        let signal = pot_top * wiper_bottom / (wiper_top + wiper_bottom);
        self.input.commit(x, u[0]);
        self.bypass.commit(wiper, 0.0);
        self.output.commit(tap, pot_top);
        self.base = u[0];
        self.shared = u[1];
        self.emitter = u[2];
        self.collector = u[3];
        signal
    }
}

/// One sample's worth of folded passives, handed to the residual and its
/// Jacobian so neither recomputes the pot algebra.
#[derive(Clone, Copy)]
struct Context {
    x: f64,
    in_g: f64,
    in_h: f64,
    feedback: f64,
    first_load: f64,
    emitter_load: f64,
    /// The bypass companion's history, arriving at the emitter through the
    /// pot's upper leg: a constant of the same node equation as its
    /// `emitter_load` conductance, since the wiper's own node folded away.
    wiper_source: f64,
    split: f64,
    tap_g: f64,
    tap_total: f64,
    source: f64,
    first: Junction,
    second: Junction,
}

impl Context {
    /// Worst absolute current imbalance across the four nodes, writing the
    /// residuals into `f`. The nodes, in order: Q1's base, the shared
    /// collector-base node, Q2's emitter, Q2's collector.
    fn nodes(&self, u: [f64; 4], f: &mut [f64; 4]) -> f64 {
        let [base, shared, emitter, collector] = u;
        let q1 = self.first.currents(base, base - shared);
        let q2 = self.second.currents(shared - emitter, shared - collector);
        let in_flow = self.in_g * (self.x - base) + self.in_h;
        f[0] = -in_flow + q1.0 + (base - emitter) * self.feedback;
        f[1] = (shared - RAIL) * self.first_load + q1.1 + q2.0;
        f[2] = -(q2.0 + q2.1)
            + emitter * self.emitter_load
            + self.wiper_source
            + (emitter - base) * self.feedback;
        // The collector's split load hangs from the collector node to the
        // rail, not to ground: the box's output tap sits between the 8k2
        // and the 470, and the 470 goes up to the rail, which is AC ground.
        let tap = (collector * self.split + RAIL * self.tap_g - self.source) / self.tap_total;
        f[3] = q2.1 + (collector - tap) * self.split;
        f.iter().fold(0.0f64, |a, e| a.max(e.abs()))
    }

    fn jacobian(&self, u: [f64; 4], j: &mut [[f64; 4]; 4]) {
        let [base, shared, emitter, collector] = u;
        let q1 = self.first.slopes(base, base - shared);
        let q2 = self.second.slopes(shared - emitter, shared - collector);
        // Q1's base node: the input companion, its own base current, and
        // the feedback resistor to Q2's emitter.
        j[0] = [
            self.in_g + q1.base_forward + q1.base_reverse + self.feedback,
            -q1.base_reverse,
            -self.feedback,
            0.0,
        ];
        // The shared node: the 33k to the rail, Q1's collector current, and
        // Q2's base current. Q1's collector junction voltage is base minus
        // this node; Q2's two junction voltages both ride on it.
        j[1] = [
            q1.collector_forward + q1.collector_reverse,
            self.first_load - q1.collector_reverse + q2.base_forward + q2.base_reverse,
            -q2.base_forward,
            -q2.base_reverse,
        ];
        // Q2's emitter: what the pair's own currents push into it, the
        // unbypassed fraction of the FUZZ pot, and the feedback resistor.
        j[2] = [
            -self.feedback,
            -(q2.base_forward + q2.base_reverse + q2.collector_forward + q2.collector_reverse),
            q2.base_forward + q2.collector_forward + self.emitter_load + self.feedback,
            q2.base_reverse + q2.collector_reverse,
        ];
        // Q2's collector: its own collector current, which enters the node
        // from the device and leaves down the split load toward the rail.
        // The tap follows this node at `split / tap_total`, so the load
        // looks lighter than its bare conductance by exactly that share.
        j[3] = [
            0.0,
            q2.collector_forward + q2.collector_reverse,
            -q2.collector_forward,
            -q2.collector_reverse + self.split * (1.0 - self.split / self.tap_total),
        ];
    }
}

/// The damped Newton pass shared by the sample loop and the power-up solve:
/// no node may move further than half a volt at once, and any step that
/// grows the worst residual is halved until it doesn't or a step outgrows
/// its welcome — at which point the previous solution is what stands, finite
/// thanks to the exponentials' clamp.
fn newton(context: &Context, u: &mut [f64; 4]) {
    let mut f = [0.0; 4];
    let mut residual = context.nodes(*u, &mut f);
    for _ in 0..32 {
        if residual < 1e-12 {
            break;
        }
        let mut j = [[0.0; 4]; 4];
        context.jacobian(*u, &mut j);
        let Some(step) = solve4(&mut j, [-f[0], -f[1], -f[2], -f[3]]) else {
            break;
        };
        let mut gain = (0.5 / step.iter().map(|s| s.abs()).fold(1e-9, f64::max)).min(1.0);
        let mut trial = *u;
        let mut best = [0.0; 4];
        for slot in 0..4 {
            trial[slot] = u[slot] + gain * step[slot];
        }
        let mut improved = context.nodes(trial, &mut best);
        for _ in 0..8 {
            if improved <= residual {
                break;
            }
            gain *= 0.5;
            for slot in 0..4 {
                trial[slot] = u[slot] + gain * step[slot];
            }
            improved = context.nodes(trial, &mut best);
        }
        if improved > residual {
            break;
        }
        *u = trial;
        f = best;
        residual = improved;
    }
}

/// A 4×4 linear solve by Gauss-Jordan with partial pivoting; `None` on a
/// pivot small enough that the system has gone singular.
fn solve4(a: &mut [[f64; 4]; 4], b: [f64; 4]) -> Option<[f64; 4]> {
    let mut x = b;
    for column in 0..4 {
        let mut pivot = column;
        for row in column + 1..4 {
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
        for row in 0..4 {
            if row != column && a[row][column] != 0.0 {
                let factor = a[row][column];
                for slot in 0..4 {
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

    fn gain(controls: [f64; 3], build: Build, frequency: f64) -> f64 {
        let mut face = Face::with_build(384_000.0, controls, build);
        let (mut re, mut im) = (0.0, 0.0);
        for i in 0..32_768 {
            let phase = std::f64::consts::TAU * frequency * i as f64 / 384_000.0;
            let y = face.tick(1e-4 * phase.cos());
            if i > 16_384 {
                re += y * phase.cos();
                im -= y * phase.sin();
            }
        }
        re.hypot(im) * 4.0 / 16_384.0 / 1e-4
    }

    /// Odd and even harmonic amplitudes relative to the fundamental, at one
    /// knob setting and one input level.
    fn harmonics(controls: [f64; 3], build: Build, amplitude: f64) -> (f64, f64) {
        let mut face = Face::with_build(384_000.0, controls, build);
        let mut re = [0.0; 3];
        let mut im = [0.0; 3];
        for i in 0..16_384 {
            let phase = std::f64::consts::TAU * 400.0 * i as f64 / 384_000.0;
            let y = face.tick(amplitude * phase.sin());
            if i > 8_192 {
                for (order, slot) in [1.0, 2.0, 3.0].into_iter().zip(0..3) {
                    re[slot] += y * (phase * order).cos();
                    im[slot] -= y * (phase * order).sin();
                }
            }
        }
        let magnitude = |slot: usize| re[slot].hypot(im[slot]);
        (magnitude(1) / magnitude(0), magnitude(2) / magnitude(0))
    }

    #[test]
    fn the_pair_biases_where_the_published_analyses_measure_it() {
        // The published rest points: the first collector half a volt or so
        // (the design article's table: about half), the second near half the
        // nine-volt rail. Both builds must sit there, in the active region,
        // before a note ever arrives.
        for build in [Build::GERMANIUM, Build::SILICON] {
            let face = Face::with_build(384_000.0, [0.5, 0.5, 0.5], build);
            assert!(face.shared > 0.3 && face.shared < 1.8, "first collector");
            assert!(face.emitter > 0.05 && face.emitter < face.shared);
            assert!(
                face.collector > 2.0 && face.collector < 7.0,
                "second collector"
            );
        }
    }

    #[test]
    fn the_box_starts_where_the_battery_leaves_it() {
        // Construction solves the open-capacitor point and charges the
        // companions to it, so the very first silent sample must already sit
        // at the settled bias — no power-up transient for a note to fall
        // into. Settling here means a hundred thousand silent samples.
        let mut face = Face::with_build(48_000.0, [0.5, 0.5, 0.8], Build::GERMANIUM);
        let built = [face.base, face.shared, face.emitter, face.collector];
        face.tick(0.0);
        let one = [face.base, face.shared, face.emitter, face.collector];
        for _ in 0..100_000 {
            face.tick(0.0);
        }
        let long = [face.base, face.shared, face.emitter, face.collector];
        for node in 0..4 {
            assert!((one[node] - long[node]).abs() < 1e-6, "node {node} drifts");
            assert!(
                (built[node] - long[node]).abs() < 1e-6,
                "node {node} starts away from rest"
            );
        }
    }

    #[test]
    fn the_fuzz_pot_raises_the_gain_as_it_frees_the_emitter() {
        // Full FUZZ removes the resistor from under the second transistor:
        // the published box's gain climbs from a few tens to its hard-
        // clipping maximum, at both a low mid and an upper mid.
        let mut last_low = 0.0;
        let mut last_high = 0.0;
        for fuzz in [0.0, 0.5, 1.0] {
            let low = gain([fuzz, 0.5, 0.9], Build::GERMANIUM, 200.0);
            let high = gain([fuzz, 0.5, 0.9], Build::GERMANIUM, 2_000.0);
            assert!(low > last_low * 1.5 && high > last_high * 1.5, "{fuzz}");
            last_low = low;
            last_high = high;
        }
    }

    #[test]
    fn a_quiet_note_is_bent_and_a_loud_one_is_chopped() {
        // The box's whole reputation: the same knob setting leaves a soft,
        // mostly even asymmetry at whisper level and a hard square edge at
        // playing level. The even component alone separates the two regimes
        // by an order of magnitude.
        let (quiet_even, quiet_odd) = harmonics([0.5, 0.5, 0.9], Build::GERMANIUM, 0.001);
        let (loud_even, loud_odd) = harmonics([0.5, 0.5, 0.9], Build::GERMANIUM, 0.1);
        assert!(quiet_even < 0.08, "quiet even {quiet_even}");
        assert!(quiet_odd < 0.02, "quiet odd {quiet_odd}");
        assert!(loud_even > 0.4, "loud even {loud_even}");
        assert!(loud_odd > 0.1, "loud odd {loud_odd}");
        assert!(loud_even > 5.0 * quiet_even);
    }

    #[test]
    fn the_two_builds_share_a_quiet_voice_and_differ_when_driven() {
        // The published silicon table keeps the same netlist and the same
        // three capacitors' order and swaps the devices and the tap's
        // resistor: at whisper level the two must be near-indistinguishable,
        // and the odd-order content of a driven note must separate them.
        let ge = harmonics([0.5, 0.5, 0.9], Build::GERMANIUM, 0.1);
        let si = harmonics([0.5, 0.5, 0.9], Build::SILICON, 0.1);
        assert!((ge.0 - si.0).abs() < 0.25, "loud even {ge:?} {si:?}");
        assert!((ge.1 - si.1).abs() > 0.1, "loud odd {ge:?} {si:?}");
        let quiet = |build| harmonics([0.5, 0.5, 0.9], build, 0.001).0;
        let (ge, si) = (quiet(Build::GERMANIUM), quiet(Build::SILICON));
        assert!((ge - si).abs() < 0.15 * ge.max(si), "quiet {ge} {si}");
    }

    #[test]
    fn the_volume_knob_turns_the_real_pot() {
        // An ordinary pot behind an ordinary capacitor, so the output climbs
        // in coarse steps exactly as the wiper divides the loaded track.
        let mut last = 0.0;
        for volume in [0.2, 0.5, 0.9] {
            let mid = gain([0.5, 0.5, volume], Build::GERMANIUM, 2_000.0);
            assert!(mid > last * 1.5, "{volume}: {mid} after {last}");
            last = mid;
        }
    }

    #[test]
    fn the_volume_knob_never_moves_the_bias() {
        // An ordinary pot behind an ordinary capacitor: from full mute to
        // full level, the transistors' shared working point must not notice.
        for volume in [0.0, 0.5, 1.0] {
            let mut face = Face::with_build(48_000.0, [0.5, 0.5, volume], Build::GERMANIUM);
            for _ in 0..200_000 {
                face.tick(0.0);
            }
            assert!((face.shared - 0.711_048).abs() < 1e-4, "{volume}");
            assert!((face.collector - 4.709_927).abs() < 1e-4, "{volume}");
        }
    }

    #[test]
    fn finite_inputs_stay_finite_and_muted_output_is_quiet() {
        for build in [Build::GERMANIUM, Build::SILICON] {
            let mut muted = Face::with_build(384_000.0, [1.0, 0.5, 0.0], build);
            let mut loud = Face::with_build(384_000.0, [1.0, 0.5, 1.0], build);
            for i in 0..4_096 {
                let x = 3.0 * (i as f64 * 0.013).sin();
                let y = muted.tick(x);
                assert!(y.is_finite() && y.abs() < 1e-4, "{y}");
                let y = loud.tick(x);
                assert!(y.is_finite() && y.abs() < 3.0, "{y}");
            }
        }
    }

    #[test]
    #[ignore = "wall-clock timing: run with --release"]
    fn the_solved_pair_keeps_the_audio_rate_budget() {
        // Four coupled nodes solved every sample: a release build must keep
        // the pair's solve inside the same twenty-five microseconds the
        // Muff's two stage solves are held to.
        let mut face = Face::new(48_000.0, [1.0, 0.5, 0.9]);
        let start = std::time::Instant::now();
        for i in 0..48_000 {
            face.tick((i as f64 * 0.004).sin());
        }
        let micros = start.elapsed().as_micros() as f64 / 48_000.0;
        eprintln!("{micros:.2} us per sample");
        assert!(micros < 25.0, "{micros} us per sample");
    }

    #[test]
    fn the_tone_knob_adds_bass_and_touches_nothing_else() {
        // Turning the knob swaps the output capacitor: the bottom end lifts,
        // the upper midband does not move at all, and the box's narrow
        // input network keeps its famous hole at sixty hertz wherever the
        // knob sits — the bass that comes back is C3's, never C1's.
        let bass = |tone| gain([0.5, tone, 0.9], Build::GERMANIUM, 60.0);
        let mut any_mid = 0.0;
        for tone in [0.0, 0.5, 1.0] {
            let low = bass(tone);
            let mid = gain([0.5, tone, 0.9], Build::GERMANIUM, 2_000.0);
            if any_mid == 0.0 {
                any_mid = mid;
            }
            assert!((mid - any_mid).abs() < 0.01 * any_mid, "{tone}: {mid}");
            assert!(low < 0.5 * mid, "{tone}: {low}");
        }
        assert!(bass(0.5) > 1.1 * bass(0.0));
        assert!(bass(1.0) >= bass(0.5));
    }
}
