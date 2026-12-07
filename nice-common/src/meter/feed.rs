//! The thread-crossing half of metering: the cells the audio thread
//! publishes through, and the live-or-silent reading a panel ticks its
//! [`PeakMeter`]s with. The ballistics themselves stay pure in the parent;
//! this module is only the road the numbers travel on, so the rules that
//! used to exist once per plugin — RMS from accumulated energy, the 250 ms
//! liveness window, the −120 dB floor — now exist once.

use super::{PeakMeter, SILENCE_DB};
use crate::timing::now_ms;
use crossbeam::atomic::AtomicCell;
use std::sync::atomic::{AtomicU64, Ordering};

/// How long after a publish the audio thread still counts as live. A host
/// that suspends stops calling `process()`, and a meter that kept its last
/// published truth past this window would freeze lit instead of falling to
/// silence the way silence sounds.
pub const METER_LIVE_MS: u64 = 250;

/// What the audio thread publishes for the editor, and nothing more: in a
/// host the editor reads and writes the parameters themselves through the
/// host's parameter API, so only the numbers born inside `process()` need a
/// crossing. Every field is an atomic cell of a single value — the audio
/// thread must never block behind the UI, and a torn meter reading is not
/// worth a lock.
#[derive(Debug, Default)]
pub struct MeterCells {
    pub input_rms: AtomicCell<f32>,
    /// Linear *true* peak (dBTP) of the input: the crest of the waveform the
    /// DAC rebuilds between the samples, not the loudest sample. A reading
    /// above 1.0 is a finding, not an overflow.
    pub input_peak: AtomicCell<f32>,
    pub output_rms: AtomicCell<f32>,
    /// As the input peak, of what the plugin sent out.
    pub output_peak: AtomicCell<f32>,
    /// The wall-clock millisecond of the last publish, the age [`Self::tick`]
    /// measures the liveness window against.
    pub updated: AtomicU64,
}

impl MeterCells {
    pub fn new() -> Self {
        Self::default()
    }

    /// Publish the statistics of the block just run: energies accumulated as
    /// f64 so a long block at low level still reports a truth, and the peaks
    /// as [`crate::true_peak`] reported them. A zero-length call — a host
    /// asking for no frames — leaves the last truth standing, published or
    /// not.
    pub fn publish(
        &self,
        frames: usize,
        input_energy: f64,
        input_peak: f32,
        output_energy: f64,
        output_peak: f32,
    ) {
        if frames == 0 {
            return;
        }
        self.input_rms
            .store((input_energy / frames as f64).sqrt() as f32);
        self.output_rms
            .store((output_energy / frames as f64).sqrt() as f32);
        self.input_peak.store(input_peak);
        self.output_peak.store(output_peak);
        self.updated.store(now_ms(), Ordering::Relaxed);
    }

    /// Whether the audio thread published within the liveness window as of
    /// `now` — the same question [`Self::tick`] answers with silence, for a
    /// panel that gates more than the meters on it (nice-echo's drum level).
    pub fn live(&self, now: u64) -> bool {
        now.saturating_sub(self.updated.load(Ordering::Relaxed)) < METER_LIVE_MS
    }

    /// Advance both meters with the latest published truth at `now` (the
    /// panel's frame clock, the same clock [`PeakMeter::tick`] releases
    /// against). Readings younger than [`METER_LIVE_MS`] convert from linear
    /// to dB; anything older, or below a floor that would log to −140 dB,
    /// reads as silence.
    pub fn tick(&self, input: &mut PeakMeter, output: &mut PeakMeter, now: u64) {
        let live = self.live(now);
        let db = |value: f32| {
            if live && value > 1e-7 {
                20.0 * value.log10()
            } else {
                SILENCE_DB
            }
        };
        input.tick(db(self.input_rms.load()), db(self.input_peak.load()), now);
        output.tick(db(self.output_rms.load()), db(self.output_peak.load()), now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publishing_a_block_turns_energy_into_rms_and_a_zero_block_changes_nothing() {
        let cells = MeterCells::new();
        // 4 frames with 0.25 of accumulated energy: sqrt(0.25/4) = 0.25.
        cells.publish(4, 0.25, 0.5, 1.0, 0.9);
        assert_eq!(cells.input_rms.load(), 0.25);
        assert_eq!(cells.input_peak.load(), 0.5);
        assert_eq!(cells.output_rms.load(), 0.5);
        assert_eq!(cells.output_peak.load(), 0.9);
        // A zero-length call leaves the last truth standing, stamp included.
        let stamped = cells.updated.load(Ordering::Relaxed);
        cells.publish(0, 1e6, 1e6, 1e6, 1e6);
        assert_eq!(cells.input_rms.load(), 0.25);
        assert_eq!(cells.updated.load(Ordering::Relaxed), stamped);
    }

    #[test]
    fn a_live_publish_lifts_the_meter_and_a_stale_one_only_ever_sees_silence() {
        let cells = MeterCells::new();
        // A constant 0.5 over the whole block: RMS 0.5 → -6.02 dB.
        cells.publish(64, 64.0 * 0.25, 0.5, 0.0, 0.0);
        let stamped = cells.updated.load(Ordering::Relaxed);
        let mut input = PeakMeter::new(stamped);
        let mut output = PeakMeter::new(stamped);
        cells.tick(&mut input, &mut output, stamped + 10);
        assert!(
            input.level_db() > SILENCE_DB,
            "a live reading must lift the bar off the floor, read {}",
            input.level_db()
        );
        // Fresh meters, same cells, one frame past the liveness window: the
        // audio thread has gone quiet, so the feed hands the meters silence
        // — and silence-to-silence ballistics keep them exactly on the floor.
        let mut stale = PeakMeter::new(stamped);
        let mut stale_out = PeakMeter::new(stamped);
        cells.tick(&mut stale, &mut stale_out, stamped + METER_LIVE_MS + 1);
        assert_eq!(stale.level_db(), SILENCE_DB);
        assert_eq!(stale.peak_db(), SILENCE_DB);
        assert_eq!(stale_out.level_db(), SILENCE_DB);
    }
}
