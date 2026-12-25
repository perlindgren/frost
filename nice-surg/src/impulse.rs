//! Catching a step or click: when did it arrive, and what did it look
//! like on the way down.

/// A trigger-and-record tap on the captured signal — the latency
/// witness's hand on the stopwatch.
///
/// The capture counts samples from wherever the application started
/// listening; when a sample reaches `threshold` in magnitude the tap
/// arms, and the delay it reports is that sample's index in the capture.
/// The clock's zero — the moment the click left the application — is
/// known only to the holder, and subtracting the two is theirs to do;
/// what this type promises is that the crossing it names is exact to the
/// sample, which is the whole of a latency readout at audio rates within
/// a period's worth, and the recorded window is the impulse response for
/// whoever wants the shape as well as the number.
pub struct Impulse {
    threshold: f64,
    record: usize,
    /// Samples seen before the crossing — the delay.
    seen: usize,
    armed: bool,
    collected: usize,
    ir: Vec<f32>,
}

impl Impulse {
    /// Arm at `threshold` (in the captured signal's own units) and keep
    /// `record` samples from the crossing onward. Every allocation
    /// happens here.
    pub fn new(threshold: f64, record: usize) -> Self {
        assert!(threshold > 0.0 && record > 0);
        Self {
            threshold,
            record,
            seen: 0,
            armed: false,
            collected: 0,
            ir: vec![0.0; record],
        }
    }

    /// The captured block, sample by sample. The scan path allocates
    /// nothing.
    pub fn push_block(&mut self, block: &[f32]) {
        for &x in block {
            if !self.armed {
                if f64::from(x).abs() >= self.threshold {
                    // `seen` has counted every quiet sample before this
                    // one already — including this block's — so it is
                    // exactly this crossing's index.
                    self.armed = true;
                } else {
                    self.seen += 1;
                    continue;
                }
            }
            if self.collected < self.record {
                self.ir[self.collected] = x;
                self.collected += 1;
            }
        }
    }

    /// Whether a sample has crossed the threshold yet.
    pub fn armed(&self) -> bool {
        self.armed
    }

    /// The crossing's index in the capture — `None` while the signal has
    /// stayed under the threshold.
    pub fn delay(&self) -> Option<usize> {
        self.armed.then_some(self.seen)
    }

    /// What arrived, from the crossing onward, as far as it has been
    /// recorded.
    pub fn response(&self) -> &[f32] {
        &self.ir[..self.collected]
    }

    /// Whether the whole `record` window is in.
    pub fn complete(&self) -> bool {
        self.collected == self.record
    }

    /// Back to a watching silence: the tap disarms, the count and the
    /// record go blank, and the next crossing is measured as if fresh.
    /// Reset allocates nothing.
    pub fn reset(&mut self) {
        self.seen = 0;
        self.armed = false;
        self.collected = 0;
        self.ir.fill(0.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_buried_click_is_found_where_it_lay() {
        // A half-crest click at sample 137 of an empty capture, fed in
        // odd-sized blocks so any seam that loses the count shows up.
        let mut capture = vec![0.0f32; 512];
        capture[137] = 0.5;
        let mut tap = Impulse::new(0.1, 64);
        for chunk in capture.chunks(101) {
            tap.push_block(chunk);
        }
        assert_eq!(tap.delay(), Some(137));
        assert_eq!(tap.response()[0], 0.5);
        assert!(tap.complete());
        assert!(tap.response()[1..].iter().all(|&x| x == 0.0));
    }

    #[test]
    fn nothing_arms_on_a_signal_that_stays_under() {
        let mut tap = Impulse::new(0.5, 32);
        let hum: Vec<f32> = (0..10_000)
            .map(|i| (i as f32 * 0.001).sin() * 0.4)
            .collect();
        tap.push_block(&hum);
        assert!(!tap.armed());
        assert_eq!(tap.delay(), None);
        assert!(tap.response().is_empty());
    }

    #[test]
    fn a_click_at_sample_zero_arms_at_once_and_the_window_ends_when_full() {
        let mut tap = Impulse::new(0.25, 4);
        tap.push_block(&[0.5, -0.3, 0.2, -0.1, 0.05, 0.9]);
        assert_eq!(tap.delay(), Some(0));
        assert_eq!(tap.response(), &[0.5, -0.3, 0.2, -0.1]);
        assert!(tap.complete());
        // Later sound is heard no more: the record is the record.
        tap.push_block(&[0.9, 0.9]);
        assert_eq!(tap.response().len(), 4);
    }

    #[test]
    fn the_tap_rearms_and_forthgets() {
        // A latency run caught its click; the next run must catch the
        // next one at its own place, not report the first and never
        // again.
        let mut tap = Impulse::new(0.1, 8);
        tap.push_block(&[0.0, 0.0, 0.5, 0.1, 0.0, 0.0]);
        tap.push_block(&[0.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
        assert_eq!(tap.delay(), Some(2));
        assert!(
            tap.complete(),
            "the record runs to the block seam and past it"
        );
        tap.reset();
        assert_eq!(tap.delay(), None);
        assert!(tap.response().is_empty());
        tap.push_block(&[0.0, 0.9, 0.0, 0.0]);
        assert_eq!(tap.delay(), Some(1));
    }

    #[cfg(test)]
    mod alloc_tests {
        use super::*;

        #[test]
        fn the_scan_never_allocates() {
            let live = allocation_counter::measure(|| {
                std::hint::black_box(vec![0u8; 1024]);
            });
            assert!(live.count_total > 0, "allocation counting is off");
            let mut tap = Impulse::new(0.1, 64);
            let quiet = [0.001f32; 512];
            tap.push_block(&quiet); // warm
            let allocations = allocation_counter::measure(|| {
                for _ in 0..200 {
                    tap.push_block(std::hint::black_box(&quiet));
                }
                std::hint::black_box(tap.armed());
            });
            assert_eq!(allocations.count_total, 0, "the scan allocated");
        }
    }
}
