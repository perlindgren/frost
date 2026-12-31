//! Fixed columns for the ledger lines: the header's load line and the
//! timing meter's tooltip rows. A smoothed meter moves its digits constantly
//! — `2.4%` becomes `12.4%` and back, a count crosses into new digits — and
//! a line woven from such numbers as one string jitters like a seismograph
//! and drags every field behind it along. This module lays each field in a
//! column of its own instead, one reserved for the longest content that
//! field can ever wear, so a number changes and everything beside it stands
//! exactly where it stood. A field whose real words do outgrow the sample
//! (a counter entering new digits) widens its own column once, and only the
//! fields after it move, when the line genuinely outgrew what was reserved.
use frost::{Color, Context};
use std::sync::Arc;

/// One ledger line: each field's longest sample and its current words, in
/// reading order. Separators ride inside the fields, so a line's columns and
/// its punctuation are decided in the one place its words are said.
#[derive(Clone, Default)]
pub(super) struct Slots {
    fields: Vec<(String, String)>,
}

impl Slots {
    /// A field whose words never change; its column is its own width.
    pub fn text(&mut self, words: impl Into<String>) {
        let words = words.into();
        self.fields.push((words.clone(), words));
    }
    /// A field whose words move. `longest` names the widest content the
    /// field will ever wear — the digits it can reach, separators included —
    /// and the column keeps that width however the real words come out.
    pub fn field(&mut self, longest: &str, words: impl Into<String>) {
        self.fields.push((longest.to_owned(), words.into()));
    }
    /// Join another line's fields onto the end of this one, separators and
    /// all — how the header appends the solver's and the ring's columns to
    /// the UI loop's own.
    pub fn join(&mut self, more: Slots) {
        self.fields.extend(more.fields);
    }
    /// The pure half, for witnesses: given a rule that says how wide words
    /// are, where each field starts and how wide the whole line ends up.
    /// A field reserves its sample's width, or its own width should the
    /// real words outgrow the sample, and never less.
    pub fn layout(&self, measure: &dyn Fn(&str) -> f32) -> (Vec<f32>, f32) {
        let mut starts = Vec::with_capacity(self.fields.len());
        let mut x = 0.0;
        for (longest, now) in &self.fields {
            starts.push(x);
            x += measure(longest).max(measure(now));
        }
        (starts, x)
    }
    pub fn width(&self, ctx: &Context, font: &Arc<[u8]>, size: f32, weight: f32) -> f32 {
        self.layout(&|words| ctx.text_width(font, words, size, weight))
            .1
    }
    /// Lay the line out left-aligned from `left`: each field starts its own
    /// column, drawn at its true width inside the reserved one.
    #[allow(clippy::too_many_arguments)] // immediate-mode draw call
    pub fn draw(
        &self,
        ctx: &mut Context,
        font: &Arc<[u8]>,
        left: f32,
        y: f32,
        size: f32,
        weight: f32,
        color: Color,
        z: f32,
    ) {
        let (starts, _) = self.layout(&|words| ctx.text_width(font, words, size, weight));
        for ((_, now), start) in self.fields.iter().zip(starts) {
            let width = ctx.text_width(font, now, size, weight);
            ctx.text(
                left + start + width / 2.0,
                y,
                font,
                now.clone(),
                size,
                weight,
                color,
                z,
            );
        }
    }
}

use super::thread_cpu::UiLedger;

/// The UI loop's line, as the header wears it and the master meter's ledger
/// repeats it: CPU share, delivered pace, and the misses of the last window
/// against the beat the frames proved. The longest samples here are what
/// those fields can actually reach: the share is clamped to one core, the
/// pace to a plausible monitor, the late count to what one window's gaps can
/// be charged at most.
pub(super) fn ui_line(ledger: &UiLedger) -> Slots {
    let mut line = Slots::default();
    line.text("UI CPU ");
    line.field(
        "100.0% · ",
        ledger
            .cpu
            .map_or("— · ".to_owned(), |value| format!("{value:.1}% · ")),
    );
    line.field(
        "999.9 fps · ",
        ledger
            .fps
            .map_or("— fps · ".to_owned(), |fps| format!("{fps:.1} fps · ")),
    );
    line.text("Late@");
    line.field(
        "999.99 ",
        ledger.late_rate.map_or("? ".to_owned(), |hz| {
            let hz = format!("{hz:.2}");
            format!("{} ", hz.trim_end_matches('0').trim_end_matches('.'))
        }),
    );
    line.field(
        "999999",
        if ledger.late_rate.is_some() {
            ledger.late.to_string()
        } else {
            "—".into()
        },
    );
    line
}

/// The Face solver's two numbers, as the header words them: mean Newton
/// steps per tick and the worst tick lately, both as the plugin publishes
/// them — plain passes, no wire normalization left on them. `None` while no
/// card answers, and while the Face is not the one solving.
pub(super) fn solver_line(solver: Option<(f32, f32)>) -> Option<Slots> {
    let (mean, worst) = solver?;
    let mut line = Slots::default();
    line.text(" · solver ");
    line.field("99.99 avg · ", format!("{mean:.2} avg · "));
    line.field("9999 peak", format!("{worst:.0} peak"));
    Some(line)
}

/// The output ring's fill, as the header words it: what stood between the
/// chain and silence when the device last came around, and the lowest and
/// highest that margin reached in the current window — all three as a share
/// of the cushion the transport steers toward, which is the number that
/// means the same thing at every buffer size. A sagging low is a coming
/// crack; a high past 100% is the chain having run ahead of the latency the
/// dial promises. `None` where no worker-path monitor has run to ask.
pub(super) fn ring_line(ring: Option<(f64, f64, f64)>) -> Option<Slots> {
    let (fill, lowest, highest) = ring?;
    let mut line = Slots::default();
    line.text(" · ring ");
    line.field("9999% ", format!("{:.0}% ", fill * 100.0));
    line.text("low ");
    line.field("9999%", format!("{:.0}%", lowest * 100.0));
    line.text(" high ");
    line.field("9999%", format!("{:.0}%", highest * 100.0));
    Some(line)
}

/// The input side of the same promise, in the same share units: the
/// backlog standing between the capture callback and the chain, as a
/// share of the allowance the transport spills past. Audio inside the
/// allowance is honest slack — late, and shown as late; a sag that crosses
/// 100% spilled, and the spill counter says how much. A high above 100%
/// is the chain losing laps. Unlike the ring row there is no low: an
/// empty input ring is a chain fully caught up, which is the wish rather
/// than the warning. `None` where no capture callback has published one.
pub(super) fn backlog_line(backlog: Option<(f64, f64)>) -> Option<Slots> {
    let (fill, highest) = backlog?;
    let mut line = Slots::default();
    line.text(" · in ");
    line.field("9999% ", format!("{:.0}% ", fill * 100.0));
    line.text("high ");
    line.field("9999%", format!("{:.0}%", highest * 100.0));
    Some(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The witness the layout exists for: two renderings of the same line,
    /// one with narrow digits and one with wide, must start every field at
    /// exactly the same x — the numbers move and the columns do not.
    #[test]
    fn columns_stand_still_while_the_numbers_inside_them_move() {
        // Seven of a glyph, as a mock rule: widths become countable.
        let measure = |words: &str| words.chars().count() as f32 * 7.0;
        let mut quiet = Slots::default();
        quiet.text("UI CPU ");
        quiet.field("100.0% · ", "2.4% · ");
        quiet.text("Late@");
        quiet.field("999.99 ", "59.94 ");
        quiet.field("999999", "0");
        let mut loud = Slots::default();
        loud.text("UI CPU ");
        loud.field("100.0% · ", "100.0% · ");
        loud.text("Late@");
        loud.field("999.99 ", "1000.0 ");
        loud.field("999999", "123456");
        let (quiet_starts, quiet_width) = quiet.layout(&measure);
        let (loud_starts, loud_width) = loud.layout(&measure);
        assert_eq!(quiet_starts, loud_starts, "no field moves");
        assert_eq!(quiet_width, loud_width, "nor does the line breathe");
        // The line is as wide as its longest contents, not its current ones.
        let glyphs = |words: &str| words.chars().count() as f32;
        assert_eq!(
            loud_width,
            (glyphs("UI CPU ")
                + glyphs("100.0% · ")
                + glyphs("Late@")
                + glyphs("999.99 ")
                + glyphs("999999"))
                * 7.0
        );
    }

    #[test]
    fn a_field_that_outgrows_its_sample_widens_only_itself_and_reports_it() {
        let measure = |words: &str| words.chars().count() as f32;
        let mut line = Slots::default();
        line.text("over ");
        line.field("999999", "1234567");
        let (starts, width) = line.layout(&measure);
        assert_eq!(starts, vec![0.0, 5.0]);
        assert_eq!(width, 5.0 + 7.0, "the true width, once, not a jitter");
    }

    #[test]
    fn the_header_line_carries_the_solver_only_when_a_plugin_answers() {
        assert!(solver_line(None).is_none());
        let line = solver_line(Some((2.41, 18.0))).unwrap();
        let (_, width) = line.layout(&|words| words.len() as f32);
        // The sample widths, not the current words, fix the line: the same
        // line with one-digit numbers is exactly as wide.
        let narrow = solver_line(Some((0.5, 1.0))).unwrap();
        assert_eq!(width, narrow.layout(&|words| words.len() as f32).1);
    }

    #[test]
    fn a_quiet_header_line_and_a_busy_one_occupy_the_same_ground() {
        let measure = |words: &str| words.chars().count() as f32;
        let quiet = UiLedger {
            cpu: Some(2.4),
            fps: Some(60.0),
            late_rate: Some(59.94),
            late: 0,
        };
        let busy = UiLedger {
            cpu: Some(100.0),
            fps: Some(144.0),
            late_rate: Some(144.0),
            late: 1234,
        };
        let waiting = UiLedger {
            cpu: None,
            fps: None,
            late_rate: None,
            late: 0,
        };
        let (quiet_starts, quiet_width) = ui_line(&quiet).layout(&measure);
        let (busy_starts, busy_width) = ui_line(&busy).layout(&measure);
        let (waiting_starts, waiting_width) = ui_line(&waiting).layout(&measure);
        assert_eq!(quiet_starts, busy_starts, "no field moves");
        assert_eq!(
            quiet_starts, waiting_starts,
            "not even before the first number"
        );
        assert_eq!(quiet_width, busy_width, "nor does the line breathe");
        assert_eq!(waiting_width, busy_width, "an em dash holds its column too");
    }

    #[test]
    fn the_ring_line_keeps_its_columns_whatever_the_ring_holds() {
        let measure = |words: &str| words.chars().count() as f32;
        let dry = ring_line(Some((0.02, 0.0, 0.05))).unwrap();
        let full = ring_line(Some((1.0, 0.75, 1.5))).unwrap();
        assert!(
            ring_line(None).is_none(),
            "a road with no ring says nothing"
        );
        let (dry_starts, dry_width) = dry.layout(&measure);
        let (full_starts, full_width) = full.layout(&measure);
        assert_eq!(dry_starts, full_starts, "a sagging fill moves no word");
        assert_eq!(dry_width, full_width, "nor does a fill past 100%");
    }

    #[test]
    fn the_backlog_line_keeps_its_columns_whatever_the_ring_holds() {
        let measure = |words: &str| words.chars().count() as f32;
        let caught = backlog_line(Some((0.0, 0.5))).unwrap();
        let spilling = backlog_line(Some((1.5, 2.0))).unwrap();
        assert!(
            backlog_line(None).is_none(),
            "a road with no capture callback to ask says nothing"
        );
        let (caught_starts, caught_width) = caught.layout(&measure);
        let (spilling_starts, spilling_width) = spilling.layout(&measure);
        assert_eq!(
            caught_starts, spilling_starts,
            "a sagging chain moves no word"
        );
        assert_eq!(
            caught_width, spilling_width,
            "nor does a backlog past its allowance"
        );
    }
}
