//! One block-budget meter per rack card. Purple is time already consumed;
//! green is this card, amber is approaching the deadline, red is over budget.
//! Where a frame budget is being carried — one editor's own paints on its
//! card, the whole GUI's render work (every panel plus the rack's own pass)
//! on the master — a second bar of the same language stands one step above,
//! read against the retrace instead of the audio block.
use frost::Context;
use nice_rack_engine::audio::ProcessingTime;
use std::sync::Arc;

#[derive(Default)]
pub(super) struct TimingMeter {
    value: ProcessingTime,
    live: bool,
    overload: f32,
    paused: bool,
    host_overhead: f64,
    pub summary: Option<nice_common::timing::Snapshot>,
    /// Transport faults, for the master meter only: a card measures work,
    /// the master can also say what the transport lost. Input frames
    /// discarded by a full ring, output frames delivered as silence,
    /// input frames the worker skipped as too late to matter, and — on a
    /// graphed transport — frames whose input never arrived at all.
    pub overflows: Option<u64>,
    pub dropouts: Option<u64>,
    pub stale: Option<u64>,
    pub gaps: Option<u64>,
    /// Which road the open transport runs its chain on, for the master
    /// meter's first tooltip line: in the device's callback, on the
    /// worker, or — with no transport open — not at all.
    pub graphed: Option<bool>,
    /// The hosted editor's own paint time, as the rack's beat measured it
    /// (`None` while no editor of this card has been poked): the average
    /// wears itself on the card just above this bar, and the accumulation
    /// behind it opens here beside the audio numbers it is the GUI twin of.
    pub editor_paint: Option<crate::editors::Paint>,
    /// The UI loop's own health line — CPU share and display-rate misses,
    /// as the load meter words them — offered only to the master meter,
    /// so one hover over the rack's output opens the whole GUI picture:
    /// every panel's paints, the rack's own pass, the late frames those
    /// costs did or did not miss, all beside the audio ledger.
    pub gui_line: Option<String>,
}
impl TimingMeter {
    pub fn tick(&mut self, sample: Option<ProcessingTime>, dt: f32, paused: bool) {
        if self.paused != paused {
            self.value.added = 0.0;
            self.overload = 0.0;
        }
        self.paused = paused;
        let dt = dt.clamp(0.0, 0.25);
        self.overload = (self.overload - dt).max(0.0);
        if let Some(mut value) = sample {
            self.host_overhead = if paused { value.added } else { 0.0 };
            if paused {
                value.added = 0.0;
            }

            if value.total() >= 1.0 {
                self.overload = 0.5;
            }
            let mix = if self.live {
                1.0 - (-f64::from(dt) / 0.08).exp()
            } else {
                1.0
            };
            self.value.incoming += (value.incoming - self.value.incoming) * mix;
            self.value.added += (value.added - self.value.added) * mix;
            self.live = true;
        } else {
            self.live = false;
            self.host_overhead = 0.0;
            self.value = ProcessingTime::default();
            self.overload = 0.0;
        }
    }
    /// The smoothed audio-budget fraction, or `None` while there is no
    /// live processing timing to show.
    pub fn reading(&self) -> Option<f64> {
        self.live.then_some(self.value.total())
    }
    /// The hosted editor's mean inline paint as a fraction of the frame
    /// budget the display asked for — the number the meter above this
    /// card's bar wears. `None` while no editor of this card has been
    /// poked; a fraction over 1.0 is real (a panel costing more than a
    /// whole frame) and the meter says so in red.
    pub fn editor_fraction(&self, frame_ms: f64) -> Option<f64> {
        self.editor_paint
            .map(|p| p.average_ms / frame_ms.max(f64::EPSILON))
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
        use nice_common::knob::{AMBER, GREEN, MUTED, PANEL, RED};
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
        if self.overload > 0.0 {
            ctx.rectangle(x + width / 2.0 - 1.5, at, 1.5, 3.0, RED, 0.25);
        }
        // The editor's own meter, one bar above the audio budget's: the
        // panel's mean inline paint against the frame the display asked
        // for, drawn in the same language — green inside budget, amber
        // near it, red over, with the same over-budget tick — because it
        // is the same kind of promise, just kept against the retrace
        // instead of the audio block. Absent while no editor of this card
        // stands open: nothing poked, nothing to promise.
        if let Some(fraction) = self.editor_fraction(frame_ms) {
            let at = at - 8.0;
            ctx.rectangle(x, at, width / 2.0, 2.0, PANEL, 0.23);
            let color = if fraction >= 1.0 {
                RED
            } else if fraction >= 0.85 {
                AMBER
            } else {
                GREEN
            };
            let shown = fraction.min(1.0) as f32 * width;
            if shown > 0.0 {
                ctx.rectangle(left + shown / 2.0, at, shown / 2.0, 2.0, color, 0.24);
            }
            if fraction > 1.0 {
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
        let half = (w / 2.0 - 16.0).min(250.0);
        let tx = (mx + half + 15.0).clamp(-w / 2.0 + half + 8.0, w / 2.0 - half - 8.0);
        let ty = (my + 65.0).clamp(-h / 2.0 + 60.0, h / 2.0 - 60.0);
        // The render line rides below the three audio rows, growing the
        // box by exactly the row it adds — and every field of the ledger
        // is here to be read: mean and worst per frame, the share of the
        // display's frame those means eat, and the accumulation the
        // above-bar meter averages over. "Editor" on a card, "All render"
        // on the master: the same ledger shape, one measured over one
        // panel's pokes and one over the whole GUI's drawn work.
        let paint = self.editor_paint.map(|p| {
            let total = if p.total_ms < 1000.0 {
                format!("{:.0} ms", p.total_ms)
            } else if p.total_ms < 60_000.0 {
                format!("{:.1} s", p.total_ms / 1000.0)
            } else {
                format!("{:.1} min", p.total_ms / 60_000.0)
            };
            format!(
                "Render paint: {:.2} ms avg · {:.0}% of frame · worst {:.1} ms · {total} over {} frames",
                p.average_ms,
                100.0 * p.average_ms / frame_ms.max(f64::EPSILON),
                p.peak_ms,
                p.frames
            )
        });
        let extra = u8::from(paint.is_some()) + u8::from(self.gui_line.is_some());
        let height = 52.0 + f32::from(extra) * 24.0;
        ctx.rectangle(tx, ty, half, height, nice_common::style::FLOAT, 0.9);
        let rows = if self.paused {
            [
                "PAUSED: DSP 0.0%".into(),
                format!("Incoming budget: {:.1}%", self.value.incoming * 100.0),
                if self.live {
                    format!("Rack overhead: {:.2}%", self.host_overhead * 100.0)
                } else {
                    "No live processing timing".into()
                },
            ]
        } else if self.live {
            let mut peak = self.summary.map_or_else(
                || "100% = one audio block's deadline".into(),
                |s| {
                    format!(
                        "Peak {:.1}% | max {:.0} us | over {}/{}",
                        s.maximum_budget * 100.0,
                        s.maximum_ns as f64 / 1000.0,
                        s.overruns,
                        s.calls
                    )
                },
            );
            if let Some(overflows) = self.overflows {
                peak.push_str(&format!(" | overflowed {overflows}"));
            }
            if let Some(dropouts) = self.dropouts {
                peak.push_str(&format!(" | dropouts {dropouts}"));
            }
            if let Some(stale) = self.stale {
                peak.push_str(&format!(" | stale {stale}"));
            }
            // Gaps belong to the graphed transport alone; a worker-path
            // master keeps a quiet ledger row rather than a permanent zero.
            if let Some(gaps) = self.gaps.filter(|gaps| *gaps > 0) {
                peak.push_str(&format!(" | gaps {gaps}"));
            }
            [
                format!(
                    "Audio budget: {:.1}% used{}",
                    self.value.total() * 100.0,
                    match self.graphed {
                        // Which road the open transport runs the chain on:
                        // the answer to "am I testing what I think I'm
                        // testing?", in the one place the ledger lives.
                        Some(true) => "  ·  in the callback",
                        Some(false) => "  ·  on the worker",
                        None => "",
                    }
                ),
                format!(
                    "Before {:.1}%  + card {:.1}%",
                    self.value.incoming * 100.0,
                    self.value.added * 100.0
                ),
                peak,
            ]
        } else {
            [
                "Audio budget".into(),
                "No live processing timing".into(),
                self.summary.filter(|s| s.calls > 0).map_or_else(
                    || "Purple: before  |  Green: this card".into(),
                    |s| {
                        format!(
                            "Saved peak {:.1}%; overruns {}/{}",
                            s.maximum_budget * 100.0,
                            s.overruns,
                            s.calls
                        )
                    },
                ),
            ]
        };
        for (i, row) in rows
            .into_iter()
            .chain(paint)
            .chain(self.gui_line.clone())
            .enumerate()
        {
            ctx.text(
                tx,
                ty + height / 2.0 - i as f32 * 24.0,
                font,
                row,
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
    fn smoothing_preserves_the_sum_and_overload_holds_then_clears_on_stop() {
        let mut meter = TimingMeter::default();
        meter.tick(
            Some(ProcessingTime {
                incoming: 0.2,
                added: 0.1,
            }),
            0.016,
            false,
        );
        meter.tick(
            Some(ProcessingTime {
                incoming: 0.8,
                added: 0.3,
            }),
            0.016,
            false,
        );
        assert!(meter.value.total() > 0.3 && meter.value.total() < 1.1);
        assert_eq!(meter.overload, 0.5);
        meter.tick(None, 0.016, false);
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
            0.016,
            false,
        );
        assert!(
            meter
                .reading()
                .is_some_and(|total| (total - 0.6).abs() < 1e-9)
        );
        meter.tick(None, 0.016, false);
        assert_eq!(meter.reading(), None);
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
            0.016,
            false,
        );
        assert_eq!(meter.value.added, 0.2);
        meter.tick(
            Some(ProcessingTime {
                incoming: 0.3,
                added: 0.001,
            }),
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
            0.016,
            false,
        );
        assert!(meter.value.added > 0.0);
        assert_eq!(meter.host_overhead, 0.0);
    }
}
