//! Sines that know their own period.

use std::f64::consts::TAU;

/// A sine whose frequency is whatever the sample rate can actually
/// generate in whole samples per period.
///
/// Asking for 1 000 Hz at 44 100 means 44.1 samples a period, and 44.1
/// never closes: a window of such a tone always ends mid-slope, and the
/// opening edge is exactly the leakage that turned a published ninth into
/// a fifth in the witness that learned this the hard way. So [`Tone::new`]
/// rounds to 44 samples and sounds 1 002.27 Hz — the error is under a
/// quarter of a percent at the rates and ranges a doctor sweeps, while
/// the coherence it buys is total: any whole number of periods of a
/// [`Tone`] is an exact measurement window for [`crate::Probe`], at every
/// harmonic at once.
///
/// The phase is continuous across blocks and wraps at a turn, so one
/// [`Tone`] fed in chunks is bit-for-bit the stream it feeds in one —
/// there is no block seam for a measurement to trip over.
pub struct Tone {
    period: usize,
    step: f64,
    phase: f64,
    amplitude: f64,
}

impl Tone {
    /// The tone nearest `asked_hz` at `rate`, at `amplitude` of crest.
    /// The frequency is quantised to a whole number of samples per
    /// period — at least three. Two would be possible arithmetic, but a
    /// two-sample period *is* the Nyquist frequency, and an alternating
    /// ±crest is a tone that aliases itself; the honest ceiling for a
    /// measurable note is a third of the rate, which is also what
    /// rounding a near-Nyquist ask can never overshoot.
    pub fn new(rate: f64, asked_hz: f64, amplitude: f64) -> Self {
        assert!(
            rate > 0.0 && asked_hz > 0.0 && asked_hz < rate / 2.0,
            "a tone of {asked_hz} Hz does not fit under a Nyquist of {} Hz",
            rate / 2.0
        );
        let period = (rate / asked_hz).round().max(3.0) as usize;
        Self {
            period,
            step: TAU / period as f64,
            phase: 0.0,
            amplitude,
        }
    }

    /// Samples per period — the window every multiple of which is
    /// coherent at every harmonic.
    pub fn period(&self) -> usize {
        self.period
    }

    /// The crest the tone sounds.
    pub fn amplitude(&self) -> f64 {
        self.amplitude
    }

    /// Back to the crest at sample zero, so a new measurement starts
    /// from the same written phase as the first.
    pub fn reset(&mut self) {
        self.phase = 0.0;
    }

    /// [`Tone::new`]'s contract, on a tone already alive. Retuning
    /// allocates nothing — which is what lets a measurement change stops
    /// inside a live block path, where the host's law says the allocator
    /// must not wake.
    pub fn retune(&mut self, rate: f64, asked_hz: f64, amplitude: f64) {
        assert!(
            rate > 0.0 && asked_hz > 0.0 && asked_hz < rate / 2.0,
            "a tone of {asked_hz} Hz does not fit under a Nyquist of {} Hz",
            rate / 2.0
        );
        let period = (rate / asked_hz).round().max(3.0) as usize;
        *self = Self {
            period,
            step: TAU / period as f64,
            phase: 0.0,
            amplitude,
        };
    }

    /// The next sample: the cosine of the phase, so sample zero of a
    /// [`Tone`] — and of every [`crate::Probe`] reading it — sits on the
    /// crest, and a declared phase offset is read as what it was added
    /// to.
    pub fn sample(&mut self) -> f32 {
        let y = (self.amplitude * self.phase.cos()) as f32;
        self.phase += self.step;
        if self.phase >= TAU {
            self.phase -= TAU;
        }
        y
    }

    /// One sample after another into `out` — the block form of
    /// [`Tone::sample`], phase-continuous with it.
    pub fn fill(&mut self, out: &mut [f32]) {
        for slot in out {
            *slot = self.sample();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tone_sounds_the_nearest_frequency_the_rate_can_close() {
        // 1 kHz at 44.1 kHz is 44.1 samples a period and never closes;
        // the tone sounds the 44-sample one and says so honestly.
        let tone = Tone::new(44_100.0, 1_000.0, 0.25);
        assert_eq!(tone.period(), 44);
        assert_eq!(tone.amplitude(), 0.25);
        // The rounding bound the doc promises: never more than half a
        // sample's worth of period, in either direction.
        let hz = 44_100.0 / tone.period() as f64;
        assert!((hz - 1_000.0).abs() <= 1_000.0_f64.powi(2) / 44_100.0);
        // And the floor holds where a near-Nyquist ask would round to
        // two — two being the Nyquist frequency itself, so the nearest
        // closable tone is the three-sample one, well under the limit.
        assert_eq!(Tone::new(100.0, 45.0, 1.0).period(), 3);
    }

    #[test]
    fn a_whole_period_is_flat_where_a_partial_one_would_lie() {
        // The leak-free rule at its smallest: the samples of exactly one
        // period sum to nothing, and the crest stands where it was
        // written. Add a fraction of a period and that sum is no longer
        // zero — which is the whole smear, in one line. (The bound is
        // the f32 delivery's floor: quantisation noise of a few times
        // 1e-8 a sample, wandering over one period. A partial window
        // misses by a metre, not by this.)
        let rate = 48_000.0;
        let mut full = Tone::new(rate, 1_103.0, 0.5);
        let mut half = Tone::new(rate, 1_103.0, 0.5);
        let mut sum_full = 0.0f64;
        for _ in 0..full.period() {
            sum_full += f64::from(full.sample());
        }
        assert!(sum_full.abs() < 1e-6, "a whole period summed to {sum_full}");
        let mut sum_part = 0.0f64;
        for _ in 0..half.period() / 2 {
            sum_part += f64::from(half.sample());
        }
        assert!(sum_part.abs() > 1e-3, "a half period summed to {sum_part}");
        let mut crest = Tone::new(rate, 100.0, 0.5);
        assert!((f64::from(crest.sample()) - 0.5).abs() < 1e-7);
    }

    #[test]
    fn a_retuned_tone_is_the_fresh_built_tone_bit_for_bit() {
        // A measurement changes stops by retuning, inside live block
        // paths that must not allocate — so the retuned tone must be
        // exactly the instrument `new` would have built, down to the
        // last bit, whatever phase the old one had wandered to.
        let mut retuned = Tone::new(48_000.0, 1_000.0, 0.5);
        let mut stray = [0.0f32; 517];
        retuned.fill(&mut stray);
        retuned.retune(44_100.0, 1_000.0, 0.4);
        let mut fresh = Tone::new(44_100.0, 1_000.0, 0.4);
        let mut one = [0.0f32; 2_000];
        let mut two = [0.0f32; 2_000];
        retuned.fill(&mut one);
        fresh.fill(&mut two);
        assert_eq!(&one[..], &two[..]);
        assert_eq!(retuned.period(), fresh.period());
    }

    #[test]
    fn the_phase_survives_the_block_seam() {
        // A doctor feeds chains in the device's blocks, which are no
        // multiple of any period. Chunked and unchunked must be the same
        // stream sample for sample, bit for bit — no seam, no restart.
        let mut whole = Tone::new(44_100.0, 1_000.0, 0.4);
        let mut chunked = Tone::new(44_100.0, 1_000.0, 0.4);
        let mut stream = [0.0f32; 5_000];
        whole.fill(&mut stream);
        let mut heard = [0.0f32; 5_000];
        // One walk of the buffer in 137-sample bites — a width no
        // period divides and no block size matches.
        for frame in heard.chunks_mut(137) {
            chunked.fill(frame);
        }
        assert_eq!(&stream[..], &heard[..]);
        // And reset puts the crest back at sample zero, exactly.
        chunked.reset();
        let mut first = [0.0f32; 3];
        chunked.fill(&mut first);
        assert!((f64::from(first[0]) - 0.4).abs() < 1e-7);
    }
}
