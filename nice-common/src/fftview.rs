//! The shared spectrum picture: the frame, the axis, the curves and the
//! switches, once.
//!
//! Every panel that shows the analyser draws the same picture with different
//! furniture around it — nice-eq between its faders and settings, nice-wah as
//! a strip under its treadle — and the picture itself has no business being
//! spelled twice. What lives here is the drawing half of one promise: the log
//! axis from [`spectrum::FLO`] to [`spectrum::FHI`], the decades and their
//! numerals, the decibels down the left, the two renderings (bars, line) of
//! one measured curve, the words the picture says when it has nothing to
//! draw, and the row of switches the picture runs on — caption and dropdown
//! field, measured once by the family's own field law, hit-tested, drawn and
//! anchored for the popup from the same numbers on both panels. The analyser
//! that fills it is [`spectrum`], which knows nothing about drawing; this
//! module knows nothing about plugins.
//!
//! What stays on each panel: where the frame and the row stand, which
//! switches there are and what their clicks write (the enums and the
//! commands are the panel's; the row only counts, lights and names), which
//! ends are watched for the over-full line, and the colours of everything
//! that is not the picture's own ink.
//!
//! [`spectrum`]: crate::spectrum

use crate::spectrum::{self, Analyser, FftSize, Scope, Style, Taps};
use frost::{Color, Context};
use std::sync::Arc;

/// The weight every numeral and caption in the picture sets at: the panel
/// face's own black, the same 700 the shared knob and every nice panel draw
/// their words at, kept out of the call for the same reason it is kept out
/// of [`crate::knob`] — one family, one weight.
const TEXT_WEIGHT: f32 = 700.0;

/// What the picture prints for a frequency: the way the machine prints it on
/// its escutcheon, `1.6k` for a band at 1 600 hertz. One formatter, because
/// the caption under a rail and the numeral on the axis below it are one
/// frequency and must not be spelled two ways.
pub fn hz_caption(hz: f32) -> String {
    if hz >= 1_000.0 {
        format!("{:.1}k", hz / 1_000.0).replace(".0k", "k")
    } else {
        format!("{hz:.0}")
    }
}

/// The analyser's frame: the decades across, the decibels down. Everything
/// about the picture — gridlines, curves, the pointer's frequency — comes off
/// these numbers, so the axis and the hit test are the same statement.
pub struct Plot {
    pub left: f32,
    pub right: f32,
    pub top: f32,
    pub bottom: f32,
    /// The x that the picture's dBFS numerals end on, right-aligned. One
    /// column of numbers down the frame's left hand side, a pad outside it;
    /// both the numerals and the grid they name are drawn from here, so they
    /// cannot drift into two columns.
    pub scale_x: f32,
    /// The bottom of this frame's level axis, in dBFS. Anything under it is
    /// drawn on the floor line, which is what a capped view means: the
    /// analyser still measures deeper — twelve decibels deeper at the
    /// analyser's own [`spectrum::FLOOR_DB`] — and the frame says so by
    /// having no room for it.
    pub floor_db: f32,
    /// How far above full scale the frame's top stands, in decibels. At
    /// zero the top line *is* zero dBFS and a curve running off it is a
    /// finding the frame can only announce, not show. A panel whose own
    /// sound can overshoot — a wah's boosted resonance rides well over
    /// full scale — lifts the top to keep the overshoot inside the frame,
    /// where its shape is visible and the zero line stands among the grid
    /// as the witness it always was.
    pub headroom_db: f32,
}

impl Plot {
    pub fn width(&self) -> f32 {
        (self.right - self.left).max(1.0)
    }

    /// The x for a frequency, on the log axis the analyser was reduced on.
    pub fn x_of(&self, hz: f32) -> f32 {
        spectrum::hz_to_x(hz, self.left, self.width())
    }

    /// The frequency under a pointer x.
    pub fn hz_at(&self, x: f32) -> f32 {
        spectrum::x_to_hz(x, self.left, self.width())
    }

    /// The y for a level in dBFS: the top of the frame is `headroom_db`
    /// above full scale and the bottom is the frame's own floor,
    /// [`Plot::floor_db`]. A frame with no headroom tops out at zero.
    pub fn y_of(&self, db: f32) -> f32 {
        let t = (db - self.floor_db) / (self.headroom_db - self.floor_db);
        self.bottom + t.clamp(0.0, 1.0) * (self.top - self.bottom)
    }

    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.left && x <= self.right && y >= self.bottom && y <= self.top
    }

    /// One value per horizontal pixel of the frame: the reduction the
    /// analyser offers is per column, and a column per pixel is what makes
    /// the interpolated view a curve rather than a fence.
    pub fn columns(&self) -> usize {
        (self.width().ceil() as usize).clamp(8, 2_048)
    }
}

/// The frequencies the analyser's axis has something to say about between its
/// ends: every minor of every decade the frame spans — 50 … 90 Hz, then 100 …
/// 900, 1 k … 9 k, and 10 k with 20 k at the top of the last one. The second
/// field marks a decade's own step (100, 1 k, 10 k) and the axis's top: the
/// reference points every other numeral is read against. Twenty-five of them,
/// because the axis begins at 50 Hz: the decades of tens start whole, at 100.
pub fn axis_minors() -> Vec<(f32, bool)> {
    let mut out = Vec::with_capacity(25);
    for decade in 1..=4 {
        for mantissa in 1..=9u32 {
            let hz = mantissa as f32 * 10f32.powi(decade);
            if hz > spectrum::FHI {
                break;
            }
            if hz >= spectrum::FLO {
                out.push((hz, mantissa == 1 || hz == spectrum::FHI));
            }
        }
    }
    out
}

/// Which of the axis's marks get a numeral, and where each one is centred.
/// A decade step always does; a minor only when its measured width fits in the
/// room left by the numeral printed before it *and* in the room before the next
/// decade step, so a minor gives way to a reference point and never the other
/// way round — which is why the same twenty-five marks carry their own names at
/// one window size and stand as bare lines at another. `marks` is the axis's own
/// `(x, width, is a decade step)` left to right, `frame` the plot's edges that no
/// numeral may hang over, and `pad` the room kept between two numerals. The
/// widths come from the real text metric when the panel draws and from a stated
/// one in the test, which is the only way this crowding rule can be tested at
/// all.
pub fn printable(marks: &[(f32, f32, bool)], frame: (f32, f32), pad: f32) -> Vec<(usize, f32)> {
    // Where a numeral's left edge lands once it has been pulled inside the
    // frame — 50 Hz and 20 kHz sit on the ends of it, so their words cannot be
    // centred on their own ticks.
    let left_of =
        |m: &(f32, f32, bool)| m.0.clamp(frame.0 + m.1 * 0.5, frame.1 - m.1 * 0.5) - m.1 * 0.5;
    let steps: Vec<(f32, f32)> = marks
        .iter()
        .filter(|m| m.2)
        .map(|m| (m.0, left_of(m)))
        .collect();
    let mut printed = Vec::new();
    let mut used = f32::MIN;
    for (index, mark) in marks.iter().enumerate() {
        let left = left_of(mark);
        // The next decade step along the axis, found by position rather than by
        // where the room runs out: a minor pressed up against a step has its own
        // centre inside that step's word, and measuring from there would hand the
        // argument to the step a decade away and drop the one being crowded.
        let next = steps
            .iter()
            .find(|(x, _)| *x > mark.0)
            .map(|(_, edge)| *edge);
        if left >= used + pad && next.is_none_or(|edge| left + mark.1 + pad <= edge) {
            printed.push((index, left + mark.1 * 0.5));
            used = left + mark.1;
        }
    }
    printed
}

/// Static grid labels and their measured placement. The font bytes are fixed
/// for the life of this panel, and everything that moves — the axis bounds
/// and the label scale a resize carries — stands in the key beside the
/// answers it guards (nice-tuner's law for a cached derivation).
#[derive(Default)]
pub struct AxisCache {
    key: Option<[u32; 3]>,
    pub marks: Vec<(f32, f32, bool)>,
    pub captions: Vec<String>,
    pub printed: Vec<(usize, f32)>,
    pub decibels: Vec<(f32, String, f32)>,
}

impl AxisCache {
    /// `measure` answers at the panel's design sizes — the `fit_width` law —
    /// so the marks, the printed row and the numerals carry `fit` from
    /// measurements that never step: a dragged window rescales them instead
    /// of re-popping them at every raster crossing. `levels` names the
    /// decibels the frame prints down its left edge; each panel picks the
    /// density its own height can carry.
    pub fn update(
        &mut self,
        plot: &Plot,
        fit: f32,
        levels: &[f32],
        mut measure: impl FnMut(&str) -> f32,
    ) {
        let key = [plot.left.to_bits(), plot.right.to_bits(), fit.to_bits()];
        if self.key == Some(key) {
            return;
        }
        self.marks.clear();
        self.captions.clear();
        self.decibels.clear();
        for (hz, step) in axis_minors() {
            let caption = hz_caption(hz);
            self.marks.push((plot.x_of(hz), measure(&caption), step));
            self.captions.push(caption);
        }
        self.printed = printable(&self.marks, (plot.left, plot.right), 6.0 * fit);
        for level in levels {
            let caption = format!("{level:.0}");
            let width = measure(&caption);
            self.decibels.push((*level, caption, width));
        }
        self.key = Some(key);
    }
}

/// The frame and the grid: a picture with no axis is a shape. The decibels
/// are printed outside the frame, right-aligned on the edge the panel named
/// with [`Plot::scale_x`]; the frequency minors stand inside it and their
/// numerals under it, in the band the panel's layout bought for them. `hot`
/// is the frame's answer to a watched end over full scale: the level nought
/// in the panel's list *is* zero dBFS — the top line where the frame keeps
/// no headroom, a line inside it where the frame was raised to show an
/// overshoot — and that line is drawn in the set's over-full colour while
/// the finding lasts.
///
/// `rectangle`'s last argument is a z, not an alpha, and faintness in this
/// picture comes from `Color.a` and nowhere else: a gridline's faintness is
/// its ink and its rank is its z. The minor lines sit at 0.21, above the
/// plot's own ground at 0.2 and under the dB grid at 0.22, so a dB line wins
/// every crossing instead of being chopped by it.
pub fn draw_frame(
    plot: &Plot,
    cache: &AxisCache,
    fit: f32,
    scale_size: f32,
    hot: bool,
    font: &Arc<[u8]>,
    ctx: &mut Context,
) {
    let width = plot.width();
    let height = (plot.top - plot.bottom).max(1.0);
    ctx.rectangle(
        (plot.left + plot.right) * 0.5,
        (plot.top + plot.bottom) * 0.5,
        width * 0.5,
        height * 0.5,
        crate::style::PLOT,
        0.2,
    );
    for (level, caption, words) in &cache.decibels {
        let level = *level;
        let y = plot.y_of(level);
        let full = level == 0.0;
        ctx.rectangle(
            (plot.left + plot.right) * 0.5,
            y,
            width * 0.5,
            0.6 * fit,
            if full {
                if hot {
                    crate::style::RED
                } else {
                    crate::style::BORE
                }
            } else {
                crate::style::GRID
            },
            0.22,
        );
        ctx.text(
            plot.scale_x - words * 0.5,
            y,
            font,
            caption.clone(),
            scale_size,
            TEXT_WEIGHT,
            if full && hot {
                crate::style::RED
            } else {
                crate::style::MUTED
            },
            0.5,
        );
    }
    // The minors of the axis, every decade the frame spans: a line for each
    // one, and a numeral for the ones there is room for. A logarithmic
    // decade spends most of its width on its first few steps, so at a
    // reference window 100 to 200 Hz is 97 pixels of axis while 800 to 900 is
    // 16, and "900" is twenty-two of them wide at the size these panels set
    // their numerals. The lines are what the dense part of the axis is read
    // by, the numerals what the open part is. A decade step is `GRID`, and a
    // minor is the same colour at half its alpha: two opacities of one ink,
    // one grid with a hierarchy.
    let line = 0.6 * fit;
    for &(x, _, step) in &cache.marks {
        ctx.rectangle(
            x,
            (plot.top + plot.bottom) * 0.5,
            line,
            height * 0.5,
            if step {
                crate::style::GRID
            } else {
                Color {
                    a: 0.5,
                    ..crate::style::GRID
                }
            },
            0.21,
        );
    }
    for &(index, centre) in &cache.printed {
        ctx.text(
            centre,
            plot.bottom - 13.0 * fit,
            font,
            cache.captions[index].clone(),
            scale_size,
            TEXT_WEIGHT,
            if cache.marks[index].2 {
                crate::style::MUTED
            } else {
                // A caption the ruler does not print: ink that cannot be
                // used right now.
                crate::style::DISABLED
            },
            0.5,
        );
    }
}

/// One measured curve, drawn either way. Both renderings read the same array
/// of per-column maxima, which is the reason switching between them changes
/// the picture's grammar and not its information.
pub fn draw_curve(
    ctx: &mut Context,
    plot: &Plot,
    curve: &[f32],
    columns: usize,
    style: Style,
    color: Color,
    fit: f32,
) {
    let step = plot.width() / columns as f32;
    match style {
        Style::Bars => {
            for (index, &level) in curve.iter().enumerate().take(columns) {
                // A column at or under the picture's floor has no height
                // inside it to draw. The analyser measured it, and the frame
                // says there is no room for it.
                if level <= plot.floor_db {
                    continue;
                }
                let x = plot.left + (index as f32 + 0.5) * step;
                let y = plot.y_of(level);
                ctx.rectangle(
                    x,
                    (y + plot.bottom) * 0.5,
                    (step * 0.38).max(0.7),
                    (y - plot.bottom) * 0.5,
                    color,
                    0.3,
                );
            }
        }
        Style::Line => {
            let mut previous: Option<(f32, f32)> = None;
            for (index, &level) in curve.iter().enumerate().take(columns) {
                let x = plot.left + (index as f32 + 0.5) * step;
                let y = plot.y_of(level);
                if let Some((px, py)) = previous {
                    ctx.line(px, py, x, y, color, (1.4 * fit).max(0.8), 0.32);
                }
                previous = Some((x, y));
            }
        }
    }
}

/// What the picture is asked to show: the four switches of a spectrum panel
/// as enums, the rate the fed samples were taken at, and whether either
/// watched end is over full scale right now. The panel computes `hot` from
/// its own meters; the frame's zero line *is* zero dBFS, and a curve riding
/// over it is a finding the line says so about in the set's over-full
/// colour while it lasts.
pub struct View {
    pub scope: Scope,
    pub taps: Taps,
    pub style: Style,
    pub size: FftSize,
    pub rate: f32,
    pub hot: bool,
}

/// The panel's scratch, gathered so the picture's one call carries a subject
/// and not an argument list. The numerals' design size and the decibel
/// levels are the two densities each panel buys with its own height; the
/// rest is working memory the picture writes into.
pub struct Surface<'a> {
    pub axis: &'a mut AxisCache,
    pub analyser: &'a mut Analyser,
    pub sizes: &'a mut [FftSize; FftSize::ALL.len()],
    pub curve: &'a mut Vec<f32>,
    pub numeral: f32,
    pub levels: &'a [f32],
    /// The panel's own curve, already one decibel value per column: the
    /// wah draws its filter's response here, gain and all, because the
    /// thing is computed and not measured — no transform makes it and no
    /// feed feeds it. `Some` says the player asked for that line and here
    /// it is; the picture draws it in the set's white over the measured
    /// curves and names it in the legend with the word the panel brings.
    /// A panel without such a curve passes `None` and the white line and
    /// its word simply do not exist.
    pub response: Option<(&'a [f32], &'static str)>,
}

/// The whole picture: frame, grid, curves, the words it says when it has
/// nothing to draw, and the legend that names every curve it shows. The
/// overlay of `Scope::All` is the whole of that setting's idea — every
/// window is measured from the same history, the short ones first and the
/// selected one last, so the line the player asked for is the one the eye
/// keeps and the others are the context around it. Input is drawn first and
/// output on top of it: the amber curve is the answer and the green one the
/// question it is an answer to, and the two are never blended, because "what
/// came in and what went out" only has an answer if they stay two. An
/// overlay the player did not select is context, so it goes behind at a
/// quarter of its own ink — never a third colour, because a third colour
/// would be a third thing being measured. The panel's own computed curve —
/// a filter as a line, which no transform measures and no feed feeds — goes
/// over the measured ends last, in the set's white and as a line whatever
/// the style switch says: it is not a measurement with maxima per column,
/// it is the answer of the machine itself, and the style switch speaks about
/// measurements. The legend stands in the picture's own corner and says a
/// word for each curve that is drawn, because a colour that is not said is
/// a colour that is guessed.
pub fn draw_view(
    ctx: &mut Context,
    font: &Arc<[u8]>,
    plot: &Plot,
    surface: &mut Surface<'_>,
    view: View,
    fit: f32,
) {
    let numeral = surface.numeral;
    let levels = surface.levels;
    surface.axis.update(plot, fit, levels, |caption| {
        ctx.text_width(font, caption, numeral, TEXT_WEIGHT) * fit
    });
    draw_frame(plot, surface.axis, fit, numeral * fit, view.hot, font, ctx);
    if matches!(view.scope, Scope::Off) {
        ctx.text(
            (plot.left + plot.right) * 0.5,
            (plot.top + plot.bottom) * 0.5,
            font,
            "SPECTRUM OFF".to_owned(),
            13.0 * fit,
            TEXT_WEIGHT,
            crate::style::MUTED,
            0.5,
        );
        return;
    }
    let count = spectrum::sizes_for(view.scope, view.size, surface.sizes);
    let columns = plot.columns();
    let mut measured = 0usize;
    for slot in spectrum::Slot::BOTH {
        let wanted = match slot {
            spectrum::Slot::In => view.taps.input,
            spectrum::Slot::Out => view.taps.output,
        };
        if !wanted {
            continue;
        }
        let ink = match slot {
            spectrum::Slot::In => crate::style::GREEN,
            spectrum::Slot::Out => crate::style::AMBER,
        };
        for index in 0..count {
            let window = surface.sizes[index];
            let selected = index + 1 == count;
            if !surface.analyser.ready(slot, window) {
                continue;
            }
            if surface
                .analyser
                .measure(slot, window, view.rate, columns, surface.curve)
            {
                measured += 1;
            }
            let color = if selected {
                ink
            } else {
                Color { a: 0.25, ..ink }
            };
            draw_curve(ctx, plot, surface.curve, columns, view.style, color, fit);
        }
    }
    if measured == 0 && view.taps.wants_feed() {
        // The line says what it is waiting for, in the units the waiting is
        // counted in: the window that was asked for, and how much of it has
        // arrived since the stream started or its rate changed. A picture
        // that asked for no measured end has nothing to wait for, and says
        // nothing: the computed line below is what was asked for and it is
        // already here.
        let slot = if view.taps.input {
            spectrum::Slot::In
        } else {
            spectrum::Slot::Out
        };
        let (have, want) = (surface.analyser.held(slot), view.size.len());
        ctx.text(
            (plot.left + plot.right) * 0.5,
            (plot.top + plot.bottom) * 0.5,
            font,
            format!("WAITING FOR SIGNAL — {have} OF {want} SAMPLES"),
            13.0 * fit,
            TEXT_WEIGHT,
            crate::style::MUTED,
            0.5,
        );
    }
    if view.taps.response
        && let Some((response, _)) = surface.response
    {
        draw_curve(
            ctx,
            plot,
            response,
            columns,
            Style::Line,
            crate::style::TEXT,
            fit,
        );
    }
    // The legend, in the corner of the picture it belongs to: the words are
    // set from the right margin in, the computed curve innermost and the
    // world's question outermost — the same order the curves are stacked,
    // newest ink nearest the frame's end. Every curve that is drawn is said,
    // and only that: two curves on the glass without their colours spoken
    // are two guesses waiting to be made.
    let mut words: Vec<(&str, Color)> = Vec::new();
    if view.taps.input {
        words.push(("IN", crate::style::GREEN));
    }
    if view.taps.output {
        words.push(("OUT", crate::style::AMBER));
    }
    if view.taps.response
        && let Some((_, label)) = surface.response
    {
        words.push((label, crate::style::TEXT));
    }
    let mut right = plot.right - 12.0 * fit;
    for (word, ink) in words.iter().rev() {
        let width = ctx.text_width(font, word, 10.0 * fit, TEXT_WEIGHT);
        ctx.text(
            right - width * 0.5,
            plot.top - 9.0 * fit,
            font,
            (*word).to_owned(),
            10.0 * fit,
            TEXT_WEIGHT,
            *ink,
            0.5,
        );
        right -= width + 10.0 * fit;
    }
}

/// One group's control as the row lays it out: the family's dropdown field
/// measured by the field's own law, or a line of check boxes — one per word
/// — that the player ticks on and off independently. A switch whose
/// positions are fixed combinations of independent answers (in, out, the
/// panel's own line) gives the player the answers, not the combinations:
/// one tick per question.
pub enum Control {
    /// A dropdown field, as wide as its widest position name.
    Field(&'static [&'static str]),
    /// One check box and its word per name; the words are measured, so the
    /// row reserves exactly the ink it will print.
    Checks(&'static [&'static str]),
}

/// What the pointer found on the row: a whole group — a dropdown's field, or
/// a check group's caption — or one check box with its word inside a check
/// group. The panel decides what each answer means; the row only says which
/// ink the pointer is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowHit {
    Group(usize),
    Check { group: usize, index: usize },
}

/// One check box as the row draws it: whether it is ticked, whether the
/// pointer is on this box, and the ink of the curve it gates — the tick
/// wears the colour of the line it switches on, so the box and the curve it
/// owns are one thing in two places.
#[derive(Clone, Copy)]
pub struct Check {
    pub on: bool,
    pub hot: bool,
    pub ink: Color,
}

/// One switch group of a settings row, as the row draws it. The panel owns
/// the switch — the enum, the parameter, what a click or a pick writes, and
/// the popup itself, which it draws through [`crate::dropdown`] anchored on
/// [`SettingsRow::field`] — and tells the row only what the row must see:
/// what the control is showing, and what is lit.
pub struct GroupSpec<'a> {
    /// The word the row prints before the control: `SPECTRUM`, `SOURCE`,
    /// `VIEW`.
    pub caption: &'static str,
    /// What the group shows: a field printing the position it is on, or
    /// the boxes with their ticks.
    pub kind: GroupKind<'a>,
    /// Words printed after the control, for the switches whose position is
    /// not the whole answer — the window's length is in the field, and the
    /// bins that length buys ride after it.
    pub readout: Option<&'a str>,
}

/// The two controls a group can wear, with the ink each needs.
pub enum GroupKind<'a> {
    Dropdown {
        /// The position's name, printed centred in the field.
        value: &'a str,
        /// The pointer is on this group now: caption and field ink
        /// together, because they are one button.
        hot: bool,
        /// This group's list stands open: the caption keeps the hover's
        /// amber while the player reads the list, so the open box's owner
        /// is named.
        open: bool,
    },
    /// `hot` is the group's own — the caption lights when the pointer is on
    /// any of the boxes — and `checks` answers box by box. The panel brings
    /// one `Check` per word the group was measured with, in that order.
    Checks { hot: bool, checks: &'a [Check] },
}

/// A row of the switches a spectrum picture runs on: caption and the
/// family's dropdown field, measured by the field's own law — the box holds
/// the widest position name and the value never touches the caret. nice-eq's
/// row over its faders and nice-wah's row over its strip measure through
/// this once per frame and then hit-test and draw from the same numbers —
/// what can be clicked is exactly what can be seen, the click opens the
/// house popup rather than stepping the switch, and the two rows cannot
/// drift into two laws.
/// A row of the switches a spectrum picture runs on: a caption and a
/// control — the family's dropdown field, or a line of check boxes —
/// measured by that control's own law. nice-eq's row over its faders and
/// nice-wah's row over its strip measure through this once per frame and
/// then hit-test and draw from the same numbers — what can be clicked is
/// exactly what can be seen, a dropdown click opens the house popup rather
/// than stepping the switch, a check box click ticks its curve, and the two
/// rows cannot drift into two laws.
pub struct SettingsRow {
    y: f32,
    fit: f32,
    groups: Vec<GroupLayout>,
}

/// One group's laid-out body: a field at its centre and half-width, or the
/// boxes with their words, each an answered span.
enum GroupLayout {
    Field {
        caption_w: f32,
        cx: f32,
        half: f32,
    },
    Checks {
        caption_w: f32,
        words: &'static [&'static str],
        boxes: Vec<CheckBox>,
    },
}

/// One check box as laid out: the hit span from the box's edge to the
/// word's, and where the two pieces of ink stand.
struct CheckBox {
    x0: f32,
    x1: f32,
    box_cx: f32,
    word_cx: f32,
}

impl SettingsRow {
    /// The row's metrics in fit units: the caption's size and the gap to its
    /// control, the gap between groups, the pointer's six of fit outside a
    /// group's ends — and above and below, the field's whole height plus
    /// that slack, so a hair's miss at the smallest window is still a click
    /// on the switch it was aimed at. The field's size, half-height and
    /// padding are the dropdown's own, imported rather than repeated; the
    /// check's box, its gap to the word, and the air between checks are
    /// this law's.
    const CAPTION_SIZE: f32 = 11.0;
    const FIELD_SIZE: f32 = 12.0;
    const CAPTION_GAP: f32 = 8.0;
    const GROUP_GAP: f32 = 22.0;
    const SLACK: f32 = 6.0;
    const CHECK: f32 = 12.0;
    const CHECK_INK_GAP: f32 = 4.0;
    const CHECK_STRIDE: f32 = 10.0;

    /// Lay `groups` — each its caption and its control — out along the line
    /// at `y`, starting at `left`. `width_of` measures a string at the size
    /// it is handed, in real ink (the `fit_width` law on the panel side, so
    /// a dragged window rescales the row instead of re-popping it at every
    /// raster crossing). Each field measures through
    /// [`crate::dropdown::field_half_width`], the same call every dropdown
    /// in the family makes, so a settings field and a voice field are one
    /// shape; each check is box, word and stride, measured word for word.
    pub fn measure(
        groups: &[(&'static str, Control)],
        y: f32,
        left: f32,
        fit: f32,
        mut width_of: impl FnMut(&str, f32) -> f32,
    ) -> Self {
        let mut row = Self {
            y,
            fit,
            groups: Vec::with_capacity(groups.len()),
        };
        let mut x = left;
        for (caption, control) in groups {
            let caption_w = width_of(caption, Self::CAPTION_SIZE * fit);
            let body_x = x + caption_w + Self::CAPTION_GAP * fit;
            let body_right = match control {
                Control::Field(positions) => {
                    let words: Vec<(&str, f32)> = positions
                        .iter()
                        .map(|name| (*name, Self::FIELD_SIZE * fit))
                        .collect();
                    let half = crate::dropdown::field_half_width(
                        &mut |text, size| width_of(text, size),
                        &words,
                        fit,
                    );
                    let cx = body_x + half;
                    row.groups.push(GroupLayout::Field {
                        caption_w,
                        cx,
                        half,
                    });
                    cx + half
                }
                Control::Checks(words) => {
                    let mut boxes = Vec::with_capacity(words.len());
                    let mut bx = body_x;
                    for word in words.iter() {
                        let w = width_of(word, Self::CAPTION_SIZE * fit);
                        boxes.push(CheckBox {
                            x0: bx,
                            x1: bx + (Self::CHECK + Self::CHECK_INK_GAP) * fit + w,
                            box_cx: bx + Self::CHECK * fit * 0.5,
                            word_cx: bx + (Self::CHECK + Self::CHECK_INK_GAP) * fit + w * 0.5,
                        });
                        bx += (Self::CHECK + Self::CHECK_INK_GAP + Self::CHECK_STRIDE) * fit + w;
                    }
                    let right = bx - Self::CHECK_STRIDE * fit;
                    row.groups.push(GroupLayout::Checks {
                        caption_w,
                        words,
                        boxes,
                    });
                    right
                }
            };
            x = body_right + Self::GROUP_GAP * fit;
        }
        row
    }

    /// Where a group's body stands, caption included: the ends the pointer
    /// is answered by, with the caption's centre for its own door.
    fn extents(&self, index: usize) -> (f32, f32, f32, f32) {
        let (caption_w, body_left, body_right) = match &self.groups[index] {
            GroupLayout::Field {
                caption_w,
                cx,
                half,
            } => (*caption_w, cx - half, cx + half),
            GroupLayout::Checks {
                caption_w, boxes, ..
            } => {
                // A check group answers with its outer edges; a group
                // measured from an empty word list has no body to hold.
                let left = boxes.first().map_or(0.0, |b| b.x0);
                let right = boxes.last().map_or(0.0, |b| b.x1);
                (*caption_w, left, right)
            }
        };
        let caption_cx = body_left - Self::CAPTION_GAP * self.fit - caption_w * 0.5;
        (body_left, body_right, caption_cx, caption_w)
    }

    /// The group whose box holds the pointer — field, check box, or caption,
    /// each with its slack — or `None` when the pointer is off the row.
    pub fn hit(&self, mx: f32, my: f32) -> Option<RowHit> {
        if (my - self.y).abs() > (crate::dropdown::FIELD_HALF_HEIGHT + Self::SLACK) * self.fit {
            return None;
        }
        for index in 0..self.groups.len() {
            let (body_left, body_right, caption_cx, caption_w) = self.extents(index);
            let in_body = mx >= body_left - Self::SLACK * self.fit
                && mx <= body_right + Self::SLACK * self.fit;
            let on_caption = (mx - caption_cx).abs() <= caption_w * 0.5 + Self::SLACK * self.fit;
            match &self.groups[index] {
                GroupLayout::Field { .. } => {
                    if in_body || on_caption {
                        return Some(RowHit::Group(index));
                    }
                }
                GroupLayout::Checks { boxes, .. } => {
                    // The caption names the group; a box or its word answers
                    // as that one check. The stride's half on each side is
                    // the pointer's air, and neighbours meet at its middle.
                    if on_caption {
                        return Some(RowHit::Group(index));
                    }
                    if in_body {
                        let pad = Self::CHECK_STRIDE * self.fit * 0.5;
                        for (at, box_span) in boxes.iter().enumerate() {
                            if mx >= box_span.x0 - pad && mx <= box_span.x1 + pad {
                                return Some(RowHit::Check {
                                    group: index,
                                    index: at,
                                });
                            }
                        }
                    }
                }
            }
        }
        None
    }

    /// The group's control box: centre and half-extents. The panel hangs the
    /// open popup from here, and nothing else may anchor it, or the list
    /// points at ink that is not its owner. A check group answers with the
    /// whole line of its boxes — nothing opens from there, but the anchor
    /// is the group's ink either way.
    pub fn field(&self, index: usize) -> ([f32; 2], [f32; 2]) {
        match &self.groups[index] {
            GroupLayout::Field { cx, half, .. } => (
                [*cx, self.y],
                [*half, crate::dropdown::FIELD_HALF_HEIGHT * self.fit],
            ),
            GroupLayout::Checks { .. } => {
                let (left, right, _, _) = self.extents(index);
                (
                    [(left + right) * 0.5, self.y],
                    [
                        (right - left) * 0.5,
                        crate::dropdown::FIELD_HALF_HEIGHT * self.fit,
                    ],
                )
            }
        }
    }

    /// Draw the row: captions in the house muted — a hovered or open group
    /// in the house amber — the family's field with its value centred and
    /// its caret, or the check boxes ticked in their curves' inks with
    /// their words after them, and the position's appendix where one was
    /// spelled.
    pub fn draw(&self, ctx: &mut Context, font: &Arc<[u8]>, specs: &[GroupSpec<'_>]) {
        debug_assert_eq!(
            specs.len(),
            self.groups.len(),
            "the row was drawn for a different switch list than it was measured for"
        );
        for (index, spec) in specs.iter().enumerate() {
            let lit = match &spec.kind {
                GroupKind::Dropdown { hot, open, .. } => *hot || *open,
                GroupKind::Checks { hot, .. } => *hot,
            };
            let ink = if lit {
                crate::style::AMBER
            } else {
                crate::style::MUTED
            };
            let (_, body_right, caption_cx, _) = self.extents(index);
            ctx.text(
                caption_cx,
                self.y,
                font,
                spec.caption.to_owned(),
                Self::CAPTION_SIZE * self.fit,
                TEXT_WEIGHT,
                ink,
                0.5,
            );
            match (&spec.kind, &self.groups[index]) {
                (GroupKind::Dropdown { value, .. }, GroupLayout::Field { cx, half, .. }) => {
                    crate::dropdown::draw_field(
                        ctx,
                        font,
                        [*cx, self.y],
                        [*half, crate::dropdown::FIELD_HALF_HEIGHT * self.fit],
                        self.fit,
                        0.4,
                        (*value).to_owned(),
                        Self::FIELD_SIZE * self.fit,
                    );
                }
                (GroupKind::Checks { checks, .. }, GroupLayout::Checks { boxes, words, .. }) => {
                    debug_assert_eq!(
                        checks.len(),
                        boxes.len(),
                        "the row was drawn with fewer ticks than it measured boxes for"
                    );
                    let half = Self::CHECK * self.fit * 0.5;
                    let hollow = half * 0.62;
                    for (at, box_span) in boxes.iter().enumerate() {
                        let Some(check) = checks.get(at) else {
                            continue;
                        };
                        if check.on {
                            // The curve's own ink, filled: the tick and the
                            // line it gates are one thing in two places.
                            ctx.rectangle(box_span.box_cx, self.y, half, half, check.ink, 0.42);
                        } else {
                            ctx.rectangle(
                                box_span.box_cx,
                                self.y,
                                half,
                                half,
                                crate::style::MUTED,
                                0.42,
                            );
                            ctx.rectangle(
                                box_span.box_cx,
                                self.y,
                                hollow,
                                hollow,
                                crate::style::GRID,
                                0.43,
                            );
                        }
                        ctx.text(
                            box_span.word_cx,
                            self.y,
                            font,
                            words[at].to_owned(),
                            Self::CAPTION_SIZE * self.fit,
                            TEXT_WEIGHT,
                            if check.hot {
                                crate::style::AMBER
                            } else if check.on {
                                crate::style::TEXT
                            } else {
                                crate::style::MUTED
                            },
                            0.5,
                        );
                    }
                }
                _ => unreachable!("a group was drawn wearing a control it was not measured for"),
            }
            if let Some(readout) = spec.readout {
                let words =
                    ctx.text_width(font, readout, Self::CAPTION_SIZE * self.fit, TEXT_WEIGHT);
                ctx.text(
                    body_right + Self::CAPTION_GAP * self.fit + words * 0.5,
                    self.y,
                    font,
                    readout.to_owned(),
                    Self::CAPTION_SIZE * self.fit,
                    TEXT_WEIGHT,
                    if lit {
                        crate::style::AMBER
                    } else {
                        crate::style::TEXT
                    },
                    0.5,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The dropdown row's law, measured with the monospace estimate: fields
    /// stand after their captions and grow with their widest name, no two
    /// groups own the same ink, and the pointer's boxes answer by group —
    /// field, its six of slack, and the caption as a door of its own.
    #[test]
    fn the_settings_row_lays_out_fields_and_answers_its_pointer() {
        let estimate = |text: &str, size: f32| 0.6 * size * text.chars().count() as f32;
        let groups: &[(&str, Control)] = &[
            ("SPECTRUM", Control::Field(&["Off", "Top", "All"])),
            ("SOURCE", Control::Field(&["In", "Out", "Both"])),
        ];
        let row = SettingsRow::measure(groups, 0.0, -200.0, 1.0, estimate);
        let ([c0, _], [w0, _]) = row.field(0);
        let ([c1, _], [w1, _]) = row.field(1);
        assert!(
            w1 > w0,
            "the field holding the wider word came out no wider"
        );
        assert!(c1 - w1 > c0 + w0, "two groups own the same ink");
        assert_eq!(row.hit(c0, 0.0), Some(RowHit::Group(0)));
        assert_eq!(row.hit(c1, 0.0), Some(RowHit::Group(1)));
        assert_eq!(
            row.hit(c1 + w1 + 3.0, 0.0),
            Some(RowHit::Group(1)),
            "the slack went unanswered"
        );
        let caption_cx = c0 - w0 - 8.0 - estimate("SPECTRUM", 11.0) * 0.5;
        assert_eq!(
            row.hit(caption_cx, 0.0),
            Some(RowHit::Group(0)),
            "the caption is one button with its field"
        );
        assert_eq!(row.hit(c0, 30.0), None, "the pointer left the row's band");
    }

    /// The check row's law: box, word and stride, word by measured word;
    /// every box answers its own index and the caption answers the group;
    /// and the line of boxes stops short of the next group's field.
    #[test]
    fn the_checks_row_lays_boxes_out_and_answers_each_one() {
        let estimate = |text: &str, size: f32| 0.6 * size * text.chars().count() as f32;
        let groups: &[(&str, Control)] = &[
            ("SOURCE", Control::Checks(&["IN", "OUT", "WAH"])),
            ("VIEW", Control::Field(&["Bars", "Line"])),
        ];
        let row = SettingsRow::measure(groups, 0.0, -200.0, 1.0, estimate);
        let ([cx, _], [half, _]) = row.field(0);
        // The middle box answers its own index; the outer edges answer the
        // first and last, and the caption names the group whole.
        assert_eq!(row.hit(cx, 0.0), Some(RowHit::Check { group: 0, index: 1 }));
        assert_eq!(
            row.hit(cx - half + 2.0, 0.0),
            Some(RowHit::Check { group: 0, index: 0 })
        );
        assert_eq!(
            row.hit(cx + half - 2.0, 0.0),
            Some(RowHit::Check { group: 0, index: 2 })
        );
        let caption_cx = cx - half - 8.0 - estimate("SOURCE", 11.0) * 0.5;
        assert_eq!(
            row.hit(caption_cx, 0.0),
            Some(RowHit::Group(0)),
            "the caption names the group, not a curve"
        );
        // A wider word claims its ground: WAH's line is longer than a
        // same-count field's words would make it, and the next group starts
        // clear of the last word's ink.
        let ([c1, _], [w1, _]) = row.field(1);
        assert!(c1 - w1 > cx + half, "a check walked into the next group");
        assert_eq!(row.hit(c1, 0.0), Some(RowHit::Group(1)));
        assert_eq!(row.hit(cx, 30.0), None, "the pointer left the row's band");
    }

    /// A frame two hundred and forty of the axis wide, wherever it stands,
    /// with its top at full scale — no headroom above zero.
    fn strip() -> Plot {
        Plot {
            left: -120.0,
            right: 120.0,
            top: 20.0,
            bottom: -20.0,
            scale_x: -126.0,
            floor_db: -60.0,
            headroom_db: 0.0,
        }
    }

    #[test]
    fn the_plot_maps_its_axis_back_and_forth() {
        let plot = strip();
        for hz in [50.0, 100.0, 1_000.0, 6_400.0, 20_000.0] {
            let x = plot.x_of(hz);
            assert!((plot.hz_at(x) - hz).abs() / hz < 0.01, "{hz} Hz");
        }
        // A decade is a fixed distance on a log axis, wherever it is.
        let low = plot.x_of(1_000.0) - plot.x_of(100.0);
        let high = plot.x_of(20_000.0) - plot.x_of(2_000.0);
        assert!(
            (low - high).abs() < 1.0,
            "the decades are not even: {low} vs {high}"
        );
        // What is off the ends lands on them instead of beyond, and what is
        // under the floor lands on the floor line and no further.
        assert_eq!(plot.x_of(5.0), plot.left);
        assert_eq!(plot.x_of(90_000.0), plot.right);
        assert_eq!(plot.y_of(0.0), plot.top);
        assert_eq!(plot.y_of(-60.0), plot.bottom);
        assert_eq!(plot.y_of(-400.0), plot.bottom);
        assert!(plot.y_of(-40.0) > plot.y_of(-50.0));
    }

    #[test]
    fn headroom_raises_the_frame_over_full_scale() {
        // A strip lifted twenty-four decibels over zero, as a wah's boosted
        // resonance asks for: the top now stands at +24, the zero line sits
        // inside the frame as a line among the grid — and a floor that has
        // kept its place keeps the whole span honest, so what used to run
        // off the top is drawn where it really stands.
        let plot = Plot {
            headroom_db: 24.0,
            ..strip()
        };
        assert_eq!(plot.y_of(24.0), plot.top);
        assert_eq!(plot.y_of(-60.0), plot.bottom, "the floor did not move");
        // Zero of eighty-four above a floor of minus sixty is five-sevenths
        // of the way up a span raised from sixty to eighty-four.
        let t = (0.0 - plot.floor_db) / (plot.headroom_db - plot.floor_db);
        assert!(
            (plot.y_of(0.0) - (plot.bottom + t * (plot.top - plot.bottom))).abs() < 1e-5,
            "the zero line does not stand where the span puts it"
        );
        assert!(plot.y_of(0.0) < plot.top, "zero stands under the top");
        assert!(plot.y_of(12.0) > plot.y_of(0.0), "the band reads upward");
        // What is over the raised top still lands on it and no beyond.
        assert_eq!(plot.y_of(600.0), plot.top);
        assert_eq!(plot.y_of(-400.0), plot.bottom);
    }

    #[test]
    fn the_axis_names_its_decades_and_stops_at_its_ends() {
        let minors = axis_minors();
        assert!(
            minors
                .iter()
                .all(|(hz, _)| *hz >= spectrum::FLO && *hz <= spectrum::FHI),
            "a minor stands outside the axis it labels"
        );
        for pair in minors.windows(2) {
            assert!(pair[0].0 < pair[1].0, "the minors are not in order");
        }
        let steps: Vec<f32> = minors
            .iter()
            .filter(|(_, step)| *step)
            .map(|(hz, _)| *hz)
            .collect();
        assert_eq!(steps, [100.0, 1_000.0, 10_000.0, 20_000.0]);
    }

    #[test]
    fn a_minor_gives_way_to_a_step_and_two_numerals_never_share_pixels() {
        // Hand-built: one minor pressed against a step's word — the minor's
        // own centre inside the step's numeral. The rule says the minor
        // goes, never the other way round.
        let pad = 6.0;
        let marks = vec![(0.0, 20.0, false), (15.0, 24.0, true)];
        let printed = printable(&marks, (-100.0, 100.0), pad);
        // The minor at x 0 spans -10..10 and the step at 15 spans 3..27:
        // they overlap, and the reference point keeps its ground.
        assert_eq!(printed, vec![(1, 15.0)], "the minor survived its step");

        // And on a frame the width of a real panel's strip: the four
        // reference points carry their names, and no two printed words
        // share pixels. (A 240 px frame legitimately loses decades to the
        // rule — lines are what the dense part of the axis is read by.)
        let plot = Plot {
            left: -300.0,
            right: 300.0,
            ..strip()
        };
        let marks: Vec<(f32, f32, bool)> = axis_minors()
            .iter()
            .map(|(hz, step)| (plot.x_of(*hz), hz_caption(*hz).len() as f32 * 8.0, *step))
            .collect();
        let printed = printable(&marks, (plot.left, plot.right), 6.0);
        let steps: Vec<f32> = printed
            .iter()
            .filter(|(i, _)| marks[*i].2)
            .map(|(i, _)| axis_minors()[*i].0)
            .collect();
        assert_eq!(steps, [100.0, 1_000.0, 10_000.0, 20_000.0]);
        for pair in printed.windows(2) {
            let (a, b) = (marks[pair[0].0].1, marks[pair[1].0].1);
            assert!(
                pair[1].1 - b * 0.5 >= pair[0].1 + a * 0.5 - 1e-3,
                "two numerals share pixels at this width"
            );
        }
    }

    #[test]
    fn the_caption_prints_the_escutcheon_form() {
        assert_eq!(hz_caption(50.0), "50");
        assert_eq!(hz_caption(100.0), "100");
        assert_eq!(hz_caption(1_000.0), "1k");
        assert_eq!(hz_caption(1_600.0), "1.6k");
        assert_eq!(hz_caption(20_000.0), "20k");
    }
}
