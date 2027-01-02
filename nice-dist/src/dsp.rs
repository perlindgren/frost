//! Independent BS808/BS9/OH-1/SH-1/CAT signal-path approximations.
//! Inspired by the TS808/TS9/OD-1/SD-1/RAT circuits; see README.md and
//! docs/plugin-inspiration.md for source attribution and limits.
#![allow(clippy::needless_range_loop)]
#[path = "dsp/cat.rs"]
mod cat;
#[path = "dsp/face.rs"]
mod face;
#[path = "dsp/fz1.rs"]
mod fz1;
#[path = "dsp/muff.rs"]
mod muff;
use crate::controls::{Build, Pad, Variant};
/// The Face solver's step cap, stated at the door: the plugin publishes its
/// solver numbers normalized against it, and a host that reads them must
/// multiply by the same cap the solver itself enforces.
pub use face::MAX_PASSES;
use nice_common::oversample::{Oversampling, Resampler, TAPS, fir};
const CONTACT: f64 = 0.1;
const IS: f64 = 2.52e-9; // nominal silicon pair, not a measured pedal fit
const NVT: f64 = 0.045;
const LATENCY: u32 = 32;

#[derive(Clone, Copy)]
pub struct Controls {
    pub drive: f32,
    pub tone: f32,
    pub level: f32,
}
impl Default for Controls {
    fn default() -> Self {
        Self {
            drive: 0.5,
            tone: 0.5,
            level: 0.5,
        }
    }
}
fn position(x: f32) -> f64 {
    if x.is_finite() {
        f64::from(x).clamp(0.0, 1.0)
    } else {
        0.5
    }
}
#[derive(Clone, Copy)]
enum Port {
    Node(usize),
    Source(usize),
    Ground,
}
use Port::{Ground as G, Node as N, Source as S};

#[derive(Clone, Copy)]
struct Capacitor {
    a: Port,
    b: Port,
    conductance: f64,
    history: f64,
}
impl Capacitor {
    fn new(a: Port, b: Port, farads: f64, rate: f64) -> Self {
        Self {
            a,
            b,
            conductance: 2.0 * rate * farads,
            history: 0.0,
        }
    }
    fn update(&mut self, nodes: &[f64], sources: &[f64; 2]) {
        let voltage = voltage(self.a, nodes, sources) - voltage(self.b, nodes, sources);
        self.history = -2.0 * self.conductance * voltage - self.history;
    }
}
fn voltage(port: Port, nodes: &[f64], sources: &[f64; 2]) -> f64 {
    match port {
        N(i) => nodes[i],
        S(i) => sources[i],
        G => 0.0,
    }
}

/// A passive network, factorized only when a knob moves. Capacitor histories
/// remain physical voltages/currents when resistances change.
#[derive(Clone)]
struct Network<const SIZE: usize, const CAPS: usize> {
    matrix: [[f64; SIZE]; SIZE],
    inverse: [[f64; SIZE]; SIZE],
    sources: [[f64; 2]; SIZE],
    caps: [Capacitor; CAPS],
    // An amplifier equation replaces this KCL row; source 1 supplies its RHS.
    constraint_row: Option<usize>,
}
impl<const SIZE: usize, const CAPS: usize> Network<SIZE, CAPS> {
    fn new(caps: [Capacitor; CAPS]) -> Self {
        Self {
            matrix: [[0.0; SIZE]; SIZE],
            inverse: [[0.0; SIZE]; SIZE],
            sources: [[0.0; 2]; SIZE],
            caps,
            constraint_row: None,
        }
    }
    fn begin(&mut self) {
        self.matrix = [[0.0; SIZE]; SIZE];
        self.sources = [[0.0; 2]; SIZE];
        for i in 0..CAPS {
            let cap = self.caps[i];
            self.stamp(cap.a, cap.b, cap.conductance);
        }
    }
    fn resistor(&mut self, a: Port, b: Port, ohms: f64) {
        self.stamp(a, b, 1.0 / ohms.max(CONTACT));
    }
    fn stamp(&mut self, a: Port, b: Port, conductance: f64) {
        for (from, to) in [(a, b), (b, a)] {
            if let N(i) = from {
                self.matrix[i][i] += conductance;
                match to {
                    N(j) => self.matrix[i][j] -= conductance,
                    S(j) => self.sources[i][j] += conductance,
                    G => {}
                }
            }
        }
    }
    fn finish(&mut self) {
        let mut a = self.matrix;
        let mut inv = [[0.0; SIZE]; SIZE];
        for i in 0..SIZE {
            inv[i][i] = 1.0;
        }
        for col in 0..SIZE {
            let mut pivot = col;
            for row in col + 1..SIZE {
                if a[row][col].abs() > a[pivot][col].abs() {
                    pivot = row;
                }
            }
            a.swap(col, pivot);
            inv.swap(col, pivot);
            let scale = a[col][col].recip();
            for j in 0..SIZE {
                a[col][j] *= scale;
                inv[col][j] *= scale;
            }
            for row in 0..SIZE {
                if row == col {
                    continue;
                }
                let weight = a[row][col];
                for j in 0..SIZE {
                    a[row][j] -= weight * a[col][j];
                    inv[row][j] -= weight * inv[col][j];
                }
            }
        }
        self.inverse = inv;
    }
    fn solve(&self, sources: [f64; 2]) -> [f64; SIZE] {
        let mut rhs = [0.0; SIZE];
        for i in 0..SIZE {
            rhs[i] = self.sources[i][0] * sources[0] + self.sources[i][1] * sources[1];
        }
        for cap in &self.caps {
            if let N(i) = cap.a {
                rhs[i] -= cap.history;
            }
            if let N(i) = cap.b {
                rhs[i] += cap.history;
            }
        }
        if let Some(row) = self.constraint_row {
            rhs[row] = sources[1];
        }
        let mut result = [0.0; SIZE];
        for i in 0..SIZE {
            for j in 0..SIZE {
                result[i] += self.inverse[i][j] * rhs[j];
            }
        }
        result
    }
    fn commit(&mut self, nodes: &[f64; SIZE], sources: [f64; 2]) {
        for cap in &mut self.caps {
            cap.update(nodes, &sources);
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Filter {
    b0: f64,
    b1: f64,
    a1: f64,
    x: f64,
    y: f64,
}
impl Filter {
    fn highpass(rate: f64, cap: f64, series: f64, load: f64) -> Self {
        let k = 2.0 * rate * cap;
        let denominator = 1.0 + k * (series + load);
        let b0 = k * load / denominator;
        Self {
            b0,
            b1: -b0,
            a1: (1.0 - k * (series + load)) / denominator,
            ..Self::default()
        }
    }
    /// One RC low pass — the shape of a lag capacitor across a buffered
    /// resistor. Capacitor histories survive retuning because only the
    /// coefficients move, the same rule `highpass` follows.
    fn lowpass(rate: f64, res: f64, cap: f64) -> Self {
        let k = 2.0 * rate * res * cap;
        let denominator = 1.0 + k;
        Self {
            b0: 1.0 / denominator,
            b1: 1.0 / denominator,
            a1: (1.0 - k) / denominator,
            ..Self::default()
        }
    }
    fn tick(&mut self, x: f64) -> f64 {
        let y = self.b0 * x + self.b1 * self.x - self.a1 * self.y;
        self.x = x;
        self.y = y;
        y
    }
}

/// Fast symmetric feedback solution shared by both Tube Screamer variants.
fn symmetric_feedback_voltage(current: f64, g: f64) -> f64 {
    let target = current.abs();
    if target == 0.0 {
        return 0.0;
    }
    let mut lo = 0.0;
    let mut hi = (target / g).min(NVT * (target / (2.0 * IS)).asinh());
    let mut v = hi;
    for _ in 0..20 {
        let a = v / NVT;
        let error = g * v + 2.0 * IS * a.sinh() - target;
        if error.abs() < 1e-22 + target * 1e-12 {
            break;
        }
        if error > 0.0 {
            hi = v;
        } else {
            lo = v;
        }
        let next = v - error / (g + 2.0 * IS / NVT * a.cosh());
        v = if next > lo && next < hi {
            next
        } else {
            (lo + hi) * 0.5
        };
    }
    v.copysign(current)
}

/// Solve the parallel resistor/capacitor and antiparallel diode strings.
/// SH-1 has two diodes for positive output-minus-input voltage and one
/// for negative voltage; Tube Screamers have one in each direction.
fn feedback_voltage(current: f64, g: f64, variant: Variant) -> f64 {
    if !matches!(variant, Variant::Sh1 | Variant::Oh1) {
        return symmetric_feedback_voltage(current, g);
    }
    let target = current.abs();
    if target == 0.0 {
        return 0.0;
    }
    let (forward, reverse) = if current >= 0.0 {
        (2.0, 1.0)
    } else {
        (1.0, 2.0)
    };
    let mut lo = 0.0;
    let mut hi = (target / g).min(forward * NVT * (target / IS).ln_1p());
    let mut v = hi;
    for _ in 0..24 {
        let a = v / (forward * NVT);
        let b = -v / (reverse * NVT);
        let diode = IS * (a.exp_m1() - b.exp_m1());
        let error = g * v + diode - target;
        if error.abs() < 1e-22 + target * 1e-12 {
            break;
        }
        if error > 0.0 {
            hi = v;
        } else {
            lo = v;
        }
        let next = v - error / (g + IS * (a.exp() / (forward * NVT) + b.exp() / (reverse * NVT)));
        v = if next > lo && next < hi {
            next
        } else {
            (lo + hi) * 0.5
        };
    }
    v.copysign(current)
}

/// The four Tube-Screamer-family signal paths, each one hand-stamped
/// network. Boxes that are not screamers own a module instead; the enum
/// below chooses between them.
struct Screamer {
    input: Filter,
    coupling: Filter,
    ground_cap: f64,
    ground_history: f64,
    feedback_cap: f64,
    feedback_history: f64,
    resistance: f64,
    variant: Variant,
    tone: Network<5, 3>,
    level: Network<5, 2>,
    output: Filter,
    od_tone: Filter,
}
impl Screamer {
    fn new(rate: f64, c: [f64; 3], variant: Variant) -> Self {
        let oh1 = variant == Variant::Oh1;
        let sh1 = matches!(variant, Variant::Sh1 | Variant::Oh1);
        let (series, shunt, output_cap) = match variant {
            Variant::Bs808 => (100.0, 10_000.0, 10e-6),
            Variant::Bs9 => (470.0, 100_000.0, 10e-6),
            _ => (1_000.0, 100_000.0, 1e-6),
        };
        let mut circuit = Self {
            variant,
            // OH-1 R7=R8=10k, C4=18nF: inverting unity-gain low pass.
            od_tone: {
                let k = 2.0 * rate * 10_000.0 * 18e-9;
                Filter {
                    b0: -1.0 / (1.0 + k),
                    b1: -1.0 / (1.0 + k),
                    a1: (1.0 - k) / (1.0 + k),
                    ..Filter::default()
                }
            },
            input: Filter::highpass(
                rate,
                if sh1 { 47e-9 } else { 22e-9 },
                if oh1 {
                    1_000.0
                } else if sh1 {
                    10_000.0
                } else {
                    1_000.0
                },
                if sh1 { 470_000.0 } else { 510_000.0 },
            ),
            coupling: Filter::highpass(
                rate,
                if oh1 {
                    4.7e-9
                } else if sh1 {
                    18e-9
                } else {
                    1e-6
                },
                0.0,
                if sh1 { 100_000.0 } else { 10_000.0 },
            ),
            ground_cap: 2.0 * rate * 47e-9,
            ground_history: 0.0,
            feedback_cap: if sh1 { 0.0 } else { 2.0 * rate * 51e-12 },
            feedback_history: 0.0,
            resistance: 0.0,
            tone: Network::new([
                Capacitor::new(N(0), G, if sh1 { 18e-9 } else { 220e-9 }, rate),
                Capacitor::new(N(1), N(2), if sh1 { 27e-9 } else { 220e-9 }, rate),
                Capacitor::new(N(3), N(4), if sh1 { 10e-9 } else { 0.0 }, rate),
            ]),
            level: Network::new([
                Capacitor::new(S(0), N(0), 1e-6, rate),
                Capacitor::new(N(3), N(4), if sh1 { 47e-9 } else { 100e-9 }, rate),
            ]),
            output: Filter::highpass(
                rate,
                output_cap,
                series,
                1.0 / (1.0 / shunt + 1.0 / 1_000_000.0),
            ),
        };
        circuit.tune(c);
        circuit
    }
    fn tune(&mut self, [drive, tone, level]: [f64; 3]) {
        let oh1 = self.variant == Variant::Oh1;
        let sh1 = matches!(self.variant, Variant::Sh1 | Variant::Oh1);
        self.resistance = if sh1 {
            33_000.0 + 1_000_000.0 * drive
        } else {
            51_000.0 + 500_000.0 * drive * drive
        };
        self.tone.begin();
        self.tone
            .resistor(S(0), N(0), if sh1 { 10_000.0 } else { 1_000.0 });
        if !sh1 {
            self.tone.resistor(N(0), G, 10_000.0);
        }
        self.tone.resistor(N(0), N(1), 20_000.0 * tone);
        self.tone.resistor(N(1), N(3), 20_000.0 * (1.0 - tone));
        self.tone.resistor(N(2), G, if sh1 { 470.0 } else { 220.0 });
        self.tone
            .resistor(N(3), N(4), if sh1 { 10_000.0 } else { 1_000.0 });
        // Ideal second op-amp: inverting input (3) equals noninverting (0).
        // Capacitor history on the output node must not enter the ideal
        // op-amp voltage constraint (row 4 is not an output KCL equation).
        self.tone.constraint_row = Some(4);
        self.tone.matrix[4] = [-1.0, 0.0, 0.0, 1.0, 0.0];
        self.tone.finish();
        let level = if sh1 { level } else { level * level };
        let pot = if sh1 { 10_000.0 } else { 100_000.0 };
        self.level.begin();
        self.level
            .resistor(N(0), N(1), if sh1 { 4_700.0 } else { 1_000.0 });
        self.level.resistor(N(1), N(2), pot * (1.0 - level));
        self.level.resistor(N(2), G, pot * level);
        self.level
            .resistor(N(2), N(3), if sh1 && !oh1 { 22_000.0 } else { CONTACT });
        if sh1 && !oh1 {
            self.level.resistor(N(3), G, 22_000.0);
        }
        self.level
            .resistor(N(4), G, if sh1 { 1_000_000.0 } else { 510_000.0 });
        self.level.finish();
    }
    fn tick(&mut self, x: f64) -> f64 {
        let x = self.input.tick(x).clamp(-3.0, 3.0);
        let x = self.coupling.tick(x);
        let grounded =
            (self.ground_cap * x + self.ground_history) / (self.ground_cap + 1.0 / 4_700.0);
        let current = grounded / 4_700.0;
        self.ground_history = -2.0 * self.ground_cap * (x - grounded) - self.ground_history;
        let delta = feedback_voltage(
            current + self.feedback_history,
            self.resistance.recip() + self.feedback_cap,
            self.variant,
        );
        let clipped = (x + delta).clamp(-3.0, 3.0);
        self.feedback_history = 2.0 * self.feedback_cap * (clipped - x) - self.feedback_history;
        let toned = if self.variant == Variant::Oh1 {
            self.od_tone.tick(clipped).clamp(-3.0, 3.0)
        } else {
            let nodes = self.tone.solve([clipped, 0.0]);
            self.tone.commit(&nodes, [clipped, 0.0]);
            nodes[4].clamp(-3.0, 3.0)
        };
        let nodes = self.level.solve([toned, 0.0]);
        self.level.commit(&nodes, [toned, 0.0]);
        self.output.tick(nodes[4].clamp(-3.0, 3.0))
    }
}

/// The machine's signal path is one circuit, chosen by the model: the four
/// Screamers share their machinery, and every other box owns a module that
/// takes the whole tick. A new model adds an arm here; it does not add a
/// field that every other circuit builds and never reads.
// The boxes differ in size by design. Boxing the largest would put a pointer
// hop on a solve that runs every sample, and building the box would touch the
// heap at a model switch — which tests/no_alloc.rs exists to forbid, cycling
// every model through it.
#[allow(clippy::large_enum_variant)]
enum Circuit {
    Screamer(
        Screamer,
        /// The selector's clean share, applied in front of a buffered
        /// jack that has nothing else to load. Unity at the direct
        /// position, so a cut is one multiplication of the sample.
        f64,
    ),
    Cat(cat::Cat, f64),
    Clone(nice_common::clone_drive::Circuit, f64),
    Face(face::Face),
    Muff(muff::Muff, f64),
    Fz1(fz1::Fz1),
}
impl Circuit {
    /// `pad` engages the input attenuator on every box: the two built
    /// for a bare pickup switch the physical L-pad or the pad's own
    /// clean cuts at the input capacitor, and the buffered seven take
    /// the selector's clean share of the jack — a scale in front of a
    /// buffered input, which is the whole honest thing a pad could be
    /// there. A number the met box does not offer crosswalks first
    /// (`Pad::for_variant`), so the saved word means the nearest thing
    /// that box can actually deliver. `build` picks which of the Face's
    /// two documented transistor tables the box wears; every other
    /// circuit is one table and never reads that either.
    fn new(rate: f64, c: [f64; 3], variant: Variant, pad: Pad, build: Build) -> Self {
        let pad = pad.for_variant(variant);
        match variant {
            Variant::Cat => Self::Cat(cat::Cat::new(rate, c), pad.cut_share()),
            Variant::Clone => Self::Clone(
                nice_common::clone_drive::Circuit::new(rate, c),
                pad.cut_share(),
            ),
            Variant::Face => Self::Face(face::Face::new(rate, c, pad, build)),
            Variant::Muff => Self::Muff(muff::Muff::new(rate, c), pad.cut_share()),
            Variant::Fz1 => Self::Fz1(fz1::Fz1::new(rate, c, pad)),
            _ => Self::Screamer(Screamer::new(rate, c, variant), pad.cut_share()),
        }
    }
    fn tune(&mut self, c: [f64; 3]) {
        match self {
            Self::Screamer(circuit, _) => circuit.tune(c),
            Self::Cat(circuit, _) => circuit.tune(c),
            Self::Clone(circuit, _) => circuit.tune(c),
            Self::Face(circuit) => circuit.tune(c),
            Self::Muff(circuit, _) => circuit.tune(c),
            Self::Fz1(circuit) => circuit.tune(c),
        }
    }
    fn tick(&mut self, x: f64) -> f64 {
        match self {
            Self::Screamer(circuit, cut) => circuit.tick(x * *cut),
            Self::Cat(circuit, cut) => circuit.tick(x * *cut),
            Self::Clone(circuit, cut) => circuit.tick(x * *cut),
            Self::Face(circuit) => circuit.tick(x),
            Self::Muff(circuit, cut) => circuit.tick(x * *cut),
            Self::Fz1(circuit) => circuit.tick(x),
        }
    }
    /// What this circuit's solver cost since the last report, or nothing.
    /// The Face is the only model here that solves: every other circuit is
    /// closed form, and a solver ledger for a circuit that owns no solver
    /// would be a number invented rather than one measured.
    fn take_solves(&mut self) -> Option<(u64, u64, u32)> {
        match self {
            Self::Face(circuit) => Some(circuit.take_solves()),
            _ => None,
        }
    }
}

/// What the Face solver has cost lately, kept between the circuit's windows
/// and the plugin's publications. The mean is time-weighted over about half
/// a second, so it settles like the meters it is read beside and one loud
/// block cannot swing it alone; the worst holds a tick's cost for two
/// seconds after it was paid, which is long enough for a rack asking once a
/// second to always hear about it and short enough to be news again after.
#[derive(Default)]
struct SolverWatch {
    mean: f32,
    worst: f32,
    held: f32,
}

pub struct Dist {
    rate: f64,
    controls: [f64; 3],
    targets: [f64; 3],
    until_update: usize,
    mode: Oversampling,
    requested: Oversampling,
    variant: Variant,
    requested_variant: Variant,
    pad: Pad,
    requested_pad: Pad,
    build: Build,
    requested_build: Build,
    circuit: Circuit,
    solver: SolverWatch,
    resampler: Resampler,
    taps: [f64; TAPS],
    fade: f64,
    off_delay: [f64; 32],
    cursor: usize,
}
impl Dist {
    pub fn new(
        rate: f32,
        c: &Controls,
        variant: Variant,
        mode: Oversampling,
        pad: Pad,
        build: Build,
    ) -> Self {
        let rate = f64::from(rate);
        assert!(rate.is_finite() && rate >= 8_000.0);
        let values = [position(c.drive), position(c.tone), position(c.level)];
        Self {
            rate,
            controls: values,
            targets: values,
            until_update: 0,
            mode,
            requested: mode,
            variant,
            requested_variant: variant,
            pad,
            requested_pad: pad,
            build,
            requested_build: build,
            circuit: Circuit::new(rate * mode.factor() as f64, values, variant, pad, build),
            solver: SolverWatch::default(),
            resampler: Resampler::new(),
            taps: fir(mode),
            fade: 1.0,
            off_delay: [0.0; 32],
            cursor: 0,
        }
    }
    pub fn latency(&self) -> u32 {
        LATENCY
    }
    pub fn set_controls(
        &mut self,
        c: &Controls,
        variant: Variant,
        mode: Oversampling,
        pad: Pad,
        build: Build,
    ) {
        self.targets = [position(c.drive), position(c.tone), position(c.level)];
        self.requested = mode;
        self.requested_variant = variant;
        self.requested_pad = pad;
        self.requested_build = build;
    }
    pub fn reset(&mut self) {
        let controls = Controls {
            drive: self.targets[0] as f32,
            tone: self.targets[1] as f32,
            level: self.targets[2] as f32,
        };
        *self = Self::new(
            self.rate as f32,
            &controls,
            self.requested_variant,
            self.requested,
            self.requested_pad,
            self.requested_build,
        );
    }
    /// Push one sample of one signal through one circuit. The plugin hands
    /// this the mono input directly; the pedal never folds channels together,
    /// because width is the host's work, not the pedal's.
    pub fn process(&mut self, input: f32) -> f32 {
        if self.requested != self.mode
            || self.requested_variant != self.variant
            || self.requested_pad != self.pad
            || self.requested_build != self.build
        {
            self.fade = (self.fade - 1.0 / 64.0).max(0.0);
            if self.fade == 0.0 {
                self.mode = self.requested;
                self.variant = self.requested_variant;
                self.pad = self.requested_pad;
                self.build = self.requested_build;
                self.circuit = Circuit::new(
                    self.rate * self.mode.factor() as f64,
                    self.controls,
                    self.variant,
                    self.pad,
                    self.build,
                );
                // A new box is a new solver: its ledger starts at its own
                // first tick, not at the last one the previous model paid.
                self.solver = SolverWatch::default();
                self.resampler = Resampler::new();
                self.taps = fir(self.mode);
                self.off_delay = [0.0; 32];
                self.cursor = 0;
            }
        } else {
            self.fade = (self.fade + 1.0 / 64.0).min(1.0);
        }
        if self.until_update == 0 {
            let mix = 1.0 - (-16.0 / (0.010 * self.rate)).exp();
            let mut changed = false;
            for i in 0..3 {
                let error = self.targets[i] - self.controls[i];
                if error != 0.0 {
                    self.controls[i] = if error.abs() < 1e-8 {
                        self.targets[i]
                    } else {
                        self.controls[i] + mix * error
                    };
                    changed = true;
                }
            }
            if changed {
                self.circuit.tune(self.controls);
            }
            self.until_update = 16;
        }
        self.until_update -= 1;
        let x = if input.is_finite() {
            f64::from(input).clamp(-64.0, 64.0)
        } else {
            0.0
        };
        let y = if self.mode == Oversampling::Off {
            let y = self.circuit.tick(x);
            let delayed = self.off_delay[self.cursor];
            self.off_delay[self.cursor] = y;
            delayed
        } else {
            self.resampler
                .tick(x, &self.taps[..self.mode.taps()], self.mode.factor(), |x| {
                    self.circuit.tick(x)
                })
        };
        self.cursor = (self.cursor + 1) % 32;
        (y * self.fade) as f32
    }
    /// What the Face solver has cost lately: Newton steps per tick, smoothed
    /// over about half a second, and the worst single tick held for about
    /// two seconds after it was paid. The circuit reports short windows and
    /// this drains them block by block, weighting each by the `output_samples`
    /// of audio it covers — a settled box reads near one step a tick, and a
    /// bend that keeps the solution running reads as the climb a rack shows
    /// beside its audio budget. A circuit without a solver reports nothing,
    /// because there is no solver to measure.
    pub fn take_solver(&mut self, output_samples: usize) -> Option<(f32, f32)> {
        let (ticks, passes, worst) = self.circuit.take_solves()?;
        let seconds = (output_samples as f64 / self.rate).max(0.0) as f32;
        if ticks > 0 {
            let block_mean = (passes as f64 / ticks as f64) as f32;
            self.solver.mean += (block_mean - self.solver.mean) * (1.0 - (-seconds / 0.5).exp());
        }
        self.solver.held += seconds;
        let worst = worst as f32;
        if worst >= self.solver.worst || self.solver.held > 2.0 {
            self.solver.worst = worst;
            self.solver.held = 0.0;
        }
        Some((self.solver.mean, self.solver.worst))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn clone_model_matches_existing_plugin_dsp_with_fixed_controls() {
        for mode in Oversampling::ALL {
            let c = Controls {
                drive: 0.7,
                tone: 0.3,
                level: 0.8,
            };
            let mut family = Dist::new(
                48000.0,
                &c,
                Variant::Clone,
                mode,
                Pad::Guitar,
                Build::Germanium,
            );
            let mut original = nice_common::clone_drive::CloneDrive::with_oversampling(
                48000.0,
                &nice_common::clone_drive::Controls {
                    gain: c.drive,
                    treble: c.tone,
                    output: c.level,
                },
                mode,
            );
            let mut delay = [0.0; 32];
            for i in 0..4096 {
                let x = (i as f32 * 0.031).sin() * 0.3;
                let actual = family.process(x);
                let mut expected = original.process(x);
                if mode == Oversampling::Off {
                    std::mem::swap(&mut expected, &mut delay[i % 32]);
                }
                assert_eq!(actual, expected, "{mode:?}, frame {i}");
            }
        }
    }
    #[test]
    fn oh1_tone_is_fixed_and_differs_from_sh1() {
        let mut a = Circuit::new(
            384000.0,
            [0.5, 0.0, 0.7],
            Variant::Oh1,
            Pad::Guitar,
            Build::Germanium,
        );
        let mut b = Circuit::new(
            384000.0,
            [0.5, 1.0, 0.7],
            Variant::Oh1,
            Pad::Guitar,
            Build::Germanium,
        );
        let mut sd = Circuit::new(
            384000.0,
            [0.5, 0.5, 0.7],
            Variant::Sh1,
            Pad::Guitar,
            Build::Germanium,
        );
        let mut difference = 0.0;
        for i in 0..32768 {
            let x = 0.2 * (i as f64 * std::f64::consts::TAU * 750.0 / 384000.0).sin();
            let y = a.tick(x);
            assert_eq!(y, b.tick(x));
            difference += (y - sd.tick(x)).abs();
        }
        assert!(difference > 1.0);
    }
    #[test]
    fn sh1_diode_strings_are_asymmetric_and_satisfy_kirchhoff() {
        let g = 1.0 / 1_033_000.0;
        for current in [-1.0, -0.01, -0.0001, -1e-12, 1e-12, 0.0001, 0.01, 1.0] {
            let v = feedback_voltage(current, g, Variant::Sh1);
            let solved = g * v + IS * ((v / (2.0 * NVT)).exp_m1() - (-v / NVT).exp_m1());
            assert!(
                (solved - current).abs() < 1e-11 * current.abs() + 1e-20,
                "{current}: {solved}"
            );
        }
        let positive = feedback_voltage(0.0001, g, Variant::Sh1);
        let negative = feedback_voltage(-0.0001, g, Variant::Sh1);
        assert!(positive > 1.8 * negative.abs());
    }
    #[test]
    fn silicon_feedback_solution_satisfies_kirchhoff() {
        for current in [-1.0, -0.01, -0.0001, 0.0, 0.0001, 0.01, 1.0] {
            let g = 1.0 / 551000.0 + 2.0 * 384000.0 * 51e-12;
            let v = feedback_voltage(current, g, Variant::Bs808);
            let solved = g * v + 2.0 * IS * (v / NVT).sinh();
            assert!((solved - current).abs() < 1e-10, "{current} {solved}");
        }
    }
    #[test]
    fn small_signal_matches_independent_complex_nodal_reference() {
        for line in include_str!("../tests/reference/ac.csv").lines().skip(1) {
            let p: Vec<f64> = line.split(',').map(|x| x.parse().unwrap()).collect();
            // Rows may carry an eighth field — the input pad engaged for
            // that measurement — and every row written before the pad
            // exists means `Guitar` by not having it. Every Face row was
            // measured on the germanium build, as is every row before the
            // TRANSISTOR selector shipped; a silicon row would need its
            // own field and its own reference passes.
            let pad = Pad::from_index(p.get(7).copied().unwrap_or(0.0) as i32);
            let mut c = Circuit::new(
                384000.0,
                [p[1], p[2], p[3]],
                Variant::from_index(p[4] as i32),
                pad,
                Build::Germanium,
            );
            let (mut re, mut im) = (0.0, 0.0);
            let n = 32768;
            for i in 0..n * 16 {
                let phase = std::f64::consts::TAU * p[0] * i as f64 / 384000.0;
                let y = c.tick(1e-7 * phase.cos());
                if i >= n * 15 {
                    re += y * phase.cos();
                    im -= y * phase.sin();
                }
            }
            let h = [re * 2.0 / n as f64 / 1e-7, im * 2.0 / n as f64 / 1e-7];
            let error = ((h[0] - p[5]).powi(2) + (h[1] - p[6]).powi(2)).sqrt();
            assert!(
                error < 0.002 * p[5].hypot(p[6]),
                "{line}: {h:?}, error {error}"
            );
        }
    }
    #[test]
    fn reset_matches_fresh() {
        for mode in Oversampling::ALL {
            let c = Controls::default();
            for variant in Variant::ALL {
                let mut effect =
                    Dist::new(48000.0, &c, variant, mode, Pad::Guitar, Build::Germanium);
                for _ in 0..1000 {
                    effect.process(0.5);
                }
                effect.reset();
                let mut fresh =
                    Dist::new(48000.0, &c, variant, mode, Pad::Guitar, Build::Germanium);
                for _ in 0..512 {
                    let out = effect.process(0.25);
                    assert_eq!(out, fresh.process(0.25));
                    assert!(out.is_finite());
                }
                assert_eq!(effect.latency(), 32);
            }
        }
    }
    #[test]
    fn the_input_selector_reaches_every_box_at_its_own_input() {
        // Every box now answers the INPUT selector — each at its own
        // input's arithmetic. The two germanium ones carry the physical
        // pad in front of the input capacitor: the Face's famous
        // few-hundred-ohm load makes the divider a twenty-seventh, the
        // follower's published megohm a ninth. The buffered seven take
        // the pad's number as the crosswalk delivers it — the bare
        // ninth — and a bare ninth in front of a buffered jack is the
        // scalar's exact fraction: a ninetieth of the energy.
        for variant in Variant::ALL {
            let mut bare = Circuit::new(
                48_000.0,
                [0.6, 0.5, 0.7],
                variant,
                Pad::Guitar,
                Build::Germanium,
            );
            let mut padded = Circuit::new(
                48_000.0,
                [0.6, 0.5, 0.7],
                variant,
                Pad::Pad,
                Build::Germanium,
            );
            let (mut bare_power, mut padded_power) = (0.0, 0.0);
            let mut differs = false;
            // A millivolt note: every circuit here, both fuzzes included,
            // is under its own clipping knee at this level, so the padded
            // one's energy must answer the divider's arithmetic and the
            // buffered ones the scale's.
            for i in 0..4_000 {
                let x = 0.001 * (i as f64 * 0.017).sin();
                let (a, b) = (bare.tick(x), padded.tick(x));
                assert!(a.is_finite() && b.is_finite());
                differs |= a.to_bits() != b.to_bits();
                bare_power += a * a;
                padded_power += b * b;
            }
            match variant {
                Variant::Face => {
                    assert!(differs, "the pad left the Face alone");
                    // The divider is a twenty-seventh in amplitude and this
                    // box is linear at a millivolt: two orders of magnitude
                    // of energy off the top, with room in the witness for
                    // the bass corner's share.
                    assert!(
                        padded_power < 0.1 * bare_power,
                        "the pad left {} of the energy",
                        padded_power / bare_power
                    );
                }
                Variant::Fz1 => {
                    assert!(differs, "the pad left the Fizz Tune alone");
                    // A ninth into the megohm, squared: a ninetieth of the
                    // energy, with room for the input network's share.
                    assert!(
                        padded_power < 0.05 * bare_power,
                        "the pad left {} of the energy",
                        padded_power / bare_power
                    );
                }
                // A buffered jack gives the pad's resistors nothing to
                // load, so the crosswalk delivers the bare ninth — and a
                // bare ninth is one multiplication, exact at every
                // frequency: a ninetieth of the energy and no corner.
                _ => {
                    assert!(differs, "{variant:?} ignored the pad entirely");
                    let ratio = padded_power / bare_power;
                    assert!(
                        (ratio - 1.0 / 81.0).abs() < 2e-3,
                        "{variant:?}'s crosswalked pad left {ratio}, not a ninetieth"
                    );
                }
            }
        }
    }

    #[test]
    fn the_clean_cuts_answer_the_bare_box_with_the_scaled_track() {
        // The scalar's one claim, witnessed whole: on the seven buffered
        // boxes, a cut answers the host with exactly what the un-cut box
        // answers a track scaled by the same share — every sample, every
        // frequency, bit for bit. The cut is one multiplication of the
        // jack's sample, and this is where the multiplication is held to
        // the sentence the tooltip says.
        for variant in Variant::ALL {
            if variant.wires_pad() {
                continue; // the germanium cuts answer the solver, not a scale
            }
            for cut in [Pad::Cut19, Pad::Cut23] {
                let share = cut.cut_share();
                let mut scaled_bare = Circuit::new(
                    48_000.0,
                    [0.6, 0.5, 0.7],
                    variant,
                    Pad::Guitar,
                    Build::Germanium,
                );
                let mut cut_box =
                    Circuit::new(48_000.0, [0.6, 0.5, 0.7], variant, cut, Build::Germanium);
                for i in 0..6_000 {
                    // Past the knee at this drive, and through two
                    // frequencies at once so both pass the clipper.
                    let t = i as f64;
                    let hot = 0.5 * (t * 0.02).sin() + 0.2 * (t * 0.13).sin();
                    let (a, b) = (scaled_bare.tick(hot * share), cut_box.tick(hot));
                    assert!(a.is_finite() && b.is_finite());
                    assert_eq!(
                        a.to_bits(),
                        b.to_bits(),
                        "{variant:?} on {cut:?} diverged from the scaled jack at sample {i}"
                    );
                }
            }
        }
    }

    #[test]
    fn the_crosswalk_delivers_the_nearest_offered_dimming() {
        // A saved number the met box does not offer must run as the
        // offered row nearest in decibels — the physical pad becomes
        // its own bare ninth at the buffered jack, the deep
        // twenty-seventh becomes the buffered fourteen, and the
        // buffered fourteen met by a fuzz is the ninth its own table
        // already offers. And every crosswalk lands inside the met
        // box's table, so no number can name a circuit a box does not
        // have.
        assert_eq!(Pad::Pad.for_variant(Variant::Bs9), Pad::Cut19);
        assert_eq!(Pad::Cut29.for_variant(Variant::Bs9), Pad::Cut23);
        assert_eq!(Pad::Cut23.for_variant(Variant::Face), Pad::Cut19);
        assert_eq!(Pad::Cut23.for_variant(Variant::Fz1), Pad::Cut19);
        for pad in [Pad::Guitar, Pad::Pad, Pad::Cut19, Pad::Cut29, Pad::Cut23] {
            for variant in Variant::ALL {
                let runs = pad.for_variant(variant);
                assert!(
                    Pad::positions(variant).contains(&runs),
                    "{variant:?} would run {runs:?}, which is not in its table"
                );
            }
        }
    }
    #[test]
    fn the_clipper_ceiling_outranks_the_jack_on_the_rat() {
        // A player noticed the honest consequence of the selector and it
        // deserves a witness, because it looks like a bug and is not one:
        // the RAT's clipper sits behind enough inverting gain that anything
        // above a few millivolts at the jack is already pinned at the
        // square-wave ceiling, so the cut cannot dim the loudness — it only
        // dims the screamer boxes, whose output still tracks the jack, and
        // the RAT ends up the loudest box on the panel after a cut that was
        // meant to even them. A real RAT does the same: its level is set by
        // the clipper and the volume knob, not by the picking hand. The
        // plateau, its indifference to the selector, and the reversal are
        // all held here, in relations so a retrim cannot silently pass.
        let rms = |variant, amp, pad| {
            let mut c = Circuit::new(48_000.0, [0.5, 0.5, 0.5], variant, pad, Build::Germanium);
            let (mut acc, n) = (0.0f64, 8_192.0f64);
            for i in 0..(8_192 + 8_192) {
                let x = amp * (std::f64::consts::PI * i as f64 / 24.0).sin();
                let y = c.tick(x);
                assert!(y.is_finite());
                if i >= 8_192 {
                    acc += y * y;
                }
            }
            (acc / n).sqrt()
        };
        // Pinned from 30 mV at the jack up: the plateau is flat to a decibel.
        let low = rms(Variant::Cat, 0.03, Pad::Guitar);
        let high = rms(Variant::Cat, 1.0, Pad::Guitar);
        assert!(high / low < 1.13, "the RAT plateau grew by more than 1 dB");
        // And the selector cannot dim what is pinned: at most a fraction of
        // a decibel, where a linear box would drop nineteen.
        let bare = rms(Variant::Cat, 0.35, Pad::Guitar);
        let cut = rms(Variant::Cat, 0.35, Pad::Cut19);
        assert!(
            (bare / cut).ln().abs() < 0.025,
            "a cut dimmed the RAT plateau"
        );
        // The screamer does answer the cut, though well under nineteen dB —
        // it was compressed at the ceiling and the cut walks it back down.
        let ts_bare = rms(Variant::Bs808, 1.0, Pad::Guitar);
        let ts_cut = rms(Variant::Bs808, 1.0, Pad::Cut19);
        assert!(
            ts_bare / ts_cut > 1.5 && ts_bare / ts_cut < 4.0,
            "the cut dimmed the TS808 by {}x",
            ts_bare / ts_cut
        );
        // The reversal a player hears, at one hot track both boxes share:
        // direct, the TS808 answers it louder than the RAT does; cut, the
        // order flips, and at a slightly gentler track the RAT already
        // leads before any cut at all.
        let cat_bare = rms(Variant::Cat, 1.0, Pad::Guitar);
        assert!(ts_bare > cat_bare * 1.1, "direct, the TS808 did not lead");
        assert!(
            rms(Variant::Cat, 1.0, Pad::Cut19) > ts_cut * 1.5,
            "cut, the RAT did not overtake the TS808"
        );
        assert!(
            rms(Variant::Cat, 0.35, Pad::Guitar) > rms(Variant::Bs808, 0.35, Pad::Guitar) * 1.1,
            "at a 0.35 V track the RAT did not already lead"
        );
    }
    #[test]
    fn the_build_choice_reaches_only_the_face() {
        // Two transistor tables are documented for one circuit. The Face
        // wears whichever the selector picks — germanium's leaky pair and
        // 470 Ω tap, or the silicon reprint's hot junctions and 330 Ω —
        // and every other model is a single circuit with a single table,
        // which must answer a build pick with bit for bit the signal it
        // answers the default with.
        for variant in Variant::ALL {
            let mut ge = Circuit::new(
                48_000.0,
                [0.6, 0.5, 0.7],
                variant,
                Pad::Guitar,
                Build::Germanium,
            );
            let mut si = Circuit::new(
                48_000.0,
                [0.6, 0.5, 0.7],
                variant,
                Pad::Guitar,
                Build::Silicon,
            );
            let mut differs = false;
            for i in 0..4_000 {
                let x = 0.001 * (i as f64 * 0.017).sin();
                let (a, b) = (ge.tick(x), si.tick(x));
                assert!(a.is_finite() && b.is_finite());
                differs |= a.to_bits() != b.to_bits();
            }
            if variant == Variant::Face {
                assert!(differs, "both Face tables answered identically");
            } else {
                assert!(!differs, "{variant:?} noticed a build it never has");
            }
        }
    }
    #[test]
    fn moving_controls_and_quality_switches_stay_finite() {
        for rate in [8000.0, 44100.0, 48000.0, 96000.0, 192000.0] {
            let mut effect = Dist::new(
                rate,
                &Controls::default(),
                Variant::Bs808,
                Oversampling::X8,
                Pad::Guitar,
                Build::Germanium,
            );
            for i in 0..4096 {
                if i % 256 == 0 {
                    effect.set_controls(
                        &Controls {
                            drive: (i % 7) as f32 / 6.0,
                            tone: (i % 5) as f32 / 4.0,
                            level: 0.7,
                        },
                        Variant::ALL[(i / 256) % Variant::ALL.len()],
                        Oversampling::ALL[(i / 256) % 4],
                        Pad::ALL[(i / 768) % 2],
                        Build::ALL[(i / 512) % 2],
                    );
                }
                let input = match i % 7 {
                    0 => f32::NAN,
                    1 => f32::INFINITY,
                    2 => -64.0,
                    _ => 0.2,
                };
                let output = effect.process(input);
                assert!(output.is_finite() && output.abs() < 16.0);
            }
        }
    }
}

#[cfg(test)]
mod signal_tests {
    use super::*;
    fn spectrum(
        variant: Variant,
        mode: Oversampling,
        c: Controls,
        frequency: f64,
        amplitude: f64,
        bins: &[f64],
    ) -> Vec<f64> {
        let mut effect = Dist::new(48000.0, &c, variant, mode, Pad::Guitar, Build::Germanium);
        let mut sums = vec![(0.0, 0.0); bins.len()];
        for i in 0..16384 {
            let t = i as f64 / 48000.0;
            let x = amplitude * (std::f64::consts::TAU * frequency * t).sin();
            let y = f64::from(effect.process(x as f32));
            if i >= 8192 {
                for (sum, f) in sums.iter_mut().zip(bins) {
                    let phase = std::f64::consts::TAU * f * t;
                    sum.0 += y * phase.cos();
                    sum.1 += y * phase.sin();
                }
            }
        }
        sums.into_iter()
            .map(|(re, im)| re.hypot(im) * 2.0 / 8192.0)
            .collect()
    }
    #[test]
    fn sh1_produces_even_harmonics_unlike_the_symmetric_ts_clipper() {
        let c = Controls {
            drive: 0.7,
            tone: 0.5,
            level: 0.8,
        };
        let sh1 = spectrum(
            Variant::Sh1,
            Oversampling::X8,
            c,
            750.0,
            0.1,
            &[750.0, 1500.0],
        );
        let ts = spectrum(
            Variant::Bs808,
            Oversampling::X8,
            c,
            750.0,
            0.1,
            &[750.0, 1500.0],
        );
        assert!(sh1[1] / sh1[0] > 0.001, "SH-1: {sh1:?}");
        assert!(
            sh1[1] / sh1[0] > 100.0 * ts[1] / ts[0],
            "SH-1 {sh1:?}, BS808 {ts:?}"
        );
    }
    #[test]
    fn eightfold_oversampling_reduces_folded_clipping_harmonic() {
        let c = Controls {
            drive: 1.0,
            tone: 1.0,
            level: 0.8,
        };
        let off = spectrum(
            Variant::Bs808,
            Oversampling::Off,
            c,
            9000.0,
            0.7,
            &[9000.0, 21000.0],
        );
        let on = spectrum(
            Variant::Bs808,
            Oversampling::X8,
            c,
            9000.0,
            0.7,
            &[9000.0, 21000.0],
        );
        let reduction = 20.0 * ((off[1] / off[0]) / (on[1] / on[0])).log10();
        eprintln!("8x normalized alias reduction at 21 kHz: {reduction:.1} dB");
        assert!(reduction > 20.0, "Off {off:?}, 8x {on:?}");
    }
    #[test]
    fn drive_adds_distortion_and_level_can_mute() {
        let c = Controls {
            drive: 0.0,
            tone: 0.5,
            level: 0.8,
        };
        let low = spectrum(
            Variant::Bs808,
            Oversampling::X8,
            c,
            750.0,
            0.02,
            &[750.0, 2250.0],
        );
        let high = spectrum(
            Variant::Bs808,
            Oversampling::X8,
            Controls { drive: 1.0, ..c },
            750.0,
            0.02,
            &[750.0, 2250.0],
        );
        assert!(
            high[1] / high[0] > low[1] / low[0] * 2.0,
            "{low:?} {high:?}"
        );
        let muted = spectrum(
            Variant::Bs808,
            Oversampling::X8,
            Controls { level: 0.0, ..c },
            750.0,
            0.02,
            &[750.0],
        );
        assert!(muted[0] < low[0] * 0.0001, "{muted:?}");
    }

    #[test]
    fn the_solver_ledger_belongs_to_the_face_alone() {
        let c = Controls {
            drive: 0.7,
            tone: 0.3,
            level: 0.8,
        };
        let mut face = Dist::new(
            48_000.0,
            &c,
            Variant::Face,
            Oversampling::Off,
            Pad::Guitar,
            Build::Germanium,
        );
        let mut clone = Dist::new(
            48_000.0,
            &c,
            Variant::Clone,
            Oversampling::Off,
            Pad::Guitar,
            Build::Germanium,
        );
        // The Face owns a ledger before it has solved anything; the Clone
        // owns no ledger at all, and is silent rather than zero.
        assert_eq!(face.take_solver(64), Some((0.0, 0.0)));
        assert_eq!(clone.take_solver(64), None);
        for i in 0..512 {
            let x = 0.5 * (i as f32 * 0.01).sin();
            face.process(x);
            clone.process(x);
        }
        let (mean, worst) = face.take_solver(512).unwrap();
        assert!(mean > 0.0, "the Face solver paid steps while audio ran");
        assert!(worst >= mean, "the worst tick at least ties the mean");
        assert!(
            worst <= crate::dsp::MAX_PASSES as f32,
            "nothing outruns the cap"
        );
        assert_eq!(clone.take_solver(512), None, "the Clone owns no solver");
    }
}
