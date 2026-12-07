//! Echorec-inspired drum and valve signal path. Effectrode's T7E schematic
//! commentary is the topology/control reference (linked in README.md).
//! Input/output stages use prepared ECC83 load-line curves and physical RC
//! coupling. The record-valve curve, tone and 6 kHz head loss remain declared
//! approximations. The full circuit and tube curves have not been calibrated.
use super::drum_amplifiers::Amplifiers;
use super::{BLOCK, Controls, lp_coeff};
use nice_common::oversample::{Oversampling, Resampler, TAPS, fir};

// Effectrode's published twelve-position SWITCH table, bit zero = head 1.
const MASKS: [i32; 12] = [1, 2, 4, 8, 3, 6, 12, 5, 10, 7, 14, 15];
pub const DRUM_DIVISION_LABELS: [&str; 15] = [
    "1/1", "1/2", "1/4", "1/8", "1/16", "1/1.", "1/2.", "1/4.", "1/8.", "1/16.", "1/1t", "1/2t",
    "1/4t", "1/8t", "1/16t",
];
// 20 BPM, dotted whole note; reserve 0.15% wow plus interpolation headroom.
const MAX_DELAY_SECONDS: f32 = 18.04;

pub fn drum_mask(mode: i32) -> i32 {
    MASKS[mode.clamp(0, 11) as usize]
}
pub fn drum_mode(mask: i32) -> Option<usize> {
    MASKS.iter().position(|value| *value == mask)
}
pub fn drum_caption(mask: i32) -> String {
    let heads: Vec<String> = (0..4)
        .filter(|head| mask & (1 << head) != 0)
        .map(|head| (head + 1).to_string())
        .collect();
    if heads.is_empty() {
        "No heads".into()
    } else {
        format!("Heads {}", heads.join(" + "))
    }
}

/// Last-head duration: whole-note fractions of a 4/4 bar, dotted or triplet.
pub fn drum_seconds(tempo: f32, division: i32) -> f32 {
    let tempo = if tempo.is_finite() {
        tempo.clamp(20.0, 400.0)
    } else {
        100.0
    };
    let index = division.clamp(0, 14) as usize;
    let fraction = [1.0, 0.5, 0.25, 0.125, 0.0625][index % 5];
    let modifier = [1.0, 1.5, 2.0 / 3.0][index / 5];
    240.0 / tempo * fraction * modifier
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DrumControls {
    /// 0 Classic (fixed nominal taps), 1 Modern (editable timeline).
    pub style: i32,
    pub input: f32,
    pub swell: f32,
    pub volume: f32,
    pub tone: f32,
    pub tempo: f32,
    pub division: i32,
    pub tap_gain_db: [f32; 4],
    pub tap_positions: [f32; 3],
    /// 0 Echo, 1 Repeat, 2 Swell. Swell adds all-head diffusion, not a spring.
    pub selector: i32,
    /// Four independent head enables, including off and non-dial combinations.
    pub heads: i32,
    pub oversampling: i32,
    pub input_model: i32,
    /// The panel's trim between the two meters: dB off the machine's output,
    /// centred at unity. The OUT meter is metered after this, so the dial
    /// says what the meter will show.
    pub output_volume_db: f32,
}
impl Default for DrumControls {
    fn default() -> Self {
        Self {
            style: 1,
            input: 0.5,
            swell: 0.4,
            volume: 0.5,
            tone: 0.5,
            tempo: 100.0,
            division: 3,
            tap_gain_db: [0.0; 4],
            tap_positions: [0.25, 0.5, 0.75],
            selector: 1,
            heads: 15,
            oversampling: 3,
            input_model: 1,
            output_volume_db: 0.0,
        }
    }
}

/// Biased, asymmetric valve transfer normalized to unit small-signal slope.
/// Plate output inverts; a follower uses the opposite sign. Smooth limiting
/// approximates cutoff/headroom without claiming an identified tube equation.
struct Valve {
    bias: f32,
    drive: f32,
    zero: f32,
    scale: f32,
}
impl Valve {
    fn new(bias: f32, drive: f32) -> Self {
        let zero = bias.tanh();
        Self {
            bias,
            drive,
            zero,
            scale: (drive * (1.0 - zero * zero)).recip(),
        }
    }
    fn plate(&self, input: f32) -> f32 {
        -((self.bias + self.drive * input).tanh() - self.zero) * self.scale
    }
}
impl Default for Valve {
    fn default() -> Self {
        Self::new(0.25, 0.8)
    }
}

#[derive(Default)]
struct Core {
    active_len: usize,
    amplifiers: Amplifiers,
    line: Vec<f32>,
    write: usize,
    written: usize,
    rate: f32,
    delay: f64,
    phase: f32,
    heads: [f32; 4],
    record_dc: f32,
    record_lp: f32,
    tone_lp: f32,
    head_a: f32,
    record_a: f32,
    tone_a: f32,
    slew: f32,
    eye: f32,
    eye_attack: f32,
    eye_release: f32,
    record_valve: Valve,
}
impl Core {
    fn configure_rate(&mut self, rate: f32) {
        self.rate = rate;
        self.active_len = (rate * MAX_DELAY_SECONDS).ceil() as usize + 16;
        assert!(self.active_len <= self.line.len());
        self.amplifiers.select_rate(rate as f64);
        self.head_a = lp_coeff(6_000.0, rate);
        self.record_a = lp_coeff(90.0, rate);
        self.tone_a = lp_coeff(1_200.0, rate);
        self.slew = 1.0 - (-1.0 / (0.025 * rate)).exp();
        self.eye_attack = lp_coeff(1.0 / (std::f32::consts::TAU * 0.008), rate);
        self.eye_release = lp_coeff(1.0 / (std::f32::consts::TAU * 0.250), rate);
        self.record_valve = Valve::new(0.15, 0.55);
    }
    pub(super) fn reset(&mut self, controls: &Controls) {
        // Logical clear: never sweep the maximum 18-second/8x allocation on
        // the audio thread. Reads reject every sample predating this reset.
        self.write = 0;
        self.written = 0;
        self.delay =
            drum_seconds(controls.drum.tempo, controls.drum.division) as f64 * self.rate as f64;
        self.eye = 0.0;
        self.phase = 0.0;
        self.heads = [0.0; 4];
        self.amplifiers
            .select_input_model(controls.drum.input_model);
        self.amplifiers.reset();
        self.record_dc = 0.0;
        self.record_lp = 0.0;
        self.tone_lp = 0.0;
    }
    /// Rectified input-mixer envelope (new input + feedback), before record amp.
    /// EM81 detector topology is the reference; its trimmer calibration is not
    /// measured. Eight-ms attack and 250-ms release are display design choices.
    pub(super) fn level(&self) -> f32 {
        1.0 - (-3.0 * self.eye).exp()
    }

    fn read(&self, delay: f64) -> f32 {
        let len = self.active_len;
        let d = delay.clamp(1.0, len as f64 - 2.0);
        let mut p = self.write as f64 - d;
        if p < 0.0 {
            p += len as f64;
        }
        let i0 = p as usize;
        let i1 = if i0 + 1 == len { 0 } else { i0 + 1 };
        let at = |i| {
            let age = if self.write > i {
                self.write - i
            } else {
                self.write + len - i
            };
            if age <= self.written {
                self.line[i]
            } else {
                0.0
            }
        };
        let fraction = (p - p.floor()) as f32;
        at(i0) * (1.0 - fraction) + at(i1) * fraction
    }

    fn tick(&mut self, r: &Recipe, x: f32) -> f32 {
        let Recipe {
            mask,
            count,
            feedback,
            wet,
            input_gain,
            bass_gain,
            treble_gain,
            swell,
            ..
        } = *r;
        let target = r.target_seconds as f64 * self.rate as f64;

        self.delay += self.slew as f64 * (target - self.delay);
        self.phase = (self.phase + std::f32::consts::TAU / self.delay.max(1.0) as f32)
            % std::f32::consts::TAU;
        let rotation = 1.0 + self.phase.sin() * 0.0015;
        let mut selected = 0.0;
        let mut all = 0.0;
        for (head, ratio) in r.ratios.iter().enumerate() {
            let sample = self.read(self.delay * *ratio as f64 * rotation as f64);
            self.heads[head] += self.head_a * (sample - self.heads[head]);
            if self.heads[head].abs() < 1e-20 {
                self.heads[head] = 0.0;
            }
            let level = self.heads[head] * r.head_gains[head];
            all += level;
            if mask & (1 << head) != 0 {
                selected += level;
            }
        }
        let selected = selected / count;
        let echo = if swell {
            0.65 * selected + 0.35 * all * 0.25
        } else {
            selected
        };
        // Input common-cathode gain stage, followed by AC coupling.
        let pre = -self
            .amplifiers
            .input_tick_model(x as f64 * input_gain as f64, r.input_model) as f32;
        // Inverting mixer/record path: two inversions retain overall polarity;
        // feedback is phased to reinforce repeats. Band-limit before storage.
        let mixed = pre - feedback * echo;
        // The original 5B mixer output feeds T3 / detector amplifier 3B,
        // ahead of record amplifier 6A and its filtering/nonlinearity.
        let rectified = mixed.abs();
        let detector_a = if rectified > self.eye {
            self.eye_attack
        } else {
            self.eye_release
        };
        self.eye += detector_a * (rectified - self.eye);
        if self.eye.abs() < 1e-20 {
            self.eye = 0.0;
        }
        self.record_dc += self.record_a * (mixed - self.record_dc);
        let recorded = self.record_valve.plate(mixed - self.record_dc);
        self.record_lp += self.head_a * (recorded - self.record_lp);
        self.line[self.write] = self.record_lp;
        self.write += 1;
        if self.write == self.active_len {
            self.write = 0;
        }
        self.written = (self.written + 1).min(self.active_len);
        self.tone_lp += self.tone_a * (echo - self.tone_lp);
        let colored = bass_gain * self.tone_lp + treble_gain * (echo - self.tone_lp);
        // Dry plus delayed signal into the low-distortion cathode follower.
        let mixed_output = -pre + wet * colored;
        self.amplifiers.output_tick(mixed_output as f64) as f32
    }
}

#[derive(Clone, Copy)]
struct Recipe {
    target_seconds: f32,
    input_model: i32,
    ratios: [f32; 4],
    head_gains: [f32; 4],
    mask: i32,
    count: f32,
    feedback: f32,
    wet: f32,
    input_gain: f32,
    bass_gain: f32,
    treble_gain: f32,
    swell: bool,
}
impl Recipe {
    fn new(controls: &Controls) -> Self {
        let c = &controls.drum;
        let classic = c.style == 0;
        let target_seconds = if classic {
            0.3
        } else {
            drum_seconds(c.tempo, c.division)
        };
        let ratios = std::array::from_fn(|i| {
            if classic {
                (i + 1) as f32 * 0.25
            } else if i == 3 {
                1.0
            } else {
                let value = c.tap_positions[i];
                if value.is_finite() {
                    value.clamp(0.01, 0.99)
                } else {
                    (i + 1) as f32 * 0.25
                }
            }
        });
        let head_gains = c.tap_gain_db.map(|db| {
            let db = if classic {
                0.0
            } else if db.is_finite() {
                db.clamp(-6.0, 6.0)
            } else {
                0.0
            };
            10.0f32.powf(db / 20.0)
        });
        let mask = c.heads.clamp(0, 15);
        let count = (mask.count_ones() as f32).max(1.0);
        let feedback = if c.selector == 0 {
            0.0
        } else {
            c.swell.clamp(0.0, 1.0) * 1.2
        };
        let wet = c.volume.clamp(0.0, 1.0).powi(2) * 1.5;
        // The original INPUT CONTROL is an attenuator before the input stage.
        // This normalized range includes modest extra drive above its centre.
        let input_gain = 4.0 * c.input.clamp(0.0, 1.0).powi(2);
        let tilt = (c.tone.clamp(0.0, 1.0) - 0.5) * 2.0;
        let bass_gain = 10.0f32.powf(-tilt * 6.0 / 20.0);
        let treble_gain = 10.0f32.powf(tilt * 6.0 / 20.0);

        Self {
            target_seconds,
            input_model: c.input_model.clamp(0, 2),
            ratios,
            head_gains,
            mask,
            count,
            feedback,
            wet,
            input_gain,
            bass_gain,
            treble_gain,
            swell: c.selector == 2,
        }
    }
}

pub(super) struct Drum {
    core: Core,
    host_rate: f32,
    mode: Oversampling,
    resampler: Resampler,
    filters: [[f64; TAPS]; 3],
    off_delay: [f32; 32],
    cursor: usize,
    fade: f32,
}
impl Default for Drum {
    fn default() -> Self {
        Self {
            core: Core::default(),
            host_rate: 48_000.0,
            mode: Oversampling::X8,
            resampler: Resampler::new(),
            filters: [
                fir(Oversampling::X2),
                fir(Oversampling::X4),
                fir(Oversampling::X8),
            ],
            off_delay: [0.0; 32],
            cursor: 0,
            fade: 1.0,
        }
    }
}
impl Drum {
    pub(super) fn set_rate(&mut self, rate: f32) {
        self.host_rate = rate;
        self.core.amplifiers.prepare_host_rate(rate as f64);
        // Reserve the largest loop once. Mode automation only changes its active prefix.
        self.core.line = vec![0.0; (rate * 8.0 * MAX_DELAY_SECONDS).ceil() as usize + 16];
        self.reset(&Controls::default());
    }
    fn select(&mut self, controls: &Controls) {
        self.mode = Oversampling::from_index(controls.drum.oversampling);
        self.core
            .configure_rate(self.host_rate * self.mode.factor() as f32);
        self.core.reset(controls);
        self.resampler = Resampler::new();
        self.off_delay.fill(0.0);
        self.cursor = 0;
    }
    pub(super) fn reset(&mut self, controls: &Controls) {
        self.select(controls);
        self.fade = 1.0;
    }
    pub(super) fn level(&self) -> f32 {
        self.core.level()
    }
    pub(super) fn process(&mut self, controls: &Controls, input: &[f32], output: &mut [f32]) {
        let requested = Oversampling::from_index(controls.drum.oversampling);
        let recipe = Recipe::new(controls);
        // The trim rides the tail: the panel's OUT meter is metered from what
        // leaves here, so the dial standing between the two meters says what
        // the meter shows. Clamped wide of the dial's ±12 because a host
        // automates bare numbers, not good manners.
        let trim = (controls.drum.output_volume_db.clamp(-24.0, 24.0) * std::f32::consts::LN_10
            / 20.0)
            .exp();
        for (input, output) in input.iter().zip(output.iter_mut()).take(BLOCK) {
            if requested != self.mode {
                self.fade = (self.fade - 1.0 / 64.0).max(0.0);
                if self.fade == 0.0 {
                    self.select(controls);
                }
            } else {
                self.fade = (self.fade + 1.0 / 64.0).min(1.0);
            }
            let x = if input.is_finite() { *input } else { 0.0 };
            let sample = if self.mode == Oversampling::Off {
                let next = self.core.tick(&recipe, x);
                let sample = self.off_delay[self.cursor];
                self.off_delay[self.cursor] = next;
                self.cursor = (self.cursor + 1) % 32;
                sample
            } else {
                let core = &mut self.core;
                self.resampler.tick(
                    x as f64,
                    &self.filters[self.mode.index() as usize - 1][..self.mode.taps()],
                    self.mode.factor(),
                    |x| core.tick(&recipe, x as f32) as f64,
                ) as f32
            };
            *output = sample * self.fade * trim;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render(c: DrumControls, seconds: f32) -> Vec<f32> {
        let controls = Controls {
            echo_type: 1,
            drum: c,
            ..Default::default()
        };
        let mut drum = Drum::default();
        drum.set_rate(48_000.0);
        drum.reset(&controls);
        let mut result = vec![0.0; (seconds * 48_000.0) as usize];
        for (index, block) in result.chunks_mut(BLOCK).enumerate() {
            let mut input = [0.0; BLOCK];
            if index == 0 {
                input[0] = 1.0;
            }
            drum.process(&controls, &input[..block.len()], block);
        }
        result
    }

    #[test]
    fn classic_uses_nominal_300ms_taps_without_overwriting_modern_controls() {
        let mut controls = Controls::default();
        controls.drum.tempo = 140.0;
        controls.drum.division = 8;
        controls.drum.tap_positions = [0.1, 0.6, 0.9];
        controls.drum.tap_gain_db = [-6.0, 1.0, 3.0, 6.0];
        let saved = controls.drum;
        controls.drum.style = 0;
        let classic = Recipe::new(&controls);
        assert_eq!(classic.target_seconds, 0.3);
        assert_eq!(classic.ratios, [0.25, 0.5, 0.75, 1.0]);
        assert_eq!(classic.head_gains, [1.0; 4]);
        for (tap, seconds) in classic.ratios.iter().zip([0.075, 0.15, 0.225, 0.3]) {
            assert!((tap * classic.target_seconds - seconds).abs() < 1e-6);
        }
        controls.drum.style = 1;
        assert_eq!(controls.drum, saved);
        let modern = Recipe::new(&controls);
        assert_eq!(modern.target_seconds, drum_seconds(140.0, 8));
        assert_eq!(modern.ratios, [0.1, 0.6, 0.9, 1.0]);
        assert!(modern.head_gains[0] < 1.0 && modern.head_gains[3] > 1.0);
    }

    #[test]
    fn rhythm_and_tap_controls_preserve_relative_timing_and_bound_memory() {
        assert!((drum_seconds(100.0, 3) - 0.3).abs() < 1e-6);
        assert!((drum_seconds(50.0, 3) - 0.6).abs() < 1e-6);
        for d in 0..5 {
            let base = drum_seconds(100.0, d);
            assert!((drum_seconds(100.0, d + 5) / base - 1.5).abs() < 1e-6);
            assert!((drum_seconds(100.0, d + 10) / base - 2.0 / 3.0).abs() < 1e-6);
        }
        for tempo in [20.0, 100.0, 400.0] {
            for division in 0..15 {
                assert!(drum_seconds(tempo, division) * 1.0015 < MAX_DELAY_SECONDS);
            }
        }
        let mut c = Controls::default();
        c.drum.tap_positions = [0.1, 0.6, 0.9];
        c.drum.tap_gain_db = [-6.0, 0.0, 6.0, 0.0];
        let r = Recipe::new(&c);
        assert_eq!(r.ratios, [0.1, 0.6, 0.9, 1.0]);
        assert!((r.head_gains[0] - 0.5011872).abs() < 1e-6);
        assert!((r.head_gains[2] - 1.9952623).abs() < 1e-6);
    }
    #[test]
    fn logical_delay_clear_masks_old_samples_through_wrap_and_repeated_resets() {
        let mut core = Core {
            line: vec![12.0; 32],
            active_len: 32,
            ..Default::default()
        };
        let mut expected = [0.0; 32];
        for cycle in 0..3 {
            core.reset(&Controls::default());
            expected.fill(0.0);
            for n in 0..80 {
                for d in [1.0, 1.5, 7.25, 29.9] {
                    let slow = super::super::read_line(&expected, core.write, d, 32.0);
                    assert!(
                        (core.read(d as f64) - slow).abs() < 1e-4,
                        "cycle {cycle}, n {n}, d {d}"
                    );
                }
                let x = n as f32 * 0.01;
                core.line[core.write] = x;
                expected[core.write] = x;
                core.write = (core.write + 1) % 32;
                core.written = (core.written + 1).min(32);
            }
        }
    }

    #[test]
    fn every_factor_keeps_the_same_group_delay_and_can_reset_without_stale_audio() {
        for mode in 0..4 {
            let mut c = Controls {
                echo_type: 1,
                ..Default::default()
            };
            c.drum.oversampling = mode;
            c.drum.volume = 0.0;
            let mut drum = Drum::default();
            drum.set_rate(48_000.0);
            drum.reset(&c);
            let mut input = [0.0; BLOCK];
            input[0] = 0.001;
            let mut out = [0.0; BLOCK];
            drum.process(&c, &input, &mut out);
            let peak = out
                .iter()
                .enumerate()
                .max_by(|a, b| a.1.abs().total_cmp(&b.1.abs()))
                .unwrap()
                .0;
            assert!((31..=33).contains(&peak), "mode {mode} peak at {peak}");
            drum.reset(&c);
            drum.process(&c, &[0.0; BLOCK], &mut out);
            assert_eq!(out, [0.0; BLOCK]);
        }
    }

    #[test]
    fn oversampling_rejects_the_folded_third_harmonic() {
        let mut aliases = Vec::new();
        for mode in 0..4 {
            let mut c = Controls {
                echo_type: 1,
                ..Default::default()
            };
            c.drum.oversampling = mode;
            c.drum.volume = 0.0;
            c.drum.heads = 0;
            c.drum.selector = 0;
            let mut drum = Drum::default();
            drum.set_rate(48_000.0);
            drum.reset(&c);
            let mut real = 0.0f64;
            let mut imag = 0.0f64;
            for block in 0..384 {
                let input = std::array::from_fn::<_, BLOCK, _>(|i| {
                    (std::f64::consts::TAU * 13500.0 * (block * BLOCK + i) as f64 / 48_000.0).sin()
                        as f32
                        * 0.9
                });
                let mut out = [0.0; BLOCK];
                drum.process(&c, &input, &mut out);
                if block >= 256 {
                    for (i, value) in out.iter().enumerate() {
                        let phase =
                            std::f64::consts::TAU * 7500.0 * (block * BLOCK + i) as f64 / 48_000.0;
                        real += *value as f64 * phase.cos();
                        imag += *value as f64 * phase.sin();
                    }
                }
            }
            aliases.push(real.hypot(imag));
        }
        for mode in 1..4 {
            assert!(
                aliases[mode] < aliases[0] * 0.01,
                "factor index {mode}: {:?}",
                aliases
            );
        }
    }

    #[test]
    fn equally_spaced_heads_arrive_at_75_150_225_300_ms() {
        assert!((drum_seconds(100.0, 3) - 0.3).abs() < 1e-6);
        let base = DrumControls {
            heads: 0,
            selector: 0,
            volume: 1.0,
            ..Default::default()
        };
        let dry = render(base, 0.4);
        for head in 0..4 {
            let result = render(
                DrumControls {
                    heads: 1 << head,
                    ..base
                },
                0.4,
            );
            for tap in 0..4 {
                let at = (0.075 * 48_000.0 * (tap + 1) as f32) as usize;
                let peak = (at - 30..at + 50)
                    .map(|i| (result[i] - dry[i]).abs())
                    .fold(0.0, f32::max);
                if tap == head {
                    assert!(peak > 0.01, "head {head}: {peak}");
                } else {
                    assert!(peak < 0.0001, "unselected head {tap}: {peak}");
                }
            }
        }
    }

    #[test]
    fn head_buttons_and_dial_share_masks_including_custom_and_off() {
        for (position, mask) in MASKS.iter().enumerate() {
            assert_eq!(drum_mode(*mask), Some(position));
            assert_eq!(drum_mask(position as i32), *mask);
        }
        for mask in 0..16 {
            for head in 0..4 {
                let toggled = mask ^ (1 << head);
                assert_eq!(toggled ^ (1 << head), mask);
                assert_ne!(toggled & (1 << head), mask & (1 << head));
            }
        }
        for custom in [0, 9, 11, 13] {
            assert_eq!(drum_mode(custom), None);
        }
        assert_eq!(drum_caption(0), "No heads");
        assert_eq!(drum_caption(9), "Heads 1 + 4");
    }

    #[test]
    fn tube_stages_have_asymmetric_drive_and_a_low_distortion_follower() {
        let plate = Valve::new(0.25, 0.8);
        assert!((plate.plate(1e-4) / 1e-4 + 1.0).abs() < 0.002);
        assert!((plate.plate(0.5) + plate.plate(-0.5)).abs() > 0.01);
        let follower = Valve::new(0.05, 0.12);
        assert!((-follower.plate(0.1) - 0.1).abs() < 0.001);
        assert!(plate.plate(1000.0).is_finite());
    }

    #[test]
    fn feedback_and_detector_stay_bounded_at_supported_rates_and_reset_clears_both() {
        for rate in [8_000.0, 44_100.0, 48_000.0, 96_000.0, 192_000.0] {
            let mut drum = Drum::default();
            drum.set_rate(rate);
            let mut c = Controls {
                echo_type: 1,
                ..Default::default()
            };
            c.drum.swell = 1.0;
            c.drum.volume = 1.0;
            c.drum.input = 1.0;
            let mut out = [0.0; BLOCK];
            for mask in 0..16 {
                c.drum.heads = mask;
                for _ in 0..128 {
                    drum.process(&c, &[1.0; BLOCK], &mut out);
                    assert!(out.iter().all(|v| v.is_finite() && v.abs() < 16.0));
                    assert!((0.0..=1.0).contains(&drum.level()));
                }
            }
            drum.reset(&c);
            assert_eq!(drum.level(), 0.0);
            for _ in 0..1600 {
                drum.process(&c, &[0.0; BLOCK], &mut out);
                assert_eq!(out, [0.0; BLOCK]);
            }
        }
    }

    #[test]
    fn echo_has_no_feedback_repeat_repeats_and_drum_ignores_tape_spring() {
        let base = DrumControls {
            heads: 8,
            swell: 0.8,
            selector: 0,
            volume: 1.0,
            ..Default::default()
        };
        let echo = render(base, 1.0);
        assert_eq!(echo, render(DrumControls { swell: 0.0, ..base }, 1.0));
        let repeat = render(
            DrumControls {
                selector: 1,
                ..base
            },
            1.0,
        );
        let repeat_energy: f32 = repeat[28_000..31_000].iter().map(|x| x * x).sum();
        let echo_energy: f32 = echo[28_000..31_000].iter().map(|x| x * x).sum();
        assert!(repeat_energy > echo_energy * 5.0 + 1e-8);
        let mut a = Drum::default();
        a.set_rate(48_000.0);
        let mut b = Drum::default();
        b.set_rate(48_000.0);
        let c = Controls {
            echo_type: 1,
            ..Default::default()
        };
        let d = Controls {
            reverb_volume: 1.0,
            ..c
        };
        let mut oa = [0.0; BLOCK];
        let mut ob = [0.0; BLOCK];
        for _ in 0..512 {
            a.process(&c, &[0.2; BLOCK], &mut oa);
            b.process(&d, &[0.2; BLOCK], &mut ob);
            assert_eq!(oa, ob);
        }
    }

    #[test]
    fn eye_monitors_the_mixer_before_record_coloration_and_wet_volume() {
        let mut c = Controls {
            echo_type: 1,
            ..Default::default()
        };
        c.drum.selector = 0;
        c.drum.oversampling = 0;
        c.drum.volume = 0.0;
        let mut loud = c;
        loud.drum.volume = 1.0;
        let mut a = Drum::default();
        a.set_rate(48_000.0);
        a.reset(&c);
        let mut b = Drum::default();
        b.set_rate(48_000.0);
        b.reset(&loud);
        // Deliberately change the downstream record characteristic: a detector
        // attached after it would no longer agree with the unchanged mixer tap.
        b.core.record_valve = Valve::new(0.8, 3.0);
        let mut record_diff = 0.0f32;
        for block in 0..100 {
            let input = std::array::from_fn::<_, BLOCK, _>(|i| {
                ((block * BLOCK + i) as f32 * std::f32::consts::TAU * 440.0 / 48_000.0).sin() * 0.5
            });
            let mut out = [0.0; BLOCK];
            a.process(&c, &input, &mut out);
            b.process(&loud, &input, &mut out);
            assert_eq!(a.level(), b.level());
            record_diff = record_diff.max((a.core.record_lp - b.core.record_lp).abs());
        }
        assert!(record_diff > 0.01);
        assert!(a.level() > 0.1);
        // Existing delayed material also reaches the detector via feedback,
        // even with no new external input. Volume stays at zero.
        let mut feedback = c;
        feedback.drum.selector = 1;
        feedback.drum.swell = 0.8;
        a.reset(&feedback);
        a.core.line.fill(0.25);
        a.core.written = a.core.active_len;
        for _ in 0..20 {
            a.process(&feedback, &[0.0; BLOCK], &mut [0.0; BLOCK]);
        }
        assert!(a.level() > 0.01);
    }

    #[test]
    fn the_output_trim_scales_the_drums_tail_before_the_meter_sees_it() {
        // The dial between the meters promises −12 to +12 dB on the way out.
        // The promise is arithmetic: +6 doubles, −6 halves, and the centred
        // position changes nothing — the same law the OUT meter will show.
        let peak = |v: &[f32]| v.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        let base = DrumControls::default();
        let dry = render(base, 0.25);
        let loud = render(
            DrumControls {
                output_volume_db: 6.0,
                ..base
            },
            0.25,
        );
        let quiet = render(
            DrumControls {
                output_volume_db: -6.0,
                ..base
            },
            0.25,
        );
        let (a, up, down) = (peak(&dry), peak(&loud), peak(&quiet));
        assert!(
            a > 0.01,
            "the tail must be there for the ratio to mean anything"
        );
        assert!((up / a - 2.0).abs() < 0.01, "+6 dB doubled: {a} -> {up}");
        assert!((down / a - 0.5).abs() < 0.01, "-6 dB halved: {a} -> {down}");
    }

    #[test]
    fn eye_level_rises_with_drive_and_releases_after_input_stops() {
        let mut levels = Vec::new();
        for amplitude in [0.01, 0.1, 1.0, 4.0] {
            let mut drum = Drum::default();
            drum.set_rate(48_000.0);
            let mut c = Controls {
                echo_type: 1,
                ..Default::default()
            };
            c.drum.selector = 0;
            let mut out = [0.0; BLOCK];
            for block in 0..512 {
                let input = std::array::from_fn::<_, BLOCK, _>(|i| {
                    ((block * BLOCK + i) as f32 * std::f32::consts::TAU * 440.0 / 48_000.0).sin()
                        * amplitude
                });
                drum.process(&c, &input, &mut out);
            }
            let level = drum.level();
            levels.push(level);
            for _ in 0..1600 {
                drum.process(&c, &[0.0; BLOCK], &mut out);
            }
            assert!(drum.level() < level * 0.01);
        }
        assert!(levels.windows(2).all(|p| p[1] > p[0]));
        assert!(levels.iter().all(|x| (0.0..=1.0).contains(x)));
    }
}
