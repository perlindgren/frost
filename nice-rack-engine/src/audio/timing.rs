//! Optional per-card wall-clock observations. A fixed slot table is attached on
//! the control thread; processing only reads the monotonic clock and publishes
//! atomics. Readers never spin if they catch a publication in progress.
use crate::NodeId;
use std::sync::atomic::{AtomicU64, Ordering, fence};
use std::time::{Duration, Instant};

/// Finish observations on early processor-error returns as well as success.
pub(super) struct GraphObservation<'a> {
    pub times: &'a ProcessingTimes,
    pub started: Instant,
    pub budget: f64,
}
impl Drop for GraphObservation<'_> {
    fn drop(&mut self) {
        let end = Instant::now();
        self.times
            .publish_graph(end.duration_since(self.started), self.budget, end);
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ProcessingTime {
    /// Fraction of this block's deadline already spent before the card starts.
    pub incoming: f64,
    /// Fraction spent on this card's routing, trims, metering and processor.
    pub added: f64,
}
impl ProcessingTime {
    pub fn total(self) -> f64 {
        self.incoming + self.added
    }
    /// Visible fractions on a full-width 0..100% meter, including clipping.
    pub fn segments(self) -> (f32, f32) {
        let incoming = self.incoming.clamp(0.0, 1.0) as f32;
        let added = self.added.max(0.0).min(1.0 - f64::from(incoming)) as f32;
        (incoming, added)
    }
}
/// The window the recent worst block is measured over: long enough that a
/// GUI frame cannot step over a stall, short enough that the number answers
/// "what just happened" rather than "what has ever happened" — which is what
/// the lifetime peak beside it in the ledger is already for.
const RECENT_WINDOW: u64 = 1_000_000_000;

#[derive(Default)]
struct Slot {
    key: AtomicU64,
    version: AtomicU64,
    incoming: AtomicU64,
    added: AtomicU64,
    average_incoming: AtomicU64,
    average_added: AtomicU64,
    updated: AtomicU64,
    calls: AtomicU64,
    overruns: AtomicU64,
    maximum_ns: AtomicU64,
    maximum_budget: AtomicU64,
    /// The worst block budget of the current window, and when the window
    /// opened. A smoothed average hides a jitter that only visits some
    /// blocks; this is the number that says how bad the worst block of the
    /// last second really was.
    recent: AtomicU64,
    recent_since: AtomicU64,
}
pub struct ProcessingTimes {
    epoch: Instant,
    slots: Vec<Slot>,
    graph: Slot,
}
impl ProcessingTimes {
    pub fn new(capacity: usize) -> Self {
        Self {
            epoch: Instant::now(),
            graph: Slot::default(),
            slots: (0..capacity).map(|_| Slot::default()).collect(),
        }
    }
    /// Before the worker starts, with the previous worker joined.
    pub(super) fn register(&self, ids: &[NodeId]) {
        for (index, slot) in self
            .slots
            .iter()
            .chain(std::iter::once(&self.graph))
            .enumerate()
        {
            slot.version.fetch_add(1, Ordering::AcqRel);
            slot.updated.store(0, Ordering::Relaxed);
            slot.calls.store(0, Ordering::Relaxed);
            slot.overruns.store(0, Ordering::Relaxed);
            slot.maximum_ns.store(0, Ordering::Relaxed);
            slot.maximum_budget.store(0, Ordering::Relaxed);
            slot.recent.store(0, Ordering::Relaxed);
            slot.recent_since.store(0, Ordering::Relaxed);
            slot.key
                .store(ids.get(index).map_or(0, |id| id.0), Ordering::Release);
            slot.version.fetch_add(1, Ordering::Release);
        }
    }
    pub(super) fn publish(
        &self,
        index: usize,
        value: ProcessingTime,
        end: Instant,
        duration: Duration,
        budget: f64,
    ) {
        let Some(slot) = (if index == usize::MAX {
            Some(&self.graph)
        } else {
            self.slots.get(index)
        }) else {
            return;
        };
        slot.version.fetch_add(1, Ordering::AcqRel);
        let calls = slot.calls.load(Ordering::Relaxed);
        slot.calls.store(calls.saturating_add(1), Ordering::Relaxed);
        slot.overruns.store(
            slot.overruns
                .load(Ordering::Relaxed)
                .saturating_add(u64::from(value.total() > 1.0)),
            Ordering::Relaxed,
        );
        slot.maximum_ns.store(
            slot.maximum_ns
                .load(Ordering::Relaxed)
                .max(duration.as_nanos().min(u128::from(u64::MAX)) as u64),
            Ordering::Relaxed,
        );
        let peak = f64::from_bits(slot.maximum_budget.load(Ordering::Relaxed)).max(value.total());
        slot.maximum_budget.store(peak.to_bits(), Ordering::Relaxed);
        // The window's worst: open a fresh window when the old one has aged
        // out, and stand as the window's worst for as long as nothing worse
        // arrives inside it. A card's blocks all land on the audio thread,
        // so the pair of relaxed reads and writes below never races itself —
        // only a reader can catch a window mid-turnover, and a worst one
        // block too old or too new is exactly the slack this number keeps.
        let stamp = end
            .duration_since(self.epoch)
            .as_nanos()
            .min(u128::from(u64::MAX)) as u64;
        let since = slot.recent_since.load(Ordering::Relaxed);
        if since == 0 || stamp.saturating_sub(since) >= RECENT_WINDOW {
            slot.recent
                .store(value.total().to_bits(), Ordering::Relaxed);
            slot.recent_since.store(stamp, Ordering::Relaxed);
        } else if value.total() > f64::from_bits(slot.recent.load(Ordering::Relaxed)) {
            slot.recent
                .store(value.total().to_bits(), Ordering::Relaxed);
        }
        slot.incoming
            .store(value.incoming.to_bits(), Ordering::Relaxed);
        slot.added.store(value.added.to_bits(), Ordering::Relaxed);
        // Weight work by the audio time it covers. A GUI frame may skip
        // dozens of short audio blocks, but all of them belong in the meter.
        let mix = if calls == 0 {
            1.0
        } else {
            budget / (0.25 + budget)
        };
        for (average, fraction) in [
            (&slot.average_incoming, value.incoming),
            (&slot.average_added, value.added),
        ] {
            let previous = if calls == 0 {
                0.0
            } else {
                f64::from_bits(average.load(Ordering::Relaxed))
            };
            average.store(
                (previous + mix * (fraction - previous)).to_bits(),
                Ordering::Relaxed,
            );
        }
        slot.updated.store(stamp, Ordering::Relaxed);
        slot.version.fetch_add(1, Ordering::Release);
    }
    /// Every block contributes, even when no editor is open. Counts cover
    /// cumulative time through this card, not just its processor call.
    /// Reset by registration when the graph is replaced; retained while stopped.
    pub fn summary(&self, id: NodeId) -> Option<nice_common::timing::Snapshot> {
        let slot = self
            .slots
            .iter()
            .find(|slot| id.0 != 0 && slot.key.load(Ordering::Acquire) == id.0)?;
        Self::read_summary(slot)
    }
    pub fn graph_summary(&self) -> Option<nice_common::timing::Snapshot> {
        Self::read_summary(&self.graph)
    }
    fn read_summary(slot: &Slot) -> Option<nice_common::timing::Snapshot> {
        let version = slot.version.load(Ordering::Acquire);
        if version & 1 != 0 {
            return None;
        }
        let value = nice_common::timing::Snapshot {
            calls: slot.calls.load(Ordering::Relaxed),
            overruns: slot.overruns.load(Ordering::Relaxed),
            maximum_ns: slot.maximum_ns.load(Ordering::Relaxed),
            maximum_budget: f64::from_bits(slot.maximum_budget.load(Ordering::Relaxed)),
        };
        fence(Ordering::Acquire);
        (slot.version.load(Ordering::Relaxed) == version).then_some(value)
    }
    /// A coherent pair from one audio block. Suspended/stopped observations
    /// expire after 250 ms; a busy writer causes one missed UI frame, no wait.
    pub fn sample(&self, id: NodeId) -> Option<ProcessingTime> {
        let slot = self
            .slots
            .iter()
            .find(|slot| slot.key.load(Ordering::Acquire) == id.0 && id.0 != 0)?;
        self.read_sample(slot, false)
    }
    pub fn graph_sample(&self) -> Option<ProcessingTime> {
        self.read_sample(&self.graph, false)
    }

    /// DSP budget averaged on the audio thread, independently of UI sampling.
    pub fn average_sample(&self, id: NodeId) -> Option<ProcessingTime> {
        let slot = self
            .slots
            .iter()
            .find(|slot| id.0 != 0 && slot.key.load(Ordering::Acquire) == id.0)?;
        self.read_sample(slot, true)
    }

    pub fn graph_average_sample(&self) -> Option<ProcessingTime> {
        self.read_sample(&self.graph, true)
    }
    /// The worst block of the last second, as a fraction of its deadline.
    /// Where the smoothed average answers "what does this card cost", this
    /// answers "what did its worst block lately cost" — the number a crack
    /// in the audio is suspected to hide in. `None` on the same expiry as a
    /// sample: while no timing is live, no window of it is honest either.
    pub fn recent_worst(&self, id: NodeId) -> Option<f64> {
        let slot = self
            .slots
            .iter()
            .find(|slot| id.0 != 0 && slot.key.load(Ordering::Acquire) == id.0)?;
        self.read_recent(slot)
    }
    /// See [`ProcessingTimes::recent_worst`], over the whole graph.
    pub fn graph_recent_worst(&self) -> Option<f64> {
        self.read_recent(&self.graph)
    }
    fn read_recent(&self, slot: &Slot) -> Option<f64> {
        let version = slot.version.load(Ordering::Acquire);
        if version & 1 != 0 {
            return None;
        }
        let updated = slot.updated.load(Ordering::Relaxed);
        let worst = f64::from_bits(slot.recent.load(Ordering::Relaxed));
        fence(Ordering::Acquire);
        if slot.version.load(Ordering::Relaxed) != version {
            return None;
        }
        let now = self.epoch.elapsed().as_nanos();
        (updated != 0
            && now.saturating_sub(u128::from(updated)) < Duration::from_millis(250).as_nanos())
        .then_some(worst)
    }
    pub(super) fn publish_graph(&self, duration: Duration, budget: f64, end: Instant) {
        self.publish(
            usize::MAX,
            ProcessingTime {
                incoming: 0.0,
                added: duration.as_secs_f64() / budget,
            },
            end,
            duration,
            budget,
        );
    }
    fn read_sample(&self, slot: &Slot, average: bool) -> Option<ProcessingTime> {
        let version = slot.version.load(Ordering::Acquire);
        if version & 1 != 0 {
            return None;
        }
        let updated = slot.updated.load(Ordering::Relaxed);
        let (incoming, added) = if average {
            (&slot.average_incoming, &slot.average_added)
        } else {
            (&slot.incoming, &slot.added)
        };
        let value = ProcessingTime {
            incoming: f64::from_bits(incoming.load(Ordering::Relaxed)),
            added: f64::from_bits(added.load(Ordering::Relaxed)),
        };
        fence(Ordering::Acquire);
        if slot.version.load(Ordering::Relaxed) != version {
            return None;
        }
        let now = self.epoch.elapsed().as_nanos();
        (updated != 0
            && now.saturating_sub(u128::from(updated)) < Duration::from_millis(250).as_nanos())
        .then_some(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enclosing_dsp_average_includes_inner_work_even_when_the_ui_skips_blocks() {
        let outer = ProcessingTimes::new(0);
        let inner = ProcessingTimes::new(0);
        for index in 0..401 {
            let budget = if index % 2 == 0 { 0.001 } else { 0.002 };
            let child = Duration::from_micros(if index % 3 == 0 { 900 } else { 60 });
            let end = Instant::now();
            inner.publish_graph(child, budget, end);
            outer.publish_graph(child + Duration::from_micros(20), budget, end);
        }
        let outer_average = outer.graph_average_sample().unwrap().added;
        let inner_average = inner.graph_average_sample().unwrap().added;
        assert!(outer_average > inner_average);
        assert!(inner_average > inner.graph_sample().unwrap().added);
        assert_eq!(inner.graph_summary().unwrap().calls, 401);
        inner.register(&[]);
        assert!(inner.graph_average_sample().is_none());
    }

    #[test]
    fn early_returns_finish_the_graph_observation() {
        fn fail(times: &ProcessingTimes) -> Result<(), ()> {
            let _observation = GraphObservation {
                times,
                started: Instant::now(),
                budget: 0.001,
            };
            Err(())
        }
        let times = ProcessingTimes::new(0);
        assert!(fail(&times).is_err());
        assert_eq!(times.graph_summary().unwrap().calls, 1);
    }
    #[test]
    fn peaks_survive_quiet_blocks_and_graph_timing_does_not_need_plugins() {
        let times = ProcessingTimes::new(0);
        times.register(&[]);
        times.publish_graph(Duration::from_micros(900), 0.0005, Instant::now());
        times.publish_graph(Duration::from_micros(10), 0.001, Instant::now());
        let summary = times.graph_summary().unwrap();
        assert_eq!(summary.calls, 2);
        assert_eq!(summary.overruns, 1);
        assert_eq!(summary.maximum_ns, 900_000);
        assert!((summary.maximum_budget - 1.8).abs() < 1e-12);
        assert_eq!(times.graph_sample().unwrap().added, 0.01);
        times.register(&[]);
        assert_eq!(times.graph_summary().unwrap().calls, 0);
        assert!(times.graph_sample().is_none());
    }
    #[test]
    fn the_recent_worst_keeps_the_last_second_and_forgets_the_one_before() {
        let times = ProcessingTimes::new(1);
        times.register(&[NodeId(1)]);
        assert!(times.recent_worst(NodeId(1)).is_none());
        times.publish(
            0,
            ProcessingTime {
                incoming: 0.0,
                added: 1.8,
            },
            Instant::now(),
            Duration::from_micros(900),
            0.0005,
        );
        times.publish(
            0,
            ProcessingTime {
                incoming: 0.0,
                added: 0.2,
            },
            Instant::now(),
            Duration::from_micros(200),
            0.001,
        );
        // Inside one window the bad block stays the window's worst, however
        // quiet the blocks after it are — which is what the smoothed average
        // cannot say and the crack-in-the-audio question needs said.
        assert!((times.recent_worst(NodeId(1)).unwrap() - 1.8).abs() < 1e-9);
        // A window past its second is restarted by the block that proves it.
        // A test runs in microseconds, so the second itself is stood in for
        // by moving the clock's epoch back past the window's age: with a
        // stamp that old, the block that lands is the first of a new window
        // rather than another quiet voice inside the loud one.
        let aged = ProcessingTimes {
            epoch: Instant::now() - Duration::from_secs(2),
            slots: times.slots,
            graph: times.graph,
        };
        aged.publish(
            0,
            ProcessingTime {
                incoming: 0.0,
                added: 0.3,
            },
            Instant::now(),
            Duration::from_micros(300),
            0.001,
        );
        assert!(
            (aged.recent_worst(NodeId(1)).unwrap() - 0.3).abs() < 1e-9,
            "the aged window belongs to the block that reopened it"
        );
        // The graph carries its own window, and it expires where a sample
        // does: while no timing is live, no window of it is honest either.
        assert!(aged.graph_recent_worst().is_none());
        aged.publish_graph(Duration::from_micros(700), 0.0005, Instant::now());
        assert!((aged.graph_recent_worst().unwrap() - 1.4).abs() < 1e-9);
    }

    #[test]
    fn registrations_expiry_and_clipped_segments_keep_observations_honest() {
        let times = ProcessingTimes::new(2);
        times.register(&[NodeId(1), NodeId(3)]);
        assert_eq!(times.sample(NodeId(1)), None);
        let value = ProcessingTime {
            incoming: 0.3,
            added: 0.25,
        };
        times.publish(0, value, Instant::now(), Duration::from_micros(550), 0.001);
        let peak = times.summary(NodeId(1)).unwrap();
        assert_eq!(peak.calls, 1);
        assert_eq!(peak.maximum_ns, 550_000);
        assert_eq!(peak.maximum_budget, 0.55);
        assert_eq!(times.sample(NodeId(1)), Some(value));
        assert_eq!(times.sample(NodeId(0)), None);
        times.slots[0].updated.store(1, Ordering::Relaxed);
        let stale = ProcessingTimes {
            epoch: Instant::now() - Duration::from_secs(1),
            slots: times.slots,
            graph: times.graph,
        };
        assert_eq!(stale.sample(NodeId(1)), None);
        stale.register(&[NodeId(3)]);
        assert_eq!(stale.sample(NodeId(1)), None);
        assert_eq!(stale.sample(NodeId(3)), None);
        assert_eq!(stale.summary(NodeId(3)).unwrap().calls, 0);
        let (incoming, added) = ProcessingTime {
            incoming: 0.8,
            added: 0.5,
        }
        .segments();
        assert!((incoming - 0.8).abs() < 1e-6 && (added - 0.2).abs() < 1e-6);
        assert_eq!(
            ProcessingTime {
                incoming: 1.2,
                added: 0.1
            }
            .segments(),
            (1.0, 0.0)
        );
    }
}
