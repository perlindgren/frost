//! Small Bluff: inspired by the Electro-Harmonix Big Muff Pi. The parts come
//! from published analyses of the American v3 circuit — see `docs/fuzz-faces.md`
//! for every source and every declared assumption. Nothing of the original
//! drawings is reproduced here; this module is our own model, in which the
//! four transistors are stamped as their published closed-form gains and the
//! clipping diodes as junctions, and the passive parts are solved as written.
use super::*;

const BOOST: f64 = 9.6; // the input booster's published mid-band gain
const OUTPUT: f64 = 4.5; // the recovery stage's published gain, 15k over 3.3k
const POT: f64 = 100_000.0; // the three linear pots are all 100k
const LOAD: f64 = 1_000_000.0; // the external load every model assumes
const FEEDBACK: f64 = 470_000.0; // the three shunt-feedback resistors
const LAG: f64 = 470e-12; // the three Miller capacitors, across that feedback
const RAIL: f64 = 3.0; // the model's declared transistor saturation

/// One of the two clipping stages. Its transistor is an inverting amplifier
/// of published gain between base and collector; from collector to base run
/// the 470k feedback resistor with a 470p lag capacitor across it, and beside
/// them a 1µF capacitor in series with an antiparallel pair of 1N914
/// junctions. The capacitor sits in the diode path on purpose: below a
/// junction volt or two the branch carries only leakage however hard the
/// signal swings, so the stage keeps its linear gain, and when a junction
/// does conduct the capacitor is part of what the junction voltage divides.
/// Whatever current the drive source pushes at the base must come back
/// through that network, and because the amplifier ties the collector to the
/// base with a constant, both the branch current and the junction voltage
/// come out affine in the one unknown — the base node. One scalar equation,
/// bracketed by the rails, is the same discipline `symmetric_feedback_voltage`
/// applies to the Screamers' clipper.
#[derive(Clone)]
struct ClipStage {
    bias: f64,     // the 100k base bias resistor, AC to ground
    feedback: f64, // 1/470k plus the lag capacitor's companion conductance
    lag: f64,      // 2 · rate · 470p
    lag_history: f64,
    series: f64, // 2 · rate · 1µF, the coupling capacitor's companion
    series_history: f64,
    gain: f64, // the published open-loop gain, 26 then 30
}

impl ClipStage {
    fn new(rate: f64, gain: f64) -> Self {
        let lag = 2.0 * rate * LAG;
        Self {
            bias: 100_000.0f64.recip(),
            feedback: FEEDBACK.recip() + lag,
            lag,
            lag_history: 0.0,
            series: 2.0 * rate * 1e-6,
            series_history: 0.0,
            gain,
        }
    }

    /// The stage's output for one sample, given the drive source's open
    /// voltage and the resistance it presents to the base node.
    fn tick(&mut self, open: f64, drive: f64) -> f64 {
        // out − base = −a · base, so every conductance between the two looks
        // like a·g to ground at the base, and the branch current is g·v − c.
        let a = self.gain + 1.0;
        let g = drive.recip() + self.bias + a * self.feedback;
        let c = open / drive + self.lag_history;
        // The capacitor companion turns the branch into the same linear form,
        // so the junction voltage is (b − k · base) volts.
        let b = (c + self.series_history) / self.series;
        let k = a + g / self.series;
        let solve = |v: f64| {
            let junction = (b - k * v) / NVT;
            g * v - c - 2.0 * IS * junction.sinh()
        };
        // The junction current grows with the branch current and the branch
        // current grows with the base node, so the error is strictly
        // increasing; the rails bracket the root unless the transistor
        // genuinely saturates, in which case it sits at the rail.
        let (mut lo, mut hi) = (-RAIL / self.gain, RAIL / self.gain);
        let mut v = (c / g).clamp(lo, hi); // the linear answer, branch open
        for _ in 0..24 {
            let error = solve(v);
            if error.abs() < 1e-22 + c.abs() * 1e-12 {
                break;
            }
            if error > 0.0 {
                hi = v;
            } else {
                lo = v;
            }
            let slope = g + 2.0 * IS * k / NVT * ((b - k * v) / NVT).cosh();
            let next = v - error / slope;
            v = if next > lo && next < hi {
                next
            } else {
                (lo + hi) * 0.5
            };
        }
        let branch = g * v - c;
        let out = (-self.gain * v).clamp(-RAIL, RAIL);
        let node = out - (branch - self.series_history) / self.series;
        self.lag_history = -2.0 * self.lag * (out - v) - self.lag_history;
        self.series_history = -2.0 * self.series * (out - node) - self.series_history;
        out
    }
}

/// The v3 signal path in AC about the bias points the parts imply: input
/// capacitor and booster, sustain pot, the two clipping stages, the passive
/// tone network, the recovery stage and the volume pot. The tone network is
/// the stack the published analyses describe — the treble path is C9's 4n
/// into the pot's top with R5's 22k holding that node down, the bass path is
/// R8's 39k into the pot's bottom with C8's 10n shunting it, and the one
/// linear pot pans between them. Its corner frequencies leave a hole:
/// between roughly 400 Hz and 1.8 kHz neither path passes much, and the pot
/// cannot mix the mid scoop away. The 14.5k ahead of it is the second
/// clipping stage's published collector resistance; the source's own
/// behaviour — the real stage's output is anything but buffered.
#[derive(Clone)]
pub(super) struct Muff {
    input: Filter,
    boost: Filter,
    coupling: Filter,
    sustain: f64,
    level: f64,
    clipper: ClipStage,
    link: Filter,
    squarer: ClipStage,
    tone: Network<4, 2>,
}

impl Muff {
    pub(super) fn new(rate: f64, controls: [f64; 3]) -> Self {
        let mut this = Self {
            // C1 into the booster's published 20.4k input resistance.
            input: Filter::highpass(rate, 1e-6, 39_000.0, 20_400.0),
            // C10 across R9: the booster's dominant pole, 720 Hz from the
            // stamped parts; the source's 1.2 kHz includes the transistor's
            // own capacitance, which this model does not.
            boost: Filter::lowpass(rate, FEEDBACK, LAG),
            // C2 into the sustain pot's 101k, off the booster's 9k output.
            coupling: Filter::highpass(rate, 100e-9, 9_000.0, 101_000.0),
            sustain: 0.5,
            level: 0.5,
            clipper: ClipStage::new(rate, 26.0),
            // C4 and R19, off the first stage's collector and into the
            // second stage's bias resistance.
            link: Filter::highpass(rate, 100e-9, 9_800.0, 110_000.0),
            squarer: ClipStage::new(rate, 30.0),
            tone: Network::new([
                Capacitor::new(N(0), N(1), 4e-9, rate),
                Capacitor::new(N(2), G, 10e-9, rate),
            ]),
        };
        this.tune(controls);
        this
    }

    pub(super) fn tune(&mut self, [sustain, tone, level]: [f64; 3]) {
        self.sustain = sustain;
        self.level = level;
        self.tone.begin();
        self.tone.resistor(S(0), N(0), 14_500.0);
        self.tone.resistor(N(0), N(2), 39_000.0);
        self.tone.resistor(N(1), G, 22_000.0);
        self.tone
            .resistor(N(1), N(3), (POT * (1.0 - tone)).max(CONTACT));
        self.tone.resistor(N(3), N(2), (POT * tone).max(CONTACT));
        self.tone.resistor(N(3), G, LOAD);
        self.tone.finish();
    }

    pub(super) fn tick(&mut self, x: f64) -> f64 {
        let x = self.input.tick(x).clamp(-3.0, 3.0);
        let boosted = (-BOOST * self.boost.tick(x)).clamp(-3.0, 3.0);
        let to_pot = self.coupling.tick(boosted);
        // The sustain pot with R23's 1k isolation: what the first stage's
        // 10k drive resistor then sees is a Thevenin source that moves with
        // the knob.
        let bottom = (POT * self.sustain).max(1_000.0);
        let top = (POT * (1.0 - self.sustain)).max(CONTACT);
        let tap = bottom / (top + bottom);
        let driven = self.clipper.tick(
            tap * to_pot,
            top * bottom / (top + bottom) + 1_000.0 + 10_000.0,
        );
        let squared = self.squarer.tick(self.link.tick(driven), 19_800.0);
        let nodes = self.tone.solve([squared, 0.0]);
        self.tone.commit(&nodes, [squared, 0.0]);
        let last = (-OUTPUT * nodes[3]).clamp(-3.0, 3.0);
        // The linear volume pot into the assumed load, wiper to output.
        let low = (POT * self.level).max(CONTACT);
        let high = (POT * (1.0 - self.level)).max(CONTACT);
        let to_load = 1.0 / (1.0 / low + 1.0 / LOAD);
        last * to_load / (high + to_load)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn energy(muff: &mut Muff, frequency: f64, amplitude: f64) -> f64 {
        let mut sum = 0.0;
        for i in 0..16384 {
            let t = i as f64 / 384_000.0;
            let y = muff.tick(amplitude * (std::f64::consts::TAU * frequency * t).sin());
            if i > 8192 {
                sum += y * y;
            }
        }
        sum
    }

    #[test]
    fn the_passband_is_the_narrow_window_the_parts_carve() {
        // Three Miller poles and a few coupling capacitors make the box clip
        // a band-limited wave: with sustain low enough for no clipping,
        // 5 kHz must be crushed against 300 Hz.
        let mut low = Muff::new(384_000.0, [0.25, 0.5, 0.7]);
        let mut high = Muff::new(384_000.0, [0.25, 0.5, 0.7]);
        let bass = energy(&mut low, 300.0, 0.001);
        let treble = energy(&mut high, 5000.0, 0.001);
        eprintln!("300 Hz {bass:.9}, 5 kHz {treble:.12}");
        assert!(treble < bass * 0.01, "{bass} {treble}");
    }

    #[test]
    fn the_diodes_hold_the_clipping_stages_and_sustain_squares() {
        // The box's declared absolute: a stage fed hard past its published
        // gain stays in its junction's neighborhood — the source's own
        // figure is well under a volt — and the whole box stays finite.
        for (gain, drive) in [(26.0, 11_000.0), (30.0, 110_000.0)] {
            let mut stage = ClipStage::new(384_000.0, gain);
            let mut peak = 0.0f64;
            for i in 0..16384 {
                let x = 3.0 * (std::f64::consts::TAU * 400.0 * i as f64 / 384_000.0).sin();
                let y = stage.tick(x, drive);
                assert!(y.is_finite());
                if i > 12288 {
                    peak = peak.max(y.abs());
                }
            }
            eprintln!("stage gain {gain} peak {peak:.4}");
            assert!(peak < 0.8, "{gain} {peak}");
        }
        let mut hard = Muff::new(384_000.0, [1.0, 0.5, 0.7]);
        for i in 0..16384 {
            let y = hard.tick(1.5 * (std::f64::consts::TAU * 400.0 * i as f64 / 384_000.0).sin());
            assert!(y.is_finite() && y.abs() < 4.0, "{y}");
        }
        // Third-to-first harmonic, by Goertzel. The amplitude moves too,
        // because the junction softens as much as the knob drives: a deep
        // sub-threshold signal against a fully clipping one.
        let ratio = |controls: [f64; 3], amplitude: f64| {
            let mut circuit = Muff::new(384_000.0, controls);
            let mut re = [0.0; 2];
            let mut im = [0.0; 2];
            for i in 0..16384 {
                let t = i as f64 / 384_000.0;
                let phase = std::f64::consts::TAU * 400.0 * t;
                let y = circuit.tick(amplitude * phase.sin());
                if i > 8192 {
                    for (order, slot) in [1.0, 3.0].into_iter().zip(0..2) {
                        re[slot] += y * (phase * order).cos();
                        im[slot] -= y * (phase * order).sin();
                    }
                }
            }
            re[1].hypot(im[1]) / re[0].hypot(im[0]).max(1e-12)
        };
        let gentle = ratio([0.05, 0.5, 0.7], 0.001);
        let square = ratio([1.0, 0.5, 0.7], 0.05);
        eprintln!("sustain 0.05 quiet: {gentle:.4}, sustain 1 driven: {square:.4}");
        assert!(square > gentle * 2.0, "{gentle} {square}");
    }

    #[test]
    fn the_tone_pot_notches_where_the_filters_cross() {
        // The published scoop: 408 Hz and 1.8 kHz leave a hole around 1 kHz
        // that the pot only papers over at the very ends of its travel. At
        // the middle the kilohertz sits well below what either end of the
        // knob delivers at the same frequency.
        let at = |tone: f64| energy(&mut Muff::new(384_000.0, [0.1, tone, 0.7]), 1000.0, 0.001);
        let middle = at(0.5);
        let bass = at(0.05);
        let treble = at(0.95);
        eprintln!("noon 1k {middle:.9}, bass 1k {bass:.9}, treble 1k {treble:.9}");
        assert!(
            middle < bass * 0.7 && middle < treble * 0.7,
            "{bass} {middle} {treble}"
        );
        // Turning up brightens, always.
        let mut dark = Muff::new(384_000.0, [0.2, 0.02, 0.7]);
        let mut bright = Muff::new(384_000.0, [0.2, 0.98, 0.7]);
        let mut low = 0.0;
        let mut high = 0.0;
        for i in 0..16384 {
            let t = i as f64 / 384_000.0;
            let x = 0.001 * (std::f64::consts::TAU * 3000.0 * t).sin();
            let y_low = dark.tick(x);
            let y_high = bright.tick(x);
            if i > 8192 {
                low += y_low * y_low;
                high += y_high * y_high;
            }
        }
        eprintln!("tone 0.02: {low:.9}, tone 0.98: {high:.9}");
        assert!(high > low * 3.0, "{low} {high}");
    }

    #[test]
    fn the_passive_stack_scoops_as_the_sources_describe() {
        // The published numbers for this exact parts set: at the middle the
        // response bottoms out near 1 kHz about twice as deep as either edge
        // of its own band, and the ends of the knob dissolve the dip into a
        // plain tilt. Probed on the passive network alone, one volt stiff.
        let stack = |tone: f64, frequency: f64| {
            let mut net: Network<4, 2> = Network::new([
                Capacitor::new(N(0), N(1), 4e-9, 384_000.0),
                Capacitor::new(N(2), G, 10e-9, 384_000.0),
            ]);
            net.begin();
            net.resistor(S(0), N(0), 14_500.0);
            net.resistor(N(0), N(2), 39_000.0);
            net.resistor(N(1), G, 22_000.0);
            net.resistor(N(1), N(3), (POT * (1.0 - tone)).max(CONTACT));
            net.resistor(N(3), N(2), (POT * tone).max(CONTACT));
            net.resistor(N(3), G, LOAD);
            net.finish();
            let (mut re, mut im) = (0.0, 0.0);
            for i in 0..32768 {
                let t = i as f64 / 384_000.0;
                let ph = std::f64::consts::TAU * frequency * t;
                let x = ph.cos();
                let n = net.solve([x, 0.0]);
                net.commit(&n, [x, 0.0]);
                if i > 16384 {
                    re += n[3] * ph.cos();
                    im -= n[3] * ph.sin();
                }
            }
            re.hypot(im) * 4.0 / 16384.0
        };
        let dip = stack(0.5, 934.0);
        eprintln!(
            "noon: {dip:.3} at 934, {:.3} at 150, {:.3} at 6k",
            stack(0.5, 150.0),
            stack(0.5, 6000.0)
        );
        assert!(dip < stack(0.5, 150.0) * 0.65, "{dip}");
        assert!(dip < stack(0.5, 6000.0) * 0.65, "{dip}");
        // And the scoop is the pot's middle, not the parts: each end of the
        // knob gets its own band back — the treble side above both corners,
        // the bass side below them. The stack's own source resistance (the
        // clipping stage's collector, 14.5k) drags the treble edge, as the
        // published calculations warn.
        eprintln!(
            "3k: treble {:.3}, bass {:.3}; 200: bass {:.3}, treble {:.3}",
            stack(1.0, 3000.0),
            stack(0.0, 3000.0),
            stack(0.0, 200.0),
            stack(1.0, 200.0)
        );
        assert!(stack(1.0, 3000.0) > stack(0.0, 3000.0) * 2.0);
        assert!(stack(0.0, 200.0) > stack(1.0, 200.0) * 2.0);
    }

    #[test]
    fn level_zero_mutes_and_finite_inputs_stay_finite() {
        let mut muted = Muff::new(384_000.0, [1.0, 0.5, 0.0]);
        for i in 0..4096 {
            let y = muted.tick(0.5 * (i as f64 * 0.02).sin());
            // The pot's declared contact floor, CONTACT over its own
            // resistance, against the declared ±3 V model rails.
            assert!(y.abs() < 1e-5, "{y}");
        }
        for controls in [
            [0.0, 0.0, 1.0],
            [1.0, 1.0, 1.0],
            [1.0, 0.0, 0.5],
            [0.0, 1.0, 0.5],
        ] {
            let mut muff = Muff::new(384_000.0, controls);
            for _ in 0..512 {
                assert!(muff.tick(3.0).abs() < 4.0);
                assert!(muff.tick(-3.0).abs() < 4.0);
            }
        }
    }

    #[test]
    fn a_box_at_rest_settles_to_rest_and_a_hard_hit_never_walks_off() {
        // Sustain to ground leaves the clipping stages unbiased. Every stage
        // there recovers through its own lag network, so the box must settle
        // to silence on its own — and a hard hit into the unbiased stages,
        // which is the worst case the solve ever sees, must come back down
        // to the same silence rather than walk away with it.
        let mut muff = Muff::new(48_000.0, [0.0, 0.5, 0.8]);
        for _ in 0..4_800 {
            muff.tick(0.0);
        }
        let mut quiet = 0.0;
        for _ in 0..4_800 {
            quiet += muff.tick(0.0).abs();
        }
        assert!(quiet / 4_800.0 < 1e-3, "{}", quiet / 4_800.0);
        for _ in 0..2_000 {
            assert!(muff.tick(2.5).abs() < 4.0);
            assert!(muff.tick(-2.5).abs() < 4.0);
        }
        let mut settled = 0.0;
        for _ in 0..48_000 {
            let y = muff.tick(0.0);
            assert!(y.is_finite() && y.abs() < 4.0, "{y}");
            settled += y.abs();
        }
        assert!(settled / 48_000.0 < 1e-2, "{}", settled / 48_000.0);
    }

    #[test]
    #[ignore = "wall-clock timing: run with --release"]
    fn the_solved_clips_keep_the_audio_rate_budget() {
        // The solve's whole justification is that it costs less than a
        // sample period leaves for it: at 48 kHz, twenty-five microseconds
        // of processing per sample with both stages clipping hard, measured
        // in a release build.
        let mut muff = Muff::new(48_000.0, [1.0, 0.5, 0.8]);
        let start = std::time::Instant::now();
        for i in 0..48_000 {
            muff.tick((i as f64 * 0.004).sin());
        }
        let micros = start.elapsed().as_micros() as f64 / 48_000.0;
        eprintln!("{micros:.2} us per sample");
        assert!(micros < 25.0, "{micros} us per sample");
    }
}
