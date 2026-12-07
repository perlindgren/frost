//! Independently written, reduced-order ECC83 load-line models.
//! Component values: local reference drawings; tube nominal point: JJ ECC83S
//! datasheet. No third-party implementation, image or datasheet is embedded.
//! Simple/Grid-leak plate laws fit one nominal point and its derivatives.
//! Full uses the measured RSD-1 cathode and grid laws. Input grid current follows the independently implemented
//! Dempwolf/Zölzer DAFx-2011 equation (RSD-1 measured sample); its 47nF coupling
//! capacitor develops grid-leak bias dynamically. No paper artwork/source code
//! is embedded. Heater effects and parasitic capacitances remain omitted.

pub const SUPPLY_V: f64 = 160.0;
pub const INPUT_FS_V: f64 = 1.0;
pub const OUTPUT_GRID_FS_V: f64 = 20.0;
const MU: f64 = 100.0;
const NOMINAL_I: f64 = 0.0012;
const NOMINAL_GM: f64 = 0.0016;
const EXPONENT: f64 = 1.5;
const E0: f64 = EXPONENT * NOMINAL_I / NOMINAL_GM;
const CONTACT_V: f64 = E0 - (-2.0 + 250.0 / MU);
const POINTS: usize = 8193;

/// Space-charge power law, calibrated to Ia=1.2mA, gm=1.6mS, mu=100 at
/// Vpk=250V, Vgk=-2V. The low-plate knee enforces zero current at Vpk=0.
pub fn plate_current(vpk: f64, vgk: f64) -> f64 {
    let vpk = vpk.max(0.0);
    let k = NOMINAL_I / E0.powf(EXPONENT);
    k * (vgk + vpk / MU + CONTACT_V).max(0.0).powf(EXPONENT) * (1.0 - (-vpk / 5.0).exp())
}
/// Dempwolf & Zölzer, DAFx-2011, eq. 11/table 1, measured RSD-1 sample.
/// Current directed INTO the grid, in amperes. Parameters are experimental
/// data, not a fit to the Echorec's voltage annotations. Above +3V is extrapolation.
pub fn grid_current(vgk: f64) -> f64 {
    let x = 9.901 * vgk;
    let soft = (x.max(0.0) + (-x.abs()).exp().ln_1p()) / 9.901;
    6.177e-4 * soft.powf(1.314) + 8.025e-8
}
/// Measured RSD-1 cathode/grid characteristic model, Dempwolf/Zölzer
/// equations 10–12 and table 1. Independent implementation; data fitted over
/// Vpk=20..300V and Vgk=-5..3V. A low-plate knee enforces Ia=0 at Vpk=0;
/// this boundary extension is ours, not a fit to data below 20V.
pub fn full_plate_current(vpk: f64, vgk: f64) -> f64 {
    let vp = vpk.max(0.0);
    let x = 3.4 * (vp / 103.2 + vgk);
    let effective = (x.max(0.0) + (-x.abs()).exp().ln_1p()) / 3.4;
    let cathode = 2.242e-3 * effective.powf(1.26);
    (cathode - grid_current(vgk)).max(0.0) * (1.0 - (-vp / 5.0).exp())
}

/// 1M grid return, grounded cathode; capacitor is an open circuit at DC.
pub fn input_grid_bias() -> f64 {
    root(-2.0, 0.0, |grid| grid / 1_000_000.0 + grid_current(grid))
}

fn root(mut low: f64, mut high: f64, f: impl Fn(f64) -> f64) -> f64 {
    // All load-line residuals below increase monotonically on their brackets.
    for _ in 0..52 {
        let mid = (low + high) * 0.5;
        if f(mid) > 0.0 {
            high = mid;
        } else {
            low = mid;
        }
    }
    (low + high) * 0.5
}

#[derive(Clone, Copy, Debug)]
pub struct InputCircuit {
    model: i32,
    pub grid_q: f64,
    pub plate_q: f64,
    pub gain: f64,
}
impl Default for InputCircuit {
    fn default() -> Self {
        Self::for_model(1)
    }
}
impl InputCircuit {
    /// 0: original simple law/zero grid bias; 1: grid-leak hybrid; 2: measured
    /// plate + grid laws for the same RSD-1 sample. This only changes the input.
    pub fn for_model(model: i32) -> Self {
        let model = model.clamp(0, 2);
        let grid_q = if model == 0 { 0.0 } else { input_grid_bias() };
        let plate_q = root(0.0, SUPPLY_V, |plate| {
            Self::current(model, plate, grid_q) - (SUPPLY_V - plate) / 100_000.0
        });
        let mut circuit = Self {
            model,
            grid_q,
            plate_q,
            gain: 0.0,
        };
        circuit.gain = (circuit.transfer(1e-5) - circuit.transfer(-1e-5)) / 2e-5;
        circuit
    }
    fn current(model: i32, plate: f64, grid: f64) -> f64 {
        if model == 2 {
            full_plate_current(plate, grid)
        } else {
            plate_current(plate, grid)
        }
    }
    /// AC plate volts for grid excursion about grid_q, with a 500k AC load.
    pub fn transfer(&self, grid: f64) -> f64 {
        root(0.0, SUPPLY_V, |plate| {
            Self::current(self.model, plate, self.grid_q + grid) - (SUPPLY_V - plate) / 100_000.0
                + (plate - self.plate_q) / 500_000.0
        }) - self.plate_q
    }
}
#[derive(Clone, Copy, Debug)]
pub struct OutputCircuit {
    pub cathode_q: f64,
    pub grid_q: f64,
    pub gain: f64,
}
impl Default for OutputCircuit {
    fn default() -> Self {
        // DC grid return is bootstrapped to the 47k/1k5 cathode junction.
        let cathode_q = root(0.0, SUPPLY_V, |cathode| {
            cathode / 48_500.0 - plate_current(SUPPLY_V - cathode, -cathode * 1_500.0 / 48_500.0)
        });
        let mut circuit = Self {
            cathode_q,
            grid_q: cathode_q * 47_000.0 / 48_500.0,
            gain: 0.0,
        };
        circuit.gain = (circuit.transfer(1e-4) - circuit.transfer(-1e-4)) / 2e-4;
        circuit
    }
}
impl OutputCircuit {
    /// AC cathode volts for AC grid volts; 47k output loading is AC-only.
    pub fn transfer(&self, input: f64) -> f64 {
        root(0.0, SUPPLY_V, |cathode| {
            cathode / 48_500.0 + (cathode - self.cathode_q) / 47_000.0
                - plate_current(SUPPLY_V - cathode, self.grid_q + input - cathode)
        }) - self.cathode_q
    }
}

/// Prepared outside processing. Interpolation replaces iterative load-line
/// solutions on the audio thread; out-of-domain values approach physical rails.
#[derive(Clone)]
struct Curve {
    values: std::sync::Arc<[f64]>,
    half: f64,
}
impl Curve {
    fn new(half: f64, f: impl Fn(f64) -> f64) -> Self {
        let values = (0..POINTS)
            .map(|i| {
                if i == POINTS / 2 {
                    0.0
                } else {
                    f((2.0 * i as f64 / (POINTS - 1) as f64 - 1.0) * half)
                }
            })
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Self {
            values: values.into(),
            half,
        }
    }
    fn at(&self, x: f64) -> f64 {
        let position =
            ((x / self.half + 1.0) * 0.5 * (POINTS - 1) as f64).clamp(0.0, (POINTS - 1) as f64);
        let i = (position as usize).min(POINTS - 2);
        let t = position - i as f64;
        let b = self.values[i];
        let c = self.values[i + 1];
        if i == 0 || i + 2 >= POINTS {
            return b + (c - b) * t;
        }
        // C1 interpolation avoids a false low-level harmonic floor at the
        // zero crossing that piecewise-linear table slopes would introduce.
        let a = self.values[i - 1];
        let d = self.values[i + 2];
        let value = b + 0.5
            * t
            * (c - a + t * (2.0 * a - 5.0 * b + 4.0 * c - d + t * (3.0 * (b - c) + d - a)));
        value.clamp(b.min(c), b.max(c))
    }
}
/// Implicit backward-Euler solution of C*d(Vg-Vin)/dt + Vg/R + Ig(Vg)=0.
/// Only its inverse lookup runs in audio processing. Each rate's immutable
/// inverse is built/cached during preparation, never on oversampling automation.
struct InputCoupling {
    prepared: Vec<(f64, Curve)>,
    selected: usize,
    grid_ac: f64,
    previous_input: f64,
}
impl Default for InputCoupling {
    fn default() -> Self {
        Self {
            prepared: Vec::new(),
            selected: 0,
            grid_ac: 0.0,
            previous_input: 0.0,
        }
    }
}
impl InputCoupling {
    fn prepare(&mut self, rates: &[f64]) {
        use std::sync::{Mutex, OnceLock};
        static CACHE: OnceLock<Mutex<Vec<(f64, Curve)>>> = OnceLock::new();
        let q = input_grid_bias();
        let mut cache = CACHE.get_or_init(|| Mutex::new(Vec::new())).lock().unwrap();
        self.prepared.clear();
        for rate in rates {
            if !cache.iter().any(|(r, _)| r == rate) {
                let dt_c = 1.0 / (rate * 47e-9);
                let inverse = Curve::new(32.0, |u| {
                    root(-32.0, 32.0, |v| {
                        v + dt_c * ((v + q) / 1_000_000.0 + grid_current(v + q)) - u
                    })
                });
                if cache.len() == 16 {
                    cache.remove(0);
                }
                cache.push((*rate, inverse));
            }
            self.prepared
                .push(cache.iter().find(|(r, _)| r == rate).unwrap().clone());
        }
    }
    fn select(&mut self, rate: f64) {
        self.selected = self
            .prepared
            .iter()
            .position(|(r, _)| *r == rate)
            .expect("input grid curve must be prepared before audio processing");
        self.reset();
    }
    fn reset(&mut self) {
        // The capacitor starts charged to -grid_q: no artificial warm-up transient.
        self.grid_ac = 0.0;
        self.previous_input = 0.0;
    }
    fn tick(&mut self, input: f64) -> f64 {
        let excitation = self.grid_ac + input - self.previous_input;
        self.previous_input = input;
        self.grid_ac = self.prepared[self.selected].1.at(excitation);
        self.grid_ac
    }
}

#[derive(Default)]
struct HighPass {
    low: f64,
    a: f64,
}
impl HighPass {
    fn tune(&mut self, rate: f64, r: f64, c: f64) {
        self.a = 1.0 - (-1.0 / (rate * r * c)).exp();
    }
    fn tick(&mut self, x: f64) -> f64 {
        self.low += self.a * (x - self.low);
        if self.low.abs() < 1e-25 {
            self.low = 0.0;
        }
        x - self.low
    }
    fn reset(&mut self) {
        self.low = 0.0;
    }
}

pub struct Amplifiers {
    pub input: InputCircuit,
    grid_return_ac: f64,
    input_models: [InputCircuit; 3],
    input_curve: [Curve; 3],
    selected_input: usize,
    model_mix: [f64; 3],
    model_slew: f64,
    simple_input_cap: HighPass,
    output_curve: Curve,
    input_cap: InputCoupling,
    plate_cap: [HighPass; 3],
    grid_cap: HighPass,
    output_cap: HighPass,
}
impl Default for Amplifiers {
    fn default() -> Self {
        let input = InputCircuit::default();
        let output = OutputCircuit::default();
        let input_models = std::array::from_fn(|i| InputCircuit::for_model(i as i32));
        static TABLES: std::sync::OnceLock<([Curve; 3], Curve)> = std::sync::OnceLock::new();
        let curves = TABLES.get_or_init(|| {
            (
                std::array::from_fn(|i| Curve::new(8.0, |x| input_models[i].transfer(x))),
                Curve::new(200.0, |x| output.transfer(x)),
            )
        });
        Self {
            input,
            grid_return_ac: 1_000_000.0 / (1.0 - (47_000.0 / 48_500.0) * output.gain),
            input_models,
            input_curve: curves.0.clone(),
            selected_input: 1,
            model_mix: [0.0, 1.0, 0.0],
            model_slew: 1.0,
            simple_input_cap: HighPass::default(),
            output_curve: curves.1.clone(),
            input_cap: InputCoupling::default(),
            plate_cap: std::array::from_fn(|_| HighPass::default()),
            grid_cap: HighPass::default(),
            output_cap: HighPass::default(),
        }
    }
}
impl Amplifiers {
    /// Standalone analysis preparation; must be called outside audio processing.
    #[allow(dead_code)] // Used by the standalone circuit-analysis example and tests.
    pub fn set_rate(&mut self, rate: f64) {
        self.input_cap.prepare(&[rate]);
        self.select_rate(rate);
    }
    /// Prepare every oversampling rate during activation.
    pub fn prepare_host_rate(&mut self, rate: f64) {
        self.input_cap
            .prepare(&[rate, rate * 2.0, rate * 4.0, rate * 8.0]);
    }
    /// Allocation-free, lock-free selection among rates prepared at activation.
    pub fn select_rate(&mut self, rate: f64) {
        self.input_cap.select(rate);
        self.model_slew = 1.0 - (-1.0 / (rate * 0.002)).exp();
        self.simple_input_cap.tune(rate, 1_000_000.0, 47e-9);
        for cap in &mut self.plate_cap {
            cap.tune(rate, 500_000.0, 47e-9);
        }
        // The 1M grid return is bootstrapped by the cathode-divider signal.
        self.grid_cap.tune(rate, self.grid_return_ac, 10e-9);
        self.output_cap.tune(rate, 47_000.0, 270e-9);
        self.reset();
    }
    pub fn reset(&mut self) {
        self.input_cap.reset();
        self.simple_input_cap.reset();
        for cap in &mut self.plate_cap {
            cap.reset();
        }
        self.model_mix = std::array::from_fn(|i| if i == self.selected_input { 1.0 } else { 0.0 });
        self.grid_cap.reset();
        self.output_cap.reset();
    }
    /// Unity small-signal digital gain; physical plate gain is explicit and
    /// compensated here. This polarity compensation represents intervening
    /// inverting stages, not an assertion that a common-cathode stage follows.
    #[allow(dead_code)] // Circuit-analysis example convenience API.
    pub fn input_tick(&mut self, sample: f64) -> f64 {
        self.input_tick_model(sample, self.selected_input as i32)
    }
    /// Activation/reset selection. Live edits instead crossfade inside tick.
    pub fn select_input_model(&mut self, model: i32) {
        self.selected_input = model.clamp(0, 2) as usize;
        self.model_mix = std::array::from_fn(|i| if i == self.selected_input { 1.0 } else { 0.0 });
    }
    /// Keep all three small input paths warm so switching does not restart a
    /// capacitor or clear the delay tail. Model weights slew over about 2ms.
    /// This is a fixed number of lookups and filters, no iterative tube solver.
    pub fn input_tick_model(&mut self, sample: f64, model: i32) -> f64 {
        self.selected_input = model.clamp(0, 2) as usize;
        let source = sample * INPUT_FS_V;
        let simple = self.simple_input_cap.tick(source);
        let biased = self.input_cap.tick(source);
        let mut result = 0.0;
        for i in 0..3 {
            let grid = if i == 0 { simple } else { biased };
            let ac = self.plate_cap[i].tick(self.input_curve[i].at(grid));
            let value = ac / (self.input_models[i].gain * INPUT_FS_V);
            let target = if i == self.selected_input { 1.0 } else { 0.0 };
            self.model_mix[i] += self.model_slew * (target - self.model_mix[i]);
            result += value * self.model_mix[i];
        }
        // Complete the asymptotic fade before unused weights become denormal.
        let selected = self.model_mix[self.selected_input];
        if selected < 1.0 && selected > 1.0 - 1e-12 {
            self.model_mix =
                std::array::from_fn(|i| if i == self.selected_input { 1.0 } else { 0.0 });
        }
        result
    }
    /// Absolute grid voltage for the circuit-analysis exporter.
    #[allow(dead_code)]
    pub fn input_grid_voltage(&self) -> f64 {
        self.input.grid_q + self.input_cap.grid_ac
    }
    /// A declared 20Vpk per digital full-scale at the follower grid, followed
    /// by output-level calibration. Internal floats are never clipped at ±1.
    pub fn output_tick(&mut self, sample: f64) -> f64 {
        let grid = self.grid_cap.tick(sample * OUTPUT_GRID_FS_V);
        self.output_cap.tick(self.output_curve.at(grid)) / OUTPUT_GRID_FS_V
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn selectable_models_have_distinct_valid_operating_points() {
        let simple = InputCircuit::for_model(0);
        assert_eq!(simple.grid_q, 0.0);
        assert!((simple.plate_q - 46.137632).abs() < 1e-5);
        assert!((simple.gain + 56.666379).abs() < 1e-5);
        let grid = InputCircuit::for_model(1);
        let full = InputCircuit::for_model(2);
        assert_eq!(grid.grid_q, full.grid_q);
        assert!((grid.plate_q - full.plate_q).abs() > 1.0);
        for (i, c) in [simple, grid, full].iter().enumerate() {
            let current = InputCircuit::current(i as i32, c.plate_q, c.grid_q);
            assert!((current - (SUPPLY_V - c.plate_q) / 100_000.0).abs() < 1e-12);
            assert!(c.gain < -10.0 && c.gain > -100.0);
            for signal in [-8.0, -1.0, 0.0, 1.0, 8.0] {
                assert!((0.0..=SUPPLY_V).contains(&(c.transfer(signal) + c.plate_q)));
            }
        }
        assert_eq!(full_plate_current(0.0, 3.0), 0.0);
        assert!(full_plate_current(100.0, -0.9) > full_plate_current(100.0, -1.0));
        assert!(full_plate_current(200.0, -1.0) > full_plate_current(100.0, -1.0));
    }
    #[test]
    fn model_automation_crossfades_warm_paths_and_reset_retains_selection() {
        let mut amps = Amplifiers::default();
        amps.set_rate(48_000.0);
        for i in 0..2400 {
            amps.input_tick_model((i as f64 * 0.13).sin() * 2.0, 1);
        }
        for model in [0, 2, 1, 2, 0] {
            for i in 0..1200 {
                let y = amps.input_tick_model((i as f64 * 0.13).sin() * 2.0, model);
                assert!(y.is_finite() && y.abs() < 16.0);
                assert!((amps.model_mix.iter().sum::<f64>() - 1.0).abs() < 1e-12);
                assert!(amps.model_mix.iter().all(|x| (0.0..=1.0).contains(x)));
            }
            assert!(amps.model_mix[model as usize] > 0.99999);
            amps.reset();
            assert_eq!(amps.model_mix[model as usize], 1.0);
            assert!(amps.input_tick_model(0.0, model).abs() < 1e-12);
        }
    }

    #[test]
    fn measured_grid_model_establishes_bias_and_capacitor_memory() {
        let q = input_grid_bias();
        assert!((q + 0.359109).abs() < 1e-6);
        assert!((q / 1_000_000.0 + grid_current(q)).abs() < 1e-16);
        for v in [-5.0, -1.0, 0.0, 1.0, 3.0] {
            assert!(grid_current(v + 0.001) >= grid_current(v));
        }
        let mut cap = InputCoupling::default();
        cap.prepare(&[48_000.0]);
        cap.select(48_000.0);
        assert_eq!(cap.tick(0.0), 0.0);
        for i in 0..2400 {
            cap.tick((i as f64 * std::f64::consts::TAU * 200.0 / 48_000.0).sin() * 4.0);
        }
        cap.tick(0.0);
        assert!(
            cap.grid_ac < -0.05,
            "overdrive must charge the coupling capacitor"
        );
        for _ in 0..48_000 {
            cap.tick(0.0);
        }
        assert!(cap.grid_ac.abs() < 1e-6);
        cap.reset();
        assert_eq!(cap.tick(0.0), 0.0);
    }
    #[test]
    fn implicit_grid_lookup_satisfies_discrete_kcl_at_all_factors() {
        let mut cap = InputCoupling::default();
        let rates = [8000.0, 48000.0, 96000.0, 192000.0, 384000.0];
        cap.prepare(&rates);
        let q = input_grid_bias();
        for rate in rates {
            cap.select(rate);
            for i in 0..1000 {
                let input = (i as f64 * 0.21).sin() * 4.0;
                let u = cap.grid_ac + input - cap.previous_input;
                let v = cap.tick(input);
                let residual =
                    v + ((v + q) / 1_000_000.0 + grid_current(v + q)) / (rate * 47e-9) - u;
                assert!(residual.abs() < 2e-6, "rate {rate}: residual {residual}");
            }
        }
    }

    #[test]
    fn nominal_current_and_local_slopes_match_the_datasheet_point() {
        assert!((plate_current(250.0, -2.0) - 0.0012).abs() < 1e-10);
        let gm = (plate_current(250.0, -1.99999) - plate_current(250.0, -2.00001)) / 2e-5;
        let gp = (plate_current(250.001, -2.0) - plate_current(249.999, -2.0)) / 0.002;
        assert!((gm - 0.0016).abs() < 1e-8);
        assert!((gm / gp - 100.0).abs() < 1e-4);
    }
    #[test]
    fn second_published_operating_point_and_annotation_consistency() {
        // Philips ECC83, January 1970, p. 2: a second manufacturer point,
        // independent of the 250V/-2V point used to choose our coefficients.
        let published = 0.0005;
        assert!((plate_current(100.0, -1.0) / published - 1.0).abs() < 0.1);
        // The 150V cathode annotation would imply Vpk=10V, Vgk=-4.64V
        // and 3.09mA. It cannot be used as this circuit's solved bias.
        let vk: f64 = 150.0;
        let vgk = -vk * 1500.0 / 48_500.0;
        assert!((vk / 48_500.0 - 0.003093).abs() < 1e-6);
        assert!(plate_current(SUPPLY_V - vk, vgk) < 1e-6);
    }
    #[test]
    fn operating_points_satisfy_kirchhoff_and_stage_polarities() {
        let a = InputCircuit::default();
        let b = OutputCircuit::default();
        assert!(
            (plate_current(a.plate_q, a.grid_q) - (SUPPLY_V - a.plate_q) / 100_000.0).abs() < 1e-12
        );
        assert!(
            (plate_current(SUPPLY_V - b.cathode_q, b.grid_q - b.cathode_q)
                - b.cathode_q / 48_500.0)
                .abs()
                < 1e-12
        );
        assert!(a.gain < -10.0 && a.gain > -100.0);
        assert!(b.gain > 0.8 && b.gain < 1.0);
        for x in [-200.0, -20.0, -1.0, 0.0, 1.0, 20.0, 200.0] {
            let v = a.transfer(x) + a.plate_q;
            assert!((0.0..=SUPPLY_V).contains(&v));
            let v = b.transfer(x) + b.cathode_q;
            assert!((0.0..=SUPPLY_V).contains(&v));
        }
    }
    #[test]
    fn lookup_error_is_small_and_internal_levels_can_exceed_full_scale() {
        let mut a = Amplifiers::default();
        a.set_rate(384_000.0);
        for i in 0..300 {
            let x = (i as f64 / 299.0 * 2.0 - 1.0) * 3.0;
            assert!((a.input_curve[1].at(x) - a.input.transfer(x)).abs() < 0.001);
            assert!(
                (a.output_curve.at(x * 40.0) - OutputCircuit::default().transfer(x * 40.0)).abs()
                    < 0.002
            );
        }
        let mut largest = 0.0f64;
        for i in 0..1024 {
            let y = a.output_tick((i as f64 * 0.1).sin() * 4.0);
            largest = largest.max(y.abs());
        }
        assert!(largest > 1.0);
    }
}
