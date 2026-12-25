//! # nice-surg
//!
//! Measurement for the Nice applications: the instruments a doctor surface
//! runs on, in one dependency-free crate. The rack's analysis cards, a
//! plugin's own witnesses and any future bench application all read the
//! same arithmetic, so a ratio claimed in a fuzz face's test and a ratio
//! drawn on the rack's screen are one number twice, not two numbers that
//! happen to agree.
//!
//! ## The one rule every instrument keeps
//!
//! A sine measured over a fraction of its period lies: the window's edge
//! smears energy into every bin, and the Fuzz-Tune's published ninth once
//! read as a fifth in this workspace's own witness because a window was
//! counted in samples instead of in whole periods. The crate therefore
//! admits no tone the probe cannot read exactly. [`Tone::new`] quantises
//! its frequency to a whole number of samples per period — paying the
//! rounding in hertz, which is nothing, rather than in leakage, which is
//! everything — and [`Probe`] accumulates only complete periods, so every
//! amplitude and phase it reports is coherent by construction. The rule
//! outlives any particular FFT library choice for the same reason.
//!
//! ## The real-time contract
//!
//! The rack's graph calls these instruments from the audio thread. Every
//! allocation a type will ever make happens in its constructor; the
//! per-sample and per-block paths ([`Tone::sample`], [`Tone::fill`],
//! [`Probe::push_block`], [`Impulse::push_block`]) are allocation-free by
//! construction, with pre-sized tables and running sums, and a counting
//! allocator witness holds each of them to that claim. Reading a result
//! ([`Probe::spectrum`]) returns owned values and may allocate: results
//! are asked for once per measurement, never per block.
//!
//! ## Vocabulary
//!
//! [`Tone`] generates, [`Probe`] reads back one frequency's spectrum with
//! its harmonics, [`Harmonics`] is that answer — with the distortion
//! ratios [`Harmonics::thd`], [`Harmonics::odd`] and [`Harmonics::even`]
//! spelled the way the fuzz witnesses spell them — [`plan`] lays out the
//! frequency stops and level steps of a measurement, and [`Impulse`]
//! catches a step or click for latency and impulse work. [`db`] and
//! [`gain`] are the whole decibel vocabulary; the crate owns no clocks,
//! no device and no UI — those belong to the application holding it.

#![deny(unsafe_code)]

pub mod impulse;
pub mod plan;
pub mod probe;
pub mod tone;

pub use impulse::Impulse;
pub use plan::{Stop, levels, stops};
pub use probe::{Harmonics, Probe, distortion};
pub use tone::Tone;

/// A linear ratio in decibels. Zero carries no meaning here beyond the
/// arithmetic: whether a ratio of one is unity gain or full scale is the
/// application's convention, and this crate is told nothing of it.
pub fn db(ratio: f64) -> f64 {
    20.0 * ratio.log10()
}

/// The linear ratio a decibel number asks for — [`db`] reversed.
pub fn gain(db: f64) -> f64 {
    10.0_f64.powf(db / 20.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_decibel_pair_round_trips_and_anchors_where_the_boxes_do() {
        for ratio in [1.0, 0.5, 0.1, 1.0 / 9.0, 1.0 / 27.0, 3.0, 0.001] {
            let there = db(ratio);
            let back = gain(there);
            assert!(
                (back / ratio - 1.0).abs() < 1e-12,
                "{ratio} -> {there} -> {back}"
            );
        }
        // The anchors the fuzz selectors speak in: the pad's unloaded
        // divider reads −19 dB on a panel because 1/9 is −19.085, and the
        // Face's loaded dim reads −29 because 1/27 is −28.627. The labels
        // round; this crate's arithmetic must not.
        assert!((db(1.0 / 9.0) + 19.085).abs() < 0.001);
        assert!((db(1.0 / 27.0) + 28.627).abs() < 0.001);
        assert_eq!(db(1.0), 0.0);
        assert!((db(0.1) + 20.0).abs() < 1e-12);
    }
}
