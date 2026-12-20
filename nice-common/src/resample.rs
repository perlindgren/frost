//! Streaming, band-limited frame conversion owned by the standalone application.
//! The plugin itself always processes at the input device's rate.
use rtrb::Consumer;
use std::ops::{Add, AddAssign, Mul, Sub};

pub trait Frame:
    Copy + Default + Add<Output = Self> + AddAssign + Sub<Output = Self> + Mul<f32, Output = Self>
{
}
impl<T> Frame for T where
    T: Copy
        + Default
        + Add<Output = Self>
        + AddAssign
        + Sub<Output = Self>
        + Mul<f32, Output = Self>
{
}

/// Both channels share one queue, interpolation phase and clock correction.
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct StereoFrame(pub [f32; 2]);
impl Add for StereoFrame {
    type Output = Self;
    fn add(self, rhs: Self) -> Self {
        Self([self.0[0] + rhs.0[0], self.0[1] + rhs.0[1]])
    }
}
impl AddAssign for StereoFrame {
    fn add_assign(&mut self, rhs: Self) {
        *self = *self + rhs;
    }
}
impl Sub for StereoFrame {
    type Output = Self;
    fn sub(self, rhs: Self) -> Self {
        Self([self.0[0] - rhs.0[0], self.0[1] - rhs.0[1]])
    }
}
impl Mul<f32> for StereoFrame {
    type Output = Self;
    fn mul(self, rhs: f32) -> Self {
        Self([self.0[0] * rhs, self.0[1] * rhs])
    }
}

const TAPS: usize = 128;
const PHASES: usize = 1024;

pub struct Monitor<F: Frame = f32> {
    input: Consumer<F>,
    history: [F; TAPS],
    head: usize,
    phase: f64,
    needed: usize,
    nominal_ratio: f64,
    ratio: f64,
    /// One band-limited table per phase, and `None` for two clocks that are
    /// already the same rate: the path that would read it is not the one taken.
    kernels: Option<Box<[[f32; TAPS]]>>,
    target: usize,
    tolerance: usize,
    started: bool,
    same_rate: bool,
    /// Silent frames handed to the device since the last take: frames the
    /// worker owed the listener and did not deliver in time. Silence counts
    /// only after the ring has once filled to target — the ramp-up before
    /// that is priming, not a fault.
    starved: u64,
    /// Whether audio has ever flowed: after that, silence is a fault.
    primed: bool,
    /// Frames readable in the ring when `begin_block` last looked. The
    /// device asks each block how much the chain had put up against it;
    /// this is the answer carried out for whoever publishes the ledger.
    fill: usize,
}

impl<F: Frame> Monitor<F> {
    pub fn new(
        input: Consumer<F>,
        input_rate: f64,
        output_rate: f64,
        target: usize,
        tolerance: usize,
    ) -> Self {
        assert!(input_rate.is_finite() && input_rate > 0.0);
        assert!(output_rate.is_finite() && output_rate > 0.0);
        let ratio = input_rate / output_rate;
        // Leave a transition band below the lower Nyquist limit. A Blackman
        // window suppresses aliases when downsampling; each phase has unity DC.
        let cutoff = (1.0 / ratio).min(1.0) * 0.94;
        // Half a megabyte of phases, and only for a monitor that will read them:
        // equal rates take the interpolated path in `next_sample` and never name a
        // kernel. A copy to a second device runs one monitor per channel pair at
        // the rate the first device is already running at, so paying for the table
        // there would be four tables of nothing.
        let kernels = (ratio != 1.0).then(|| {
            let mut kernels = vec![[0.0; TAPS]; PHASES].into_boxed_slice();
            for (phase, kernel) in kernels.iter_mut().enumerate() {
                let fraction = phase as f64 / PHASES as f64;
                let mut sum = 0.0;
                for (tap, coefficient) in kernel.iter_mut().enumerate() {
                    let distance = (TAPS / 2) as f64 - fraction - tap as f64;
                    let x = distance * cutoff;
                    let sinc = if x.abs() < 1e-12 {
                        1.0
                    } else {
                        (std::f64::consts::PI * x).sin() / (std::f64::consts::PI * x)
                    };
                    let window_phase = std::f64::consts::PI * distance / (TAPS / 2) as f64;
                    let window =
                        0.42 + 0.5 * window_phase.cos() + 0.08 * (2.0 * window_phase).cos();
                    *coefficient = (cutoff * sinc * window) as f32;
                    sum += *coefficient as f64;
                }
                for coefficient in kernel {
                    *coefficient /= sum as f32;
                }
            }
            kernels
        });
        Self {
            input,
            history: [F::default(); TAPS],
            head: 0,
            phase: 0.0,
            needed: 1,
            nominal_ratio: ratio,
            ratio,
            kernels,
            target,
            tolerance,
            started: false,
            same_rate: ratio == 1.0,
            starved: 0,
            primed: false,
            fill: 0,
        }
    }

    /// The standing cushion this monitor was built to hold: the frame count
    /// `begin_block` steers the ring back toward. The transport's ledger
    /// reads a fill as a share of this, so an operator sees headroom rather
    /// than a raw count that means different things at different settings.
    pub fn cushion(&self) -> usize {
        self.target
    }

    /// The frames readable when the current (or last) block began. Between
    /// one `begin_block` and the next this is the fill the callback started
    /// the block with — the margin between the chain and the silence that
    /// an empty ring delivers.
    pub fn fill(&self) -> usize {
        self.fill
    }

    /// Once per output callback: compensate slowly for independent hardware
    /// clocks. Leave normal callback-size jitter inside a deadband untouched.
    pub fn begin_block(&mut self) {
        let available = self.input.slots();
        self.fill = available;
        if !self.started {
            if available < self.target {
                return;
            }
            self.started = true;
            self.primed = true;
        }
        let error = available as f64 - self.target as f64;
        let correction = if error.abs() <= self.tolerance as f64 {
            0.0
        } else {
            (error.signum() * (error.abs() - self.tolerance as f64) / self.target.max(1) as f64
                * 0.001)
                .clamp(-0.002, 0.002)
        };
        self.ratio = self.nominal_ratio * (1.0 + correction);
    }

    pub fn next_sample(&mut self) -> F {
        if !self.started {
            if self.primed {
                self.starved += 1;
            }
            return F::default();
        }
        while self.needed > 0 {
            let Ok(sample) = self.input.pop() else {
                self.started = false;
                self.starved += 1;
                return F::default();
            };
            self.head = (self.head + 1) % TAPS;
            self.history[self.head] = sample;
            self.needed -= 1;
        }
        let value = if self.same_rate {
            // One frame of lookahead allows smooth clock correction without
            // switching filter paths or changing latency mid-stream.
            let previous = self.history[(self.head + TAPS - 1) % TAPS];
            previous + (self.history[self.head] - previous) * self.phase as f32
        } else {
            let mut value = F::default();
            // No table means equal rates, and equal rates take the branch above,
            // so this guard is here for the day the two conditions are separated.
            // It answers silence rather than panicking because the caller is a
            // driver's own callback.
            if let Some(kernels) = self.kernels.as_deref() {
                let kernel = &kernels[((self.phase * PHASES as f64) as usize).min(PHASES - 1)];
                for (tap, coefficient) in kernel.iter().enumerate() {
                    value += self.history[(self.head + TAPS - tap) % TAPS] * *coefficient;
                }
            }
            value
        };
        let advance = self.phase + self.ratio;
        self.needed = advance.floor() as usize;
        self.phase = advance.fract();
        if self.same_rate && self.ratio == self.nominal_ratio {
            // The corrector is idle — the ring sits inside its deadband. Home
            // the interpolation fraction to zero: a two-tap read at a resting
            // fraction is a static high-frequency tilt (-3 dB at 12 kHz when
            // parked at a half), while a fraction of zero is bit-transparent
            // pass-through, exact to the sample. Decaying rather than snapping
            // keeps the aperture gliding, so the tilt unwinds slowly instead
            // of jumping; the one sample of timing that surrenders on the way
            // is inaudible, and a correction that wakes before the end simply
            // takes the fraction in hand again. Different rates are excluded:
            // there the fraction is the read position itself, not a choice.
            self.phase *= 0.99996;
            if self.phase < 1e-4 {
                self.phase = 0.0;
            }
        }
        value
    }

    /// The frames this monitor handed the device as silence after audio had
    /// flowed — output dropouts — and the clearing of that count. Each
    /// transport calls this once per callback and reports what it gets.
    pub fn take_starved(&mut self) -> u64 {
        std::mem::take(&mut self.starved)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn convert(input_rate: u32, output_rate: u32, frequency: f64) -> Vec<f32> {
        let (mut producer, consumer) = rtrb::RingBuffer::new(input_rate as usize + 1024);
        for i in 0..input_rate {
            producer
                .push(
                    (std::f64::consts::TAU * frequency * i as f64 / input_rate as f64).sin() as f32,
                )
                .unwrap();
        }
        let mut monitor = Monitor::new(
            consumer,
            input_rate as f64,
            output_rate as f64,
            1,
            usize::MAX,
        );
        monitor.begin_block();
        (0..output_rate - 128)
            .map(|_| monitor.next_sample())
            .collect()
    }
    #[test]
    fn conversion_preserves_pitch_and_level_in_both_directions() {
        for (input, output) in [(44100, 48000), (48000, 44100), (96000, 32000)] {
            let samples = convert(input, output, 440.0);
            let steady = &samples[512..];
            let crossings = steady
                .windows(2)
                .filter(|pair| pair[0] <= 0.0 && pair[1] > 0.0)
                .count();
            let frequency = crossings as f64 * output as f64 / steady.len() as f64;
            assert!(
                (frequency - 440.0).abs() < 2.0,
                "{input}->{output}: {frequency}"
            );
            let rms = (steady.iter().map(|x| (*x as f64).powi(2)).sum::<f64>()
                / steady.len() as f64)
                .sqrt();
            assert!((rms - 0.5f64.sqrt()).abs() < 0.01);
        }
    }
    #[test]
    fn downsampling_rejects_above_nyquist_instead_of_aliasing() {
        let samples = convert(96000, 32000, 24000.0);
        let rms = (samples[512..].iter().map(|x| x * x).sum::<f32>()
            / (samples.len() - 512) as f32)
            .sqrt();
        assert!(rms < 0.001, "aliased RMS: {rms}");
    }
    /// The table behind the band-limited path is half a megabyte. Two clocks at
    /// one rate — the case a copy to a second device is in — interpolate instead,
    /// and building twelve of those tables to read none of them is a cost this
    /// module can state it does not pay.
    /// What the transport's ledger publishes from a monitor: the cushion it
    /// was built to hold, and the frames readable when the block began —
    /// the margin between the chain and the silence an empty ring delivers.
    #[test]
    fn the_watch_reports_the_fill_the_block_began_with() {
        let (mut producer, consumer) = rtrb::RingBuffer::new(1024);
        let mut monitor = Monitor::<f32>::new(consumer, 48_000.0, 48_000.0, 256, 0);
        assert_eq!(monitor.cushion(), 256, "the cushion is the standing target");
        assert_eq!(monitor.fill(), 0, "an unwritten ring is empty");
        for frame in 0..600 {
            producer.push(frame as f32).unwrap();
        }
        monitor.begin_block();
        assert_eq!(
            monitor.fill(),
            600,
            "the block began with what the ring held"
        );
        // The reading belongs to the block it was taken for: an arrival
        // after the device came around does not rewrite the margin it saw.
        producer.push(600.0).unwrap();
        assert_eq!(monitor.fill(), 600);
        monitor.begin_block();
        assert_eq!(
            monitor.fill(),
            601,
            "and the next block reads the new standing"
        );
    }

    #[test]
    fn equal_rates_do_not_pay_for_a_table_they_never_read() {
        let (_, consumer) = rtrb::RingBuffer::new(8);
        let same = Monitor::<f32>::new(consumer, 48_000.0, 48_000.0, 1, 1);
        assert!(same.kernels.is_none());
        let (_, consumer) = rtrb::RingBuffer::new(8);
        let apart = Monitor::<f32>::new(consumer, 48_000.0, 44_100.0, 1, 1);
        assert!(apart.kernels.is_some());
    }

    #[test]
    fn matching_rates_preserve_samples_and_underflow_is_silence() {
        let (mut producer, consumer) = rtrb::RingBuffer::new(8);
        for value in [0.25, -0.5, 0.75, 0.0] {
            producer.push(value).unwrap();
        }
        let mut monitor = Monitor::new(consumer, 48000.0, 48000.0, 1, 8);
        monitor.begin_block();
        assert_eq!(
            [
                monitor.next_sample(),
                monitor.next_sample(),
                monitor.next_sample(),
                monitor.next_sample(),
                monitor.next_sample()
            ],
            [0.0, 0.25, -0.5, 0.75, 0.0]
        );
    }

    #[test]
    fn silence_counts_as_a_dropout_only_after_audio_has_flowed() {
        let (mut producer, consumer) = rtrb::RingBuffer::new(8);
        let mut monitor = Monitor::new(consumer, 48000.0, 48000.0, 4, 2);
        // Silence before the ring has ever filled to target is priming.
        monitor.begin_block();
        assert_eq!(monitor.next_sample(), 0.0);
        assert_eq!(monitor.take_starved(), 0);
        for value in [0.25, -0.5, 0.75, -0.25] {
            producer.push(value).unwrap();
        }
        monitor.begin_block();
        for _ in 0..4 {
            monitor.next_sample();
        }
        // The ring has run dry after audio flowed: every frame owed now is
        // a dropout the listener did not hear.
        for _ in 0..3 {
            assert_eq!(monitor.next_sample(), 0.0);
        }
        assert_eq!(monitor.take_starved(), 3);
        // The take cleared the account, as each transport reports per block.
        assert_eq!(monitor.take_starved(), 0);
    }

    #[test]
    fn an_idle_same_rate_monitor_homes_its_fraction_to_exact_pass_through() {
        let (mut producer, consumer) = rtrb::RingBuffer::new(64);
        let mut monitor = Monitor::new(consumer, 48000.0, 48000.0, 8, 2);
        for value in 0..8 {
            producer.push(value as f32).unwrap();
        }
        monitor.begin_block();
        // Park the interpolation fraction mid-aperture, as a correction that
        // ended inside the deadband would have left it.
        monitor.phase = 0.4;
        let mut last = 0.0;
        let mut previous = 0.0;
        for step in 100u32..300_000 {
            let value = step as f32;
            producer.push(value).unwrap();
            last = monitor.next_sample();
            if step == 1_000 {
                // Decaying, but not snapped: the aperture glides toward zero.
                assert!(monitor.phase > 0.0 && monitor.phase < 0.4);
            }
            previous = value;
        }
        assert_eq!(monitor.phase, 0.0);
        // At rest the output is bit-exactly the input stream, delayed by the
        // monitor's standing cushion: the eight primed frames plus the one
        // frame of lookahead the interpolator keeps.
        assert_eq!(last, previous - 9.0);
    }
}

#[cfg(test)]
mod stereo_tests {
    use super::*;
    #[test]
    fn stereo_channels_share_clock_phase_through_rate_conversion_and_underflow() {
        let (mut producer, consumer) = rtrb::RingBuffer::new(8192);
        for frame in 0..4096 {
            let sample = (frame as f32 * 0.03).sin();
            producer.push(StereoFrame([sample, -sample])).unwrap();
        }
        let mut monitor = Monitor::new(consumer, 48000.0, 44100.0, 128, 64);
        for frame in 0..6000 {
            if frame % 73 == 0 {
                monitor.begin_block();
            }
            let [left, right] = monitor.next_sample().0;
            assert_eq!(left, -right);
        }
        for frame in 0..1024 {
            let sample = (frame as f32 * 0.03).sin();
            producer.push(StereoFrame([sample, -sample])).unwrap();
        }
        monitor.begin_block();
        for _ in 0..512 {
            let [left, right] = monitor.next_sample().0;
            assert_eq!(left, -right);
        }
    }
}
