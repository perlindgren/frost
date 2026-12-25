//! Where a measurement goes: the frequency stops a probe can close, and
//! the levels it climbs.
//!
//! A plan is data, not a driver — the rack's analysis card walks it and
//! owns the settling, the transport and the ledger. What the plan owns is
//! the one arithmetic both sides must agree on: stops chosen so every
//! stop is a whole number of samples per period (the [`crate::Tone`]
//! rule, applied before anyone plays), and a level ladder that means the
//! same log spacing whatever it climbs.

/// One measurement frequency, named the only way the probe can read it
/// exactly: by its period in samples.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stop {
    /// Whole samples per period — the coherent window.
    pub period: usize,
    /// The frequency that period actually sounds, `rate / period`. The
    /// plan says so plainly rather than calling the rounded hertz by the
    /// asked name.
    pub frequency: f64,
}

/// `count` stops spaced evenly per decade from `from_hz` to `to_hz`,
/// each quantised to a whole period. The first and last sound as close
/// to the asked edges as rounding allows; with a rate too low for so
/// many stops two may land on the same period, which is the plan's way
/// of saying the sweep deserves a higher rate.
pub fn stops(rate: f64, from_hz: f64, to_hz: f64, count: usize) -> Vec<Stop> {
    assert!(
        rate > 0.0 && from_hz > 0.0 && to_hz >= from_hz && to_hz < rate / 2.0,
        "cannot sweep {from_hz}..{to_hz} Hz under a Nyquist of {rate} Hz"
    );
    assert!(count >= 1);
    (0..count)
        .map(|k| {
            let ideal = if count == 1 {
                from_hz
            } else {
                from_hz * f64::powf(to_hz / from_hz, k as f64 / (count - 1) as f64)
            };
            // The same floor as `Tone`: rounding must never land a stop
            // at period two, which is the Nyquist frequency itself — a
            // 20 kHz ask at 48 k closes at period three, at 16 kHz, and
            // the header says so. (This overshoot once crashed a live
            // ward at the full-band chip's top stop.)
            let period = (rate / ideal).round().max(3.0) as usize;
            Stop {
                period,
                frequency: rate / period as f64,
            }
        })
        .collect()
}

/// `count` amplitudes from `from_db` to `to_db`, both ends inclusive,
/// climbing by one constant ratio. With one step the ladder is the
/// bottom rung.
pub fn levels(from_db: f64, to_db: f64, count: usize) -> Vec<f64> {
    assert!(count >= 1);
    (0..count)
        .map(|k| {
            let db = if count == 1 {
                from_db
            } else {
                from_db + (to_db - from_db) * k as f64 / (count - 1) as f64
            };
            crate::gain(db)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_stop_closes_and_its_error_is_the_roundings_own_bound() {
        let (rate, from, to, count) = (48_000.0, 20.0, 20_000.0, 24);
        let plan = stops(rate, from, to, count);
        assert_eq!(plan.len(), count);
        for (k, stop) in plan.iter().enumerate() {
            assert!(stop.period >= 2);
            assert!((stop.frequency - rate / stop.period as f64).abs() < 1e-9);
            // The stop's only error is the rounding to a whole period,
            // and rounding never exceeds half a sample of period —
            // f²/rate in hertz. At the top of the band that bound is
            // wide, honestly wide: 20 kHz at 48 kHz is 2.4 samples a
            // period, and a closed tone is the 2-sample one. A plan
            // that needs the asked hertz back needs a higher rate, and
            // this bound is the plan admitting it in numbers.
            let ideal = from * f64::powf(to / from, k as f64 / (count - 1) as f64);
            assert!(
                (stop.frequency - ideal).abs() <= ideal * ideal / rate,
                "stop {k}: asked {ideal}, sounds {}, beyond rounding",
                stop.frequency
            );
        }
        for pair in plan.windows(2) {
            assert!(
                pair[1].frequency >= pair[0].frequency,
                "a decade ladder never walks down"
            );
        }
        assert!(plan[count - 1].frequency > plan[0].frequency);
    }

    #[test]
    fn the_ladder_climbs_by_one_ratio_only() {
        let ladder = levels(-60.0, 0.0, 11);
        assert_eq!(ladder.len(), 11);
        assert!((ladder[0] - 1e-3).abs() < 1e-15);
        assert!((ladder[10] - 1.0).abs() < 1e-15);
        let step = f64::powf(10.0, 6.0 / 20.0);
        for pair in ladder.windows(2) {
            assert!((pair[1] / pair[0] / step - 1.0).abs() < 1e-12);
        }
    }

    #[test]
    fn one_is_a_plan_too() {
        assert_eq!(stops(44_100.0, 1_000.0, 1_000.0, 1).len(), 1);
        assert_eq!(stops(44_100.0, 1_000.0, 20_000.0, 1)[0].period, 44);
        assert_eq!(levels(-20.0, 0.0, 1), vec![crate::gain(-20.0)]);
    }

    #[test]
    fn rounding_a_stop_never_lands_on_nyquist() {
        // The full-band chip's top stop is 20 kHz, which asks 48000 for
        // 2.4 samples a period. Rounding *down* to two would sound 24 kHz
        // — the Nyquist frequency itself, which the tone refuses to
        // build — and a live ward asked to arm it died right there. The
        // floor is a whole three: the stop closes at 16 kHz, under
        // Nyquist by a third, and `frequency` says so plainly.
        let plan = stops(48_000.0, 20.0, 20_000.0, 12);
        for stop in &plan {
            assert!(
                stop.frequency < 24_000.0,
                "a stop sounds {stop:?}, at or past Nyquist"
            );
        }
        assert_eq!(plan[plan.len() - 1].period, 3);
        assert_eq!(plan[plan.len() - 1].frequency, 16_000.0);
        // And the same at 44.1 k, where the arithmetic differs: rounding
        // may pull in towards the asked edge, never past the limit.
        let plan = stops(44_100.0, 20.0, 20_000.0, 12);
        for stop in &plan {
            assert!(stop.frequency < 22_050.0, "a stop reached {stop:?}");
        }
    }
}
