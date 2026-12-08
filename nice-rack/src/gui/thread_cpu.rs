//! Approximate UI-thread utilization, the pace the loop keeps, and missed
//! display-rate frame opportunities.
use std::{
    thread::ThreadId,
    time::{Duration, Instant},
};
const SAMPLE_PERIOD: Duration = Duration::from_millis(500);
/// The fastest gap worth believing: no display retraces that fast yet, and
/// the bursts a reconfiguring swap chain delivers (two `frame` calls inside
/// a millisecond of each other while the chain rebuilds) are reconfigure
/// noise, not a beat.
const BEAT_FLOOR: Duration = Duration::from_micros(500);

pub(super) struct UiLoad {
    last_poll: Option<Instant>,
    baseline: Option<(Instant, Duration)>,
    owner: Option<ThreadId>,
    last_frame: Option<Instant>,
    last_refresh_query: Option<Instant>,
    refresh_millihertz: Option<u32>,
    frame_period: Option<Duration>,
    /// The beat the drawn frames themselves prove: no chain can deliver
    /// frames faster than the display retraces, so the fastest gap the loop
    /// sustains *is* the retrace — which matters where a query cannot say
    /// it, as on Windows' dynamic refresh, which reports the panel's floor
    /// (60 Hz) while it runs at its ceiling (120), and the winit query
    /// faithfully hands that floor onward. A floor the frames outdraw is a
    /// lie the frames overrule.
    measured_period: Option<Duration>,
    /// When the measured floor last moved — adopted down, relaxed up — so
    /// its slow side creeps at a tenth a minute, too slow for a spell of
    /// CPU-bound frames to pass itself off as the beat, while any honest
    /// fast gap snaps it down the frame it lands.
    measured_at: Option<Instant>,
    rendering: bool,
    percent: Option<f64>,
    /// Frames delivered per second, as a 0.5 s average of the real gaps
    /// between drawn frames — what the display actually got, whatever the
    /// refresh rate turned out to be.
    fps: Option<f64>,
    /// The published pair the label last showed — fps to the tenth, and
    /// the late count — so relabelling happens when what the label says
    /// moves, not on every drawn frame.
    shown: Option<(f64, u64)>,
    late: u64,
    label: String,
}
impl Default for UiLoad {
    fn default() -> Self {
        Self {
            last_poll: None,
            baseline: None,
            owner: None,
            last_frame: None,
            last_refresh_query: None,
            refresh_millihertz: None,
            frame_period: None,
            measured_period: None,
            measured_at: None,
            rendering: true,
            percent: None,
            fps: None,
            shown: None,
            late: 0,
            label: "UI CPU — · — fps · Late@? —".into(),
        }
    }
}
impl UiLoad {
    pub(super) fn poll(&mut self) {
        let now = Instant::now();
        if self
            .last_poll
            .is_some_and(|last| now.duration_since(last) < SAMPLE_PERIOD)
        {
            return;
        }
        let owner = std::thread::current().id();
        if self.owner != Some(owner) {
            self.baseline = None;
            self.owner = Some(owner);
        }
        self.last_poll = Some(now);
        self.sample(now, rack_window_input::current_thread_cpu_time());
    }
    fn sample(&mut self, now: Instant, cpu: Option<Duration>) {
        let Some(cpu) = cpu else {
            self.baseline = None;
            self.percent = None;
            self.relabel();
            return;
        };
        let previous = self.baseline.replace((now, cpu));
        self.percent = previous.and_then(|(wall, used)| {
            let elapsed = now.checked_duration_since(wall)?.as_secs_f64();
            let work = cpu.checked_sub(used)?.as_secs_f64();
            (elapsed > 0.0).then(|| (100.0 * work / elapsed).clamp(0.0, 100.0))
        });
        self.relabel();
    }
    pub(super) fn rendering(&mut self, visible: bool) {
        if self.rendering != visible {
            self.last_frame = None;
        }
        self.rendering = visible;
    }
    /// Monitor/refresh queries are needed only twice per second, not per draw.
    pub(super) fn refresh_due(&mut self, now: Instant) -> bool {
        if self
            .last_refresh_query
            .is_some_and(|last| now.duration_since(last) < SAMPLE_PERIOD)
        {
            return false;
        }
        self.last_refresh_query = Some(now);
        true
    }
    pub(super) fn set_refresh_rate(&mut self, millihertz: Option<u32>) {
        let rate = millihertz.filter(|rate| *rate > 0);
        if rate == self.refresh_millihertz {
            return;
        }
        self.refresh_millihertz = rate;
        self.frame_period = rate.map(|rate| Duration::from_secs_f64(1000.0 / f64::from(rate)));
        self.reset_frames();
    }
    /// The period the display actually asks the loop to keep: what the
    /// monitor query says, corrected down by any beat the frames have
    /// outdrawn — a query faster than the frames (a 240 Hz panel the loop
    /// only reaches half of) is believed as-is, because its misses are
    /// real. `None` only while neither has landed yet.
    fn effective_period(&self) -> Option<Duration> {
        match (self.frame_period, self.measured_period) {
            (Some(queried), Some(measured)) => Some(queried.min(measured)),
            (Some(queried), None) => Some(queried),
            (None, measured) => measured,
        }
    }
    /// One inter-frame gap, at `now`: the floor moves down the instant a
    /// faster gap proves the display can be outdrawn so far, and up only
    /// at a tenth a minute, so the beat a slower display genuinely asks
    /// for is adopted while a slow stretch of frames charges the CPU, not
    /// the display. Adopting never touches the late count: a beat newly
    /// proven finer makes past honesty readable, not undone.
    fn observe_gap(&mut self, gap: Duration, now: Instant) {
        if gap < BEAT_FLOOR {
            return;
        }
        let Some(held) = self.measured_period else {
            self.measured_period = Some(gap);
            self.measured_at = Some(now);
            return;
        };
        let held = match self.measured_at {
            Some(at) => {
                let minutes = (now.duration_since(at).as_secs_f64() / 60.0).clamp(0.0, 60.0);
                let relaxed = held.mul_f64(1.1f64.powf(minutes));
                if minutes >= 1.0 {
                    self.measured_at = Some(now);
                }
                relaxed
            }
            None => held,
        };
        if gap < held {
            self.measured_period = Some(gap);
            self.measured_at = Some(now);
        } else {
            self.measured_period = Some(held);
        }
    }
    /// The frame budget the display actually asked for, in milliseconds:
    /// the period of the beat the loop is kept to — the queried refresh
    /// corrected by any faster pace the frames prove — which is the budget
    /// every hosted editor's paint is measured against. Sixty hertz stands
    /// in only until the first frame has been drawn against some beat at
    /// all — which is the same first frame that draws any meter at all.
    pub(super) fn frame_budget_ms(&self) -> f64 {
        self.effective_period()
            .map_or(1000.0 / 60.0, |period| period.as_secs_f64() * 1000.0)
    }
    pub(super) fn reset_frames(&mut self) {
        self.last_frame = None;
        self.measured_period = None;
        self.measured_at = None;
        self.fps = None;
        self.shown = None;
        self.late = 0;
        self.relabel();
    }
    /// One drawn frame, at `now`: feeds both halves of the loop's public
    /// health — the pace the display actually got, and the misses against
    /// the rate it asked for. The gap between frames is the only honest
    /// fps clock here: everything upstream of it is work, not delivery.
    pub(super) fn frame(&mut self, now: Instant) {
        if !self.rendering {
            return;
        }
        if let Some(previous) = self.last_frame.replace(now)
            && let Some(gap) = now.checked_duration_since(previous)
            && gap.as_secs_f64() > 0.0
        {
            // A time-based average over the CPU sample's own 0.5 s window,
            // so the pace settles like the share beside it and one dragged
            // frame cannot swing the published number by itself.
            self.observe_gap(gap, now);
            let gap = gap.as_secs_f64();
            let arrived = 1.0 / gap;
            let step = (gap / SAMPLE_PERIOD.as_secs_f64()).min(1.0);
            self.fps = Some(
                self.fps
                    .map_or(arrived, |held| held + step * (arrived - held)),
            );
            if let Some(period) = self.effective_period()
                && gap > period.as_secs_f64() * 1.5
            {
                // A 1.5-frame tolerance avoids treating normal pacing jitter as a
                // miss. This estimates skipped slots, not hardware presentation.
                let missed = ((gap / period.as_secs_f64()).round() as u64).saturating_sub(1);
                self.late = self.late.saturating_add(missed);
            }
            let shown = ((self.fps.unwrap_or(0.0) * 10.0).round(), self.late);
            if self.shown.replace(shown) != Some(shown) {
                self.relabel();
            }
        }
    }
    fn relabel(&mut self) {
        let cpu = match self.percent {
            Some(value) => format!("UI CPU {value:.1}%"),
            None => "UI CPU —".into(),
        };
        let pace = match self.fps {
            Some(fps) => format!("{fps:.1} fps"),
            None => "— fps".into(),
        };
        // The `Late@` rate is the beat the misses are counted against —
        // the queried refresh corrected down by any faster pace the frames
        // outdrew it with, so a display running at its ceiling while its
        // query reports its floor is billed, and read, at its ceiling.
        self.label = match self
            .effective_period()
            .map(|period| 1.0_f64 / period.as_secs_f64())
        {
            Some(hz) => {
                let hz = format!("{hz:.2}");
                format!(
                    "{cpu} · {pace} · Late@{} {}",
                    hz.trim_end_matches('0').trim_end_matches('.'),
                    self.late
                )
            }
            None => format!("{cpu} · {pace} · Late@? —"),
        };
    }

    pub(super) fn label(&self) -> &str {
        &self.label
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn measures_one_core_usage_without_counting_idle_time_as_cpu_work() {
        let now = Instant::now();
        let mut load = UiLoad::default();
        load.sample(now, Some(Duration::from_secs(2)));
        assert!(load.percent.is_none());
        load.sample(now + SAMPLE_PERIOD, Some(Duration::from_millis(2125)));
        assert_eq!(load.percent, Some(25.0));
        load.sample(now + SAMPLE_PERIOD * 2, Some(Duration::from_millis(2125)));
        assert_eq!(load.percent, Some(0.0));
    }
    #[test]
    fn failures_and_counter_resets_do_not_publish_stale_or_negative_usage() {
        let now = Instant::now();
        let mut load = UiLoad::default();
        load.sample(now, Some(Duration::from_secs(2)));
        load.sample(now + SAMPLE_PERIOD, Some(Duration::from_secs(1)));
        assert!(load.percent.is_none());
        load.sample(now + SAMPLE_PERIOD * 2, None);
        assert!(load.percent.is_none() && load.baseline.is_none());
        load.sample(now + SAMPLE_PERIOD * 3, Some(Duration::from_secs(3)));
        assert!(load.percent.is_none());
    }
    #[test]
    fn counts_missed_reference_slots_but_not_normal_pacing_jitter() {
        let now = Instant::now();
        let mut load = UiLoad::default();
        load.set_refresh_rate(Some(60_000));
        load.frame(now);
        load.frame(now + Duration::from_millis(17));
        load.frame(now + Duration::from_millis(35));
        assert_eq!(load.late, 0);
        load.frame(now + Duration::from_millis(68));
        assert_eq!(load.late, 1);
        load.frame(now + Duration::from_millis(118));
        assert_eq!(load.late, 3);
    }
    #[test]
    fn publishes_the_pace_the_loop_actually_kept() {
        let now = Instant::now();
        let mut load = UiLoad::default();
        load.set_refresh_rate(Some(60_000));
        let period = load.frame_period.unwrap();
        load.frame(now);
        load.frame(now + period);
        assert!(load.label().contains("60.0 fps"), "{}", load.label());
        // Half the display's slots missed, sustained: the pace is a 0.5 s
        // average, so it takes roughly that long of 30 fps frames before
        // the label says 30 — one dragged frame alone never moves it far.
        for i in 1..=120 {
            load.frame(now + period * (1 + i * 2));
        }
        assert!(load.label().contains("30.0 fps"), "{}", load.label());
    }
    #[test]
    fn hidden_windows_do_not_accumulate_fake_misses_on_restore() {
        let now = Instant::now();
        let mut load = UiLoad::default();
        load.set_refresh_rate(Some(60_000));
        load.frame(now);
        load.rendering(false);
        load.frame(now + Duration::from_secs(1));
        load.rendering(true);
        load.frame(now + Duration::from_secs(5));
        load.frame(now + Duration::from_secs(5) + load.frame_period.unwrap());
        assert_eq!(load.late, 0);
    }
}

#[cfg(test)]
mod refresh_tests {
    use super::*;
    #[test]
    fn normal_and_late_callbacks_use_each_reported_display_rate() {
        for rate in [30_000, 59_940, 60_000, 120_000, 144_000, 240_000] {
            let now = Instant::now();
            let mut load = UiLoad::default();
            load.set_refresh_rate(Some(rate));
            let period = load.frame_period.unwrap();
            load.frame(now);
            load.frame(now + period);
            assert_eq!(load.late, 0);
            load.frame(now + period * 3);
            assert_eq!(load.late, 1);
            load.frame(now + period * 6);
            assert_eq!(load.late, 3);
        }
    }
    #[test]
    fn changing_refresh_rate_resets_timing_without_resetting_cpu_usage() {
        let now = Instant::now();
        let mut load = UiLoad::default();
        load.set_refresh_rate(Some(60_000));
        load.percent = Some(25.0);
        load.frame(now);
        load.frame(now + Duration::from_millis(50));
        assert_eq!(load.late, 2);
        load.set_refresh_rate(Some(120_000));
        assert_eq!(load.late, 0);
        assert_eq!(load.percent, Some(25.0));
        assert!(load.last_frame.is_none());
        load.frame(now + Duration::from_secs(1));
        assert_eq!(load.late, 0);
        assert!(load.label().contains("Late@120 0"));
    }
    #[test]
    fn unchanged_rate_keeps_the_count_and_absent_query_leaves_the_frames_to_prove_the_beat() {
        let now = Instant::now();
        let mut load = UiLoad::default();
        load.set_refresh_rate(Some(59_940));
        assert!(load.label().contains("Late@59.94"));
        load.frame(now);
        load.frame(now + load.frame_period.unwrap() * 2);
        assert_eq!(load.late, 1);
        load.set_refresh_rate(Some(59_940));
        assert_eq!(load.late, 1);
        for rate in [None, Some(0)] {
            load.set_refresh_rate(rate);
            load.frame(now + Duration::from_secs(2));
            load.frame(now + Duration::from_secs(3));
            assert!(load.frame_period.is_none());
            // With no query the frames alone carry the estimate — and a
            // steady one-second pace has missed no slot of the beat they
            // proved, so `late` reads honest zero against a proven `Late@1`.
            assert_eq!(load.late, 0);
            assert!(load.label().contains("Late@1 "), "{}", load.label());
        }
    }
    #[test]
    fn frames_that_outdraw_a_lying_query_bill_it_at_the_beat_they_drew() {
        // Windows' dynamic refresh reports a 120 Hz panel's 60 Hz floor
        // and winit hands that floor on: the query says 60, the frames
        // arrive at 120. The beats the query hides become billable — a
        // gap of two true beats is one miss, where against the lying
        // 60 Hz period the same gap would look like nothing at all.
        let now = Instant::now();
        let mut load = UiLoad::default();
        load.set_refresh_rate(Some(60_000));
        let beat = Duration::from_nanos(8_333_333);
        load.frame(now);
        for i in 1..=10 {
            load.frame(now + beat * i);
        }
        assert_eq!(load.late, 0);
        let effective = load.effective_period().unwrap();
        assert!(effective < load.frame_period.unwrap());
        load.frame(now + beat * 12);
        assert_eq!(load.late, 1);
        // Adoption never resets the count: the beats proven finer stay
        // billed, and the label names the rate the misses are counted at.
        load.frame(now + beat * 13);
        assert_eq!(load.late, 1);
        assert!(load.label().contains("Late@120"), "{}", load.label());
    }
    #[test]
    fn a_standing_beat_rises_only_a_tenth_a_minute_never_one_slow_frame() {
        let now = Instant::now();
        let mut load = UiLoad::default();
        let beat = Duration::from_nanos(10_000_000);
        load.frame(now);
        for i in 1..=5 {
            load.frame(now + beat * i);
        }
        assert_eq!(load.measured_period, Some(beat));
        // The display genuinely drops to half speed. Four frames of the
        // slower beat, all inside the first minute, move the floor a
        // hair: the estimator keeps billing them as misses rather than
        // believing a pace halved as fast as a frame rate can fall.
        let slow = beat * 2;
        let dropped = now + beat * 5;
        for k in 1..=4 {
            load.frame(dropped + slow * k);
        }
        let held = load.measured_period.unwrap();
        assert!(held > beat && held < slow, "{held:?}");
        // Ten minutes of the slower beat and it stands: the floor has
        // crept past it and the next gap is believed.
        let crept = dropped + slow * 4 + Duration::from_secs(601);
        load.frame(crept);
        load.frame(crept + slow);
        assert_eq!(load.measured_period, Some(slow));
    }
    #[test]
    fn reconfigure_bursts_are_no_beat_at_all() {
        let now = Instant::now();
        let mut load = UiLoad::default();
        load.frame(now);
        load.frame(now + Duration::from_micros(120));
        assert!(load.measured_period.is_none());
    }
    #[test]
    fn display_queries_are_throttled_and_monitor_change_can_reset_same_rate() {
        let now = Instant::now();
        let mut load = UiLoad::default();
        assert!(load.refresh_due(now));
        assert!(!load.refresh_due(now + Duration::from_millis(499)));
        assert!(load.refresh_due(now + Duration::from_millis(500)));
        load.set_refresh_rate(Some(60_000));
        load.frame(now);
        load.frame(now + Duration::from_millis(50));
        load.reset_frames();
        assert_eq!(load.late, 0);
        assert!(load.last_frame.is_none());
    }
}
