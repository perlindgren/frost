//! One block-budget meter per rack card. Purple is time already consumed;
//! green is this card, amber is approaching the deadline, red is over budget.
//! A peak marker rides the audio bar with the house meter's ballistics: it
//! catches any block that beats the shown marker and sticks for a beat, then
//! falls back to the bar — and wears red once a block has eaten the whole
//! deadline, the one thing a bar that tops out at 100% cannot say by position.
//! Where a frame budget is being carried, a second bar stands one step
//! below the audio bar, clear of the card's face, stacking the way the
//! DSP graph runs — green is the render work the chain has already spent
//! reaching this card, amber is this party's own load, red is over
//! budget — read against the retrace instead of the audio block. The
//! head of the chain is the `IN` card, wearing the rack's own canvas
//! pass in amber; every bar downstream carries it in green, the `OUT`
//! card ending the walk as the whole stack and nothing of its own.
use super::ledger::Slots;
use frost::Context;
use nice_rack_engine::audio::ProcessingTime;
use std::sync::Arc;

/// Seconds the peak marker stands still after a block last beat it — the
/// stick of [`nice_common::meter::STICK_MS`], in the seconds this meter's
/// own clock counts.
const PEAK_STICK_S: f64 = 1.0;
/// Marker fall rate, budget shares per second. The linear cousin of the
/// wall meters' 24 dB/s: a marker left alone crosses the whole scale of
/// the bar in two seconds.
const PEAK_FALL_PER_S: f64 = 0.5;

#[derive(Default)]
pub(super) struct TimingMeter {
    value: ProcessingTime,
    live: bool,
    overload: f32,
    /// The audio bar's peak marker, as a share of the block deadline: it
    /// catches any raw block above the shown value at once, stands for a
    /// beat, then falls at the house rate floored at the smoothed bar it
    /// rides. Raw blocks, not the average — this marker exists to show the
    /// peak load the smoothed bar is built to smooth away.
    peak: f64,
    /// Seconds of stick left before the marker may fall.
    stick: f64,
    paused: bool,
    host_overhead: f64,
    pub summary: Option<nice_common::timing::Snapshot>,
    /// Transport faults, for the master meter only: a card measures work,
    /// the master can also say what the transport lost. Input frames
    /// discarded by a full ring, output frames delivered as silence,
    /// input frames that stood above the allowance the transport may be
    /// late by and spilled as the overflow, on a graphed
    /// transport frames whose input never arrived at all, and on the fixed
    /// cushion's road the output frames it threw away rather than play past
    /// the chosen latency — with how many callbacks had to.
    pub overflows: Option<u64>,
    pub dropouts: Option<u64>,
    pub spill: Option<u64>,
    pub gaps: Option<u64>,
    pub surplus: Option<(u64, u64)>,
    /// The worst block of the last second, as a share of its deadline. The
    /// lifetime peak beside it says what ever happened; this says what has
    /// been happening lately, which is the tense a crack in the audio is
    /// asked about.
    pub worst: Option<f64>,
    /// The output ring at the end of the chain: frames queued when the
    /// device last came around, the lowest and highest that margin reached in
    /// the current window, and the cushion they are read against — all in
    /// frames. `None` while no worker-path monitor has run to answer; a
    /// graphed chain has no such ring to report.
    pub ring: Option<(u64, u64, u64, u64)>,
    /// The input ring at the head of the chain: frames standing unread when
    /// the capture callback last came around, the highest that reading
    /// reached in the current window, and the allowance it spills past —
    /// the other half of the latency promise, since audio the chain has
    /// not reached yet is late besides the standing cushion. `None` under
    /// the same conditions as [`Self::ring`].
    pub backlog: Option<(u64, u64, u64)>,
    /// Times the worker's sleep ran its full backstop instead of waking
    /// on the transport's bell — the wake path's witness, worn in the
    /// backlog row's tooltip. Beside a running transport it should never
    /// move; a silent one walks it up meaning only that nothing arrived.
    pub backstops: Option<u64>,
    /// What the hosted plugin answered when last asked about its solver:
    /// Newton steps per tick, smoothed, and the worst tick lately — plain
    /// passes, normalized shares unwound on the way in. `None` for every
    /// card whose plugin carries no solver ledger, which is every plugin
    /// but the one Face model that solves for a living.
    pub solver: Option<(f32, f32)>,
    /// Which road the open transport runs its chain on, for the master
    /// meter's first tooltip line: in the device's callback, on the
    /// worker, or — with no transport open — not at all.
    pub graphed: Option<bool>,
    /// The hosted editor's own paint time, as the panel reported it to the
    /// rack's beat (`None` while no editor of this card has been poked):
    /// the average wears the amber of the bar under this one, and the
    /// accumulation behind it opens here beside the audio numbers it is
    /// the GUI twin of.
    pub editor_paint: Option<crate::editors::Paint>,
    /// The render work the chain has stacked upstream of this card — the
    /// rack's own pass at the head, then every editor ahead in plan
    /// order, worn in green on the bar below. `None` only where no render
    /// meter belongs. The master carries the whole chain's stack here and
    /// has no amber of its own: the rack's cost is counted once, at `IN`.
    pub editor_incoming: Option<f64>,
    /// The UI loop's own health, on the same hover as the audio
    /// ledger: the UI thread's CPU share, the pace its frames actually
    /// arrived at, and the display-rate frames the load clock says
    /// arrived late — the parts of a frame that live past every
    /// in-process clock, met by the render line's "what we spent" with
    /// the loop's "what we missed". The numbers as such, not a woven
    /// sentence: this ledger's rows are laid out in fixed columns, and
    /// a sentence measured nothing.
    pub gui_line: Option<super::thread_cpu::UiLedger>,
}
impl TimingMeter {
    /// Advance one frame. `sample` is the smoothed average the bar wears;
    /// `instant` is the last raw block's own timing, the number no average
    /// is allowed to hide — it flags the overrun and feeds the peak marker.
    pub fn tick(
        &mut self,
        sample: Option<ProcessingTime>,
        instant: Option<ProcessingTime>,
        dt: f32,
        paused: bool,
    ) {
        if self.paused != paused {
            self.value.added = 0.0;
            self.overload = 0.0;
            self.peak = 0.0;
            self.stick = 0.0;
        }
        self.paused = paused;
        let dt = f64::from(dt.clamp(0.0, 0.25));
        self.overload = (self.overload as f64 - dt).max(0.0) as f32;
        if let Some(mut value) = sample {
            self.host_overhead = if paused { value.added } else { 0.0 };
            if paused {
                value.added = 0.0;
            }

            if instant.is_some_and(|time| time.total() >= 1.0) || value.total() >= 1.0 {
                self.overload = 0.5;
            }
            self.value = value;
            self.live = true;
            // The wall meters' ballistics, in linear shares: a block that
            // beats the SHOWN marker catches it at once and re-arms the
            // stick; otherwise the stick burns down and, when it is out,
            // the marker falls — floored at the bar, so it can never show
            // less than the load it is marking.
            let share = instant.map_or(0.0, |time| time.total());
            if share > self.peak {
                self.peak = share;
                self.stick = PEAK_STICK_S;
            } else {
                self.stick = (self.stick - dt).max(0.0);
                if self.stick == 0.0 {
                    self.peak = (self.peak - PEAK_FALL_PER_S * dt).max(self.value.total());
                }
            }
        } else {
            self.live = false;
            self.host_overhead = 0.0;
            self.value = ProcessingTime::default();
            self.overload = 0.0;
            self.peak = 0.0;
            self.stick = 0.0;
        }
    }
    /// The smoothed audio-budget fraction, or `None` while there is no
    /// live processing timing to show.
    pub fn reading(&self) -> Option<f64> {
        self.live.then_some(self.value.total())
    }
    /// The stacked render load against the frame the loop actually got:
    /// the work the chain has spent reaching this card — the rack's
    /// own pass at the head, every upstream editor's too — and this card's
    /// own. Every card on the chain wears the bar, open or closed: an
    /// editor that stands open adds amber, one that stands closed shows
    /// the chain's stack in green and no amber, as the OUT card does.
    /// `None` remains only where no render meter belongs at all.
    /// Fractions over 1.0 are real (a chain costing
    /// more than a whole frame) and the meter says so in red.
    pub fn editor_fractions(&self, frame_ms: f64) -> Option<(f64, f64)> {
        if self.editor_paint.is_none() && self.editor_incoming.is_none() {
            return None;
        }
        let frame = frame_ms.max(f64::EPSILON);
        Some((
            self.editor_incoming.unwrap_or(0.0) / frame,
            self.editor_paint.map_or(0.0, |p| p.average_ms) / frame,
        ))
    }
    pub fn draw(
        &self,
        ctx: &mut Context,
        font: &Arc<[u8]>,
        [x, y]: [f32; 2],
        width: f32,
        details: bool,
        frame_ms: f64,
    ) {
        use nice_common::knob::{AMBER, GREEN, MUTED, PANEL, RED, TEXT};
        let at = y - 54.0;
        let left = x - width / 2.0;
        ctx.rectangle(x, at, width / 2.0, 2.0, PANEL, 0.23);
        let (incoming, added) = self.value.segments();
        let color = if self.value.total() >= 1.0 {
            RED
        } else if self.value.total() >= 0.85 {
            AMBER
        } else {
            GREEN
        };
        for (start, fraction, color) in [(0.0, incoming, MUTED), (incoming, added, color)] {
            if fraction > 0.0 {
                let length = fraction * width;
                ctx.rectangle(
                    left + start * width + length / 2.0,
                    at,
                    length / 2.0,
                    2.0,
                    color,
                    0.24,
                );
            }
        }
        // The peak marker, drawn over the bar it marks: the highest block
        // lately, falling back the way the wall meters' markers do. Once a
        // block has eaten the whole deadline it wears red and stands at the
        // bar's end — over budget there is no position left to stand at,
        // so colour says what the scale cannot.
        if self.live && self.peak > 0.0 {
            let over = self.peak >= 1.0;
            let at_marker = (left + self.peak.min(1.0) as f32 * width).min(x + width / 2.0 - 1.5);
            ctx.rectangle(at_marker, at, 1.5, 3.0, if over { RED } else { TEXT }, 0.25);
        }
        if self.overload > 0.0 {
            ctx.rectangle(x + width / 2.0 - 1.5, at, 1.5, 3.0, RED, 0.25);
        }
        // The editor's meter, one bar below the audio budget's and clear
        // of the card's face, stacking
        // the way the DSP graph runs and speaking the audio bar's oldest
        // language: green is the render work every card upstream has
        // already spent by the time the chain reaches this one, amber is
        // this plugin's own load — so a plugin moved later in the chain
        // shows the room it arrived into, and its amber width is the
        // work it is. Red with the over-budget tick when the two pass a
        // frame. Every card wears it, open or closed: a closed editor
        // shows the green the chain had spent arriving there, and no
        // amber.
        if let Some(fractions) = self.editor_fractions(frame_ms) {
            let (incoming, own) = fractions;
            let at = at - 8.0;
            ctx.rectangle(x, at, width / 2.0, 2.0, PANEL, 0.23);
            let over = incoming + own >= 1.0;
            let in_end = incoming.min(1.0) as f32;
            if in_end > 0.0 {
                ctx.rectangle(
                    left + in_end * width / 2.0,
                    at,
                    in_end * width / 2.0,
                    2.0,
                    if over { RED } else { GREEN },
                    0.24,
                );
            }
            let all_end = (incoming + own).min(1.0) as f32;
            if all_end > in_end {
                ctx.rectangle(
                    left + (in_end + all_end) * width / 2.0,
                    at,
                    (all_end - in_end) * width / 2.0,
                    2.0,
                    if over { RED } else { AMBER },
                    0.24,
                );
            }
            if incoming + own > 1.0 {
                ctx.rectangle(x + width / 2.0 - 1.5, at, 1.5, 3.0, RED, 0.25);
            }
        }
        if !details {
            return;
        }
        let Some([mx, my]) = ctx.mouse_position() else {
            return;
        };
        let (w, h) = ctx.size();
        // Every row of this ledger is a `Slots` line: the numbers move and
        // the columns stand still, each field reserved for the longest
        // words it can ever wear. A box of centered sentences re-centers
        // itself every time a digit changes, and a meter a player watches
        // through a bend — the ring's fill, the solver's steps — cannot be
        // read if its words dance. So the rows are left-aligned against
        // the box's own edge, one column per field.
        let mut rows: Vec<Slots> = Vec::new();
        if self.paused {
            let mut row = Slots::default();
            row.text("PAUSED: DSP 0.0%");
            rows.push(row);
            let mut row = Slots::default();
            row.text("Incoming budget: ");
            row.field("999.9%", format!("{:.1}%", self.value.incoming * 100.0));
            rows.push(row);
            let mut row = Slots::default();
            if self.live {
                row.text("Rack overhead: ");
                row.field("999.99%", format!("{:.2}%", self.host_overhead * 100.0));
            } else {
                row.text("No live processing timing");
            }
            rows.push(row);
        } else if self.live {
            let mut row = Slots::default();
            row.text("Audio budget: ");
            row.field("999.9%", format!("{:.1}%", self.value.total() * 100.0));
            row.text(match self.graphed {
                // Which road the open transport runs the chain on:
                // the answer to "am I testing what I think I'm
                // testing?", in the one place the ledger lives.
                Some(true) => "% used  ·  in the callback",
                Some(false) => "% used  ·  on the worker",
                None => "% used",
            });
            rows.push(row);
            let mut row = Slots::default();
            row.text("Before ");
            row.field("999.9%", format!("{:.1}%", self.value.incoming * 100.0));
            row.text("  + card ");
            row.field("999.9%", format!("{:.1}%", self.value.added * 100.0));
            rows.push(row);
            // The peak says what ever happened; the window beside it says
            // what has been happening, which is the tense a crack in the
            // audio is asked about. The counters after them are frames
            // actually lost — an overrun the ring absorbed is jitter, and
            // these are the parts that were not.
            let mut row = Slots::default();
            match self.summary {
                Some(s) => {
                    row.text("Peak ");
                    row.field("999.9%", format!("{:.1}%", s.maximum_budget * 100.0));
                    row.text(" | max ");
                    row.field(
                        "999999 us",
                        format!("{:.0} us", s.maximum_ns as f64 / 1000.0),
                    );
                    row.text(" | over ");
                    row.field("999999/999999", format!("{}/{}", s.overruns, s.calls));
                }
                None => row.text("100% = one audio block's deadline"),
            }
            if let Some(worst) = self.worst {
                row.text(" | last second ");
                row.field("999.9%", format!("{:.1}%", worst * 100.0));
            }
            if let Some(overflows) = self.overflows {
                row.text(" | overflowed ");
                row.field("999999999", overflows.to_string());
            }
            if let Some(dropouts) = self.dropouts {
                row.text(" | dropouts ");
                row.field("999999999", dropouts.to_string());
            }
            if let Some(spill) = self.spill {
                row.text(" | spilled ");
                row.field("999999999", spill.to_string());
            }
            // Gaps belong to the graphed transport alone; a worker-path
            // master keeps a quiet ledger row rather than a permanent zero.
            if let Some(gaps) = self.gaps.filter(|gaps| *gaps > 0) {
                row.text(" | gaps ");
                row.field("999999999", gaps.to_string());
            }
            // The fixed cushion's mirror of the dropouts above, and the
            // opposite accident: not audio that never arrived, but audio that
            // arrived into a queue already at its chosen depth and was
            // thrown away rather than played at a latency the dial does not
            // admit to. Quiet on a road with no cushion to overstep, and on
            // one keeping its word.
            if let Some((surplus, trims)) = self.surplus.filter(|(surplus, _)| *surplus > 0) {
                row.text(" | too late ");
                row.field("999999999/99999", format!("{surplus}/{trims}"));
            }
            rows.push(row);
        } else {
            let mut row = Slots::default();
            row.text("Audio budget");
            rows.push(row);
            let mut row = Slots::default();
            row.text("No live processing timing");
            rows.push(row);
            let mut row = Slots::default();
            match self.summary.filter(|s| s.calls > 0) {
                Some(s) => {
                    row.text("Saved peak ");
                    row.field("999.9%", format!("{:.1}%", s.maximum_budget * 100.0));
                    row.text("; overruns ");
                    row.field("999999/999999", format!("{}/{}", s.overruns, s.calls));
                }
                None => row.text("Purple: before  |  Green: this card"),
            }
            rows.push(row);
        }
        // The render line rides below the audio rows, growing the box by
        // exactly the row it adds — and every field of the ledger is here
        // to be read: mean and worst per frame, the share of the display's
        // frame those means eat, and the accumulation the above-bar meter
        // averages over. "Editor" on a card, "All render" on the master:
        // the same ledger shape, one measured over one panel's pokes and
        // one over the whole GUI's drawn work.
        let paint = match (self.editor_paint, self.editor_incoming) {
            (Some(p), incoming) => {
                let total = if p.total_ms < 1000.0 {
                    format!("{:.0} ms", p.total_ms)
                } else if p.total_ms < 60_000.0 {
                    format!("{:.1} s", p.total_ms / 1000.0)
                } else {
                    format!("{:.1} min", p.total_ms / 60_000.0)
                };
                let stacked = incoming.unwrap_or(0.0) + p.average_ms;
                let mut row = Slots::default();
                row.text("Render paint: ");
                row.field("9999.99 ms", format!("{stacked:.2} ms"));
                row.text(" avg · ");
                row.field(
                    "9999%",
                    format!("{:.0}%", 100.0 * stacked / frame_ms.max(f64::EPSILON)),
                );
                row.text(" of frame · worst ");
                row.field("9999.9 ms", format!("{:.1} ms", p.peak_ms));
                row.text(" · ");
                row.field("99999.9 min", total);
                row.text(" over ");
                row.field("999999999", p.frames.to_string());
                row.text(" frames");
                Some(row)
            }
            // The OUT card's own line: nothing of its own to charge, so
            // the chain's stack, arrived in full, is the whole story.
            (None, Some(incoming)) => {
                let mut row = Slots::default();
                row.text("Render paint: ");
                row.field("9999.99 ms", format!("{incoming:.2} ms"));
                row.text(" avg · ");
                row.field(
                    "9999%",
                    format!("{:.0}%", 100.0 * incoming / frame_ms.max(f64::EPSILON)),
                );
                row.text(" of frame (all upstream)");
                Some(row)
            }
            (None, None) => None,
        };
        rows.extend(paint);
        // The ring's fill, first among the extras: on the worker road the
        // chain and the device are separated by this queue, and how much
        // of the cushion stood in it when the device last came around is
        // the one number that says how close the chain came to feeding
        // silence. Plain text, not the header's reserved columns: the
        // columns exist so a live row cannot jitter, and a tooltip has no
        // continuity to jitter against — it would only pay in gaps.
        if let Some((fill, lowest, highest, cushion)) =
            self.ring.filter(|(_, _, _, cushion)| *cushion > 0)
        {
            // Two breaths, not one run-on: the sentence wraps where its
            // first clause ends so it survives even the smallest window
            // the rack will sit in, and the plate grows to whichever of
            // its rows is widest regardless.
            let mut row = Slots::default();
            row.text(format!(
                "Output ring: {fill} / {cushion} frames ({:.0}%)",
                100.0 * fill as f64 / cushion as f64
            ));
            rows.push(row);
            let mut row = Slots::default();
            row.text(format!(
                "\u{b7} lowest lately {lowest} \u{b7} highest lately {highest}"
            ));
            rows.push(row);
        }
        // The queue at the chain's head, read beside the one at its tail:
        // the output ring says how late the machine agreed to be, and this
        // says how much later it currently is, because audio the chain has
        // not reached yet is latency the old dial did not show. Both ring
        // rows together are the whole distance between the device's two
        // callbacks, and neither number moves without the panel knowing.
        // `sleeps that ran out` is the wake path's witness: beside a
        // running transport it must stand still, because every block ends
        // in a ring of the bell.
        if let Some((fill, highest, allowance)) =
            self.backlog.filter(|(_, _, allowance)| *allowance > 0)
        {
            let mut row = Slots::default();
            row.text(format!(
                "Input backlog: {fill} / {allowance} frames ({:.0}%)",
                100.0 * fill as f64 / allowance as f64
            ));
            rows.push(row);
            let mut row = Slots::default();
            row.text(format!(
                "\u{b7} highest lately {highest} \u{b7} sleeps that ran out {}",
                self.backstops.unwrap_or(0)
            ));
            rows.push(row);
        }
        if let Some((mean, worst)) = self.solver {
            let mut row = Slots::default();
            row.text("Solver: ");
            row.field("99.99", format!("{mean:.2}"));
            row.text(" avg · ");
            row.field("999", format!("{worst:.0}"));
            row.text(" Newton passes a tick");
            rows.push(row);
        }
        if let Some(ledger) = self.gui_line {
            rows.push(super::ledger::ui_line(&ledger));
        }
        // The box is grown to whatever its widest row actually needs,
        // clamped only by the window's own edge: a plate with a fixed
        // width and text that ignores it is a plate that lies about where
        // the words end. Rows are drawn left-aligned from `tx − half`, so
        // half the needed width plus a margin is the plate's half-extent;
        // the floor keeps the short ledgers the quiet box they always had.
        let widest = rows
            .iter()
            .map(|row| row.width(ctx, font, 13.0, 600.0))
            .fold(0.0_f32, f32::max);
        let half = (w / 2.0 - 16.0)
            .min(250.0)
            .max(widest / 2.0 + 12.0)
            .min(w / 2.0 - 8.0);
        let tx = (mx + half + 15.0).clamp(-w / 2.0 + half + 8.0, w / 2.0 - half - 8.0);
        let ty = (my + 65.0).clamp(-h / 2.0 + 60.0, h / 2.0 - 60.0);
        let height = 52.0 + 24.0 * rows.len().saturating_sub(3) as f32;
        ctx.rectangle(tx, ty, half, height, nice_common::style::FLOAT, 0.9);
        let left = tx - half + 10.0;
        for (i, row) in rows.into_iter().enumerate() {
            row.draw(
                ctx,
                font,
                left,
                ty + height / 2.0 - 13.0 - i as f32 * 24.0,
                13.0,
                600.0,
                if i == 0 { color } else { MUTED },
                0.91,
            );
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn displays_the_audio_average_and_holds_overload_until_stop() {
        let mut meter = TimingMeter::default();
        meter.tick(
            Some(ProcessingTime {
                incoming: 0.2,
                added: 0.1,
            }),
            None,
            0.016,
            false,
        );
        meter.tick(
            Some(ProcessingTime {
                incoming: 0.4,
                added: 0.2,
            }),
            Some(ProcessingTime {
                incoming: 0.6,
                added: 0.4,
            }),
            0.016,
            false,
        );
        assert!((meter.value.total() - 0.6).abs() < 1e-9);
        assert_eq!(meter.overload, 0.5);
        meter.tick(None, None, 0.016, false);
        assert_eq!(meter.value.total(), 0.0);
        assert!(!meter.live);
        assert_eq!(meter.overload, 0.0);
    }
    #[test]
    fn a_reading_shows_the_smoothed_total_only_while_the_meter_is_live() {
        let mut meter = TimingMeter::default();
        assert_eq!(meter.reading(), None);
        meter.tick(
            Some(ProcessingTime {
                incoming: 0.4,
                added: 0.2,
            }),
            None,
            0.016,
            false,
        );
        assert!(
            meter
                .reading()
                .is_some_and(|total| (total - 0.6).abs() < 1e-9)
        );
        meter.tick(None, None, 0.016, false);
        assert_eq!(meter.reading(), None);
    }
    /// The frame-rate clock this meter's ballistics run on: eighths of a
    /// second, exact in binary, so every stick and fall below lands on a
    /// countable frame.
    const FRAME_S: f32 = 0.125;
    fn feed(meter: &mut TimingMeter, bar: f64, frames: usize) {
        for _ in 0..frames {
            meter.tick(
                Some(ProcessingTime {
                    incoming: 0.0,
                    added: bar,
                }),
                None,
                FRAME_S,
                false,
            );
        }
    }
    #[test]
    fn the_peak_marker_catches_a_block_the_smoothed_bar_never_shows() {
        let mut meter = TimingMeter::default();
        // One loud block the average barely notices: the marker catches it
        // the frame it arrives.
        meter.tick(
            Some(ProcessingTime {
                incoming: 0.0,
                added: 0.05,
            }),
            Some(ProcessingTime {
                incoming: 0.2,
                added: 0.7,
            }),
            FRAME_S,
            false,
        );
        assert!((meter.peak - 0.9).abs() < 1e-9);
        // Through the stick — a second of these frames, minus the one the
        // catch itself spends arming it — the marker stands, whatever the
        // quiet bar says.
        feed(&mut meter, 0.05, 7);
        assert!((meter.peak - 0.9).abs() < 1e-9);
        // After the stick it falls at two seconds to the bottom of the
        // scale: nine frames of fall have taken nine sixty-fourths off.
        feed(&mut meter, 0.05, 9);
        assert!(
            (meter.peak - 0.3375).abs() < 1e-9,
            "fell to {}, expected 0.3375",
            meter.peak
        );
        // And it floors at the bar: a marker may never show less than the
        // load it marks.
        feed(&mut meter, 0.05, 24);
        assert!((meter.peak - 0.05).abs() < 1e-9);
    }
    #[test]
    fn a_beat_inside_the_stick_catches_the_marker_higher_and_rearms() {
        let mut meter = TimingMeter::default();
        meter.tick(
            Some(ProcessingTime {
                incoming: 0.0,
                added: 0.05,
            }),
            Some(ProcessingTime {
                incoming: 0.1,
                added: 0.3,
            }),
            FRAME_S,
            false,
        );
        assert!((meter.peak - 0.4).abs() < 1e-9);
        feed(&mut meter, 0.05, 5);
        meter.tick(
            Some(ProcessingTime {
                incoming: 0.0,
                added: 0.05,
            }),
            Some(ProcessingTime {
                incoming: 0.3,
                added: 0.5,
            }),
            FRAME_S,
            false,
        );
        assert!((meter.peak - 0.8).abs() < 1e-9);
        // The re-armed stick holds the new height for its whole second.
        feed(&mut meter, 0.05, 7);
        assert!((meter.peak - 0.8).abs() < 1e-9);
    }
    #[test]
    fn a_block_over_the_deadline_marks_red_until_the_fall_takes_it_back() {
        let mut meter = TimingMeter::default();
        meter.tick(
            Some(ProcessingTime {
                incoming: 0.0,
                added: 0.05,
            }),
            Some(ProcessingTime {
                incoming: 0.6,
                added: 0.7,
            }),
            FRAME_S,
            false,
        );
        // The red condition the drawing reads: a marker at or over the
        // budget's top.
        assert!(meter.peak >= 1.0);
        assert!((meter.peak - 1.3).abs() < 1e-9);
        // It stands red through the stick and half a second of fall —
        // the exceedance is not allowed to flash past unread.
        feed(&mut meter, 0.05, 11);
        assert!(meter.peak >= 1.0);
        // And the fall does take it back below the deadline in the end.
        feed(&mut meter, 0.05, 10);
        assert!(meter.peak < 1.0);
    }
    #[test]
    fn the_marker_rests_when_the_meter_does() {
        let mut meter = TimingMeter::default();
        meter.tick(
            Some(ProcessingTime {
                incoming: 0.0,
                added: 0.05,
            }),
            Some(ProcessingTime {
                incoming: 0.4,
                added: 0.5,
            }),
            FRAME_S,
            false,
        );
        assert!((meter.peak - 0.9).abs() < 1e-9);
        // Silence takes the marker with the bar.
        meter.tick(None, None, FRAME_S, false);
        assert_eq!(meter.peak, 0.0);
        // And so does a change of pause state, which clears the bar too.
        meter.tick(
            Some(ProcessingTime {
                incoming: 0.0,
                added: 0.05,
            }),
            Some(ProcessingTime {
                incoming: 0.4,
                added: 0.5,
            }),
            FRAME_S,
            false,
        );
        meter.tick(
            Some(ProcessingTime {
                incoming: 0.0,
                added: 0.05,
            }),
            None,
            FRAME_S,
            true,
        );
        assert_eq!(meter.peak, 0.0);
    }
    #[test]
    fn every_card_wears_the_stack_bar_open_or_closed() {
        // A closed editor adds no amber but still wears the chain's
        // incoming green; nothing measured at all is the only absence.
        let mut meter = TimingMeter::default();
        assert_eq!(meter.editor_fractions(8.0), None);
        meter.editor_incoming = Some(2.0);
        assert_eq!(meter.editor_fractions(8.0), Some((0.25, 0.0)));
        let mut paint = crate::editors::Paint::default();
        paint.average_ms = 1.0;
        meter.editor_paint = Some(paint);
        assert_eq!(meter.editor_fractions(8.0), Some((0.25, 0.125)));
    }
}

#[cfg(test)]
mod paused_tests {
    use super::*;
    #[test]
    fn pause_clears_the_cards_dsp_usage_immediately_and_keeps_incoming_cost() {
        let mut meter = TimingMeter::default();
        meter.tick(
            Some(ProcessingTime {
                incoming: 0.3,
                added: 0.2,
            }),
            None,
            0.016,
            false,
        );
        assert_eq!(meter.value.added, 0.2);
        meter.tick(
            Some(ProcessingTime {
                incoming: 0.3,
                added: 0.001,
            }),
            None,
            0.016,
            true,
        );
        assert_eq!(meter.value.added, 0.0);
        assert_eq!(meter.value.incoming, 0.3);
        assert_eq!(meter.host_overhead, 0.001);
        assert_eq!(meter.value.segments(), (0.3, 0.0));
        meter.tick(
            Some(ProcessingTime {
                incoming: 0.3,
                added: 0.25,
            }),
            None,
            0.016,
            false,
        );
        assert!(meter.value.added > 0.0);
        assert_eq!(meter.host_overhead, 0.0);
    }
}
