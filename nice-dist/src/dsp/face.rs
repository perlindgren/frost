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
//!
//! The input arrives as a guitar or through the selector's pad — the
//! sensitivity switch the modern reissues of this kind of box carry, since
//! a bare pickup and a line level are forty decibels apart and the box
//! was scaled for the pickup. The pad is an 8k2 series, 1k shunt L-pad in
//! front of C1: declared parts, not period ones. Standing in front of the
//! input capacitor, it cannot touch the transistors' DC — C1 blocks it —
//! and the bias witness proves that. What it changes is the level: the
//! divider alone is a ninth, and the box's own famous few-hundred-ohm
//! input impedance set against the pad's 891 ohms makes the whole thing
//! twenty-sevenfold at the mids, about thirty decibels; the jack's load
//! rises to roughly 8.5 kΩ; and C1, charging through the pad's output
//! impedance instead of the bare jack's near-zero one, pulls its corner
//! down instead of up — the pad fills part of the hole the input network
//! famously cuts, and the witnesses below measure exactly that.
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

/// The pad's L-pad, declared: about −30 dB into the box's published input
/// impedance, and roughly 8.5 kΩ of load at the jack either way.
const PAD_SERIES: f64 = 8_200.0;
const PAD_SHUNT: f64 = 1_000.0;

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
    /// The silicon table ships at the celebrated hundred already, so on
    /// that build the expression has no range and the panel leaves the
    /// dial off — the mod the knob carries is already in the box.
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

/// The solver's exponential, bounded and fast. The clamp in
/// `Junction::exponential` confines every argument to [-30, 26]; inside
/// that range a two-part range reduction and a degree-eight polynomial
/// track glibc's `exp` to 2.7 parts in 10^12 — measured over the whole
/// clamped range, reduction boundaries included, by
/// `the_fast_exp_stays_within_its_promised_error`, and end to end by the
/// golden-drive fence, which holds the box's output within 1e-9 of the
/// libm solver this replaced.
///
/// The reduction splits ln 2 into a thirty-three-bit head — exact when
/// multiplied by every integer `k` in range — and a tail carrying the
/// rest, so `r` lands inside the polynomial's fitted interval and the
/// scale `2^k` is written whole through the exponent field. Every `k`
/// the clamp can produce, [-43, 38], is a normal power of two: there is
/// no denormal country here to guard.
///
/// The polynomial's constant term is one to the last bit, because
/// `fast_exp(0.0)` is exactly one, as libm's is: a box at rest computes
/// its honest zero residual from `exp(0) - 1`, and a constant of
/// 0.9999999999997 would leave every silent tick paying a Newton pass
/// that an honest rest never paid. The approximation inherits its range
/// promise from the same clamp the libm exponential had; the fence's
/// frozen copy inherits everything else.
const LN2_HI: f64 = 0.693_147_180_485_539_1; // 0x1.62e42fef00000p-1
const LN2_LO: f64 = 7.440_614_790_965_583e-11; // 0x1.473de00000000p-34
/// 1/ln 2, to the last bit — the standard library's own constant, which
/// the fit's reduction boundary lands on exactly.
const INV_LN2: f64 = std::f64::consts::LOG2_E;
/// Degree 8, highest power first, fitted over [-ln 2 / 2, ln 2 / 2].
const EXP_COEFFS: [f64; 9] = [
    2.487_628_948_826_234_5e-05,
    0.000_199_115_352_908_610_82,
    0.001_388_881_884_631_685_6,
    0.008_333_274_174_330_052,
    0.041_666_666_930_630_79,
    0.166_666_668_490_596_22,
    0.499_999_999_996_722_07,
    0.999_999_999_985_309_8,
    1.0,
];

#[inline]
fn fast_exp(v: f64) -> f64 {
    // k = round(v / ln 2); r = v - k ln 2, |r| <= ln 2 / 2 by a whisker
    // the fit's domain carries.
    let k = (v * INV_LN2 + 0.5).floor();
    let r = (v - k * LN2_HI) - k * LN2_LO;
    // Horner with fused multiply-add: the polynomial is the whole cost,
    // and the fma both shortens the dependency chain and sharpens it.
    let mut p = EXP_COEFFS[0];
    for slot in 1..EXP_COEFFS.len() {
        p = f64::mul_add(p, r, EXP_COEFFS[slot]);
    }
    // 2^k through the exponent field; k in [-43, 38] under the clamp.
    p * f64::from_bits(((k as i64 + 1023) as u64) << 52)
}

/// One transistor of the published Ebers-Moll shape: forward and reverse
/// diodes sharing the collector, with a published reverse beta of 20 for the
/// germanium pair and the same ratio for the silicon one. Saturation is then
/// not a clamp but the reverse junction doing what junctions do, which is
/// what makes this box's hard clip the soft-edged one the analyses describe.
#[derive(Clone, Copy)]
struct Junction {
    is: f64,
    /// The published reverse beta and the thermal voltage, kept because
    /// the frozen reference solver reads them inline — the shipped path
    /// runs off `is_over_beta` and `inv_nvt` instead, so nothing outside
    /// `#[cfg(test)]` reads these two fields, and the compiler is told
    /// so.
    #[cfg_attr(not(test), allow(dead_code))]
    beta: f64,
    #[cfg_attr(not(test), allow(dead_code))]
    nvt: f64,
    /// `is / 20` and `is / beta`, hoisted to construction: the published
    /// reverse beta is a constant of the build, so the division was a
    /// constant of the arithmetic — the same division, once instead of
    /// per evaluation, to the same bits.
    back: f64,
    is_over_beta: f64,
    /// `1 / nvt`, the one value here the arithmetic does not reproduce
    /// to the last bit: `v * inv_nvt` against `v / nvt` is one ulp apart
    /// at worst, and the dual fence holds the box to the libm solver
    /// under 1e-9 end to end.
    inv_nvt: f64,
}

/// The junction of a build's published constants, with the divisions the
/// hot path repeated hoisted into fields. Pure data: every value is the
/// same expression the inline code computed, and the frozen copy keeps
/// computing its own inline from `is`, `beta`, and `nvt`.
fn junction(is: f64, beta: f64, nvt: f64) -> Junction {
    Junction {
        is,
        beta,
        nvt,
        back: is / 20.0,
        is_over_beta: is / beta,
        inv_nvt: 1.0 / nvt,
    }
}

/// The published exponential with a clamp on its argument: the input cap can
/// kick volts onto a base in one sub-sample, and an unguarded exponent is
/// infinity. The clamp sits far above any conducting junction (26 thermal
/// volts is two thirds of a volt of silicon), so the model never sees it at
/// a settled solution — it is there for Newton iterates that stray. The
/// exponential itself is `fast_exp`, the bounded approximation above; the
/// golden-drive fence holds the box's output to the libm solver this
/// replaced within 1e-9.
impl Junction {
    fn exponential(self, v: f64) -> f64 {
        fast_exp((v * self.inv_nvt).clamp(-30.0, 26.0))
    }
    /// Base and collector currents at the given junction voltages.
    fn currents(self, vbe: f64, vbc: f64) -> (f64, f64) {
        let forward = self.exponential(vbe) - 1.0;
        let reverse = self.exponential(vbc) - 1.0;
        (
            self.is_over_beta * forward + self.back * reverse,
            self.is * (forward - reverse) - self.back * reverse,
        )
    }
    /// How those currents move: each one's slope against the emitter-side
    /// and the collector-side junction voltage.
    fn slopes(self, vbe: f64, vbc: f64) -> Slopes {
        Slopes {
            base_forward: self.is_over_beta * self.exponential(vbe) * self.inv_nvt,
            base_reverse: self.back * self.exponential(vbc) * self.inv_nvt,
            collector_forward: self.is * self.exponential(vbe) * self.inv_nvt,
            collector_reverse: -(self.is + self.back) * self.exponential(vbc) * self.inv_nvt,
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
    /// The pad as a source transformation: the input reaches C1's left
    /// plate at `pad_share` of the jack's voltage, behind `pad_z` of
    /// source impedance. Guitar, the default, is exactly one and zero —
    /// and dividing the companion by `1 + 0·g` is an exact no-op, so the
    /// unpadded box runs the bit-identical arithmetic it always ran.
    pad_share: f64,
    pad_z: f64,
    input: Link,
    bypass: Link,
    output: Link,
    // The last settled solution, the Newton system's first guess.
    base: f64,
    shared: f64,
    emitter: f64,
    collector: f64,
    // The solver's own ledger, kept per tick since the last report: how
    // many ticks were solved, how many Newton steps they paid in total,
    // and the worst single tick among them. A settled tick pays one step
    // and a rest pays none, so the mean reads near its floor while the
    // box plays steadily and climbs while a bend keeps the solution
    // running; the worst says what one stubborn tick can cost.
    solves: u64,
    passes: u64,
    worst: u32,
    /// The last tick's solve record — steps paid, the warm start, the
    /// settled nodes, and the context they were solved against — so the
    /// witnesses below can watch one tick without a shipped-path change.
    #[cfg(test)]
    probe: Option<(u32, [f64; 4], [f64; 4], Context)>,
}

impl Face {
    /// The box at one of its two documented builds, at one sensitivity.
    /// The panel's TRANSISTOR field picks which table; every other door
    /// to this module (witnesses, references) reaches `with_build`
    /// directly.
    pub(super) fn new(
        rate: f64,
        controls: [f64; 3],
        pad: Pad,
        build: crate::controls::Build,
    ) -> Self {
        let table = match build {
            crate::controls::Build::Germanium => Build::GERMANIUM,
            crate::controls::Build::Silicon => Build::SILICON,
        };
        Self::with_build(rate, controls, table, pad)
    }

    /// The box as one build wired at one sensitivity. `Pad::Guitar` is the
    /// bare jack; `Pad::Pad` hangs the declared L-pad in front of C1.
    pub(super) fn with_build(rate: f64, controls: [f64; 3], build: Build, pad: Pad) -> Self {
        let (pad_share, pad_z) = match pad {
            Pad::Guitar => (1.0, 0.0),
            Pad::Pad => (
                PAD_SHUNT / (PAD_SERIES + PAD_SHUNT),
                PAD_SERIES * PAD_SHUNT / (PAD_SERIES + PAD_SHUNT),
            ),
        };
        let mut this = Self {
            build,
            rate,
            fuzz: 0.5,
            level: 0.5,
            pad_share,
            pad_z,
            input: Link::new(rate, INPUT_CAP),
            bypass: Link::new(rate, BYPASS_CAP),
            output: Link::new(rate, build.stock_cap),
            base: 0.2,
            shared: 0.7,
            emitter: 0.5,
            collector: 4.5,
            solves: 0,
            passes: 0,
            worst: 0,
            #[cfg(test)]
            probe: None,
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
            first: junction(self.build.first_is, self.build.first_beta, self.build.nvt),
            second: junction(self.build.second_is, self.build.second_beta, self.build.nvt),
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

        // The pad, if on, sits between the jack and C1's left plate: a
        // divider (pad_share) behind a source impedance (pad_z). The
        // capacitor companion is a resistor of 1/g in series with a
        // history source, so folding the pad in is exact series algebra —
        // one bigger resistor, one dimmer history, one quieter drive — and
        // the four-node system below never learns the pad exists.
        let pad_load = 1.0 + self.pad_z * self.input.conductance;
        let in_g = self.input.conductance / pad_load;
        let in_h = self.input.history / pad_load;
        let drive = self.pad_share * x;

        let context = Context {
            x: drive,
            in_g,
            in_h,
            feedback: FEEDBACK.recip(),
            first_load: FIRST_LOAD.recip(),
            emitter_load,
            wiper_source,
            split: SPLIT.recip(),
            tap_g,
            tap_total,
            source,
            first: junction(self.build.first_is, self.build.first_beta, self.build.nvt),
            second: junction(self.build.second_is, self.build.second_beta, self.build.nvt),
        };

        let mut u = [self.base, self.shared, self.emitter, self.collector];
        #[cfg(test)]
        let warm = u;
        let steps = newton(&context, &mut u);
        #[cfg(test)]
        {
            self.probe = Some((steps, warm, u, context));
        }
        self.solves += 1;
        self.passes += u64::from(steps);
        self.worst = self.worst.max(steps);

        // Commit the companions against the settled nodes, then read the
        // wiper through the same closed forms the pass used.
        let wiper = u[2] * wiper_share - self.bypass.history / wiper_total;
        let tap = (u[3] * SPLIT.recip() + RAIL * tap_g - source) / tap_total;
        let pot_top = (tap * out_g + self.output.history) / (out_g + volume_g);
        let signal = pot_top * wiper_bottom / (wiper_top + wiper_bottom);
        // The companion commits against the pad node's settled voltage —
        // the divider's own terminal, which sags by the very current the
        // capacitor carried. With no pad this is the jack, exactly.
        let plate = drive - self.pad_z * (in_g * (drive - u[0]) + in_h);
        self.input.commit(plate, u[0]);
        self.bypass.commit(wiper, 0.0);
        self.output.commit(tap, pot_top);
        self.base = u[0];
        self.shared = u[1];
        self.emitter = u[2];
        self.collector = u[3];
        signal
    }

    /// What the solver cost since the last report: the ticks it was asked
    /// to settle, the Newton steps those ticks paid in total, and the
    /// worst single tick among them. Reporting spends the window — the
    /// numbers are meant to say what the solver did lately, so the watch
    /// that publishes them keeps windows, not a lifetime.
    pub(super) fn take_solves(&mut self) -> (u64, u64, u32) {
        (
            std::mem::take(&mut self.solves),
            std::mem::take(&mut self.passes),
            std::mem::take(&mut self.worst),
        )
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

/// The cap on Newton steps one tick may spend: a damped pass that has not
/// settled by now is not settling this block, and the solve stops at the
/// last point it committed. Also the denominator of the published solver
/// numbers — a rack reading them multiplies a normalized share back by
/// this, so the two must travel together.
///
/// The number is witness-driven, not guessed. Where the germanium box gates
/// Q2 off — a loud 1.2 kHz note, or line level through the pad — the
/// Jacobian goes near singular and this loop converges linearly instead of
/// quadratically: at the old cap of thirty-two it was still two percent
/// from its own picoampere promise when the cap stopped it, and the tick
/// committed microseconds of current away from the node equations about
/// once a cycle. That is the crack the ledger caught: audible spit on
/// exactly those notes, and the meter pinned at the cap for as long as
/// the note rang.
///
/// The size of the repair is a measured tail, not a sample. A sweep of
/// fuzz, tone and level by a logarithmic frequency sweep, line level
/// through the pad and drive through the jack, at 384 and 768 kHz, with
/// the cap borrowed at eight thousand: every configuration settles. The
/// unpadded box never asked for more than 42 passes. The padded one's
/// marathons are rare and bimodal, crowded in one fuzz-full setting near
/// the bottom of the range and each wanting over a thousand steps, and
/// the first cap of 256 — chosen against a narrower sample — was caught
/// by this sweep cutting those very ticks off. That is how the tail got
/// measured properly.
///
/// The tail was measured again after the line search learned to commit
/// instead of abandon, because committing through uphill ground is a way
/// of walking deeper, and because loud playing was in the field by then:
/// amplitudes to fourteen volts through either input at the worst
/// controls, and seeded riffing with pick attacks, decay and scrap
/// noise, all with the cap borrowed at eight thousand. The jack still
/// never asked past 180. The pad asked 1323 of sine and 1486 of
/// noise-laced transients, and every tick measured exited the solver at
/// its picoampere promise. So the cap is 2048: a third again over the
/// most this box's arithmetic has ever demanded, every tick allowed to
/// finish, and a tick that somehow still runs out stops where it last
/// stood — finite, and now an exception with no known instance.
pub const MAX_PASSES: u32 = 2048;

/// The damped Newton pass shared by the sample loop and the power-up solve:
/// no node may move further than half a volt at once, and any step that
/// grows the worst residual is halved eight times before it stands —
/// halved or not, it stands, and the loop re-aims from there. Nothing
/// stands in place of a refused step: this loop used to return the
/// previous point when eight halvings could not improve on it, but the
/// line search is deterministic, so every following pass redrew and
/// refused the identical step, and the tick committed its previous
/// sample's nodes at whatever error the transient had left there. That
/// was this file's second solver bug; the replay that caught it solved
/// every abandoned tick from the very same start. It answers the number
/// of steps it actually paid: the sample loop counts what its solver
/// costs, and a rest at a settled point is honestly zero.
fn newton(context: &Context, u: &mut [f64; 4]) -> u32 {
    let mut f = [0.0; 4];
    let mut residual = context.nodes(*u, &mut f);
    // The picoampere threshold below which a mismatch is a round-off
    // nothing, and one exception written as a shape of the loop rather
    // than a size: a tick that moved anything gets at least one step.
    // The pad's twenty-sevenfold attenuation leaves a small-signal tick
    // starting *inside* a picoampere at the input node, and a loop that
    // tested its threshold first would freeze the nodes wherever the
    // previous sample left them — an error of the threshold's own
    // making, and a full third of the attenuated signal. One damped step
    // from a settled node lands on the root for problems this smooth, so
    // a driven sample pays what it always paid — and a tick at perfect
    // rest, residual exactly nil, pays nothing at all.
    if residual == 0.0 {
        return 0;
    }
    for pass in 0..MAX_PASSES {
        if pass > 0 && residual < 1e-12 {
            return pass;
        }
        let mut j = [[0.0; 4]; 4];
        context.jacobian(*u, &mut j);
        let Some(step) = solve4(&mut j, [-f[0], -f[1], -f[2], -f[3]]) else {
            return pass + 1;
        };
        // Each node moves by its share of one gain, clamped so the largest
        // mover takes at most half a volt. A per-node leash instead — each
        // node on its own half volt — was tried against this loop's slow
        // gate-region convergence and rejected where it matters: with the
        // Jacobian near singular the leashed vector stops being a descent
        // direction, the line search throws ticks away at milliampere
        // residuals, and the padded box was latched off by a whisper. The
        // crawl is this loop's price; the cap below is what pays it.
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
        // The refused step stands anyway, and the loop re-aims next pass.
        // The alternative — keep the previous point — was this loop's
        // first solver bug, and the field found it: the line search is
        // deterministic, so a point that refused its step will refuse the
        // identical step every following pass, and an abandoned tick
        // committed its previous sample's nodes at whatever error the
        // transient left there. Under loud playing that was thousands of
        // samples a second standing milliamps away from the node
        // equations: the crack that outlived every cap. A committed bad
        // step at least changes the point the next Jacobian is drawn at;
        // every replayed tick converged once this return became a commit.
        *u = trial;
        f = best;
        residual = improved;
    }
    MAX_PASSES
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
        gain_at(controls, build, Pad::Guitar, frequency)
    }

    fn gain_at(controls: [f64; 3], build: Build, pad: Pad, frequency: f64) -> f64 {
        let mut face = Face::with_build(384_000.0, controls, build, pad);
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
    /// knob setting and one input level. The measure window spans a whole
    /// number of the note's periods (nine hundred sixty samples at four
    /// hundred hertz on this rate), because a fractional period leaks the
    /// fundamental into every harmonic bin and the leak sets the floor:
    /// a whisper's harmonics measured through a leaky window are the leak,
    /// not the box.
    fn harmonics(controls: [f64; 3], build: Build, amplitude: f64) -> (f64, f64) {
        harmonics_at(controls, build, Pad::Guitar, amplitude)
    }

    fn harmonics_at(controls: [f64; 3], build: Build, pad: Pad, amplitude: f64) -> (f64, f64) {
        let mut face = Face::with_build(384_000.0, controls, build, pad);
        let mut re = [0.0; 3];
        let mut im = [0.0; 3];
        for i in 0..16_384 {
            let phase = std::f64::consts::TAU * 400.0 * i as f64 / 384_000.0;
            let y = face.tick(amplitude * phase.sin());
            if i >= 16_384 - 7_680 {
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
    fn the_solver_says_what_each_tick_cost_and_spends_what_it_said() {
        let mut face = Face::with_build(48_000.0, [0.7, 0.3, 0.8], Build::GERMANIUM, Pad::Guitar);
        // Nothing has been solved yet, and the ledger is honest about that.
        assert_eq!(face.take_solves(), (0, 0, 0));
        // A jump across the box is the tick a bend pays. No single Newton
        // step may move a node half a volt, and the input node alone leaps
        // further than that here, so one step cannot be the whole bill.
        face.tick(2.5);
        let (ticks, steps, worst) = face.take_solves();
        assert_eq!(ticks, 1, "one tick, one report");
        assert!(steps >= 2, "the jump crossed the step limit: {steps} steps");
        assert_eq!(
            u64::from(worst),
            steps,
            "the only tick is also the worst of them"
        );
        // Reporting spends the window: the numbers answer "lately", and the
        // same window is never quoted twice.
        assert_eq!(face.take_solves(), (0, 0, 0));
        // And nothing reports louder than the cap the loop itself enforces.
        for _ in 0..64 {
            face.tick(0.0);
        }
        let (ticks, steps, worst) = face.take_solves();
        assert_eq!(ticks, 64);
        assert!(worst <= MAX_PASSES, "the worst tick stayed inside the cap");
        assert!(
            steps >= u64::from(worst),
            "the total carries its worst tick"
        );
    }

    /// The shipped loop at the old cap of thirty-two steps — the solver as
    /// the first commit wrote it and the ring-ledger commit left it. The
    /// witnesses below drive it beside the shipped one, so "the old cap
    /// stopped these notes mid-arithmetic" stays a measured claim and not
    /// a story about deleted code.
    fn newton_old(context: &Context, u: &mut [f64; 4]) -> u32 {
        let mut f = [0.0; 4];
        let mut residual = context.nodes(*u, &mut f);
        let mut paid = 0;
        for _ in 0..32 {
            if residual < 1e-12 {
                break;
            }
            paid += 1;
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
        paid
    }

    /// The pre-pad `tick`, verbatim from 62e0e07 — which is the shipped
    /// tick at `Pad::Guitar` with the pad lines deleted, at the bare jack
    /// where the pad is exactly one and zero — solved at the old cap of
    /// thirty-two. Answers the paid passes and the exit residual alongside
    /// the signal, so the witnesses can watch the capped solver against
    /// the one that finishes.
    fn tick_old(face: &mut Face, x: f64) -> (f64, u32, f64) {
        let top = (FUZZ * (1.0 - face.fuzz)).max(CONTACT);
        let bottom = (FUZZ * face.fuzz).max(CONTACT);
        let top_g = top.recip();
        let wiper_total = top_g + bottom.recip() + face.bypass.conductance;
        let wiper_share = top_g / wiper_total;
        let emitter_load = top_g * (1.0 - wiper_share);
        let wiper_source = wiper_share * face.bypass.history;
        let wiper_top = (VOLUME * (1.0 - face.level)).max(CONTACT);
        let wiper_bottom = 1.0 / ((VOLUME * face.level).max(CONTACT).recip() + LOAD.recip());
        let volume_g = 1.0 / (wiper_top + wiper_bottom);
        let out_g = face.output.conductance;
        let fold = out_g * volume_g / (out_g + volume_g);
        let source = face.output.history * volume_g / (out_g + volume_g);
        let tap_g = face.build.tap.recip();
        let tap_total = SPLIT.recip() + tap_g + fold;
        let context = Context {
            x,
            in_g: face.input.conductance,
            in_h: face.input.history,
            feedback: FEEDBACK.recip(),
            first_load: FIRST_LOAD.recip(),
            emitter_load,
            wiper_source,
            split: SPLIT.recip(),
            tap_g,
            tap_total,
            source,
            first: junction(face.build.first_is, face.build.first_beta, face.build.nvt),
            second: junction(face.build.second_is, face.build.second_beta, face.build.nvt),
        };
        let mut u = [face.base, face.shared, face.emitter, face.collector];
        let paid = newton_old(&context, &mut u);
        let exit_res = context.nodes(u, &mut [0.0; 4]);
        let wiper = u[2] * wiper_share - face.bypass.history / wiper_total;
        let tap = (u[3] * SPLIT.recip() + RAIL * tap_g - source) / tap_total;
        let pot_top = (tap * out_g + face.output.history) / (out_g + volume_g);
        let signal = pot_top * wiper_bottom / (wiper_top + wiper_bottom);
        face.input.commit(x, u[0]);
        face.bypass.commit(wiper, 0.0);
        face.output.commit(tap, pot_top);
        face.base = u[0];
        face.shared = u[1];
        face.emitter = u[2];
        face.collector = u[3];
        (signal, paid, exit_res)
    }

    /// The padded box must never latch off on a quiet note. At full fuzz
    /// down — the pot's end stop, where the emitter load is the clamp's
    /// contact floor — a line-level whisper through the pad used to be
    /// enough to walk Q2's collector from half the rail toward the rail
    /// itself, the solver signing ticks a hundred microamperes from their
    /// equations, until the box sat dead and its output read numerical
    /// zero where the independent nodal reference promised a gain of two
    /// and a half. After fifty milliseconds of that whisper the box must
    /// still sit where the battery leaves it, to the millivolt, with its
    /// node equations satisfied to the nanoampere.
    #[test]
    fn the_padded_box_never_latches_on_a_quiet_note() {
        use std::f64::consts::TAU;
        let rate = 384_000.0;
        let dt = 1.0 / rate;
        for (label, pad) in [("pad", Pad::Pad), ("guitar", Pad::Guitar)] {
            let mut face = Face::with_build(rate, [0.0, 0.2, 0.7], Build::GERMANIUM, pad);
            let rest = [face.base, face.shared, face.emitter, face.collector];
            let mut max_res = 0.0f64;
            for i in 0..(0.05 * rate) as usize {
                let t = i as f64 * dt;
                let _ = face.tick(1e-7 * (TAU * 375.0 * t).cos());
                let (_steps, _w, exit, ctx) = face.probe.unwrap();
                max_res = max_res.max(ctx.nodes(exit, &mut [0.0; 4]));
            }
            let after = [face.base, face.shared, face.emitter, face.collector];
            for (node, (was, now)) in ["base", "shared", "emitter", "collector"]
                .into_iter()
                .zip(rest.into_iter().zip(after))
            {
                assert!(
                    (now - was).abs() < 1e-3,
                    "{label} fuzz 0: the {node} node walked from {was:.4} V to {now:.4} V"
                );
            }
            assert!(
                max_res < 1e-9,
                "{label} fuzz 0: a tick signed {max_res:.1e} A of mismatch"
            );
        }
    }

    /// The cap witness music-shaped, because sine sweeps are how this
    /// file found the crack once and would not have found it the second
    /// time: raw saw notes with pick attacks, decay, scrap noise and
    /// seeded random phrasing. Every per-sample transient is a question
    /// to the line search, and when the search refused one the old loop
    /// abandoned the tick and committed the previous sample's nodes —
    /// under this input, thousands of samples a second above a hundred
    /// microamperes of error while the pass meter read healthy. The
    /// commit-through loop must leave no such sample: every tick inside
    /// the cap, every exit recomputed at the picoampere promise. The
    /// phrasing is seeded, so a regression here is reproducible to the
    /// sample.
    #[test]
    fn the_solver_commits_no_unsolved_sample_under_music() {
        use std::f64::consts::TAU;
        let rate = 384_000.0;
        let dt = 1.0 / rate;
        let mut state = 0x2545F4914F6CDD1Du64;
        let mut rnd = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 11) as f64 / (1u64 << 53) as f64
        };
        for &(label, pad, amp) in &[
            ("pad 6V", Pad::Pad, 6.0),
            ("pad 3V", Pad::Pad, 3.0),
            ("jack 1.6V", Pad::Guitar, 1.6),
        ] {
            let mut face = Face::with_build(rate, [1.0, 0.7, 1.0], Build::GERMANIUM, pad);
            let (mut worst_steps, mut worst_res) = (0u32, 0.0f64);
            let mut phase = 0.0f64;
            let mut freq = 150.0f64;
            let mut env = 0.0f64;
            let mut note_left = 0usize;
            let decay = (-dt * 18.0).exp();
            for _ in 0..(0.5 * rate) as usize {
                if note_left == 0 {
                    freq = 80.0 + rnd() * 720.0;
                    env = 1.0;
                    note_left = ((0.05 + rnd() * 0.25) * rate) as usize;
                }
                note_left -= 1;
                env *= decay;
                phase += TAU * freq * dt;
                let saw = 2.0 * (phase % TAU) / TAU - 1.0;
                let x = amp * env * (saw + 0.15 * (rnd() * 2.0 - 1.0));
                let _ = face.tick(x);
                let (steps, _warm, exit, ctx) = face.probe.unwrap();
                worst_steps = worst_steps.max(steps);
                worst_res = worst_res.max(ctx.nodes(exit, &mut [0.0; 4]));
            }
            assert!(
                worst_steps < MAX_PASSES,
                "{label}: a tick ran the solver out at {worst_steps} steps"
            );
            assert!(
                worst_res < 1e-11,
                "{label}: a tick signed {worst_res:.1e} A of mismatch at its exit"
            );
        }
    }

    /// The crack witness. Certain tones — the germanium box gating around
    /// 1.2 kHz, line level through the pad, a bent note through the pad —
    /// used to leave the solver running when its steps expired, the nodes
    /// committed microseconds of current away from their equations about
    /// once a cycle: the box audibly spitting on precisely those notes.
    /// Every tick of those tones must now finish on its own terms — a
    /// settled step, or a thrown-out one where the line search keeps its
    /// honest veto — and never a tick whose steps simply ran out. The old
    /// capped loop, driven with the same notes, must still run out
    /// mid-note: the witness is honest about both halves, that the crawl
    /// was real and that the bigger cap lets it arrive.
    #[test]
    fn the_hard_tones_settle_inside_the_cap() {
        use std::f64::consts::TAU;
        let rate = 384_000.0;
        let dt = 1.0 / rate;
        let bend = {
            let mut phase = 0.0f64;
            move |t: f64| {
                let f = if t < 0.15 {
                    110.0
                } else if t < 0.45 {
                    110.0 + 220.0 * (t - 0.15) / 0.3
                } else {
                    330.0
                };
                phase += TAU * f * dt;
                3.0 * phase.sin()
            }
        };
        type Drive = Box<dyn FnMut(f64) -> f64>;
        let scenarios: [(&str, Pad, Drive); 3] = [
            (
                "germanium gate at 1.2 kHz",
                Pad::Guitar,
                Box::new(|t| 0.6 * (TAU * 1_200.0 * t).sin()),
            ),
            (
                "line level through the pad",
                Pad::Pad,
                Box::new(|t| 3.0 * (TAU * 150.0 * t).sin()),
            ),
            ("a bent note through the pad", Pad::Pad, Box::new(bend)),
        ];
        for (label, pad, mut sample) in scenarios {
            let mut face = Face::with_build(rate, [0.5, 0.5, 0.5], Build::GERMANIUM, pad);
            let mut was = label
                .contains("1.2 kHz")
                .then(|| Face::with_build(rate, [0.5, 0.5, 0.5], Build::GERMANIUM, Pad::Guitar));
            for _ in 0..(0.02 * rate) as usize {
                face.tick(0.0);
                if let Some(old) = was.as_mut() {
                    tick_old(old, 0.0);
                }
            }
            let mut exhausted = 0;
            for i in 0..(0.35 * rate) as usize {
                let t = i as f64 * dt;
                let x = sample(t);
                let _ = face.tick(x);
                let (steps, _warm, _exit, _ctx) = face.probe.expect("every tick records its solve");
                assert!(
                    steps < MAX_PASSES,
                    "{label}: tick {i} at x {x:.3} ran the solver out at {steps}"
                );
                if let Some(old) = was.as_mut() {
                    let (_, paid, _) = tick_old(old, x);
                    if paid >= 32 {
                        exhausted += 1;
                    }
                }
            }
            if label.contains("1.2 kHz") {
                assert!(
                    exhausted > 0,
                    "the old capped loop never exhausted on this note; \
                     the crack this witness keeps honest would be gone"
                );
            }
        }
    }

    #[test]
    fn the_pair_biases_where_the_published_analyses_measure_it() {
        // The published rest points: the first collector half a volt or so
        // (the design article's table: about half), the second near half the
        // nine-volt rail. Both builds must sit there, in the active region,
        // before a note ever arrives.
        for build in [Build::GERMANIUM, Build::SILICON] {
            let face = Face::with_build(384_000.0, [0.5, 0.5, 0.5], build, Pad::Guitar);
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
        let mut face = Face::with_build(48_000.0, [0.5, 0.5, 0.8], Build::GERMANIUM, Pad::Guitar);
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
        // Measured through a leak-free window, "nearly indistinguishable"
        // means both builds leave a whisper on the straight part of the
        // curve — a hundredth of the fundamental of even-order content
        // or less — and neither makes more than two and a half times the
        // other's. (The old bound, fifteen percent of the larger, was a
        // leak artifact: the leak's floor was bigger than the difference
        // it could see.)
        let quiet = |build| harmonics([0.5, 0.5, 0.9], build, 0.001).0;
        let (ge, si) = (quiet(Build::GERMANIUM), quiet(Build::SILICON));
        assert!(ge.max(si) < 0.02, "quiet {ge} {si}");
        assert!(
            (ge - si).abs() < 1.5 * ge.min(si),
            "quiet builds differ: {ge} {si}"
        );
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
            let mut face =
                Face::with_build(48_000.0, [0.5, 0.5, volume], Build::GERMANIUM, Pad::Guitar);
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
            let mut muted = Face::with_build(384_000.0, [1.0, 0.5, 0.0], build, Pad::Guitar);
            let mut loud = Face::with_build(384_000.0, [1.0, 0.5, 1.0], build, Pad::Guitar);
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
        let mut face = Face::new(
            48_000.0,
            [1.0, 0.5, 0.9],
            Pad::Guitar,
            crate::controls::Build::Germanium,
        );
        let start = std::time::Instant::now();
        for i in 0..48_000 {
            face.tick((i as f64 * 0.004).sin());
        }
        let micros = start.elapsed().as_micros() as f64 / 48_000.0;
        eprintln!("{micros:.2} us per sample");
        assert!(micros < 25.0, "{micros} us per sample");
        // And the drive the sweep found hardest: line level through the
        // pad at full fuzz, tone up — the setting whose ticks the tail
        // measurement caught wanting eleven hundred passes — at the
        // eight-times rate the oversampled session actually runs. The
        // marathon ticks are rare; the mean is what pays the rent, and
        // two and a half microseconds a tick says a solver that averages
        // near two steps keeps the eighth-of-a-block budget with room
        // for the host's own work.
        use std::f64::consts::TAU;
        let rate = 384_000.0;
        let dt = 1.0 / rate;
        let mut padded = Face::with_build(rate, [1.0, 0.7, 1.0], Build::GERMANIUM, Pad::Pad);
        let start = std::time::Instant::now();
        let mut phase = 0.0f64;
        for i in 0..(2.0 * rate) as usize {
            let t = i as f64 * dt;
            let f = if t < 0.5 {
                150.0
            } else if t < 0.8 {
                150.0 + 1_050.0 * (t - 0.5) / 0.3
            } else if t < 1.1 {
                110.0 + 220.0 * (t - 0.8) / 0.3
            } else {
                660.0
            };
            phase += TAU * f * dt;
            padded.tick(3.0 * phase.sin());
        }
        let ticks = 2.0 * rate;
        let micros = start.elapsed().as_micros() as f64 / ticks;
        eprintln!("{micros:.2} us per tick at the pad's hardest");
        assert!(
            micros < 2.5,
            "eight-times oversampling owes 2.6 us: {micros}"
        );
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

    #[test]
    fn the_silicon_build_ships_where_the_germanium_tone_knob_ends() {
        // The silicon reprint carries the celebrated hundred nanofarads as
        // its stock part, so on that build the tone knob's expression has
        // no range at all: every position is bit-identical to the knob at
        // nothing — the mod is already in the box, which is why the panel
        // leaves the dial off the silicon Face.
        for tone in [0.0, 0.5, 1.0] {
            for frequency in [60.0, 1_000.0, 5_000.0] {
                assert_eq!(
                    gain([0.5, tone, 0.9], Build::SILICON, frequency),
                    gain([0.5, 0.0, 0.9], Build::SILICON, frequency),
                    "silicon tone at {tone} moved {frequency} Hz",
                );
            }
        }
    }

    #[test]
    fn the_pad_cannot_reach_past_the_input_capacitor() {
        // C1 stands between the pad and both transistors, so the declared
        // deviation must be provably blind at the quiescent point: from
        // bare jack to pad, every rest node and every companion history
        // arrives at the same bits, and silence at the pad stays exactly
        // the silence it was before the selector existed.
        for build in [Build::GERMANIUM, Build::SILICON] {
            let guitar = Face::with_build(48_000.0, [0.5, 0.5, 0.5], build, Pad::Guitar);
            let mut padded = Face::with_build(48_000.0, [0.5, 0.5, 0.5], build, Pad::Pad);
            let rest = [
                ("base", guitar.base, padded.base),
                ("shared", guitar.shared, padded.shared),
                ("emitter", guitar.emitter, padded.emitter),
                ("collector", guitar.collector, padded.collector),
            ];
            for (node, a, b) in rest {
                assert_eq!(a.to_bits(), b.to_bits(), "{node} moved on a pad: {a} {b}");
            }
            // Silence through a divider is still silence: a hundred
            // thousand silent samples may fold the companion's history
            // through the pad's algebra, but they must not carry a
            // picovolt of it to the output or the nodes.
            for _ in 0..100_000 {
                assert!(padded.tick(0.0).abs() < 1e-9);
            }
            assert!((padded.base - guitar.base).abs() < 1e-9);
            assert!((padded.collector - guitar.collector).abs() < 1e-9);
        }
    }

    #[test]
    fn the_pad_dims_the_box_by_the_divider_it_claims() {
        // 8k2 series, 1k shunt in front of C1: the divider alone is a
        // ninth. Measured into the box's own working input it is more —
        // the published few-hundred-ohm load set against the pad's 891
        // ohms joins the divider — and the panel's promise is the whole
        // of it: about thirty decibels less everywhere a note lives.
        let at = |pad, frequency| gain_at([0.5, 0.5, 0.9], Build::GERMANIUM, pad, frequency);
        for frequency in [200.0, 375.0, 1_500.0, 2_000.0, 6_000.0] {
            let dimming = at(Pad::Guitar, frequency) / at(Pad::Pad, frequency);
            assert!(
                dimming > 20.0 && dimming < 35.0,
                "{frequency}: dimmed by {dimming}, asked for about thirty decibels"
            );
        }
        // And the famous bass hole, measured where C1 cuts it: the pad
        // dims the sixty-hertz end less than the two-kilohertz middle
        // (the pad's source impedance joins the resistance C1 charges
        // through, pulling its corner down), so the selector fills part
        // of the hole rather than deepening it.
        let (hole_guitar, hole_pad) = (
            at(Pad::Guitar, 2_000.0) / at(Pad::Guitar, 60.0),
            at(Pad::Pad, 2_000.0) / at(Pad::Pad, 60.0),
        );
        assert!(hole_pad < 0.8 * hole_guitar, "{hole_guitar} vs {hole_pad}");
    }

    #[test]
    fn the_pad_buys_the_loud_note_headroom() {
        // The reason the reissues carry the switch at all. This box at
        // half fuzz squares off a ten-millivolt note — that is its
        // published character, and the user's ears have confirmed it —
        // and the very same note through the pad arrives a twenty-seventh
        // as large and stays on the straight part of the curve. Odd-order
        // content is the tell: squared off it is a third of the
        // fundamental, linear it is two hundredths.
        let (_, bare_odd) = harmonics_at([0.5, 0.5, 0.9], Build::GERMANIUM, Pad::Guitar, 0.01);
        let (_, padded_odd) = harmonics_at([0.5, 0.5, 0.9], Build::GERMANIUM, Pad::Pad, 0.01);
        assert!(
            bare_odd > 0.15,
            "the bare box at {bare_odd} is not squared off"
        );
        assert!(
            padded_odd < 0.02 && padded_odd < 0.15 * bare_odd,
            "the pad left {padded_odd} of {bare_odd}"
        );
    }

    /// A deterministic drive that visits the solver's hard country: rests,
    /// a moderate two-tone, gated bursts, and the full-scale slam that
    /// throws the warm start off the settled path.
    fn golden_drive(i: usize) -> f64 {
        let t = i as f64;
        let burst = (t / 600.0).sin() > 0.0;
        if burst {
            if (t / 97.0).sin() > 0.6 {
                (t * 0.041).sin()
            } else {
                0.5 * ((t * 0.037).sin() + 0.3 * (t * 0.11).cos())
            }
        } else if (t / 1500.0).sin() > 0.0 {
            0.15 * (t * 0.023).sin()
        } else {
            0.0
        }
    }

    /// The approximation's unit fence: the whole clamped range, densely
    /// swept, with the reduction's own boundaries — every integer
    /// multiple of ln 2 the clamp can reach and the points an epsilon
    /// either side of it — swept too, because those are where the range
    /// reduction's rounding lands. The promise it checks is the one
    /// `fast_exp` claims: a relative error against glibc's `exp` under
    /// 1e-11 everywhere, and `fast_exp(0.0)` exactly one, as libm's is —
    /// the bit a box at rest builds its honest zero residual from.
    #[test]
    fn the_fast_exp_stays_within_its_promised_error() {
        let mut worst = 0.0f64;
        let mut v = -30.0f64;
        while v <= 26.0 {
            let reference = v.exp();
            let got = fast_exp(v);
            assert!(got.is_finite(), "fast_exp({v}) left the finite world");
            worst = worst.max(((got - reference) / reference).abs());
            v += 1e-4;
        }
        for k in -45i64..40 {
            for eps in [-1e-9f64, -1e-14, 0.0, 1e-14, 1e-9] {
                let x = k as f64 * std::f64::consts::LN_2 + eps;
                if !(-30.0..=26.0).contains(&x) {
                    continue;
                }
                let reference = x.exp();
                worst = worst.max(((fast_exp(x) - reference) / reference).abs());
            }
        }
        assert!(
            worst < 1e-11,
            "the polynomial strayed {worst:.2e} from libm"
        );
        assert_eq!(fast_exp(0.0).to_bits(), 1.0f64.to_bits());
    }

    /// Everything the shipped solver does per sample, frozen: the
    /// pre-approximation arithmetic, verbatim, with glibc's `exp` where
    /// the hot path now runs `fast_exp`. A copy on purpose — a reference
    /// generic over the exponential would track whatever the shipped code
    /// grew and witness nothing, while this one is allowed to be
    /// redundant, because its whole job is to be the bits that were.
    ///
    /// The transcription is witnessed, not trusted: the fence below
    /// drives `tick_ref` over the golden drive from a libm-solved rest
    /// and holds it to the hash constants the shipped solver froze
    /// before the approximation went in. Any drift between this copy and
    /// the arithmetic it claims to preserve shows up there, not in the
    /// bound it is asked to hold.
    fn exponential_ref(nvt: f64, v: f64) -> f64 {
        (v / nvt).clamp(-30.0, 26.0).exp()
    }

    fn currents_ref(junction: Junction, vbe: f64, vbc: f64) -> (f64, f64) {
        let back = junction.is / 20.0;
        let forward = exponential_ref(junction.nvt, vbe) - 1.0;
        let reverse = exponential_ref(junction.nvt, vbc) - 1.0;
        (
            junction.is / junction.beta * forward + back * reverse,
            junction.is * (forward - reverse) - back * reverse,
        )
    }

    fn slopes_ref(junction: Junction, vbe: f64, vbc: f64) -> Slopes {
        let back = junction.is / 20.0;
        Slopes {
            base_forward: junction.is / junction.beta * exponential_ref(junction.nvt, vbe)
                / junction.nvt,
            base_reverse: back * exponential_ref(junction.nvt, vbc) / junction.nvt,
            collector_forward: junction.is * exponential_ref(junction.nvt, vbe) / junction.nvt,
            collector_reverse: -(junction.is + back) * exponential_ref(junction.nvt, vbc)
                / junction.nvt,
        }
    }

    fn nodes_ref(context: &Context, u: [f64; 4], f: &mut [f64; 4]) -> f64 {
        let [base, shared, emitter, collector] = u;
        let q1 = currents_ref(context.first, base, base - shared);
        let q2 = currents_ref(context.second, shared - emitter, shared - collector);
        let in_flow = context.in_g * (context.x - base) + context.in_h;
        f[0] = -in_flow + q1.0 + (base - emitter) * context.feedback;
        f[1] = (shared - RAIL) * context.first_load + q1.1 + q2.0;
        f[2] = -(q2.0 + q2.1)
            + emitter * context.emitter_load
            + context.wiper_source
            + (emitter - base) * context.feedback;
        let tap =
            (collector * context.split + RAIL * context.tap_g - context.source) / context.tap_total;
        f[3] = q2.1 + (collector - tap) * context.split;
        f.iter().fold(0.0f64, |a, e| a.max(e.abs()))
    }

    fn jacobian_ref(context: &Context, u: [f64; 4], j: &mut [[f64; 4]; 4]) {
        let [base, shared, emitter, collector] = u;
        let q1 = slopes_ref(context.first, base, base - shared);
        let q2 = slopes_ref(context.second, shared - emitter, shared - collector);
        j[0] = [
            context.in_g + q1.base_forward + q1.base_reverse + context.feedback,
            -q1.base_reverse,
            -context.feedback,
            0.0,
        ];
        j[1] = [
            q1.collector_forward + q1.collector_reverse,
            context.first_load - q1.collector_reverse + q2.base_forward + q2.base_reverse,
            -q2.base_forward,
            -q2.base_reverse,
        ];
        j[2] = [
            -context.feedback,
            -(q2.base_forward + q2.base_reverse + q2.collector_forward + q2.collector_reverse),
            q2.base_forward + q2.collector_forward + context.emitter_load + context.feedback,
            q2.base_reverse + q2.collector_reverse,
        ];
        j[3] = [
            0.0,
            q2.collector_forward + q2.collector_reverse,
            -q2.collector_forward,
            -q2.collector_reverse + context.split * (1.0 - context.split / context.tap_total),
        ];
    }

    fn newton_ref(context: &Context, u: &mut [f64; 4]) -> u32 {
        let mut f = [0.0; 4];
        let mut residual = nodes_ref(context, *u, &mut f);
        if residual == 0.0 {
            return 0;
        }
        for pass in 0..MAX_PASSES {
            if pass > 0 && residual < 1e-12 {
                return pass;
            }
            let mut j = [[0.0; 4]; 4];
            jacobian_ref(context, *u, &mut j);
            let Some(step) = solve4(&mut j, [-f[0], -f[1], -f[2], -f[3]]) else {
                return pass + 1;
            };
            let mut gain = (0.5 / step.iter().map(|s| s.abs()).fold(1e-9, f64::max)).min(1.0);
            let mut trial = *u;
            let mut best = [0.0; 4];
            for slot in 0..4 {
                trial[slot] = u[slot] + gain * step[slot];
            }
            let mut improved = nodes_ref(context, trial, &mut best);
            for _ in 0..8 {
                if improved <= residual {
                    break;
                }
                gain *= 0.5;
                for slot in 0..4 {
                    trial[slot] = u[slot] + gain * step[slot];
                }
                improved = nodes_ref(context, trial, &mut best);
            }
            *u = trial;
            f = best;
            residual = improved;
        }
        MAX_PASSES
    }

    /// The rest point the pre-approximation solver arrived at: the same
    /// open-circuit solve `energise` runs, from the constructor's own
    /// starting guess, with the libm Newton pass. The twin's nodes and
    /// companion histories are rewritten to it, so a frozen face starts
    /// exactly where the original shipped box started.
    fn energise_ref(face: &mut Face) {
        let top = (FUZZ * (1.0 - face.fuzz)).max(CONTACT);
        let bottom = (FUZZ * face.fuzz).max(CONTACT);
        let context = Context {
            x: 0.0,
            in_g: 0.0,
            in_h: 0.0,
            feedback: FEEDBACK.recip(),
            first_load: FIRST_LOAD.recip(),
            emitter_load: (top + bottom).recip(),
            wiper_source: 0.0,
            split: SPLIT.recip(),
            tap_g: face.build.tap.recip(),
            tap_total: SPLIT.recip() + face.build.tap.recip(),
            source: 0.0,
            first: junction(face.build.first_is, face.build.first_beta, face.build.nvt),
            second: junction(face.build.second_is, face.build.second_beta, face.build.nvt),
        };
        // The constructor's own guess, restored: the solve's walk depends
        // on where it starts, and the frozen bits start here.
        let mut u = [0.2, 0.7, 0.5, 4.5];
        newton_ref(&context, &mut u);
        let [base, shared, emitter, collector] = u;
        let wiper = emitter * bottom.recip() / (top.recip() + bottom.recip());
        let tap = (collector * SPLIT.recip() + RAIL * face.build.tap.recip())
            / (SPLIT.recip() + face.build.tap.recip());
        face.input.history = face.input.conductance * base;
        face.bypass.history = -face.bypass.conductance * wiper;
        face.output.history = -face.output.conductance * tap;
        face.base = base;
        face.shared = shared;
        face.emitter = emitter;
        face.collector = collector;
    }

    /// The box as the pre-approximation solver would have built it:
    /// constructed, then re-rested at the libm DC point from the
    /// constructor's own guess.
    fn frozen_face(controls: [f64; 3], build: Build, pad: Pad) -> Face {
        let mut face = Face::with_build(384_000.0, controls, build, pad);
        energise_ref(&mut face);
        face
    }

    /// The shipped `tick`'s arithmetic with the libm solver underneath:
    /// the same folding, the same context, the same commits, sample for
    /// sample — ledger and probe included, so an A/B against the shipped
    /// tick differs by the exponential and nothing else. The recording
    /// feeds no one; it is mirrored only to keep the two sides paying
    /// the same bookkeeping.
    fn tick_ref(face: &mut Face, x: f64) -> f64 {
        let top = (FUZZ * (1.0 - face.fuzz)).max(CONTACT);
        let bottom = (FUZZ * face.fuzz).max(CONTACT);
        let top_g = top.recip();
        let wiper_total = top_g + bottom.recip() + face.bypass.conductance;
        let wiper_share = top_g / wiper_total;
        let emitter_load = top_g * (1.0 - wiper_share);
        let wiper_source = wiper_share * face.bypass.history;

        let wiper_top = (VOLUME * (1.0 - face.level)).max(CONTACT);
        let wiper_bottom = 1.0 / ((VOLUME * face.level).max(CONTACT).recip() + LOAD.recip());
        let volume_g = 1.0 / (wiper_top + wiper_bottom);
        let out_g = face.output.conductance;
        let fold = out_g * volume_g / (out_g + volume_g);
        let source = face.output.history * volume_g / (out_g + volume_g);
        let tap_g = face.build.tap.recip();
        let tap_total = SPLIT.recip() + tap_g + fold;

        let pad_load = 1.0 + face.pad_z * face.input.conductance;
        let in_g = face.input.conductance / pad_load;
        let in_h = face.input.history / pad_load;
        let drive = face.pad_share * x;

        let context = Context {
            x: drive,
            in_g,
            in_h,
            feedback: FEEDBACK.recip(),
            first_load: FIRST_LOAD.recip(),
            emitter_load,
            wiper_source,
            split: SPLIT.recip(),
            tap_g,
            tap_total,
            source,
            first: junction(face.build.first_is, face.build.first_beta, face.build.nvt),
            second: junction(face.build.second_is, face.build.second_beta, face.build.nvt),
        };

        let mut u = [face.base, face.shared, face.emitter, face.collector];
        let warm = u;
        let steps = newton_ref(&context, &mut u);
        face.probe = Some((steps, warm, u, context));
        face.solves += 1;
        face.passes += u64::from(steps);
        face.worst = face.worst.max(steps);

        let wiper = u[2] * wiper_share - face.bypass.history / wiper_total;
        let tap = (u[3] * SPLIT.recip() + RAIL * tap_g - source) / tap_total;
        let pot_top = (tap * out_g + face.output.history) / (out_g + volume_g);
        let signal = pot_top * wiper_bottom / (wiper_top + wiper_bottom);
        let plate = drive - face.pad_z * (in_g * (drive - u[0]) + in_h);
        face.input.commit(plate, u[0]);
        face.bypass.commit(wiper, 0.0);
        face.output.commit(tap, pot_top);
        face.base = u[0];
        face.shared = u[1];
        face.emitter = u[2];
        face.collector = u[3];
        signal
    }

    /// The end-to-end fence, in two halves.
    ///
    /// The frozen libm copy of the solver, driven over 8,192 samples of
    /// the hard drive through both builds and both pads from a
    /// libm-solved rest, must still hash to the constants the shipped
    /// solver froze before the approximation went in — that half proves
    /// the copy never drifted from the arithmetic it preserves. Those
    /// constants outlive the experiment that motivated the fence: a
    /// fused evaluation — currents and Jacobian slopes off one pair of
    /// exponentials, the lever Fizz Tune ships — was built here, proven
    /// bit-identical by witnesses, and then measured against the split
    /// loop on an interleaved A/B: it lost every round of every scenario,
    /// because this box's line search evaluates several trials per pass
    /// and the fused form pays the slope arithmetic on each of them,
    /// where the split form pays it once. The optimizer had already
    /// commoned the duplicate exponentials the fusion was meant to save.
    /// The split solver stays; the fence stays with it.
    ///
    /// The other half is the promise the approximation made: the shipped
    /// solver's output, against that frozen solver's, sample for sample.
    /// Two measures, because the box's output is exactly zero at rest —
    /// a ratio there would be a ratio of two roundings — so the bound
    /// is relative to the signal wherever the signal speaks, and an
    /// absolute nanovolt everywhere, a thousand times below the
    /// quietest thing this box has ever been asked to keep.
    #[test]
    fn the_fast_solver_tracks_the_frozen_libm_solver() {
        let mut hashes = [0u64; 4];
        let mut mixes = [0u64; 4];
        let mut worst_relative = 0.0f64;
        let mut worst_absolute = 0.0f64;
        for (slot, (build, pad)) in [
            (Build::GERMANIUM, Pad::Guitar),
            (Build::GERMANIUM, Pad::Pad),
            (Build::SILICON, Pad::Guitar),
            (Build::SILICON, Pad::Pad),
        ]
        .into_iter()
        .enumerate()
        {
            let mut face = Face::with_build(384_000.0, [1.0, 0.5, 0.9], build, pad);
            let mut frozen = frozen_face([1.0, 0.5, 0.9], build, pad);
            let mut hash = 0xcbf2_9ce4_8422_2325u64;
            let mut mix = 0x9e37_79b9_7f4a_7c15u64;
            for i in 0..8_192 {
                let x = golden_drive(i);
                let shipped = face.tick(x);
                let reference = tick_ref(&mut frozen, x);
                let bits = reference.to_bits();
                hash ^= bits;
                hash = hash.wrapping_mul(0x0100_0000_01b3);
                mix = (mix ^ bits).wrapping_mul(0x9e37_79b9_7f4a_7c15);
                mix ^= mix >> 29;
                let absolute = (shipped - reference).abs();
                worst_absolute = worst_absolute.max(absolute);
                // Relative where the reference speaks (above a millivolt),
                // a millivolt-referenced floor where silence takes over.
                worst_relative = worst_relative.max(absolute / reference.abs().max(1e-3));
            }
            hashes[slot] = hash;
            mixes[slot] = mix;
        }
        assert_eq!(
            hashes,
            [
                0x5ecb_c988_33ca_d685,
                0xf747_21fb_2279_1578,
                0x4769_61e8_7f0d_b2b1,
                0x3307_424d_cdf1_a7b7,
            ],
            "the frozen copy drifted from the bits it preserves"
        );
        assert_eq!(
            mixes,
            [
                0xd19e_d44c_f518_9770,
                0x512b_2749_0777_14dc,
                0x6d9c_4451_afe8_e71d,
                0xcd95_73da_55c1_5663,
            ],
            "the frozen mix drifted from the bits it preserves"
        );
        eprintln!(
            "the approximation's worst sample: {worst_absolute:.2e} V absolute, \
             {worst_relative:.2e} referenced"
        );
        assert!(
            worst_relative < 1e-9,
            "the approximation strayed {worst_relative:.2e} from the frozen solver"
        );
        assert!(
            worst_absolute < 1e-9,
            "the approximation strayed {worst_absolute:.2e} V in absolute terms"
        );
    }

    /// A/B timing instrument, not a witness: it prints, it asserts
    /// nothing. This machine never offers a quiet window long enough to
    /// time a whole block on — the read that survives its noise is
    /// pairing the solvers at fine grain: each pair times the shipped
    /// tick and the frozen libm copy over the same 512 samples of the
    /// same drive, back to back, alternating which runs first, so both
    /// see the same machine state within a pair and drift between pairs
    /// lands on both equally. The median of a few thousand pair ratios
    /// is the read; the pass totals say whether the two solvers walked
    /// the same Newton steps to get there. Run with `--release --ignored
    /// --nocapture`, ideally on the quietest core available.
    #[test]
    #[ignore = "A/B timing instrument: run with --release --ignored"]
    fn the_fast_exp_ab_against_the_frozen_libm_solver() {
        const CHUNK: usize = 512;
        const PAIRS: usize = 4_000;
        const WARM: usize = 4 * CHUNK;

        fn grind(i: usize) -> f64 {
            if (i as f64 / 768.0).sin() > 0.0 {
                1.0
            } else {
                -1.0
            }
        }
        fn line_level(i: usize) -> f64 {
            3.0 * (std::f64::consts::TAU * 150.0 * i as f64 / 384_000.0).sin()
        }

        type Scenario = (&'static str, [f64; 3], Pad, fn(usize) -> f64);
        let scenarios: [Scenario; 3] = [
            ("golden", [1.0, 0.5, 0.9], Pad::Guitar, golden_drive),
            ("grind", [1.0, 0.7, 1.0], Pad::Guitar, grind),
            ("pad", [1.0, 0.7, 1.0], Pad::Pad, line_level),
        ];
        for (name, controls, pad, drive) in scenarios {
            let mut face = Face::with_build(384_000.0, controls, Build::GERMANIUM, pad);
            let mut frozen = frozen_face(controls, Build::GERMANIUM, pad);
            for i in 0..WARM {
                let x = drive(i);
                face.tick(x);
                tick_ref(&mut frozen, x);
            }
            // Slot 0 is the shipped solver, slot 1 the frozen copy.
            let mut ratios: Vec<f64> = Vec::with_capacity(PAIRS);
            for pair in 0..PAIRS {
                let first = pair % 2;
                let mut times = [0.0f64; 2];
                for slot in [first, 1 - first] {
                    let start = std::time::Instant::now();
                    match slot {
                        0 => {
                            for i in 0..CHUNK {
                                face.tick(drive(WARM + pair * CHUNK + i));
                            }
                        }
                        _ => {
                            for i in 0..CHUNK {
                                tick_ref(&mut frozen, drive(WARM + pair * CHUNK + i));
                            }
                        }
                    }
                    times[slot] = start.elapsed().as_secs_f64();
                }
                ratios.push(times[1] / times[0]);
            }
            // The ledgers counted warm-up and pairs alike; read once.
            let passes = [face.passes, frozen.passes];
            ratios.sort_by(f64::total_cmp);
            let favor = ratios.iter().filter(|r| **r > 1.0).count();
            eprintln!(
                "{name} verdict: median pair x{:.4}, quartiles x{:.4}/x{:.4}, \
                 {favor}/{PAIRS} pairs favor fast, passes {} vs {}",
                ratios[PAIRS / 2],
                ratios[PAIRS / 4],
                ratios[PAIRS * 3 / 4],
                passes[0],
                passes[1]
            );
        }
    }
}
