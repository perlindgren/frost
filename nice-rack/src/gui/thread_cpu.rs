//! Approximate UI-thread utilization, the pace the loop keeps, and the
//! display-rate frame opportunities it missed within the last beat window.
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
/// How many recent gaps carry the beat estimate: enough that no burst of
/// them can fake a mode — the median of a full window outranks any run
/// shorter than half of it — and few enough that a display which really
/// changes its pace is believed inside a second of frames.
const BEAT_WINDOW: usize = 32;
/// The number of gaps the median needs before it is a beat at all.
const BEAT_MIN: usize = 8;
/// The most one gap may charge to the late count. A gap of more than this
/// many slots is one story — the loop lost the beat — and not 119 of them:
/// a loop that slept between frames (nothing was owed, nothing was turned
/// down) used to bill the whole length of its sleep as missed retraces, so
/// a healthy 60 fps loop watched a healthy header climb for hours after a
/// few editor opens and drags. The stall still reads, at its worst honest
/// size, and then heals like every other meter.
const LATE_CHARGE_CAP: u64 = 8;

pub(super) struct UiLoad {
    last_poll: Option<Instant>,
    baseline: Option<(Instant, Duration)>,
    owner: Option<ThreadId>,
    last_frame: Option<Instant>,
    last_refresh_query: Option<Instant>,
    refresh_millihertz: Option<u32>,
    frame_period: Option<Duration>,
    /// The recent gaps the beat is read from. No chain can deliver frames
    /// at a pace the display cannot show, so the pace the gaps *mostly*
    /// keep is the retrace — which matters where a query cannot say it, as
    /// on Windows' dynamic refresh, which reports the panel's floor (60 Hz)
    /// while it runs at its ceiling (120), and the winit query faithfully
    /// hands that floor onward. A floor the frames outdraw is a lie the
    /// frames overrule. The median, not the fastest gap, because a field
    /// trial proved the fast gap can lie too: a starting rack's rebuild
    /// bursts deliver frames faster than any retrace, and one believed
    /// burst bills every honest frame after it as seven misses.
    beats: std::collections::VecDeque<Duration>,
    rendering: bool,
    percent: Option<f64>,
    /// Frames delivered per second, as a 0.5 s average of the real gaps
    /// between drawn frames — what the display actually got, whatever the
    /// refresh rate turned out to be.
    fps: Option<f64>,
    /// The published triple the label last showed — fps to the tenth, the
    /// late count, and the rate the misses are counted at, to the tenth of
    /// a hertz — so relabelling happens when what the label says moves,
    /// not on every drawn frame. The rate belongs in the triple because
    /// the median law can prove a beat after the pace has already settled,
    /// and a proven beat the label never admits is a header that lies.
    shown: Option<((f64, u64), Option<u32>)>,
    /// Slots missed across the last full window of gaps — the same thirty
    /// frames the beat is read from, so a stall that heals goes dark in
    /// half a second instead of wearing its history forever.
    late: u64,
    /// Each windowed gap's own charge, so `late` can forget in step.
    charges: std::collections::VecDeque<u64>,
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
            beats: std::collections::VecDeque::new(),
            rendering: true,
            percent: None,
            fps: None,
            shown: None,
            late: 0,
            charges: std::collections::VecDeque::new(),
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
    /// monitor query says, corrected down by the beat the frames mostly
    /// keep — a query faster than the frames (a 240 Hz panel the loop only
    /// reaches half of) is believed as-is, because its misses are real.
    /// `None` only while neither has landed yet.
    fn effective_period(&self) -> Option<Duration> {
        match (self.frame_period, self.measured_beat()) {
            (Some(queried), Some(measured)) => Some(queried.min(measured)),
            (Some(queried), None) => Some(queried),
            (None, measured) => measured,
        }
    }
    /// The beat the drawn frames prove: the median of the recent gaps. A
    /// retrace-paced loop delivers the same gap over and over, so the
    /// median lands on it; a startup burst or a spell of CPU-bound frames
    /// is a minority of the window and cannot move it; and a display that
    /// genuinely changes its pace owns the window within its thirty-odd
    /// frames — a second, in both directions, which is how fast a lie
    /// deserves to be believed.
    fn measured_beat(&self) -> Option<Duration> {
        if self.beats.len() < BEAT_MIN {
            return None;
        }
        let mut gaps: Vec<Duration> = self.beats.iter().copied().collect();
        gaps.sort_unstable();
        Some(gaps[gaps.len() / 2])
    }
    /// One inter-frame gap: too fast for any retrace, it is reconfigure
    /// noise and the window never sees it — the answer says so, and the
    /// gap earns no late charge either; otherwise it joins the window,
    /// whose median the beat is read from.
    fn observe_gap(&mut self, gap: Duration) -> bool {
        if gap < BEAT_FLOOR {
            return false;
        }
        if self.beats.len() == BEAT_WINDOW {
            self.beats.pop_front();
        }
        self.beats.push_back(gap);
        true
    }
    /// The frame the loop actually got, in milliseconds: the reciprocal of
    /// the delivered rate the header publishes — what winit and the present
    /// cadence really handed the loop, not what the monitor advertised.
    /// This is the denominator every hosted editor's paint is measured
    /// against, because the honest question a paint answers is what share
    /// of *this* frame it was: a loop held to every other retrace has a
    /// frame twice as wide as the display's query would ever bill it for,
    /// and painting into that frame is half its cost, not over budget.
    /// The display's ask (`effective_period`) stays the clock for misses —
    /// a frame the display offered and the loop skipped is a miss however
    /// wide the frame it got instead turned out to be. The achieved rate
    /// arrives only once frames have proven one; until then the queried
    /// refresh, and before that 60 Hz, stands in — the same first frames
    /// that draw any meter at all.
    pub(super) fn frame_ms(&self) -> f64 {
        match self.fps {
            Some(fps) if fps > 0.0 => 1000.0 / fps,
            _ => self.frame_budget_ms(),
        }
    }
    /// The frame budget the display asked for — the queried refresh
    /// corrected by the beat the frames mostly keep. The misses are
    /// counted against this; [`Self::frame_ms`] falls back to it until
    /// the loop has delivered frames enough to prove its own pace.
    pub(super) fn frame_budget_ms(&self) -> f64 {
        self.effective_period()
            .map_or(1000.0 / 60.0, |period| period.as_secs_f64() * 1000.0)
    }
    pub(super) fn reset_frames(&mut self) {
        self.last_frame = None;
        self.beats.clear();
        self.fps = None;
        self.shown = None;
        self.late = 0;
        self.charges.clear();
        self.relabel();
    }
    /// One drawn frame, at `now`: feeds both halves of the loop's public
    /// health — the pace the display actually got, and the misses against
    /// the rate it asked for, kept over the same window as the beat so a
    /// healed stall goes dark within half a second. The gap between frames
    /// is the only honest fps clock here: everything upstream of it is
    /// work, not delivery.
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
            let recorded = self.observe_gap(gap);
            let gap = gap.as_secs_f64();
            let arrived = 1.0 / gap;
            let step = (gap / SAMPLE_PERIOD.as_secs_f64()).min(1.0);
            self.fps = Some(
                self.fps
                    .map_or(arrived, |held| held + step * (arrived - held)),
            );
            if recorded {
                // A 1.5-frame tolerance avoids treating normal pacing jitter
                // as a miss, and the cap refuses to bill a sleep at its full
                // length: a frame that was never owed was not a slot the
                // display offered and the loop turned down.
                let missed = self
                    .effective_period()
                    .filter(|period| gap > period.as_secs_f64() * 1.5)
                    .map_or(0, |period| {
                        ((gap / period.as_secs_f64()).round() as u64)
                            .saturating_sub(1)
                            .min(LATE_CHARGE_CAP)
                    });
                self.late += missed;
                self.charges.push_back(missed);
                while self.charges.len() > BEAT_WINDOW {
                    self.late -= self.charges.pop_front().unwrap_or(0);
                }
            }
            let rate = self
                .effective_period()
                .map(|period| (100.0 / period.as_secs_f64()).round() as u32);
            let shown = (((self.fps.unwrap_or(0.0) * 10.0).round(), self.late), rate);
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
        // the queried refresh corrected down by the pace the frames mostly
        // keep, so a display running at its ceiling while its query
        // reports its floor is billed, and read, at its ceiling. The count
        // beside it is the misses of the last full window: what the loop
        // is losing now, not what it has ever lost.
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
    fn a_stall_that_heals_goes_dark_within_a_window() {
        // The field complaint this law answers: a header whose Late count
        // only ever grew, watched climbing for hours on a loop delivering
        // a clean 60 fps — misses as lifetime history read as the present
        // tense. A stall is news about the last half second; once the beat
        // keeps, the meter must say so.
        let now = Instant::now();
        let mut load = UiLoad::default();
        load.set_refresh_rate(Some(60_000));
        let period = load.frame_period.unwrap();
        load.frame(now);
        load.frame(now + period * 3);
        assert_eq!(load.late, 2);
        for i in 4..40 {
            load.frame(now + period * i);
        }
        assert_eq!(load.late, 0);
        assert!(load.label().contains("Late@60 0"), "{}", load.label());
    }
    #[test]
    fn a_sleeping_loop_charges_one_hitch_not_the_length_of_its_sleep() {
        // Two seconds without a drawn frame — nothing owed, nothing turned
        // down — then the beat resumes. Before the cap this gap billed 119
        // misses of a beat the display never offered the sleeping loop,
        // and a starting rack's editor opens and drags wound the header up
        // with nothing wrong in the frames it did draw.
        let now = Instant::now();
        let mut load = UiLoad::default();
        load.set_refresh_rate(Some(60_000));
        let period = load.frame_period.unwrap();
        load.frame(now);
        load.frame(now + Duration::from_secs(2));
        assert_eq!(load.late, LATE_CHARGE_CAP);
        // And even that one hitch is recent news only. The window holds
        // thirty-two gaps, so the thirty-third honest frame buries it.
        for i in 1..34 {
            load.frame(now + Duration::from_secs(2) + period * i);
        }
        assert_eq!(load.late, 0);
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
            // With no query the frames alone carry the estimate — and a
            // steady one-second pace has missed no slot of the beat they
            // proved, so `late` reads honest zero against a proven `Late@1`.
            for i in 1..=10 {
                load.frame(now + Duration::from_secs(1 + i as u64));
            }
            assert!(load.frame_period.is_none());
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
        // Proving a finer beat never resets the count: the beats proven
        // finer stay billed, and the label names the rate the misses are
        // actually counted at.
        load.frame(now + beat * 13);
        assert_eq!(load.late, 1);
        assert!(load.label().contains("Late@120"), "{}", load.label());
    }
    #[test]
    fn a_lone_burst_of_fast_gaps_is_noise_not_a_beat() {
        // The field trial that killed the fastest-gap law: a starting rack
        // delivers a handful of rebuild-burst gaps — legal-speed by the
        // floor, dishonest as a beat — among its true retraces. Believed,
        // one such floor billed every honest frame after it as seven
        // misses. The median outranks the burst: the beat never moves, the
        // count never spins.
        let now = Instant::now();
        let mut load = UiLoad::default();
        load.set_refresh_rate(Some(60_000));
        let beat = Duration::from_nanos(8_500_000);
        for i in 0..40 {
            load.frame(now + beat * i);
        }
        assert_eq!(load.measured_beat(), Some(beat));
        let late = load.late;
        for k in 1..=5_u32 {
            let burst = now + beat * 40 + Duration::from_millis(u64::from(k));
            load.frame(burst);
            load.frame(burst + beat);
        }
        assert_eq!(load.measured_beat(), Some(beat));
        assert_eq!(load.late, late);
        assert!(load.label().contains("Late@117"), "{}", load.label());
    }
    #[test]
    fn a_display_that_really_slows_is_belled_within_a_window() {
        let now = Instant::now();
        let mut load = UiLoad::default();
        let beat = Duration::from_nanos(10_000_000);
        for i in 0..40 {
            load.frame(now + beat * i);
        }
        assert_eq!(load.measured_beat(), Some(beat));
        // Four frames of double the beat are outnumbered by the window:
        // the standing beat holds, because a moment of CPU-bound frames is
        // not a mode switch.
        let slow = beat * 2;
        let dropped = now + beat * 40;
        for k in 1..=4 {
            load.frame(dropped + slow * k);
        }
        assert_eq!(load.measured_beat(), Some(beat));
        // A display that genuinely drops to half speed owns the window
        // within its thirty-odd frames — a second of frames, not the ten
        // minutes a creeping floor took to recover from its own mistakes.
        for k in 5..=40 {
            load.frame(dropped + slow * k);
        }
        assert_eq!(load.measured_beat(), Some(slow));
    }
    #[test]
    fn reconfigure_bursts_are_no_beat_at_all() {
        let now = Instant::now();
        let mut load = UiLoad::default();
        load.frame(now);
        load.frame(now + Duration::from_micros(120));
        assert!(load.beats.is_empty());
        assert!(load.measured_beat().is_none());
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
    #[test]
    fn editor_denominator_follows_delivered_frames_not_a_faster_query() {
        // A 240 Hz panel whose loop the rack cannot keep up with, settling
        // at ~117 fps. The misses are still billed against the display's
        // ask (skipped retraces are real), but a paint is a share of the
        // frame the loop actually got — ~8.5 ms — not of the 240 Hz ask.
        let now = Instant::now();
        let mut load = UiLoad::default();
        load.set_refresh_rate(Some(240_000)); // 4.17 ms ask
        let step = Duration::from_micros(8547); // ~117 fps delivered
        let mut t = now;
        for _ in 0..10 {
            t += step;
            load.frame(t);
        }
        let delivered = load.frame_ms();
        assert!(
            (delivered - 8.547).abs() < 0.6,
            "paint should be measured against the ~8.5 ms frame delivered, got {delivered}"
        );
        // The display's own ask stays the miss clock, untouched by pace.
        let ask = load.frame_budget_ms();
        assert!(
            (ask - 4.167).abs() < 0.6,
            "the miss clock stays on the queried 240 Hz, got {ask}"
        );
    }
}
