//! The whole-period lock-in: one frequency's spectrum and the ratios the
//! fuzz witnesses speak in.

use std::f64::consts::TAU;

/// One frequency, watched forever.
///
/// The probe multiplies each arriving sample by exact cosine and sine
/// tables for every harmonic it watches, and keeps the sums of the last
/// [`Probe::new`]'s window of *whole periods* alive in running totals:
/// when a period closes, its slot is retired, the retiring slot is
/// subtracted, the new one added. Every number [`Probe::spectrum`]
/// returns is therefore coherent by construction â€” there is no window
/// edge to leak through, because there is never a partial period in the
/// sum â€” and the per-sample path touches only pre-sized arrays, which is
/// what lets a rack run it from the audio thread.
///
/// The tables hold the phase of harmonic `h` at sample `i` as
/// `TAUÂ·hÂ·i/period`, so a tone's measured phase is the offset a listener
/// would name: zero at the cosine's crest, positive when the crest
/// arrives early.
pub struct Probe {
    period: usize,
    orders: usize,
    window: usize,
    /// `cos` and `âˆ’sin` of every watched harmonic at every sample
    /// position of the period: `[(h âˆ’ 1)Â·period + i]`, two doubles each.
    table: Vec<[f64; 2]>,
    /// The per-period sums, one slot per period of the window.
    slots: Vec<[f64; 2]>,
    /// The sum of the live slots: the answer, kept warm.
    running: Vec<[f64; 2]>,
    /// The period closing right now.
    partial: Vec<[f64; 2]>,
    index: usize,
    cycles: usize,
}

/// What a [`Probe`] answers: amplitudes and phases of harmonic 1 through
/// `orders`, in that order, `amps[0]` the fundamental.
pub struct Harmonics {
    pub amps: Vec<f64>,
    /// Radians, zero at the measured tone's crest.
    pub phases: Vec<f64>,
}

// ---------------------------------------------------------------------------
// Distortion, free: the same figures `Harmonics` answers, readable from a
// borrowed slice â€” which is the form a live lens takes, where the array is
// reused every step and `Harmonics`' owned vectors would wake the allocator.
// ---------------------------------------------------------------------------

/// The distortion figures a window of harmonic amplitudes answers:
/// `(thd, odd, even)`, each over the fundamental amplitude `amps[0]`.
/// An empty window answers silence. A silent fundamental answers NaN â€”
/// no ratio can be formed over silence, and a zero here would read as
/// "measured, pristine" rather than "measured nothing": the level stands
/// beside the ratios, and a panel that loses one loses the other's
/// meaning too.
pub fn distortion(amps: &[f64]) -> (f64, f64, f64) {
    let Some((&fundamental, rest)) = amps.split_first() else {
        return (0.0, 0.0, 0.0);
    };
    let (mut thd, mut odd, mut even) = (0.0f64, 0.0f64, 0.0f64);
    for (i, amp) in rest.iter().enumerate() {
        let ratio = amp / fundamental;
        thd += ratio * ratio;
        // `rest[0]` is the second harmonic: order `i + 2`.
        if (i + 2) % 2 == 1 {
            odd += ratio * ratio;
        } else {
            even += ratio * ratio;
        }
    }
    (thd.sqrt(), odd.sqrt(), even.sqrt())
}

impl Harmonics {
    /// The fundamental's amplitude â€” read it beside every ratio below.
    /// A starved box can measure a perfect distortion figure on a
    /// fundamental of zero, and zero over zero is silence, not hi-fi.
    pub fn fundamental(&self) -> f64 {
        self.amps[0]
    }

    /// Harmonic `harmonic` (1 = fundamental), amplitude and phase.
    pub fn order(&self, harmonic: usize) -> (f64, f64) {
        assert!(
            harmonic >= 1 && harmonic <= self.amps.len(),
            "this probe watches {} harmonics; asked for {harmonic}",
            self.amps.len()
        );
        (self.amps[harmonic - 1], self.phases[harmonic - 1])
    }

    /// Everything above the fundamental that was watched, over the
    /// fundamental â€” the total distortion this probe could see, which is
    /// the distortion *within `orders`*, stated honestly: a box humming
    /// at the seventh while a three-order probe listens looks clean.
    pub fn thd(&self) -> f64 {
        distortion(&self.amps).0
    }

    /// The odd harmonics above the fundamental â€” the squared-off note's
    /// signature, and the tell the fuzz headroom witnesses read: two
    /// hundredths linear, a third of the fundamental squared off.
    pub fn odd(&self) -> f64 {
        distortion(&self.amps).1
    }

    /// The even harmonics â€” asymmetry's signature, the one-clipping-diode
    /// family.
    pub fn even(&self) -> f64 {
        distortion(&self.amps).2
    }
}

impl Probe {
    /// How many harmonics a probe can honestly watch at `period` samples
    /// a tone: every harmonic must sit under Nyquist to exist, so at
    /// four samples a period the second *is* Nyquist and the third
    /// already aliases below the fundamental. A bin above the limit
    /// fills with an alias instead of nothing â€” a perfect straight line
    /// reported âˆš2 of distortion, which is how this clamp came to exist.
    /// [`Probe::at`] applies it; this names it.
    pub fn visible_orders(period: usize, orders: usize) -> usize {
        (period / 2).clamp(1, orders)
    }

    /// A probe for a tone whose period is `period` samples, watching
    /// harmonics `1..=orders` â€” clamped to how many a tone closing this
    /// fast can honestly carry ([`Probe::visible_orders`]). The answer
    /// averages the last `window` whole periods.
    pub fn at(period: usize, orders: usize, window: usize) -> Self {
        assert!(period >= 2, "a period of {period} cannot close");
        let orders = Self::visible_orders(period, orders);
        assert!(orders >= 1 && window >= 1);
        let mut table = vec![[0.0; 2]; orders * period];
        for h in 1..=orders {
            for i in 0..period {
                let angle = TAU * h as f64 * i as f64 / period as f64;
                table[(h - 1) * period + i] = [angle.cos(), -angle.sin()];
            }
        }
        Self {
            period,
            orders,
            window,
            table,
            slots: vec![[0.0; 2]; window * orders],
            running: vec![[0.0; 2]; orders],
            partial: vec![[0.0; 2]; orders],
            index: 0,
            cycles: 0,
        }
    }

    /// A probe that follows a [`crate::Tone`] â€” the usual pairing, since
    /// only a quantised tone's period is a coherent window.
    pub fn following(tone: &crate::Tone, orders: usize, window: usize) -> Self {
        Self::at(tone.period(), orders, window)
    }

    /// Whole periods measured so far.
    pub fn cycles(&self) -> usize {
        self.cycles
    }

    /// Whether the full window stands in the sums. Until then
    /// [`Probe::spectrum`] reads the average of what has arrived â€” a
    /// partial truth of whole periods, never a whole lie of a partial
    /// one.
    pub fn ready(&self) -> bool {
        self.cycles >= self.window
    }

    /// Back to an empty window: sums, slots and the cycle count all go to
    /// zero. Reset allocates nothing, which is what lets a live
    /// measurement change its tone and start its next window inside a
    /// block path that must not touch the allocator.
    pub fn reset(&mut self) {
        self.slots.fill([0.0; 2]);
        self.running.fill([0.0; 2]);
        self.partial.fill([0.0; 2]);
        self.index = 0;
        self.cycles = 0;
    }

    /// The signal the probe is watching, one sample at a time. This path
    /// allocates nothing, ever: every array it needs was built by
    /// [`Probe::at`].
    pub fn push_block(&mut self, block: &[f32]) {
        for &y in block {
            let y = f64::from(y);
            for o in 0..self.orders {
                let [c, s] = self.table[o * self.period + self.index];
                self.partial[o][0] += y * c;
                self.partial[o][1] += y * s;
            }
            self.index += 1;
            if self.index == self.period {
                self.close_period();
            }
        }
    }

    /// The live spectrum: amplitudes such that a tone of crest `A`
    /// reads `A` at its fundamental, and phases as the listener names
    /// them. May allocate â€” asked once per measurement, never per block.
    pub fn spectrum(&self) -> Harmonics {
        let mut amps = vec![0.0; self.orders];
        let mut phases = vec![0.0; self.orders];
        self.read_into(&mut amps, &mut phases);
        Harmonics { amps, phases }
    }

    /// The same reading [`Probe::spectrum`] gives, written into arrays
    /// the caller owns: the form a live block path takes, where the
    /// measurement must arrive without waking the allocator. Fills
    /// `min(orders, len)` of each array and returns how many it wrote;
    /// an array too short for the probe loses its top harmonics, and an
    /// overlong one keeps its old tail.
    pub fn read_into(&self, amps: &mut [f64], phases: &mut [f64]) -> usize {
        let live = self.cycles.min(self.window).max(1);
        let n = (live * self.period) as f64;
        let wrote = self.orders.min(amps.len()).min(phases.len());
        for o in 0..wrote {
            let [re, im] = self.running[o];
            amps[o] = 2.0 * re.hypot(im) / n;
            phases[o] = im.atan2(re);
        }
        wrote
    }

    /// One period ended: retire the slot this cycle reuses, keep the
    /// running sum equal to the live window by construction.
    fn close_period(&mut self) {
        self.index = 0;
        let at = (self.cycles % self.window) * self.orders;
        let retiring = self.cycles >= self.window;
        for o in 0..self.orders {
            if retiring {
                let old = self.slots[at + o];
                self.running[o][0] -= old[0];
                self.running[o][1] -= old[1];
            }
            self.slots[at + o] = self.partial[o];
            let [re, im] = std::mem::take(&mut self.partial[o]);
            self.running[o][0] += re;
            self.running[o][1] += im;
        }
        self.cycles += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Feed `period * cycles` samples of an exact synthesised wave, one
    /// that declares its own harmonics and offsets, through odd-sized
    /// blocks so a seam would show.
    fn feed<F: Fn(f64) -> f64>(probe: &mut Probe, period: usize, cycles: usize, wave: F) {
        let total = period * cycles;
        for chunk in (0..total).collect::<Vec<usize>>().chunks(127) {
            let block: Vec<f32> = chunk
                .iter()
                .map(|&i| {
                    let t = i % period;
                    wave(TAU * t as f64 / period as f64) as f32
                })
                .collect();
            probe.push_block(&block);
        }
    }

    #[test]
    fn a_pure_tone_arrives_as_one_order_and_nothing_else() {
        let period = 44;
        let mut probe = Probe::at(period, 4, 8);
        assert!(!probe.ready());
        feed(&mut probe, period, 16, |t| (0.25 * t.cos()) as f32 as f64);
        assert!(probe.ready());
        let heard = probe.spectrum();
        // The tolerances are the f32 floor, not the probe's: every sample
        // arrives through a delivery's quantisation, and its noise
        // averages down as the window grows but never to zero.
        assert!((heard.fundamental() - 0.25).abs() < 1e-8);
        for h in 2..=4 {
            let (amp, _) = heard.order(h);
            assert!(amp < 1e-7, "harmonic {h} heard {amp} of a pure tone");
        }
    }

    #[test]
    fn declared_harmonics_and_their_ratios_arrive_declared() {
        // The witness vocabulary end to end: a wave that declares a
        // tenth of third and a twentieth of fifth, read back as those
        // ratios â€” and as the odd figure the fuzz headroom witness reads.
        let period = 44;
        let mut probe = Probe::at(period, 5, 16);
        let a = 0.4;
        feed(&mut probe, period, 20, |t| {
            a * t.cos() + 0.04 * (3.0 * t + 0.7).cos() + 0.02 * (5.0 * t).cos()
        });
        let heard = probe.spectrum();
        let tolerance = a * 1e-6;
        assert!((heard.fundamental() - a).abs() < tolerance);
        let (third, phase) = heard.order(3);
        assert!((third - 0.04).abs() < tolerance);
        assert!(
            (phase - 0.7).abs() < 1e-4,
            "the third's offset read {phase}, asked 0.7"
        );
        let (fifth, _) = heard.order(5);
        assert!((fifth - 0.02).abs() < tolerance);
        let expected = (0.1f64).powi(2) + (0.05f64).powi(2);
        let expected = expected.sqrt();
        assert!((heard.thd() - expected).abs() < 1e-6);
        assert!(
            (heard.odd() - expected).abs() < 1e-6,
            "odd {odd} against thd {expected}",
            odd = heard.odd()
        );
        assert!(heard.even() < 1e-5);
    }

    #[test]
    fn the_window_rolls_and_holds_exactly_what_it_was_asked_to() {
        // Eight periods at the crest, four of silence: the answer halves
        // to the sample bits, because every slot retiring is bit-identical
        // to the slots that live.
        let period = 44;
        let mut probe = Probe::at(period, 1, 8);
        feed(&mut probe, period, 8, |t| (0.5 * t.cos()) as f32 as f64);
        let full = probe.spectrum().amps[0];
        assert!((full - 0.5).abs() < 1e-7);
        feed(&mut probe, period, 4, |_| 0.0);
        let half = probe.spectrum().amps[0];
        assert!((half - full / 2.0).abs() < 1e-10);
        feed(&mut probe, period, 4, |_| 0.0);
        assert!(probe.spectrum().amps[0].abs() < 1e-12);
    }

    #[test]
    fn phase_is_the_offset_from_the_crest_with_the_delay_sign() {
        // A crest a quarter-turn late reads a quarter-turn *negative*:
        // the sign that turns a phase plot into a delay of Ï†/Ï‰ seconds,
        // which is what a latency witness needs. A crest early â€” the
        // declared third of the test above, offset +0.7 â€” reads positive.
        let period = 96;
        let mut probe = Probe::at(period, 1, 4);
        feed(&mut probe, period, 8, |t| {
            (0.3 * (t - std::f64::consts::FRAC_PI_2).cos()) as f32 as f64
        });
        let (_, phase) = probe.spectrum().order(1);
        assert!(
            (phase + std::f64::consts::FRAC_PI_2).abs() < 1e-8,
            "read {phase}, asked a quarter-turn late"
        );
    }

    #[test]
    fn a_reset_window_measures_only_what_arrives_after_it() {
        // The sweep changes stops by resetting the live probe. The old
        // window must be gone utterly: five periods at a crest, reset,
        // then three at a half â€” the answer is a half, exactly as if
        // the probe had never heard the first five.
        let period = 44;
        let mut lived = Probe::at(period, 2, 8);
        feed(&mut lived, period, 5, |t| (0.5 * t.cos()) as f32 as f64);
        lived.reset();
        assert_eq!(lived.cycles(), 0);
        assert!(!lived.ready());
        feed(&mut lived, period, 3, |t| (0.25 * t.cos()) as f32 as f64);
        let mut fresh = Probe::at(period, 2, 8);
        feed(&mut fresh, period, 3, |t| (0.25 * t.cos()) as f32 as f64);
        let lived = lived.spectrum();
        let fresh = fresh.spectrum();
        assert_eq!(lived.amps, fresh.amps);
        assert_eq!(lived.phases, fresh.phases);
    }

    #[test]
    fn read_into_says_exactly_what_spectrum_says() {
        // The borrowed-array form exists so a live block path can read
        // without allocating; it may differ from `spectrum` by nothing
        // at all. And the short-array rules are the documented ones:
        // top harmonics lost, old tails kept.
        let period = 44;
        let mut probe = Probe::at(period, 4, 8);
        feed(&mut probe, period, 12, |t| {
            (0.3 * t.cos() + 0.02 * (3.0 * t).cos()) as f32 as f64
        });
        let owned = probe.spectrum();
        let mut amps = [0.0; 6];
        let mut phases = [0.0; 6];
        assert_eq!(probe.read_into(&mut amps, &mut phases), 4);
        for i in 0..4 {
            assert_eq!(amps[i], owned.amps[i]);
            assert_eq!(phases[i], owned.phases[i]);
        }
        assert_eq!(&amps[4..], &[0.0, 0.0], "the spare tail stays the caller's");
        let mut one = [0.0; 1];
        let mut none: [f64; 0] = [];
        assert_eq!(probe.read_into(&mut one, &mut none), 0, "no pair, no write");
    }

    #[test]
    fn a_probe_never_watches_bins_that_alias() {
        // At four samples a period, only one harmonic fits under
        // Nyquist before aliasing: ask for six and the probe watches
        // two â€” and a dead straight line through it reads as dead
        // straight, not as the âˆš2 of distortion an unwatched bin used
        // to report. That bug is the reason this witness exists.
        assert_eq!(Probe::visible_orders(4, 6), 2);
        assert_eq!(Probe::visible_orders(1000, 6), 6, "the ask survives");
        assert_eq!(
            Probe::visible_orders(2, 6),
            1,
            "and never drops below the fundamental"
        );
        let mut probe = Probe::at(4, 6, 2);
        for _ in 0..8 {
            probe.push_block(&[1.0, 1.0, 1.0, 1.0]);
        }
        let line = probe.spectrum();
        assert_eq!(line.amps.len(), 2, "the aliased bins were never watched");
        for (order, amp) in line.amps.iter().enumerate() {
            assert!(
                *amp < 1e-12,
                "bin {order} heard {amp} in a dead straight line"
            );
        }
    }

    #[test]
    fn the_free_ratios_are_the_methods_ratios() {
        // The live lens reads through `distortion` on a borrowed array;
        // the owned `Harmonics` answers through the same arithmetic.
        let amps = [0.4, 0.01, 0.04, 0.0, 0.02];
        let free = distortion(&amps);
        let owned = Harmonics {
            amps: amps.to_vec(),
            phases: vec![0.0; amps.len()],
        };
        assert_eq!(free.0, owned.thd());
        assert_eq!(free.1, owned.odd());
        assert_eq!(free.2, owned.even());
        // Third and fifth are odd, the second even: the labels the
        // fuzz witnesses read.
        assert!(free.1 > free.2);
        assert_eq!(distortion(&[]), (0.0, 0.0, 0.0));
        let silence = distortion(&[0.0, 0.0]);
        assert!(silence.0.is_nan(), "no ratio can be formed over silence");
    }

    #[cfg(test)]
    mod alloc_tests {
        use super::*;

        #[test]
        fn push_block_never_allocates_in_steady_state() {
            let live = allocation_counter::measure(|| {
                std::hint::black_box(vec![0u8; 1024]);
            });
            assert!(live.count_total > 0, "allocation counting is off");
            let mut probe = Probe::at(44, 5, 32);
            let block = [0.25f32; 512];
            probe.push_block(&block); // warm: past any first-call path
            let allocations = allocation_counter::measure(|| {
                for _ in 0..200 {
                    probe.push_block(std::hint::black_box(&block));
                }
                std::hint::black_box(probe.cycles());
            });
            assert_eq!(allocations.count_total, 0, "the hot path allocated");
        }
    }
}
