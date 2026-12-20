//! The equaliser's editor: seven faders over the band ladder, the output trim
//! standing apart at the end of the row, and a spectrum analyser under both.
//!
//! The layout is drawn in frost's window space: the origin sits at the
//! window's centre and the y axis points up, so hit tests compare against
//! `Context::mouse_position` in the same coordinates and nothing is ever
//! negated.
//!
//! Two things about this view are worth saying where they are used. A fader is
//! a *position*, not a relative control: press anywhere on a rail and the cap
//! goes where the pointer is, because that is what a fader on a machine does
//! and a graphic equaliser whose faders drift under your hand is a lie about
//! the panel. And the analyser is a guest here, not a tenant: the transforms
//! run on this thread, from the ring the audio thread fills, so a 32 k window
//! may take as long as it likes and the audio is none the worse for it. When
//! the spectrum switch says `off` this view stops asking for samples and
//! `process()` stops making them — the counters on both sides agree that
//! nothing was computed, and A-4 records why the picture is drawn from maxima
//! rather than from an average.
use crate::dsp::{self, BANDS, MAX_DB, Scope, Tap};
use crate::spectrum::{self, Analyser, FftSize, Slot, Style};
use crate::{EqParams, EqSharedState};
use crossbeam::atomic::AtomicCell;
use frost::{Color, Context, Process, Scene, SceneNode, Shape};
use nice_common::chord::Chords;
use nice_common::history::buttons::{Ink, Pair};
use nice_common::history::{Command, Direction, History};
use nice_common::meter::PeakMeter;
use nice_plug::context::gui::GuiContext;
use nice_plug::prelude::{FloatParam, IntParam};
use nice_plugin::controls;
use rtrb::Consumer;
use std::sync::Arc;
use std::sync::atomic::Ordering;

#[cfg(feature = "standalone")]
use crate::settings::{EqPreferences, Settings};
#[cfg(feature = "standalone")]
use nice_common::ui::{AudioPanel, Event};

/// The heaviest cut the embedded font has: `FiraCode-VariableFont_wght.ttf`
/// carries a single `wght` axis spanning 300..700, so 700 is as black as it
/// gets.
const TEXT_WEIGHT: f32 = 700.0;

/// How close together two presses of one rail have to be to count as one
/// double-click: long enough for a hand that clicked twice, short enough that a player
/// who came back to a fader after thinking about it is starting again. The same
/// window the rack gives its trim corners, for the same gesture.
const DOUBLE_CLICK_MS: std::time::Duration = std::time::Duration::from_millis(350);

/// Samples the view is willing to work through in one frame after a stall.
/// More than this and the newest window is what matters, so the head of the
/// queue is dropped rather than analysed: an equaliser that spends two thirds
/// of a second catching up on audio nobody can still hear is measuring the
/// past.
const MAX_DRAIN: usize = 32_768;

// The palette collects the colours now; the names here are the ones the panel
// grew up with, each bound to the role it was always drawing. Even the
// analyser's own world is a pair of roles — `GRID` and `PLOT` exist because a
// light skin must lighten the hairlines and lift the floor like anything else.
const BG: Color = nice_common::style::STAGE;
/// The face of every cap, plate and button.
const PANEL: Color = nice_common::style::PANEL;
/// The groove a cap travels in.
const BORE: Color = nice_common::style::BORE;
/// The house green: the input, and everything that is where the player left
/// it.
const GREEN: Color = nice_common::style::GREEN;
/// The house amber: the output, a grabbed control, a held peak.
const AMBER: Color = nice_common::style::AMBER;
const RED: Color = nice_common::style::RED;
const TEXT: Color = nice_common::style::TEXT;
const MUTED: Color = nice_common::style::MUTED;
/// The grid's own ink: the dB lines across the analyser, the decade steps of
/// its frequency axis, and — at half of it, which is all `Color` has for
/// faintness — the minors between them.
const GRID: Color = nice_common::style::GRID;
/// The canvas every layout number on this panel is drawn against: the default
/// window, the aspect the window is locked to, and the denominator of `fit`
/// are all this one rectangle (nice-tuner's arrangement — proportions live in
/// one place so a layout change moves the window with the drawing instead of
/// letterboxing it).
pub(crate) const DESIGN_W: f32 = 900.0;
pub(crate) const DESIGN_H: f32 = 560.0;
/// The smallest `fit` this panel draws at: `MIN_SIZE`'s readability floor on
/// the design canvas — the tuner's `FIT_MIN`, the same derivation.
const FIT_MIN: f32 = crate::MIN_SIZE.width / DESIGN_W;

/// How the corner's chrome — the two arrows and the cog — scales at a given
/// `fit`. The tuner's toolbar law: the family's constants, a 28 px glyph on
/// a 42 px pitch, are the *minimum* window's size, because the rack drew
/// that corner once and the plugins inherited it as fixed pixels, the one
/// part of the face that ignored a resize and drifted from the chrome that
/// did not. Past the minimum the corner grows with the window like every
/// fit-scaled number on the panel, keeping one proportion of itself at every
/// size. Floored at 1.0: a panel that somehow finds itself under the minimum
/// keeps the family size rather than shrinking below it.
fn icon_scale(fit: f32) -> f32 {
    (fit / FIT_MIN).max(1.0)
}

/// The body size every numeral on this panel is set in: the sliders' own
/// captions, the picture's dBFS column, the frequencies under the picture, and
/// the row's ±15 scale. One numeral size down the panel is the reason the two
/// scales on its left hand edge read as one column instead of two arguments.
/// A fader's live level above its cap is the one number set smaller, because
/// it is a reading rather than a place.
const NUMERAL_SIZE: f32 = 12.0;
/// The bottom of the picture, which is not the bottom of the measurement.
/// The analyser's own floor is `spectrum::FLOOR_DB`, twelve decibels lower, and
/// stays there: it is a statement about what the transform can resolve. This is
/// a statement about the frame, and it is where the dB grid ends. Until now the
/// frame ran a seventh of its height below its own lowest named line, so the
/// last part of the picture had neither a line nor a number and could not be
/// read against anything.
const VIEW_FLOOR_DB: f32 = -72.0;
/// The column the picture's dBFS numerals stand in, measured from the window's
/// left edge to the picture's frame. Three numerals of [`NUMERAL_SIZE`], a pad
/// to the frame and a pad to the window: the frequency axis gives up the same
/// margin at its right hand end, and the row's ±15 scale stands in this column
/// too, which is what keeps it off the first fader at every window size.
const GUTTER: f32 = 34.0;
/// The marks every slider is read against, in decibels, drawn beside its rail.
/// Zero first among them in weight — the datum of the whole row — with two steps
/// either side, and every mark strictly inside the travel's ends so that none of
/// them stands where the ±15 numerals already do. Six decibels because it is a
/// step a player reads a gain by and a third of the way to the top of the range;
/// twelve because it is two of them and still not the end.
const RULER_DB: [f32; 5] = [-12.0, -6.0, 0.0, 6.0, 12.0];

/// One column of the panel: the seven bands, low on the left, and the output
/// trim standing apart from them. `BANDS` is the split — everything below it
/// is a band of the ladder, the rest is the box's own level.
const COLUMNS: usize = BANDS + 1;

/// The ids the host sees the seven faders under. The same strings name the
/// faders in a saved preset's picture, so a preset's `band_1600` and an
/// automation lane's `band_1600` can only ever mean one thing.
const BAND_IDS: [&str; BANDS] = [
    "band_100",
    "band_200",
    "band_400",
    "band_800",
    "band_1600",
    "band_3200",
    "band_6400",
];

/// Which column is which control. The bands are positions in the ladder so the
/// labels come from the ladder itself; a second mode with different frequencies
/// therefore renames its own faders without this file being told.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fader {
    Band(usize),
    Out,
}

impl Fader {
    const ALL: [Fader; COLUMNS] = {
        let mut list = [Fader::Out; COLUMNS];
        let mut index = 0;
        while index < BANDS {
            list[index] = Fader::Band(index);
            index += 1;
        }
        list
    };

    fn param(self, params: &EqParams) -> &FloatParam {
        match self {
            Fader::Band(index) => params.band(index),
            Fader::Out => &params.gain_db,
        }
    }

    fn cell(self, shared: &EqSharedState) -> &AtomicCell<f32> {
        match self {
            Fader::Band(index) => shared.band(index),
            Fader::Out => &shared.gain_db,
        }
    }

    /// What the panel prints under the rail: the frequency the machine prints
    /// on its escutcheon, `1.6k` for a band at 1 600 hertz, and `OUT` for the
    /// trim, which belongs to no band.
    fn label(self, params: &EqParams) -> String {
        match self {
            Fader::Out => "OUT".to_string(),
            Fader::Band(index) => {
                hz_caption(dsp::Mode::from_param(params.mode.value()).bands()[index].hz)
            }
        }
    }

    fn tip(self) -> &'static str {
        match self {
            Fader::Band(_) => {
                "This band's gain — drag the rail, wheel for half dB, double-click for zero"
            }
            Fader::Out => "Output level after the seven bands — double-click for zero",
        }
    }

    /// The id the host sees this fader under — and so does a saved
    /// preset, which spells its picture the way an automation lane
    /// spells its moves.
    fn id(self) -> &'static str {
        match self {
            Fader::Out => "gain_db",
            Fader::Band(index) => BAND_IDS[index],
        }
    }
}

/// What the panel prints for a frequency: the way the machine prints it on its
/// escutcheon, `1.6k` for a band at 1 600 hertz. One formatter, because the
/// caption under a rail and the numeral on the axis below it are one frequency
/// and must not be spelled two ways.
fn hz_caption(hz: f32) -> String {
    if hz >= 1_000.0 {
        format!("{:.1}k", hz / 1_000.0).replace(".0k", "k")
    } else {
        format!("{hz:.0}")
    }
}

/// The four stepped settings of the analyser and the one of the ladder. Each
/// one is a switch on the machine, and each one is drawn as the segments it
/// has, because a player should be able to see how many positions there are
/// without clicking through them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Setting {
    Mode,
    Scope,
    Tap,
    Style,
    Size,
}

impl Setting {
    const ALL: [Setting; 5] = [
        Setting::Mode,
        Setting::Scope,
        Setting::Tap,
        Setting::Style,
        Setting::Size,
    ];

    fn caption(self) -> &'static str {
        match self {
            Setting::Mode => "MODE",
            Setting::Scope => "SPECTRUM",
            Setting::Tap => "SOURCE",
            Setting::Style => "VIEW",
            Setting::Size => "WINDOW",
        }
    }

    /// The id the host sees this switch under, and a preset its picture.
    fn id(self) -> &'static str {
        match self {
            Setting::Mode => "mode",
            Setting::Scope => "scope",
            Setting::Tap => "tap",
            Setting::Style => "style",
            Setting::Size => "size",
        }
    }

    fn tip(self) -> &'static str {
        match self {
            Setting::Mode => "Which band ladder the faders stand on",
            Setting::Scope => {
                "OFF computes nothing, TOP draws the selected window, ALL overlays all six"
            }
            Setting::Tap => "Which end of the box is measured: in green, out in amber",
            Setting::Style => "Bars, or the same maxima joined into a curve",
            Setting::Size => {
                "Transform length: longer means finer frequency, coarser time — click the plot"
            }
        }
    }

    /// The host's names for the positions, in the order the parameter's
    /// integers run: the same list the parameter was built from, so a position
    /// cannot exist on the panel and not in the automation.
    fn positions(self) -> &'static [&'static str] {
        match self {
            Setting::Mode => crate::MODE_LABELS,
            Setting::Scope => crate::SCOPE_LABELS,
            Setting::Tap => crate::TAP_LABELS,
            Setting::Style => crate::STYLE_LABELS,
            Setting::Size => crate::SIZE_LABELS,
        }
    }

    fn param<'a>(&self, params: &'a EqParams) -> &'a IntParam {
        match self {
            Setting::Mode => &params.mode,
            Setting::Scope => &params.scope,
            Setting::Tap => &params.tap,
            Setting::Style => &params.style,
            Setting::Size => &params.size,
        }
    }

    fn cell<'a>(&self, shared: &'a EqSharedState) -> &'a AtomicCell<i32> {
        match self {
            Setting::Mode => &shared.mode,
            Setting::Scope => &shared.scope,
            Setting::Tap => &shared.tap,
            Setting::Style => &shared.style,
            Setting::Size => &shared.size,
        }
    }

    /// The first and last integer this switch's parameter accepts.
    fn bounds(self, params: &EqParams) -> (i32, i32) {
        controls::int_bounds(self.param(params))
    }

    /// The name of the position a value is on, clamped because a hand-edited
    /// settings file may hold anything.
    fn readout(self, params: &EqParams, value: i32) -> String {
        let (min, max) = self.bounds(params);
        let index = (value.clamp(min, max) - min) as usize;
        self.positions()
            .get(index)
            .copied()
            .unwrap_or("?")
            .to_string()
    }
}

/// One thing the operator did to one control, in the two values that describe
/// it: what the control held before, and what it holds now.
///
/// Both are carried, and neither is looked up at replay time, because the world
/// the step returns to may have moved on: a step can be walked a hundred frames
/// later, after automation has touched the same parameter, or after the
/// preferences have been reloaded, and a step that had to ask what used to be
/// there would find out too late that nothing remembers. This is the rule
/// [`nice_common::history`] is built on; what lives here is only this panel's
/// vocabulary and the one difference between its two kinds of act.
///
/// A rail is a continuous thing — a drag is one act however many frames the
/// pointer took — so a [`Step::Gain`] names the act it belongs to and the stack
/// folds the frames of one drag into one step to take back. A switch has
/// positions and no travel: every click is an act of its own, and every step
/// back walks one position, which is why [`Step::Switch`] names nothing.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Step {
    Gain {
        fader: Fader,
        from: f32,
        to: f32,
    },
    Switch {
        setting: Setting,
        from: i32,
        to: i32,
    },
}

impl Step {
    /// Which of the panel's columns a rail stands in — the one number the stack
    /// folds a run of writes onto, so that the number is looked up in one place
    /// and cannot drift from the rail it names. The bands by their rail, the
    /// output trim last of them.
    ///
    /// A switch has no column, and that is the whole reason there is no step in
    /// the signature to take one from: [`Step::gesture`] gives a switch no number
    /// at all, and a number invented here for a click would name an act-group
    /// that nothing folds on — or worse, borrow a band's number and let a click
    /// be taken for a drag.
    fn column(fader: Fader) -> u64 {
        match fader {
            Fader::Band(index) => index as u64,
            Fader::Out => COLUMNS as u64 - 1,
        }
    }
}

impl Command for Step {
    fn label(&self) -> String {
        match self {
            // The frequency a band stands on belongs to the mode, and a label
            // has no business reaching into the machine to ask, so a band says
            // which of the seven it is. The rail itself prints the frequency.
            Step::Gain { fader, to, .. } => format!(
                "{} {to:+.1} dB",
                match fader {
                    Fader::Out => "OUT".to_string(),
                    Fader::Band(index) => format!("BAND {}", index + 1),
                }
            ),
            Step::Switch { setting, to, .. } => format!(
                "{} {}",
                setting.caption(),
                setting
                    .positions()
                    .get(*to as usize)
                    .copied()
                    .unwrap_or("?")
            ),
        }
    }

    fn gesture(&self) -> Option<(u8, u64, u64)> {
        match self {
            Step::Gain { fader, .. } => Some((0, Self::column(*fader), 0)),
            Step::Switch { .. } => None,
        }
    }

    fn fold(&mut self, later: &Self) {
        match (self, later) {
            (Step::Gain { to, .. }, Step::Gain { to: last, .. }) => *to = *last,
            (Step::Switch { to, .. }, Step::Switch { to: last, .. }) => *to = *last,
            _ => {}
        }
    }

    fn is_void(&self) -> bool {
        match self {
            Step::Gain { from, to, .. } => from == to,
            Step::Switch { from, to, .. } => from == to,
        }
    }
}

/// A frequency the way a player says it: `340 Hz`, `4.2 kHz`.
fn format_hz(value: f32) -> String {
    if value.abs() >= 1_000.0 {
        format!("{:.1} kHz", value / 1_000.0)
    } else {
        format!("{value:.0} Hz")
    }
}

/// What the pointer is on, so hovering and tooltips speak one vocabulary.
#[derive(Clone, Copy, PartialEq)]
enum Hover {
    Fader(Fader),
    Setting(Setting),
    /// The analyser's window: a click steps its length, which is the way the
    /// request for this panel asked for it to be changed.
    Plot,
    Cog,
}

/// What the left button is dragging, if it is dragging anything. Only faders
/// drag: a switch has positions and no travel.
#[derive(Clone, Copy, PartialEq)]
enum Drag {
    Fader(Fader),
}

/// Which rail the last press landed on and when, which is all a double-click can
/// be made of: this editor is handed presses, never a double-click event, and the
/// first press of a pair is already busy grabbing the rail. The rack counts its
/// trim corners' presses the same way and with the same window, so a player who
/// has reset a gain there meets the same feel here.
#[derive(Default)]
struct RailClick {
    previous: Option<(Fader, std::time::Instant)>,
}

impl RailClick {
    /// Take a press on `fader` at `time` and say whether it is the second of a
    /// pair. A press that completes a pair is not remembered, so a third click
    /// begins a new pair instead of continuing the one it just closed.
    fn press(&mut self, fader: Fader, time: std::time::Instant) -> bool {
        let previous = self.previous.take();
        if previous.is_some_and(|(last, at)| {
            last == fader
                && time
                    .checked_duration_since(at)
                    .is_some_and(|elapsed| elapsed <= DOUBLE_CLICK_MS)
        }) {
            true
        } else {
            self.previous = Some((fader, time));
            false
        }
    }
}

/// Where one row of faders lives this frame, shared between the drawing and
/// the hit testing so the two can never drift apart.
struct Rails {
    /// Centre x of each column: the seven bands stand at the x their frequency
    /// has on the analyser's axis, the last is the output trim at the end of it.
    x: [f32; COLUMNS],
    /// The travel's ends, in window space: the cap's centre stops here at each
    /// end of the range, so the cap never covers the column's caption.
    top: f32,
    bottom: f32,
    /// Half the width of a grabbed column's invisible hit strip, and of the
    /// visible rail and cap.
    strip_half: f32,
    rail_half: f32,
    cap_half_width: f32,
    cap_half_height: f32,
}

impl Rails {
    /// The y a fader's cap sits at. The range is symmetric, so the middle of
    /// the travel is 0 dB — the one number on this panel that is the same for
    /// every band and does not have to be looked up.
    fn y_of(&self, db: f32) -> f32 {
        let t = (db + MAX_DB) / (2.0 * MAX_DB);
        self.bottom + t.clamp(0.0, 1.0) * (self.top - self.bottom)
    }

    /// The level for a pointer y, clamped because a drag may leave the rail's
    /// ends and is expected to stop at them, not wrap.
    fn db_at(&self, y: f32) -> f32 {
        let t = ((y - self.bottom) / (self.top - self.bottom)).clamp(0.0, 1.0);
        -MAX_DB + t * 2.0 * MAX_DB
    }

    fn contains(&self, index: usize, x: f32, y: f32) -> bool {
        (x - self.x[index]).abs() <= self.strip_half
            && y >= self.bottom - 10.0
            && y <= self.top + 10.0
    }
}

/// The analyser's frame: the decades across, the decibels down. Everything
/// about the picture — gridlines, curves, the pointer's frequency — comes off
/// these four numbers, so the axis and the hit test are the same statement.
struct Plot {
    left: f32,
    right: f32,
    top: f32,
    bottom: f32,
    /// The x that the picture's dBFS numerals end on, right-aligned, and with
    /// them the row's ±15 scale: one column of numbers down the panel's left
    /// hand side, a pad outside the frame. Both scales are drawn from here, so
    /// they cannot drift into two columns.
    scale_x: f32,
}

impl Plot {
    fn width(&self) -> f32 {
        (self.right - self.left).max(1.0)
    }

    /// The x for a frequency, on the log axis the analyser was reduced on.
    fn x_of(&self, hz: f32) -> f32 {
        spectrum::hz_to_x(hz, self.left, self.width())
    }

    /// The frequency under a pointer x.
    fn hz_at(&self, x: f32) -> f32 {
        spectrum::x_to_hz(x, self.left, self.width())
    }

    /// The y for a level in dBFS: the top of the frame is full scale and the
    /// bottom is the picture's own floor, [`VIEW_FLOOR_DB`]. Anything under it
    /// is drawn on the floor line, which is what a capped view means: the
    /// analyser still measures twelve decibels deeper, and the picture says so
    /// by having no room for it.
    fn y_of(&self, db: f32) -> f32 {
        let t = (db - VIEW_FLOOR_DB) / (0.0 - VIEW_FLOOR_DB);
        self.bottom + t.clamp(0.0, 1.0) * (self.top - self.bottom)
    }

    fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.left && x <= self.right && y >= self.bottom && y <= self.top
    }

    /// One value per horizontal pixel of the frame: the reduction the
    /// analyser offers is per column, and a column per pixel is what makes the
    /// interpolated view a curve rather than a fence.
    fn columns(&self) -> usize {
        (self.width().ceil() as usize).clamp(8, 2_048)
    }
}

/// The frequencies the analyser's axis has something to say about between its
/// ends: every minor of every decade the frame spans — 50 … 90 Hz, then 100 …
/// 900, 1 k … 9 k, and 10 k with 20 k at the top of the last one. The second
/// field marks a decade's own step (100, 1 k, 10 k) and the axis's top: the
/// reference points every other numeral is read against. Twenty-five of them,
/// because the axis begins at 50 Hz: the decades of tens start whole, at 100.
fn axis_minors() -> Vec<(f32, bool)> {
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
fn printable(marks: &[(f32, f32, bool)], frame: (f32, f32), pad: f32) -> Vec<(usize, f32)> {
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
struct AxisCache {
    key: Option<[u32; 3]>,
    marks: Vec<(f32, f32, bool)>,
    captions: Vec<String>,
    printed: Vec<(usize, f32)>,
    decibels: Vec<(f32, String, f32)>,
}
impl AxisCache {
    /// `measure` answers at the panel's design sizes — the `fit_width` law —
    /// so the marks, the printed row and the numerals carry `fit` from
    /// measurements that never step: a dragged window rescales them instead
    /// of re-popping them at every raster crossing.
    fn update(&mut self, plot: &Plot, fit: f32, mut measure: impl FnMut(&str) -> f32) {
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
        for level in [0.0, -24.0, -48.0, -72.0] {
            let caption = format!("{level:.0}");
            let width = measure(&caption);
            self.decibels.push((level, caption, width));
        }
        self.key = Some(key);
    }
}

/// The two meters along the bottom edge of the panel, one at each end of it,
/// so the row reads in the direction the signal travels: what came in under the
/// left hand, what this panel sends on under the right.
struct Meters {
    /// The bar's own y. A `PeakMeter` draws its numerals on the house row,
    /// 16 * `fit` below this, and its ticks 4 * `fit` above, which is what
    /// sets the band it lives in.
    y: f32,
    /// Half a bar, the same for both so the pair reads on one scale. Wide on
    /// purpose: the scale prints a numeral at every 6 dB across the bar, at a
    /// spacing of a quarter of it, so a bar much under a hundred pixels sets its
    /// own numbers shoulder to shoulder.
    half: f32,
    /// From a label to the bar it labels, from the label's centre to the bar's
    /// left end. A label stands level with the bar, and the scale's numerals run
    /// on their own line centred on the house row below it, so what the gap has
    /// to clear is the word's own ink, not the numbers.
    label_gap: f32,
    /// The centre of each bar.
    input: f32,
    output: f32,
}

/// Where everything goes, derived once from the window size. The drawing, the
/// hit tests and the tests all read this one derivation, so what can be clicked
/// is what was drawn and neither can drift from the other: the row gets a fixed
/// share of what the title leaves and the plot the rest, because seven faders
/// need a travel and a spectrum needs a decade-and-a-half of axis. The rails
/// take their x from the plot's own axis rather than from a pitch of their own,
/// which is the one reason the two can never disagree about where 400 Hz is.
struct Layout {
    fit: f32,
    y_title: f32,
    y_labels: f32,
    y_settings: f32,
    rails: Rails,
    plot: Plot,
    meters: Meters,
}

impl Layout {
    /// `bands` is the ladder the mode selects. Nothing here picks a pitch for
    /// the row: a band's rail stands at the x its frequency has on the
    /// analyser's axis, so the rail, the caption under it and the bump behind
    /// it are one claim about one frequency.
    fn new(w: f32, h: f32, bands: &[dsp::Band; BANDS]) -> Self {
        // The face scales with its window in both directions, the tuner's
        // law: below the design canvas the type thins toward the minimum's
        // floor, above it everything sized in fit units — every font first
        // among them — grows with the glass instead of drowning in it. The
        // 0.45 below the minimum is not a size, it is a trip wire for a
        // host that ignores the resize floor; a panel drawn there would
        // rather shrink than clip. Continuous scales are what the caches
        // expect: the engine shapes and bakes at whole-pixel raster sizes
        // (`canvas::text_width`'s rounding), so a drag mints a glyph atlas
        // per pixel crossed, not per frame, and `AxisCache` below carries
        // the scale in its key beside the answers it caches.
        let fit = (w / DESIGN_W).min(h / DESIGN_H).max(0.45);
        let title_h = 44.0 * fit;
        let label_h = 20.0 * fit;
        let settings_h = 30.0 * fit;
        let pad = 14.0 * fit;
        let y_title = h / 2.0 - 26.0 * fit;
        let available = (h - title_h - label_h - settings_h - 2.0 * pad).max(120.0 * fit);
        // The frequency numerals stand under the picture now rather than inside
        // it, so the band they need comes off the faders' share and not off the
        // picture's. A fader's travel is a proportion the hand reads off the caps
        // and the panel's own marks are 5 dB apart, so twenty-six pixels of it is
        // four fifths of one mark; twenty-six pixels off the picture would be a
        // sixth of its decibel range, which is the difference between a shorter
        // throw and a scale that cannot be printed.
        let axis_band = 26.0 * fit;
        let fader_h = available * 0.56 - axis_band;
        let plot_h = available - fader_h;
        let rails_top = h / 2.0 - title_h;
        let rails_bottom = rails_top - fader_h;
        let y_labels = rails_bottom - label_h * 0.6;
        let y_settings = y_labels - settings_h * 0.7;
        // The meters take a band along the bottom edge, and the band comes off
        // the analyser rather than off the faders: a meter is read at a glance
        // and a few pixels of axis off a picture is nothing, while a fader's
        // travel is what the ear aims with. Inside the band the bar sits 20 *
        // fit below its top, which is the 4 * fit of ticks it draws above itself
        // and nothing else; the numerals, on the house row 16 * fit under the
        // bar, then stand 12 * fit clear of the bottom edge. The axis's own
        // numerals take the band above this one, so the picture's floor is
        // `axis_band` clear of the meters' ticks and the two lines of small
        // type never share a row.
        let meter_band = 48.0 * fit;
        // Wide, because the scale prints a numeral at every 6 dB across the
        // bar: a narrower one puts those nine numbers shoulder to shoulder.
        let meter_half = (w * 0.17).min(240.0 * fit);
        // Far enough left of its bar that the word is not sitting on it.
        let meter_label_gap = 20.0 * fit;
        let plot_top = y_settings - settings_h * 0.6;
        // The frame begins inside the gutter, because the decibels are printed
        // outside it now. The right hand inset is what it always was: the trim
        // stands one strip inside the frame and the output meter is flush with
        // it, so the row and the picture still end at one place.
        let left = -w / 2.0 + GUTTER * fit;
        let plot = Plot {
            left,
            right: w / 2.0 - 26.0 * fit,
            top: plot_top,
            bottom: (plot_top - plot_h).max(-h / 2.0 + meter_band + axis_band),
            scale_x: left - 6.0 * fit,
        };
        // The rails stand on that axis, which is the whole of the alignment: a
        // rail sits over the frequencies it moves, and the space to the left of
        // 100 Hz is empty because nothing here can touch it.
        let mut x = [0.0; COLUMNS];
        for (index, band) in bands.iter().enumerate() {
            x[index] = plot.x_of(band.hz);
        }
        // The tightest gap between two neighbouring bands is what sizes a
        // column's hit strip: a strip reaching past half a gap would answer a
        // pointer aimed at the column beside it.
        let octave = (1..BANDS)
            .map(|index| x[index] - x[index - 1])
            .fold(f32::MAX, f32::min);
        let mut strip_half = (octave * 0.42).clamp(10.0 * fit, 40.0 * fit);
        // The trim has no frequency to stand at, so it takes the right hand end
        // of the axis its level comes out of, standing one strip inside the
        // analyser's frame so that the row ends where the picture does.
        x[BANDS] = plot.right - strip_half;
        // A band standing near the end of the axis would leave the trim less
        // room than half an octave, and two overlapping strips are two strips
        // no pointer can choose between.
        strip_half = strip_half.min((x[BANDS] - x[BANDS - 1]) * 0.42);
        // The cap rides inside its own strip and stops growing with it.
        let cap_half_width = (octave * 0.34).min(16.0 * fit).min(strip_half);
        Self {
            fit,
            y_title,
            y_labels,
            y_settings,
            rails: Rails {
                x,
                top: rails_top - pad,
                bottom: rails_bottom + pad,
                strip_half,
                rail_half: 2.5 * fit,
                cap_half_width,
                cap_half_height: 8.0 * fit,
            },
            plot,
            meters: Meters {
                y: -h / 2.0 + meter_band - 20.0 * fit,
                half: meter_half,
                label_gap: meter_label_gap,
                // The input's label stands a hand's width inside the left edge
                // and its bar begins a `label_gap` further on; the output's bar
                // is flush with the plot's right edge, so the two ends of the
                // row line up with the picture above them.
                input: -w / 2.0 + 24.0 * fit + meter_label_gap + meter_half,
                output: w / 2.0 - 26.0 * fit - meter_half,
            },
        }
    }
}

pub struct EqUi {
    shared: Arc<EqSharedState>,
    font: Arc<[u8]>,
    icon_font: Arc<[u8]>,
    /// The plugin's parameters, and the host's setter when there is a host.
    /// The parameters arrive for every window — their ranges shape every drag
    /// and readout — and the setter only arrives in a host, the one place
    /// where writing through it means anything.
    params: Option<Arc<EqParams>>,
    context: Option<GuiContext>,
    input_meter: PeakMeter,
    output_meter: PeakMeter,
    was_down: bool,
    replay_pointer: nice_common::chord::ReplayPointer,
    drag: Option<Drag>,
    /// The pointer coordinate and parameter value at the moment a drag grabbed:
    /// the value is what an absolute drag writes and what a Shifted fine move
    /// counts from, so nothing jumps however the fader was last set.
    drag_anchor: f32,
    drag_start: f32,
    hovered: Option<Hover>,
    /// What the current press started on. A release over the same thing is a
    /// click; a release anywhere else was a drag that wandered off.
    armed: Option<Hover>,
    /// The presses this window has seen on its rails, for the double click that
    /// puts one back to zero.
    rail_click: RailClick,
    /// The analyser and its halves of the feed. The consumers are borrowed
    /// from the plugin for as long as this window exists and handed back on
    /// drop, so a closed editor leaves the audio thread a place to write that
    /// nobody is reading rather than a ring that grows.
    analyser: Analyser,
    axis: AxisCache,
    feed: Option<(Consumer<f32>, Consumer<f32>)>,
    /// The scratch the drawing reads: the window list, and one curve at a
    /// time. Reused every frame because a frame that allocated was the whole
    /// point of putting the transforms here instead of on the audio thread.
    sizes: [FftSize; 6],
    curve: Vec<f32>,
    /// The rate the last measurement was taken at, and the scope the last
    /// frame drew: both transitions clear the histories, because a window
    /// sampled at another rate, or filled while the view was watching, is not
    /// this picture's past.
    rate: f32,
    last_scope: Scope,
    /// What this window can take back. The stack belongs to the window and not
    /// to the plugin, because it is the hand at this window's controls that is
    /// being undone: two instances of this panel on the same parameters each
    /// undo their own work, and neither is surprised by the other.
    history: History<Step>,
    /// The chord this panel's window heard, parked there by the event thread.
    /// Shared with the window, so a panel rebuilt after a lost device starts
    /// listening on the box its operator has already been pressing.
    chords: Arc<Chords>,
    /// Whether what is being written right now came out of the history rather
    /// than out of the operator's hand. Recording is off while it is set, which
    /// is the whole of what keeps an undo from recording itself and then
    /// offering the undo of the undo as a step.
    replaying: bool,
    /// The two preset icons, their lists and the name field. The whole
    /// behaviour is the shared module's (see nice-common's presets docs),
    /// and this panel only hands it the picture and, on a save, its
    /// emptied undo stack.
    saver: nice_common::presets::Saver,
    save_hot: bool,
    load_hot: bool,
    /// A/B against the picture the panel last kept: Space walks out to it
    /// and home, Escape and Enter belong to the away leg — nice-common's
    /// presets docs own the whole behaviour.
    compare: nice_common::presets::Compare,
    was_space: bool,
    /// The preset flow's news for the caption — `Saved preset X` and its
    /// two siblings. The standalone's amber line hears the same words
    /// through [`Self::set_status`]; undo's own news keeps writing that
    /// line directly, because the caption speaks presets, not keystrokes.
    status: Option<String>,
    #[cfg(feature = "standalone")]
    settings_page: bool,
    #[cfg(feature = "standalone")]
    message: String,
    /// The settings page keeps its own button edge: the page is drawn (and the
    /// main view's bookkeeping skipped) before `was_down` is next read.
    #[cfg(feature = "standalone")]
    pressed: bool,
    #[cfg(feature = "standalone")]
    applied: Settings,
    #[cfg(feature = "standalone")]
    panel: Option<AudioPanel<EqPreferences>>,
}

impl EqUi {
    pub fn new(shared: Arc<EqSharedState>, font: Arc<[u8]>) -> Self {
        let feed = shared.take_feed();
        Self {
            shared,
            icon_font: nice_common::fonts::icon_font(),
            font,
            params: None,
            context: None,
            input_meter: PeakMeter::new(nice_common::timing::now_ms()),
            output_meter: PeakMeter::new(nice_common::timing::now_ms()),
            was_down: false,
            replay_pointer: Default::default(),
            drag: None,
            drag_anchor: 0.0,
            drag_start: 0.0,
            hovered: None,
            armed: None,
            rail_click: RailClick::default(),
            analyser: Analyser::new(),
            axis: AxisCache::default(),
            feed,
            sizes: [FftSize::DEFAULT; 6],
            curve: Vec::new(),
            rate: 0.0,
            last_scope: Scope::Off,
            history: Default::default(),
            chords: Arc::new(Chords::new()),
            replaying: false,
            saver: nice_common::presets::Saver::new("nice-eq-presets.ron"),
            save_hot: false,
            load_hot: false,
            compare: nice_common::presets::Compare::default(),
            was_space: false,
            status: None,
            #[cfg(feature = "standalone")]
            settings_page: false,
            #[cfg(feature = "standalone")]
            message: String::new(),
            #[cfg(feature = "standalone")]
            pressed: false,
            #[cfg(feature = "standalone")]
            applied: Settings::load().0,
            #[cfg(feature = "standalone")]
            panel: None,
        }
    }

    /// Receives the parameters to read their ranges and formats. Every number
    /// this view shows is read back every frame, so host automation moves the
    /// interface whether or not the user is touching it.
    pub fn set_params(&mut self, params: Arc<EqParams>) {
        self.params = Some(params);
    }

    /// Receives the host's write door on top of the parameters. Writes go
    /// through it wherever it exists; where it does not, the shared cells
    /// below are the truth and carry the writes instead.
    pub fn set_gui_context(&mut self, context: GuiContext) {
        self.context = Some(context);
    }

    /// Receives the box the window parks its `Ctrl-Z` in. The panel cannot hear
    /// the chord itself — the events come to the window, and this end only ever
    /// sees a frame — so the window hands over the mailbox and the panel reads
    /// it once a frame, at the top.
    pub fn set_chords(&mut self, chords: Arc<Chords>) {
        self.chords = chords;
    }

    fn text(&self, ctx: &mut Context, x: f32, y: f32, text: String, size: f32, color: Color) {
        ctx.text(x, y, &self.font, text, size, TEXT_WEIGHT, color, 0.5);
    }

    fn text_width(&self, ctx: &Context, text: &str, size: f32) -> f32 {
        ctx.text_width(&self.font, text, size, TEXT_WEIGHT)
    }

    /// The width `text` sets at `base` design units in a window scaled by
    /// `fit`. The engine bakes a font — glyphs and the advances between them
    /// — at the whole physical pixel nearest the size asked for
    /// (`canvas::text_width`'s rounding), which is right for ink, since
    /// 11.6 and 12.4 pixels of numeral are the same glyph, and wrong for
    /// layout: every font on this panel crosses a whole-pixel boundary at a
    /// different window size, and any position measured at the stepped size
    /// reflows against the continuous rails — the settings row and the
    /// title's mode label most of all, which is what a dragged window made
    /// jitter. So the panel measures at the design size, where the engine's
    /// shape memo answers forever and the raster is exactly `base`, and lets
    /// `fit` carry the answer like every other number. The ink still steps,
    /// half a pixel at a crossing, inside the room it scales into.
    fn fit_width(&self, ctx: &Context, text: &str, base: f32, fit: f32) -> f32 {
        self.text_width(ctx, text, base) * fit
    }

    /// Where a fader's value is authoritative: the shared cell in standalone,
    /// where the view is the only writer and nice-plug gives a parameter no
    /// public setter; the host's parameter everywhere else, where automation
    /// writes it and a paused host would leave a mirrored cell stale.
    fn fader_value(&self, params: &EqParams, fader: Fader) -> f32 {
        controls::value(
            fader.param(params),
            crate::STANDALONE_MODE.load(Ordering::Relaxed),
            || fader.cell(&self.shared).load(),
        )
    }

    fn setting_value(&self, params: &EqParams, setting: Setting) -> i32 {
        controls::value(
            setting.param(params),
            crate::STANDALONE_MODE.load(Ordering::Relaxed),
            || setting.cell(&self.shared).load(),
        )
    }

    /// A fader write: clamp through the parameter's own range, ride the host's
    /// automation door when there is one, and always leave the cell saying the
    /// same thing — in a host the next block's mirror confirms it, in
    /// standalone the cell *is* the sound. Answers with the value that was
    /// actually written, because that is the value a step has to be written
    /// down as: the one the pointer asked for may never have existed on the
    /// rail, and a step holding it would move the rail somewhere the parameter
    /// cannot go.
    fn write_fader(&mut self, params: &EqParams, fader: Fader, value: f32) -> f32 {
        self.maybe_depart(params);
        controls::write(self.context.as_ref(), fader.param(params), value, |value| {
            fader.cell(&self.shared).store(value)
        })
    }

    fn set_fader(&mut self, params: &EqParams, fader: Fader, value: f32) {
        self.maybe_depart(params);
        let from = self.fader_value(params, fader);
        let to = controls::set(self.context.as_ref(), fader.param(params), value, |value| {
            fader.cell(&self.shared).store(value)
        });
        self.record(Step::Gain { fader, from, to });
        self.save_preferences();
    }

    /// Write a step down, unless it was the history that moved the value: a step
    /// that recorded itself would leave the operator undoing an undo, and the
    /// step back they asked for would be the thing that got taken back.
    fn record(&mut self, step: Step) {
        if !self.replaying {
            self.history.record_control(step, self.drag.is_some());
        }
    }

    /// Close the active automation gesture before replay and require release
    /// before another pointer edit can start.
    fn cancel_drag(&mut self, params: &EqParams) {
        if let Some(drag) = self.drag.take()
            && let Some(context) = &self.context
        {
            match drag {
                Drag::Fader(fader) => controls::end(Some(context), fader.param(params)),
            }
        }
        self.armed = None;
        self.rail_click = RailClick::default();
        self.replay_pointer.cancel();
        self.history.break_gesture();
    }

    /// Walk one step of the history, whichever way was asked for.
    ///
    /// The tip is read, run, and only then is the stack told to move: a step the
    /// panel refused has not happened, and a stack that moved anyway would leave
    /// the operator standing one step away from the picture in front of them.
    /// Running it means the same two doors the operator's own hand uses — with
    /// recording off for the duration, so a host hears a write as a write and
    /// the walk does not write itself down.
    fn apply_history(&mut self, params: &EqParams, direction: Direction) {
        let had_drag = self.drag.is_some();
        self.cancel_drag(params);
        let Some(step) = match direction {
            Direction::Undo => self.history.undo(),
            Direction::Redo => self.history.redo(),
        }
        .copied() else {
            #[cfg(feature = "standalone")]
            if crate::STANDALONE_MODE.load(Ordering::Relaxed) {
                self.message = match direction {
                    Direction::Undo => "Nothing left to undo".into(),
                    Direction::Redo => "Nothing to redo".into(),
                };
            }
            if had_drag {
                self.save_preferences();
            }
            return;
        };
        #[cfg(feature = "standalone")]
        if crate::STANDALONE_MODE.load(Ordering::Relaxed) {
            self.message = format!("{} — {}", direction.word(), step.label());
        }
        self.replaying = true;
        match (step, direction) {
            (Step::Gain { fader, from, .. }, Direction::Undo) => {
                self.set_fader(params, fader, from)
            }
            (Step::Gain { fader, to, .. }, Direction::Redo) => self.set_fader(params, fader, to),
            (Step::Switch { setting, from, .. }, Direction::Undo) => {
                self.set_setting(params, setting, from)
            }
            (Step::Switch { setting, to, .. }, Direction::Redo) => {
                self.set_setting(params, setting, to)
            }
        }
        self.replaying = false;
        self.history.commit(direction);
    }

    /// A switch write: the same door, with the position clamped into the
    /// parameter's own range so a stale cell or a hand-edited file cannot put
    /// the analyser in a position it does not have.
    fn set_setting(&mut self, params: &EqParams, setting: Setting, position: i32) {
        self.maybe_depart(params);
        let from = self.setting_value(params, setting);
        let to = controls::set(
            self.context.as_ref(),
            setting.param(params),
            position,
            |value| setting.cell(&self.shared).store(value),
        );
        self.record(Step::Switch { setting, from, to });
        self.save_preferences();
    }

    /// The panel's whole picture, in the vocabulary a preset is written
    /// in: every fader at its plain value and every switch at its
    /// position, each under the id the host sees — and `apply_picture`
    /// below is the same vocabulary read back.
    fn capture_picture(&self, params: &EqParams) -> nice_common::presets::Values {
        let mut values: nice_common::presets::Values = Fader::ALL
            .iter()
            .map(|fader| {
                (
                    fader.id().to_owned(),
                    self.fader_value(params, *fader) as f64,
                )
            })
            .collect();
        values.extend(Setting::ALL.iter().map(|setting| {
            (
                setting.id().to_owned(),
                self.setting_value(params, *setting) as f64,
            )
        }));
        values
    }

    /// What the load list's `Default` row means on this face: every
    /// control at the place it starts from. The equaliser has one face —
    /// no second machine whose switches a reset must leave alone — so the
    /// born picture is simply a fresh plugin's: a flat ladder, a unity
    /// trim, and the analyser on the selected window only.
    fn default_picture() -> nice_common::presets::Values {
        let born = EqParams::default();
        Fader::ALL
            .iter()
            .map(|fader| (fader.id().to_owned(), fader.param(&born).value() as f64))
            .chain(
                Setting::ALL
                    .iter()
                    .map(|setting| (setting.id().to_owned(), setting.param(&born).value() as f64)),
            )
            .collect()
    }

    fn load_default(&mut self, params: &EqParams) {
        let picture = Self::default_picture();
        self.apply_picture(params, &picture);
    }

    /// What the `Default` row is worth to the player, in the few words a
    /// news line has room for. On this face the defaults are exactly how
    /// the machine was built, which is the honest thing to answer a reset
    /// with.
    fn default_tidings(&self) -> String {
        "As this machine was built".to_owned()
    }

    /// Write a whole picture in one go — a load, or either leg of the A/B
    /// comparison. Every control travels the same door an operator edit
    /// uses, so the host hears each parameter move; the panel records no
    /// undo steps for a jump across the whole board and saves its
    /// preferences once, at the end. Ids it does not own it leaves alone.
    fn apply_picture(&mut self, params: &EqParams, values: &nice_common::presets::Values) {
        self.replaying = true;
        for (id, value) in values {
            if let Some(fader) = Fader::ALL.iter().find(|fader| fader.id() == id) {
                controls::set(
                    self.context.as_ref(),
                    fader.param(params),
                    *value as f32,
                    |value| fader.cell(&self.shared).store(value),
                );
            } else if let Some(setting) = Setting::ALL.iter().find(|setting| setting.id() == id) {
                controls::set(
                    self.context.as_ref(),
                    setting.param(params),
                    *value as i32,
                    |value| setting.cell(&self.shared).store(value),
                );
            }
        }
        self.replaying = false;
        self.save_preferences();
    }

    /// The comparison's memory is the picture the panel gave up, and an
    /// edit is one of the two ways a panel gives one up: the first touch
    /// after a settle writes down the untouched picture it is walking
    /// away from, before that touch lands. Later touches in the same
    /// excursion say nothing — the picture given up was the one the first
    /// touch left — and while a remembered picture is being shown an edit
    /// belongs to that picture, which the comparison keeps on its own
    /// side of the step.
    fn maybe_depart(&mut self, params: &EqParams) {
        if self.replaying || self.compare.anchored() {
            return;
        }
        let abandoned = self.stored_preset(params);
        let values = self.capture_picture(params);
        self.compare.replaced(abandoned, values);
    }

    /// The slot name the plugin's state carries: a DAW or the rack
    /// restored it with the session, the standalone seeded it from the
    /// settings file. `None` until the first save or load — the panel
    /// belongs to no slot.
    fn stored_preset(&self, params: &EqParams) -> Option<String> {
        match params.current_preset.read() {
            Ok(name) => name.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    /// Say which slot this picture is kept under, where the host can
    /// save it.
    fn store_preset(&self, params: &EqParams, name: Option<String>) {
        match params.current_preset.write() {
            Ok(mut slot) => *slot = name,
            Err(poisoned) => *poisoned.into_inner() = name,
        }
    }

    /// The preset flow's news: to the caption on every build, and to the
    /// standalone's amber line too.
    fn set_status(&mut self, news: Option<String>) {
        #[cfg(feature = "standalone")]
        {
            self.message = news.clone().unwrap_or_default();
        }
        self.status = news;
    }

    /// The caption this panel would like, preset first and news behind
    /// it: `Bright Lift`, or `Bright Lift - Saved preset Bright Lift`,
    /// with a picture belonging to no slot under the module's live word —
    /// the family rule nice-echo keeps. `nice-plugin` reads it back
    /// through the window state's `title_suffix` (see `editor.rs`),
    /// renames the standalone's window from it, and offers the same words
    /// to a host that owns the frame instead.
    fn caption(&self) -> String {
        let name = self
            .params
            .as_ref()
            .and_then(|params| self.stored_preset(params.as_ref()))
            .unwrap_or_else(|| nice_common::presets::LIVE.to_owned());
        match &self.status {
            None => name,
            Some(news) => {
                let news: String = news.chars().take(75).collect();
                format!("{name} - {news}")
            }
        }
    }

    /// Say this panel's caption out loud, by leaving it where the window
    /// layer reads it.
    fn state_caption(&self) {
        let suffix = self.caption();
        let mut title = self.shared.window_title.lock().unwrap();
        if title.as_deref() != Some(suffix.as_str()) {
            *title = Some(suffix);
        }
    }

    /// The next (or, with `step` of `-1`, previous) position of a switch,
    /// wrapping — the way a thumb comes back round a rotary switch, and the
    /// reason the plot can be clicked forever to walk the window lengths.
    fn step_position(params: &EqParams, setting: Setting, current: i32, step: i32) -> i32 {
        let (min, max) = setting.bounds(params);
        let span = max - min + 1;
        min + (current.clamp(min, max) - min + step).rem_euclid(span)
    }

    /// Standalone persistence: what the player sets is what the next launch
    /// seeds from. The audio fields ride along untouched because this only
    /// ever reads and writes the flattened preferences half of the file.
    fn save_preferences(&mut self) {
        #[cfg(feature = "standalone")]
        if crate::STANDALONE_MODE.load(Ordering::Relaxed) {
            let shared = &self.shared;
            let mut settings = Settings::load().0;
            settings.mode = Some(shared.mode.load());
            settings.bands = Some(std::array::from_fn(|index| shared.band(index).load()));
            settings.gain_db = Some(shared.gain_db.load());
            settings.scope = Some(shared.scope.load());
            settings.tap = Some(shared.tap.load());
            settings.style = Some(shared.style.load());
            settings.fft_size = Some(shared.size.load());
            if let Some(params) = self.params.as_ref() {
                settings.current_preset = self.stored_preset(params);
            }
            if let Err(error) = settings.save() {
                self.message = error;
            }
        }
    }

    /// Take whatever the audio thread has handed over since the last frame.
    /// Both taps are drained whenever there is a feed to drain: the rings are
    /// empty unless `process()` decided this end was worth copying, so this
    /// loop costs a `slots()` call per frame when it has nothing to do.
    fn drain(&mut self) {
        let rate = self.shared.sample_rate.load();
        if rate > 0.0 && (self.rate - rate).abs() > 0.5 {
            // A rate change: every held sample was taken through a different
            // window in time, and the axis would be quietly wrong about all of
            // them.
            self.analyser.clear();
        }
        self.rate = rate;
        let Some((feed_in, feed_out)) = self.feed.as_mut() else {
            return;
        };
        const CHUNK: usize = 4_096;
        let mut buf = [0.0f32; CHUNK];
        for (slot, ring) in [(Slot::In, feed_in), (Slot::Out, feed_out)] {
            if ring.slots() > MAX_DRAIN {
                let skip = ring.slots() - MAX_DRAIN;
                for _ in 0..skip {
                    if ring.pop().is_err() {
                        break;
                    }
                }
            }
            while ring.slots() > 0 {
                let want = ring.slots().min(CHUNK);
                if ring.pop_entire_slice(&mut buf[..want]).is_err() {
                    break;
                }
                self.analyser.push(slot, &buf[..want]);
            }
        }
    }

    /// The shared audio-settings page: the same panel nice-nam, nice-tuner and
    /// the rack run, with this app's preferences flattened into it. Apply
    /// travels through the control channel to the audio owner, which resolves,
    /// opens and reports — this page only draws and asks.
    #[cfg(feature = "standalone")]
    fn draw_settings_page(&mut self, ctx: &mut Context) {
        let down = ctx.mouse_button_down(frost::MouseButton::Left);
        let clicked = down && !self.pressed;
        self.pressed = down;
        let mut panel = self.panel.take().unwrap_or_else(|| {
            let saved = Settings::load().0;
            let mut panel = AudioPanel::new(
                saved.clone(),
                self.applied.clone(),
                saved,
                !Settings::exists(),
            )
            // This app opens its device through `audio_io::open`, which is
            // where the fixed cushion's road forks: the panel may ask.
            .cushioned();
            panel.refresh();
            panel.note = (!self.message.is_empty()).then(|| self.message.clone());
            panel
        });
        panel.live_frames = Some(self.shared.buffer_frames.load(Ordering::Relaxed));
        let size = self.shared.logical_size();
        let window = nice_common::ui::window_geometry(
            [size.width, size.height],
            *self.shared.window_pos.lock().unwrap(),
            panel.draft.window,
        );
        let event = panel.process(
            ctx,
            &self.font,
            clicked,
            Vec::new(),
            window,
            crate::standalone::control::available(),
            crate::standalone::control::request,
        );
        self.applied = panel.applied.clone();
        if matches!(event, Some(Event::Back | Event::Applied)) {
            self.settings_page = false;
            self.message.clear();
        }
        self.panel = Some(panel);
    }
}

impl Drop for EqUi {
    fn drop(&mut self) {
        // The rings belong to the plugin. Handing the consumers back is what
        // lets a reopened editor find a feed instead of a plugin with nowhere
        // to write, and it is why closing a window never costs the host audio.
        if let Some(feed) = self.feed.take() {
            self.shared.put_feed(feed);
        }
    }
}

/// The scene behind the view: the same flat wash every nice plugin opens on, so
/// the editor and a screenshot of it agree on the background.
pub fn static_scene() -> Scene {
    Scene {
        root: SceneNode {
            shape: Some(Shape::Background { color: BG }),
            ..Default::default()
        },
        ..Default::default()
    }
}

impl Process for EqUi {
    fn process(&mut self, ctx: &mut Context, dt: f32) {
        // A refusal from the audio owner arrives in a slot the panel wrote
        // nothing to; it belongs to the view until the view shows it.
        #[cfg(feature = "standalone")]
        if let Some(error) = crate::standalone::control::take_error() {
            self.message = error;
            self.applied = Settings::default();
            self.panel = None;
        }
        #[cfg(feature = "standalone")]
        if crate::STANDALONE_MODE.load(Ordering::Relaxed) && self.settings_page {
            // The page owns the panel, including the chord: an ask heard here is
            // emptied out rather than kept, because a step that walked the
            // controls while the operator was choosing an audio device would
            // arrive as news when the page closed.
            self.chords.clear();
            self.draw_settings_page(ctx);
            return;
        }
        let (w, h) = ctx.size();
        let Some(params) = self.params.clone() else {
            self.text(ctx, 0.0, 0.0, "NICE EQ".into(), 24.0, MUTED);
            return;
        };
        // One step, if the operator asked for one — by the chord the window
        // heard on its event stream, or by a click on the arrows at the panel's
        // corner. A preset list, a name field or an A/B step owns the panel
        // outright: a chord spent there would spend a step of the stack the
        // excursion promised to leave untouched — and the name field owns its
        // keystrokes, chords included.
        // It runs here, above everything the frame reads, so the picture drawn
        // below is the picture after the walk. Requests are handled in event order.
        let ask = if self.saver.active() || self.compare.comparing() {
            self.chords.clear();
            None
        } else {
            self.chords.take()
        };
        let replayed = ask.is_some();
        if let Some(direction) = ask {
            self.apply_history(&params, direction);
        }
        let view = self.shared.view();
        if view.scope != self.last_scope && matches!(view.scope, Scope::Off) {
            // Switching the analyser off is a promise that nothing is being
            // computed; the histories have to go with it, or the frame after
            // the switch would still be drawing a picture from them.
            self.analyser.clear();
        }
        self.last_scope = view.scope;
        self.drain();

        // Geometry first, from the one derivation everything else reads. The
        // mode's ladder comes first of all, because the rails stand on the
        // frequencies it names.
        let ladder = dsp::Mode::from_param(self.setting_value(&params, Setting::Mode));
        let Layout {
            fit,
            y_title,
            y_labels,
            y_settings,
            rails,
            plot,
            meters,
        } = Layout::new(w, h, ladder.bands());
        // The settings row, measured rather than guessed: each group is its
        // caption and its segments, and the whole row is laid out from the
        // left of the plot so it reads as the plot's own controls.
        let segment = 17.0 * fit;
        let gap = 3.0 * fit;
        let caption_size = 11.0 * fit;
        let mut group_x = [0.0f32; Setting::ALL.len()];
        let mut group_caption_w = [0.0f32; Setting::ALL.len()];
        let mut group_strip_w = [0.0f32; Setting::ALL.len()];
        {
            let mut x = plot.left;
            for (index, setting) in Setting::ALL.iter().enumerate() {
                let caption_w = self.fit_width(ctx, setting.caption(), 11.0, fit);
                let strip_w = setting.positions().len() as f32 * segment
                    + (setting.positions().len() - 1) as f32 * gap;
                group_caption_w[index] = caption_w;
                group_strip_w[index] = strip_w;
                group_x[index] = x + caption_w + 8.0 * fit;
                x = group_x[index] + strip_w + 22.0 * fit;
            }
        }
        let cog = crate::STANDALONE_MODE.load(Ordering::Relaxed);
        let (cog_x, cog_y) = (w / 2.0 - 26.0 * fit, y_settings);
        // The corner chrome by the toolbar law: the family's fixed 28-on-42
        // is the minimum window's size and the corner grows from there, so it
        // keeps pace with the title line it stands on and the cog beside it.
        // Load/Save inherit these dimensions from the pair.
        let icons = icon_scale(fit);
        let mut arrows = Pair::toolbar(
            [
                cog_x - nice_common::fonts::TOOLBAR_ICON_PITCH * icons,
                y_title,
            ],
            Ink {
                // Where the chrome of this panel is drawn, so the arrows sit with
                // the title and not under the plates behind it.
                z: 1.0,
                ..Default::default()
            },
        );
        arrows.pitch *= icons;
        arrows.size *= icons;
        arrows.touch *= icons;

        // Meter values: the audio thread publishes linear readings and stamps
        // the frame it published one; a thread that has gone quiet (a
        // suspended host) drops the meters to silence rather than freezing
        // them lit — both rules live once in `nice_common::meter::feed`.
        let now = nice_common::timing::now_ms();
        self.shared
            .meters
            .tick(&mut self.input_meter, &mut self.output_meter, now);

        // Pointer bookkeeping: an edge on press, a delta against the same
        // frame's position for drags, hover straight from containment. The
        // preset list and its name field hold the panel exactly as a popup
        // would: nothing behind them answers a press. The module reads the
        // pointer itself from the context, so its own flows keep running.
        let mouse = if self.saver.active() {
            None
        } else {
            ctx.mouse_position()
        };
        let down = self
            .replay_pointer
            .down(ctx.mouse_button_down(frost::MouseButton::Left));
        let pressed = down && !self.was_down;
        let released = !down && self.was_down;
        if pressed {
            self.history.break_gesture();
        }
        // An arrow gets the first claim on a press: it stands where nothing else
        // is clickable, and a step taken here must not also grab the rail behind
        // it if the corner ever grows a neighbour.
        if pressed
            && let Some([mx, my]) = mouse
            && let Some(direction) = arrows.press(&self.history, [mx, my])
        {
            // Asked for, not done: the walk runs at the top of the next frame,
            // through the same door the chord uses.
            self.chords.note(direction);
        }

        // The icons answer next: the disk only while there is work to keep,
        // the folder always — there is always a picture to come back to. Both
        // open the module's list, and the module runs everything after that
        // — the naming, the file, the contract. The pointer is already
        // suppressed while a list is up, so this cannot fire into itself.
        if pressed
            && self.history.can_undo()
            && let Some(at) = mouse
            && nice_common::presets::Saver::save_hit(&arrows, at)
        {
            self.saver.open();
        } else if pressed
            && let Some(at) = mouse
            && nice_common::presets::Saver::load_hit(&arrows, at)
        {
            self.saver.open_load();
        }

        // The A/B comparison. Space walks between the live picture and the
        // one the panel last kept — by a save, a load, or the first touch
        // after a settle; Escape, while away, returns to the live one; Enter
        // settles the shown one down as current, with a load's contract: the
        // undo stack goes with the road travelled. None of the three belongs
        // to the panel while a list or a name field is up, or while a drag is
        // on its way — and a space typed into a half-named preset belongs to
        // the name, not to the comparison.
        let space = ctx.key_down(frost::KeyCode::Space);
        if !self.saver.active() && self.drag.is_none() {
            if space && !self.was_space {
                let live = self.capture_picture(&params);
                let name = self.stored_preset(&params);
                // The memory's payload can only be this panel's own tongue:
                // a snapshot written through this same door was numbers.
                if let Some(nice_common::presets::Payload::Values(values)) =
                    self.compare.toggle(name, live)
                {
                    self.apply_picture(&params, &values);
                }
            } else if ctx.key_down(frost::KeyCode::Enter) && self.compare.comparing() {
                // Enter on a remembered picture: it becomes the current one,
                // under its own name, and the comparison settles — the load's
                // contract, discharged the load's way.
                if let Some(name) = self.compare.commit() {
                    self.store_preset(&params, name.clone());
                    self.history = History::default();
                    self.set_status(name.as_ref().map(|name| format!("Selected preset {name}")));
                }
            } else if ctx.key_down(frost::KeyCode::Escape) && self.compare.comparing() {
                // Escape is a way back, not a way out: the current picture
                // goes on the controls and the memory stays for the next
                // step, carrying whatever was edited while it was shown.
                let live = self.capture_picture(&params);
                if let Some(nice_common::presets::Payload::Values(values)) =
                    self.compare.escape(live)
                {
                    self.apply_picture(&params, &values);
                }
            }
        }
        self.was_space = space;

        // The two icons hear the pointer too — the disk only while there is
        // work to keep, which is also the way it is painted.
        self.save_hot = self.history.can_undo()
            && !self.saver.active()
            && mouse.is_some_and(|at| nice_common::presets::Saver::save_hit(&arrows, at));
        self.load_hot = !self.saver.active()
            && mouse.is_some_and(|at| nice_common::presets::Saver::load_hit(&arrows, at));

        let mut hover = None;
        if let Some([mx, my]) = mouse {
            if plot.contains(mx, my) {
                hover = Some(Hover::Plot);
            }
            for (index, setting) in Setting::ALL.iter().enumerate() {
                let centre = group_x[index] + group_strip_w[index] * 0.5;
                if (mx - centre).abs() <= group_strip_w[index] * 0.5 + 6.0 * fit
                    && (my - y_settings).abs() <= 10.0 * fit
                {
                    hover = Some(Hover::Setting(*setting));
                }
                let caption_cx = group_x[index] - 8.0 * fit - group_caption_w[index] * 0.5;
                if (mx - caption_cx).abs() <= group_caption_w[index] * 0.5 + 6.0 * fit
                    && (my - y_settings).abs() <= 10.0 * fit
                {
                    hover = Some(Hover::Setting(*setting));
                }
            }
            for (index, fader) in Fader::ALL.iter().enumerate() {
                if rails.contains(index, mx, my) {
                    hover = Some(Hover::Fader(*fader));
                }
            }
            if cog
                && hover.is_none()
                && (mx - cog_x).abs() <= 16.0 * icons
                && (my - cog_y).abs() <= 16.0 * icons
            {
                hover = Some(Hover::Cog);
            }
        }
        self.hovered = hover;

        // Grab. A press takes the deepest thing under the pointer, begins a
        // gesture on its parameter, and remembers where both the finger and
        // the value started. The same press also arms a click: whatever the
        // release lands on, if it is still this, was clicked.
        if pressed {
            self.armed = hover;
        }
        if pressed
            && let Some([_, my]) = mouse
            && let Some(Hover::Fader(fader)) = hover
        {
            if self.rail_click.press(fader, std::time::Instant::now()) {
                // The second press of a pair on one rail: back to zero, the one
                // position on this panel that means "leave it alone". It goes
                // through the same door as the wheel, so a host records one
                // gesture and standalone remembers it over a restart. Nothing is
                // grabbed, so the release that follows closes nothing, and the
                // rail stays where it was put even if the hand keeps moving.
                self.set_fader(&params, fader, 0.0);
            } else {
                controls::begin(self.context.as_ref(), fader.param(&params));
                self.drag = Some(Drag::Fader(fader));
                self.drag_anchor = my;
                self.drag_start = self.fader_value(&params, fader);
            }
        }
        // Move. A fader is a position: the cap goes to the pointer, which is
        // what the machine's own faders do. Where there is a host, values ride
        // the host's setter — the only door automation can hear, and the one
        // the host may record or veto — and every build also stores into the
        // shared cell, because in standalone the cell *is* the parameter.
        if let Some(Drag::Fader(fader)) = self.drag
            && let Some([_mx, my]) = mouse
        {
            let value = if fine_shift(ctx) {
                // Shift asks for the same travel to be worth four times less:
                // the anchor and the value the press found become the datum, so
                // holding Shift mid-drag refines instead of jumping.
                let span = 2.0 * MAX_DB;
                self.drag_start + (my - self.drag_anchor) * span / (1_600.0 * fit)
            } else {
                rails.db_at(my)
            };
            // The frame's write, and the step it is a frame of. `from` is the
            // value this frame found, not the one the press found: folding only
            // ever moves `to`, so the step the stack is left holding still runs
            // from where the hand grabbed — and the frame that walks the rail
            // back to that number arrives with two different values, folds, and
            // leaves a void tip for the stack to take out. Spelled from the
            // grab instead, that last frame would be void on arrival, be
            // dropped before it could fold, and leave behind a step for a drag
            // that had changed nothing.
            let from = self.fader_value(&params, fader);
            let to = self.write_fader(&params, fader, value);
            self.record(Step::Gain { fader, from, to });
        }
        // Release closes the gesture the press opened, and a release over what
        // the press armed is a click on it.
        if released {
            self.history.break_gesture();
            if let Some(Drag::Fader(fader)) = self.drag {
                controls::end(self.context.as_ref(), fader.param(&params));
                self.drag = None;
                self.save_preferences();
            }
            if let Some(click) = self.armed.take().filter(|armed| Some(*armed) == hover) {
                match click {
                    Hover::Setting(setting) => {
                        let current = self.setting_value(&params, setting);
                        let next = Self::step_position(&params, setting, current, 1);
                        self.set_setting(&params, setting, next);
                    }
                    // The request for this panel asked for the resolution to be
                    // chosen by clicking the picture itself. It still is, even
                    // though the same setting is also reachable from its strip.
                    Hover::Plot => {
                        let current = self.setting_value(&params, Setting::Size);
                        let next = Self::step_position(&params, Setting::Size, current, 1);
                        self.set_setting(&params, Setting::Size, next);
                    }
                    Hover::Cog => {
                        #[cfg(feature = "standalone")]
                        {
                            self.panel = None;
                            self.settings_page = true;
                        }
                    }
                    Hover::Fader(_) => {}
                }
            }
            self.history.break_gesture();
        }
        // Wheel: half a decibel per notch on a fader (a tenth with Shift),
        // and one position per notch on a switch.
        let wheel = if replayed { 0.0 } else { ctx.mouse_wheel() };
        if wheel != 0.0 {
            match hover {
                Some(Hover::Fader(fader)) => {
                    let step = if fine_shift(ctx) { 0.1 } else { 0.5 };
                    let value = self.fader_value(&params, fader) + wheel.signum() * step;
                    self.set_fader(&params, fader, value);
                }
                Some(Hover::Setting(setting)) => {
                    let current = self.setting_value(&params, setting);
                    let step = if wheel > 0.0 { 1 } else { -1 };
                    let next = Self::step_position(&params, setting, current, step);
                    self.set_setting(&params, setting, next);
                }
                Some(Hover::Plot) => {
                    let current = self.setting_value(&params, Setting::Size);
                    let step = if wheel > 0.0 { 1 } else { -1 };
                    let next = Self::step_position(&params, Setting::Size, current, step);
                    self.set_setting(&params, Setting::Size, next);
                }
                Some(Hover::Cog) | None => {}
            }
        }
        self.was_down = down;

        // ---- drawing, back to front ----
        let title_size = 20.0 * fit;
        let title = "NICE EQ";
        let title_w = self.fit_width(ctx, title, 20.0, fit);
        self.text(
            ctx,
            -w / 2.0 + 26.0 * fit + title_w / 2.0,
            y_title,
            title.into(),
            title_size,
            TEXT,
        );
        let mode = ladder.label();
        let mode_size = 12.0 * fit;
        let mode_w = self.fit_width(ctx, mode, 12.0, fit);
        self.text(
            ctx,
            -w / 2.0 + 26.0 * fit + title_w + 16.0 * fit + mode_w / 2.0,
            y_title,
            mode.to_string(),
            mode_size,
            MUTED,
        );
        // The slot this picture wears, ending flush with the load icon's
        // margin — the boundary the eye measures the corner against — and
        // while comparing, both names with the side not on the controls
        // dimmed. What cannot fit between the mode label and the icons
        // ends in dots (nice-common's `draw_name`).
        nice_common::presets::draw_name(
            ctx,
            &self.font,
            -w / 2.0 + 26.0 * fit + title_w + 16.0 * fit + mode_w + 16.0 * fit,
            arrows.at[0] - 2.0 * arrows.pitch - 14.0 * icons,
            y_title,
            1.0,
            12.0 * fit,
            &self
                .stored_preset(&params)
                .unwrap_or_else(|| nice_common::presets::LIVE.to_owned()),
            self.compare.sides(),
            self.compare.showing_b(),
        );

        // The scale of the row: the marks a fader's travel has, drawn beside
        // every rail now rather than at one of them. It used to be one column of
        // numerals at the panel's left with a line from its zero the whole way to
        // the first rail, and what the player saw explains why that went: the line
        // was the longest and brightest mark in the empty room, so it read as a
        // horizontal slider, and the six marks that went with it were dark notches
        // on the face of one rail out of eight — a ruler one fader could see and
        // seven could not. The numerals stay where they are, in the panel's own
        // column of type and right-aligned on the edge the picture's dBFS scale
        // ends on, because they carry the ends of the travel and its middle: that
        // is the range the faders have, which no stub can say. The marks beside
        // each rail are the steps a gain is read by, and they carry no numerals of
        // their own — eight columns times five numbers is a wall of type, and one
        // column of numbers at the left says the same thing for a sixth of the
        // ink. Six decibels is the step to mark a ±15 travel with: the doubling of
        // voltage, and twice it fits under the end of the travel with three
        // decibels to spare. A ladder of fives ends at fifteen, which is the end of
        // the travel, and a stub there is a second claim on the pixel the ±15
        // numeral already occupies.
        let scale_size = NUMERAL_SIZE * fit;
        let edge = plot.scale_x;
        // Beside the rail, not across it: the old ticks were the rail's own dark
        // ink drawn on the rail's face, which is a scratch rather than a mark, and
        // the panel's language for "this ink, quieter" is its alpha. So the steps
        // are the datum's colour at half strength and the datum is the colour
        // itself, at every column — the one position on this panel that means
        // "leave it alone" is the longest mark wherever it is.
        let step = Color { a: 0.5, ..MUTED };
        for x in rails.x {
            let rail_edge = x - rails.rail_half;
            for mark in RULER_DB {
                let half = if mark == 0.0 { 5.0 * fit } else { 3.0 * fit };
                ctx.rectangle(
                    rail_edge - half,
                    rails.y_of(mark),
                    half,
                    0.8 * fit,
                    if mark == 0.0 { MUTED } else { step },
                    0.32,
                );
            }
        }
        for value in [MAX_DB, 0.0, -MAX_DB] {
            // A sign on the datum is not information, and the picture's own scale
            // prints its zero bare: the panel says 0 one way, not two.
            let label = if value == 0.0 {
                "0".to_string()
            } else {
                format!("{value:+.0}")
            };
            let words = self.fit_width(ctx, &label, NUMERAL_SIZE, fit);
            self.text(
                ctx,
                edge - words * 0.5,
                rails.y_of(value),
                label,
                scale_size,
                MUTED,
            );
        }

        // The faders: rail, the part of the travel that says how far this band
        // is from flat, the cap, and the two numbers a player reads — the
        // band's name under it and its level above it.
        for (index, fader) in Fader::ALL.iter().enumerate() {
            let x = rails.x[index];
            let value = self.fader_value(&params, *fader);
            let held = self.drag == Some(Drag::Fader(*fader));
            let hot = held || self.hovered == Some(Hover::Fader(*fader));
            ctx.rectangle(
                x,
                (rails.top + rails.bottom) * 0.5,
                rails.rail_half,
                (rails.top - rails.bottom) * 0.5,
                BORE,
                0.4,
            );
            let y = rails.y_of(value);
            let zero = rails.y_of(0.0);
            if (y - zero).abs() > 0.5 {
                ctx.rectangle(
                    x,
                    (y + zero) * 0.5,
                    rails.rail_half,
                    (y - zero).abs() * 0.5,
                    if value >= 0.0 { GREEN } else { AMBER },
                    0.45,
                );
            }
            ctx.rectangle(
                x,
                y,
                rails.cap_half_width,
                rails.cap_half_height,
                PANEL,
                0.5,
            );
            ctx.rectangle(
                x,
                y,
                rails.cap_half_width * 0.7,
                1.0 * fit,
                if held {
                    AMBER
                } else if hot {
                    TEXT
                } else {
                    MUTED
                },
                0.52,
            );
            self.text(
                ctx,
                x,
                y_labels,
                fader.label(&params),
                NUMERAL_SIZE * fit,
                TEXT,
            );
            self.text(
                ctx,
                x,
                rails.top + 11.0 * fit,
                format!("{value:+.1}"),
                10.5 * fit,
                if value.abs() < 0.05 {
                    MUTED
                } else if value > 0.0 {
                    GREEN
                } else {
                    AMBER
                },
            );
        }

        // The settings: caption, segments, and the position's name where a
        // strip of six says nothing on its own.
        for (index, setting) in Setting::ALL.iter().enumerate() {
            let value = self.setting_value(&params, *setting);
            let (min, max) = setting.bounds(&params);
            let active = value.clamp(min, max) - min;
            let hot = self.hovered == Some(Hover::Setting(*setting));
            self.text(
                ctx,
                group_x[index] - 8.0 * fit - group_caption_w[index] * 0.5,
                y_settings,
                setting.caption().into(),
                caption_size,
                if hot { AMBER } else { MUTED },
            );
            for position in 0..setting.positions().len() {
                let sx = group_x[index] + segment * 0.5 + position as f32 * (segment + gap);
                let on = position as i32 == active;
                ctx.rectangle(
                    sx,
                    y_settings,
                    segment * 0.5,
                    6.0 * fit,
                    if on { GREEN } else { BORE },
                    0.4,
                );
            }
            if setting.positions().len() > 3 {
                let mut readout = setting.readout(&params, value);
                // The window's resolution, spelled out next to the length it
                // comes from: a transform of N samples at this rate answers in
                // bins `rate / N` hertz wide, which is the finest thing the
                // picture can show however it is drawn. Only the window's strip
                // has a number of its own to say, and only here does the rate
                // belong in the sentence — the position's name alone answers
                // "how long", and this is the half that answers "so what".
                if matches!(setting, Setting::Size) && self.rate > 0.0 {
                    let bins = self.rate / FftSize::from_param(value).len() as f32;
                    readout.push_str(&format!(" — {bins:.1} Hz bins"));
                }
                let w_read = self.fit_width(ctx, &readout, 11.0, fit);
                self.text(
                    ctx,
                    group_x[index] + group_strip_w[index] + 8.0 * fit + w_read * 0.5,
                    y_settings,
                    readout,
                    11.0 * fit,
                    if hot { AMBER } else { TEXT },
                );
            }
        }

        self.draw_spectrum(ctx, &plot, &params, fit);

        // The meters, at the bottom of the panel and at either end of it: the
        // green bar under the left end is what came in, the amber bar under the
        // right end is what this panel is sending on, and the middle of the row
        // is left empty for the app's own counter. Each label stands to the left
        // of its bar and level with it, while the scale's own numbers run on the
        // line below, so the row reads left to right as the signal does.
        self.text(
            ctx,
            meters.input - meters.half - meters.label_gap,
            meters.y,
            "IN".into(),
            11.0 * fit,
            MUTED,
        );
        self.input_meter.draw(
            ctx,
            &self.font,
            [meters.input, meters.y],
            meters.half,
            fit,
            nice_common::meter::INCOMING,
        );
        self.text(
            ctx,
            meters.output - meters.half - meters.label_gap,
            meters.y,
            "OUT".into(),
            11.0 * fit,
            MUTED,
        );
        self.output_meter.draw(
            ctx,
            &self.font,
            [meters.output, meters.y],
            meters.half,
            fit,
            nice_common::meter::OUTGOING,
        );

        // The cog, last of the chrome: the icon on its own, as the two
        // arrows beside it are, with no plate — and the one door the plugin
        // build does not have: the app's own audio.
        if cog {
            ctx.text(
                cog_x,
                cog_y,
                &self.icon_font,
                nice_common::fonts::ICON_SETTINGS,
                nice_common::fonts::TOOLBAR_ICON_SIZE * icons,
                400.0,
                if matches!(hover, Some(Hover::Cog)) {
                    AMBER
                } else {
                    nice_common::style::LIVE
                },
                1.0,
            );
        }

        // The two arrows, last of the chrome and first to answer a press: what
        // the keyboard does with a chord, this panel also offers to the pointer,
        // so that a player who dragged a rail too far has a thing to point at.
        // They stand on the title's line at the panel's right corner; they are
        // painted here, after everything, so no plate can come over them.
        arrows.draw(ctx, &self.icon_font, &self.history, mouse);

        // The save chrome, last of all so its list and its name field stand
        // over every control on the panel. The picture is read on the frames
        // the save is on offer; a save writes it away, and the panel then
        // discharges the module's contract itself: the kept picture ends the
        // road taken to it, so the undo stack goes with it and the icon
        // darkens with the emptied stack. The current slot lives in the
        // plugin's state — a DAW or the rack saves it with the parameters,
        // the standalone with the settings — and the lists read it back from
        // there, so a restored panel opens knowing its own name.
        self.saver.remember(self.stored_preset(&params));
        let picture = if self.saver.active() {
            self.capture_picture(&params)
        } else {
            Vec::new()
        };
        let outcome = self.saver.chrome(
            ctx,
            &self.font,
            &self.icon_font,
            [w, h],
            fit,
            &arrows,
            self.history.can_undo(),
            self.save_hot,
            self.load_hot,
            pressed,
            dt,
            move || nice_common::presets::Payload::Values(picture),
        );
        match outcome {
            Some(nice_common::presets::Outcome::Saved { name }) => {
                // The contract, discharged by the panel: the picture is
                // kept, the road to it is behind the player — and it is the
                // B side for the next spacebar.
                self.history = History::default();
                self.store_preset(&params, Some(name.clone()));
                // The picture just saved IS the current one: nothing was
                // given up, so there is nothing to remember — the panel
                // settles, and the first edit after this starts the memory.
                self.compare.settled();
                self.set_status(Some(format!("Saved preset {name}")));
            }
            Some(nice_common::presets::Outcome::Loaded { name, payload }) => {
                // A load is a save read backwards; the Default row carries
                // neither name nor numbers, and the panel's own default
                // picture answers — as it answers any picture this panel
                // cannot wear, a document among its numbers being the one
                // case. The picture this load displaces is the one the space
                // bar will recall: read it while the controls still hold it.
                let displaced_name = self.stored_preset(&params);
                let displaced = self.capture_picture(&params);
                let worn = match &payload {
                    nice_common::presets::Payload::Values(values) if !values.is_empty() => {
                        Some(values)
                    }
                    _ => None,
                };
                match worn {
                    Some(values) => self.apply_picture(&params, values),
                    None => self.load_default(&params),
                }
                self.history = History::default();
                let stored = name
                    .clone()
                    .filter(|_| worn.is_some())
                    .unwrap_or_else(|| nice_common::presets::DEFAULT.to_owned());
                self.store_preset(&params, Some(stored));
                self.compare.replaced(displaced_name, displaced);
                let news = match (worn, &name) {
                    (Some(_), Some(name)) => Some(format!("Loaded preset {name}")),
                    // The name row reads `Default` by then, so what the news
                    // adds is what that word turns out to mean here.
                    _ => Some(self.default_tidings()),
                };
                self.set_status(news);
            }
            None => {}
        }

        // The caption says this frame's slot and news; the window layer
        // renames the standalone from it and offers it to the host.
        self.state_caption();

        // The app's one line of news, and its two counters: the things a host
        // would otherwise be the player's only channel for. The feed counter is
        // here because a paused picture is a finding worth showing.
        #[cfg(feature = "standalone")]
        {
            let message: String = self.message.chars().take(75).collect();
            if !message.is_empty() {
                self.text(
                    ctx,
                    cog_x - 160.0 * fit,
                    y_settings,
                    message,
                    11.0 * fit,
                    AMBER,
                );
            }
            let drops = self.shared.dropped.load(Ordering::Relaxed);
            if drops > 0 {
                // The middle of the meter row, which is the one stretch of the
                // panel no control claims.
                self.text(
                    ctx,
                    0.0,
                    meters.y,
                    format!("DROPS {drops}"),
                    10.0 * fit,
                    MUTED,
                );
            }
        }

        // A tooltip last, above everything, for whatever the pointer rests on
        // while nothing is being dragged.
        if self.drag.is_none() {
            let tip = match hover {
                Some(Hover::Fader(fader)) => Some(format!(
                    "{}: {:+.1} dB",
                    fader.tip(),
                    self.fader_value(&params, fader)
                )),
                Some(Hover::Setting(setting)) => Some(format!(
                    "{} — {} ({} positions, click to step)",
                    setting.tip(),
                    setting.readout(&params, self.setting_value(&params, setting)),
                    setting.positions().len()
                )),
                Some(Hover::Plot) => {
                    let at = mouse.map(|[mx, _]| format_hz(plot.hz_at(mx)));
                    Some(match at {
                        Some(hz) => format!("Spectrum — {hz}, click to step the window"),
                        None => "Spectrum — click to step the window".to_string(),
                    })
                }
                Some(Hover::Cog) => Some("Audio settings — devices, rates and buffers".into()),
                None => None,
            };
            if let Some(tip) = tip {
                nice_common::tooltip::draw(ctx, &self.font, &tip, fit);
            }
        }
    }
}

/// Whether the pointer should move in half-decibels or in tenths: the same
/// Shift the rest of the set asks for when a control is being worked finer.
fn fine_shift(ctx: &Context) -> bool {
    ctx.key_down(frost::KeyCode::ShiftLeft) || ctx.key_down(frost::KeyCode::ShiftRight)
}

impl EqUi {
    /// The analyser: its frame, its axis, and the curves this frame measured.
    ///
    /// Nothing here is on the audio thread, and the order of the drawing is
    /// the whole of the `all` setting's idea: every window is measured from
    /// the same history, the short ones first and the selected one last, so
    /// the one the player asked for is the one on top and the others are the
    /// context around it. Both taps get their own ink and are never blended,
    /// because the question "what came in and what went out" only has an
    /// answer if the two stay two.
    fn draw_spectrum(&mut self, ctx: &mut Context, plot: &Plot, params: &EqParams, fit: f32) {
        let scope = Scope::from_param(self.setting_value(params, Setting::Scope));
        let tap = Tap::from_param(self.setting_value(params, Setting::Tap));
        let style = Style::from_param(self.setting_value(params, Setting::Style));
        let size = FftSize::from_param(self.setting_value(params, Setting::Size));
        let rate = self.rate;
        // Whether either watched end is over full scale right now. The top line
        // of this frame *is* zero dBFS, so a curve running off it is a finding,
        // and the line is drawn in the set's over-full colour while it is.
        let now = nice_common::timing::now_ms();
        let live = self.shared.meters.live(now);
        let hot = live
            && ((tap.wants_input() && self.shared.meters.input_peak.load() > 1.0)
                || (tap.wants_output() && self.shared.meters.output_peak.load() > 1.0));

        // The frame and the grid first: a picture with no axis is a shape. The
        // decibels are printed outside the frame, in the panel's own column of
        // numerals and on the edge that column is right-aligned on: inside the
        // picture they were the only ink in the corner they stood in, at a size
        // chosen to fit there, and a scale that has to fit inside what it measures
        // is a scale drawn at two sizes instead of one.
        let width = plot.width();
        let height = (plot.top - plot.bottom).max(1.0);
        ctx.rectangle(
            (plot.left + plot.right) * 0.5,
            (plot.top + plot.bottom) * 0.5,
            width * 0.5,
            height * 0.5,
            nice_common::style::PLOT,
            0.2,
        );
        let scale_size = NUMERAL_SIZE * fit;
        self.axis.update(plot, fit, |caption| {
            ctx.text_width(&self.font, caption, NUMERAL_SIZE, TEXT_WEIGHT) * fit
        });
        for (level, caption, words) in &self.axis.decibels {
            let level = *level;
            let y = plot.y_of(level);
            let full = level == 0.0;
            ctx.rectangle(
                (plot.left + plot.right) * 0.5,
                y,
                width * 0.5,
                0.6 * fit,
                if full {
                    if hot { RED } else { BORE }
                } else {
                    GRID
                },
                0.22,
            );
            self.text(
                ctx,
                plot.scale_x - words * 0.5,
                y,
                caption.clone(),
                scale_size,
                if full && hot { RED } else { MUTED },
            );
        }
        // The minors of the axis, every decade the frame spans: a line for each
        // one, and a numeral for the ones there is room for. A logarithmic
        // decade spends most of its width on its first few steps, so at the
        // reference window 100 to 200 Hz is 97 pixels of axis while 800 to 900 is
        // 16, and "900" is twenty-two of them wide at the size this panel sets its
        // numerals. The lines are what the dense part of the axis is read by, the
        // numerals what the open part is. The numerals stand under the frame now,
        // in the band the layout bought for them, rather than on the floor line
        // inside it: inside, the bottom row of the picture and its own lowest
        // numerals were the same pixels, and a curve running down to the floor
        // arrived on top of the numbers that say how far down it ran.
        // `rectangle`'s last argument is a z, not an alpha, and faintness on this
        // panel therefore comes from `Color.a` and nowhere else: a gridline's
        // faintness is its ink and its rank is its z. That is what was wrong here.
        // These lines were drawn at z = 0.13, under the plot's own ground — a solid
        // rectangle at z = 0.2 — so twenty-eight lines went up and none of them
        // arrived, and the ask came back as "put faint vertical grid lines at 50,
        // 60, 70 …". They now sit at 0.21, above that ground and under the dB grid
        // at 0.22, so a dB line wins every crossing instead of being chopped by it.
        // The width is the dB grid's own — `rectangle` takes half-extents, so
        // 0.6 * fit is the same 1.2 pixels that draws −24 and −48 — and so is the
        // ink: a decade step is `GRID`, and a minor is the same colour at half its
        // alpha, which over this ground composites to some seven counts above it
        // against the step's fourteen. Two inks picked by eye would have been two
        // kinds of line; one ink at two opacities is one grid with a hierarchy, and
        // the alpha is the only thing between them.
        let line = 0.6 * fit;
        for &(x, _, step) in &self.axis.marks {
            ctx.rectangle(
                x,
                (plot.top + plot.bottom) * 0.5,
                line,
                height * 0.5,
                if step { GRID } else { Color { a: 0.5, ..GRID } },
                0.21,
            );
        }
        for &(index, centre) in &self.axis.printed {
            self.text(
                ctx,
                centre,
                plot.bottom - 13.0 * fit,
                self.axis.captions[index].clone(),
                scale_size,
                if self.axis.marks[index].2 {
                    MUTED
                } else {
                    // A caption the ruler does not print: ink that cannot be
                    // used right now.
                    nice_common::style::DISABLED
                },
            );
        }

        if matches!(scope, Scope::Off) {
            self.text(
                ctx,
                (plot.left + plot.right) * 0.5,
                (plot.top + plot.bottom) * 0.5,
                "SPECTRUM OFF".into(),
                13.0 * fit,
                MUTED,
            );
            return;
        }
        let count = spectrum::sizes_for(scope, size, &mut self.sizes);
        let columns = plot.columns();
        let mut measured = 0usize;
        // Input first, output on top of it: the amber curve is the answer, and
        // the green one is the question it is an answer to.
        for slot in Slot::BOTH {
            let wanted = match slot {
                Slot::In => tap.wants_input(),
                Slot::Out => tap.wants_output(),
            };
            if !wanted {
                continue;
            }
            let ink = match slot {
                Slot::In => GREEN,
                Slot::Out => AMBER,
            };
            for index in 0..count {
                let window = self.sizes[index];
                let selected = index + 1 == count;
                if !self.analyser.ready(slot, window) {
                    continue;
                }
                if self
                    .analyser
                    .measure(slot, window, rate, columns, &mut self.curve)
                {
                    measured += 1;
                }
                // An overlay the player did not select is context, so it goes
                // behind at a quarter of its own ink — never a third colour,
                // because a third colour would be a third thing being measured.
                let color = if selected {
                    ink
                } else {
                    Color { a: 0.25, ..ink }
                };
                self.draw_curve(ctx, plot, columns, style, color, fit);
            }
        }
        if measured == 0 {
            // The line says what it is waiting for, in the units the waiting is
            // counted in: the window that was asked for, and how much of it has
            // arrived since the stream started or its rate changed.
            let slot = if tap.wants_input() {
                Slot::In
            } else {
                Slot::Out
            };
            let (have, want) = (self.analyser.held(slot), size.len());
            self.text(
                ctx,
                (plot.left + plot.right) * 0.5,
                (plot.top + plot.bottom) * 0.5,
                format!("WAITING FOR SIGNAL — {have} OF {want} SAMPLES"),
                13.0 * fit,
                MUTED,
            );
        }
        // The legend, in the corner of the picture it belongs to: the taps are
        // colours, and a colour that is not said is a colour that is guessed.
        if matches!(tap, Tap::Both) {
            self.text(
                ctx,
                plot.right - 34.0 * fit,
                plot.top - 9.0 * fit,
                "IN".into(),
                10.0 * fit,
                GREEN,
            );
            self.text(
                ctx,
                plot.right - 12.0 * fit,
                plot.top - 9.0 * fit,
                "OUT".into(),
                10.0 * fit,
                AMBER,
            );
        }
        // The window's own resolution is not drawn here. It stood at the right
        // hand corner of this picture for as long as the picture had room for it,
        // and it reads better beside the selector that sets it: the number is
        // `rate / length`, and the length is what the player just clicked.
    }

    /// One measured curve, drawn either way. Both renderings read the same
    /// array of per-column maxima, which is the reason switching between them
    /// changes the picture's grammar and not its information.
    fn draw_curve(
        &self,
        ctx: &mut Context,
        plot: &Plot,
        columns: usize,
        style: Style,
        color: Color,
        fit: f32,
    ) {
        let step = plot.width() / columns as f32;
        match style {
            Style::Bars => {
                for (index, &level) in self.curve.iter().enumerate().take(columns) {
                    // A column at or under the picture's floor has no height
                    // inside it to draw. The analyser measured it — its own floor
                    // is twelve decibels lower than this frame's — and the frame
                    // says so by having no room for it.
                    if level <= VIEW_FLOOR_DB {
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
                for (index, &level) in self.curve.iter().enumerate().take(columns) {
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn type_still_reads_at_the_smallest_window() {
        // The minimum window is the type's floor, stated as pixels: `MIN_SIZE`
        // is 765 of the 900 design units — a `fit` of 0.85 — where the panel's
        // smallest numerals (`NUMERAL_SIZE`, twelve units) print at 10.2 px
        // and its smallest words, the settings captions at eleven units, at
        // 9.35. A smaller window would be a window full of texture, not text.
        let fit_min = crate::MIN_SIZE.width / DESIGN_W;
        assert!(
            (fit_min - 0.85).abs() < 1e-3,
            "MIN_SIZE is 765 of 900 design units"
        );
        assert!(
            NUMERAL_SIZE * fit_min >= 10.0,
            "a numeral reads at {}",
            NUMERAL_SIZE * fit_min
        );
        assert!(
            11.0 * fit_min >= 9.0,
            "the settings caption reads at {}",
            11.0 * fit_min
        );
    }

    #[test]
    fn the_face_grows_with_its_window_past_the_design_canvas() {
        // The tuner's law: `fit` is a scale, not a cap. The minimum window
        // sits at the readability floor, the design canvas at exactly 1.0,
        // and a doubled window doubles the type instead of drowning it in
        // margin — a clamp at 1.0 was the old bug this pins shut.
        let bands = dsp::Mode::G7.bands();
        let Layout { fit, .. } = Layout::new(crate::MIN_SIZE.width, crate::MIN_SIZE.height, bands);
        assert!(
            (fit - 0.85).abs() < 1e-3,
            "the minimum window scales the face to its readability floor, not {fit}"
        );
        let Layout { fit, .. } = Layout::new(DESIGN_W, DESIGN_H, bands);
        assert_eq!(fit, 1.0);
        let Layout { fit, .. } = Layout::new(2.0 * DESIGN_W, 2.0 * DESIGN_H, bands);
        assert_eq!(fit, 2.0, "a doubled window doubles the drawing");
        // Fonts ride it: the body numeral sets at whole 24 px there, which
        // is also what the engine's cache bakes — one atlas, not a new one
        // per frame of the drag.
        assert_eq!(NUMERAL_SIZE * fit, 24.0);
    }

    #[test]
    fn measured_widths_scale_continuously_across_a_raster_step() {
        // The engine bakes a font, glyphs and advances alike, at the whole
        // physical pixel nearest the size asked for, so measuring at the
        // scaled size steps with the raster: the numerals' 12 units cross a
        // boundary at 11.5 px, a fit of 11.5 / 12, and two windows a hair
        // apart then measure words four percent apart. First pin that the
        // emulated engine does step — the premise, not the law.
        let engine = |text: &str, size: f32| text.chars().count() as f32 * size.round() * 0.6;
        let below = 11.49 / NUMERAL_SIZE;
        let above = 11.51 / NUMERAL_SIZE;
        let stepped = engine("100", NUMERAL_SIZE * above) / engine("100", NUMERAL_SIZE * below);
        assert!(
            (stepped - above / below).abs() > 0.05,
            "the engine's own law steps at the crossing: {stepped} against {}",
            above / below
        );
        // The panel's law — `fit_width`, and the closure feeding `AxisCache`
        // — measures at the design size and carries the answer by `fit`, so
        // across the very same crossing the ratio is the fit ratio exactly:
        // a layout that measures never reflows while a window is dragged.
        let measured =
            |text: &str, fit: f32| text.chars().count() as f32 * NUMERAL_SIZE * 0.6 * fit;
        let smooth = measured("100", above) / measured("100", below);
        assert!(
            (smooth - above / below).abs() < 1e-6,
            "the panel's widths stepped where the fit did not: {smooth}"
        );
    }

    #[test]
    fn the_corner_chrome_is_the_family_size_at_the_minimum_window() {
        use nice_common::fonts::{TOOLBAR_ICON_PITCH, TOOLBAR_ICON_SIZE, TOOLBAR_ICON_TOUCH};
        // The tuner's law: today's fixed pixels are the floor's size, so at
        // `FIT_MIN` glyph, pitch and target are exactly the rack's — and the
        // hit box follows, since `Pair` answers clicks on the touched field.
        let at_min = icon_scale(FIT_MIN);
        assert_eq!(
            TOOLBAR_ICON_SIZE * at_min,
            TOOLBAR_ICON_SIZE,
            "the floor's glyph is the family's"
        );
        assert_eq!(TOOLBAR_ICON_PITCH * at_min, TOOLBAR_ICON_PITCH);
        assert_eq!(TOOLBAR_ICON_TOUCH * at_min, TOOLBAR_ICON_TOUCH);
        // Past the floor the chrome rides the window: the design canvas
        // grows the corner by the floor's own ratio, a doubled window
        // doubles it, and nothing shrinks it below the family — the same
        // trip wire as `fit`'s own floor.
        assert!((icon_scale(1.0) - 1.0 / FIT_MIN).abs() < 1e-5);
        assert!((icon_scale(2.0 * FIT_MIN) - 2.0).abs() < 1e-5);
        assert_eq!(
            icon_scale(0.5 * FIT_MIN),
            1.0,
            "below the floor it holds, not shrinks"
        );
    }

    #[test]
    fn the_host_state_carries_the_current_preset_name() {
        // The name in the title line must survive the only persistence a
        // DAW or the rack has: the plugin's own state, fields included.
        use nice_plug::prelude::Params;

        let plugin = crate::EqPlugin::default();
        let ui = EqUi::new(plugin.shared.clone(), Arc::from([]));
        assert_eq!(ui.stored_preset(&plugin.params), None);
        ui.store_preset(&plugin.params, Some("warm".into()));
        let fields = plugin.params.serialize_fields();
        assert_eq!(
            fields.get("current_preset").map(String::as_str),
            Some("\"warm\""),
            "the name must ride in the host's state"
        );

        // And a restored instance wakes knowing its own name, as the host
        // hands state back after deserialize_fields.
        let again = crate::EqPlugin::default();
        let mut restored = std::collections::BTreeMap::new();
        restored.insert(
            "current_preset".to_owned(),
            fields["current_preset"].clone(),
        );
        again.params.deserialize_fields(&restored);
        assert_eq!(
            again.params.current_preset.read().unwrap().as_deref(),
            Some("warm")
        );
    }

    #[test]
    fn an_applied_picture_moves_every_control_it_names() {
        let plugin = crate::EqPlugin::default();
        let mut ui = EqUi::new(plugin.shared.clone(), Arc::from([]));
        let picture: nice_common::presets::Values = vec![
            ("band_100".to_owned(), 6.0),
            ("band_6400".to_owned(), -3.0),
            ("gain_db".to_owned(), -4.25),
            ("scope".to_owned(), 2.0),
            ("size".to_owned(), 3.0),
            ("no_such_control".to_owned(), 9.0),
        ];
        ui.apply_picture(&plugin.params, &picture);
        let shared = &plugin.shared;
        assert!((shared.band(0).load() - 6.0).abs() < 1e-6);
        assert!((shared.band(6).load() + 3.0).abs() < 1e-6);
        assert!((shared.gain_db.load() + 4.25).abs() < 1e-6);
        assert_eq!(shared.scope.load(), 2);
        assert_eq!(shared.size.load(), 3);
        // A position the machine does not have is clamped, not trusted:
        // the ladder has one mode today, and no preset can invent a second.
        let beyond: nice_common::presets::Values = vec![("mode".to_owned(), 5.0)];
        ui.apply_picture(&plugin.params, &beyond);
        assert_eq!(shared.mode.load(), crate::dsp::Mode::G7.to_param());
        // Ids the panel does not own are left alone, not guessed at: the
        // untouched middle band stands where it was born.
        let stray: nice_common::presets::Values = vec![("no_such_thing".to_owned(), 0.5)];
        ui.apply_picture(&plugin.params, &stray);
        assert!((shared.band(0).load() - 6.0).abs() < 1e-6);
        assert_eq!(shared.band(3).load(), 0.0);
    }

    #[test]
    fn the_default_picture_is_the_way_the_machine_was_born() {
        let plugin = crate::EqPlugin::default();
        let ui = EqUi::new(plugin.shared.clone(), Arc::from([]));
        let born = EqUi::default_picture();
        // A fresh equaliser and the reset offer are the same numbers: flat
        // ladder, unity trim, the analyser on the selected window only.
        assert_eq!(ui.capture_picture(&plugin.params), born);
        let at = |id: &str| {
            born.iter()
                .find(|(name, _)| name == id)
                .map(|(_, value)| *value)
                .expect("the born picture names every control")
        };
        assert_eq!(at("band_100"), 0.0);
        assert_eq!(at("gain_db"), 0.0);
        assert_eq!(at("mode"), crate::dsp::Mode::G7.to_param() as f64);
        assert_eq!(at("scope"), crate::dsp::Scope::Top.to_param() as f64);
    }

    #[test]
    fn the_first_touch_after_a_settle_remembers_the_picture_it_leaves() {
        let plugin = crate::EqPlugin::default();
        let mut ui = EqUi::new(plugin.shared.clone(), Arc::from([]));
        ui.store_preset(&plugin.params, Some("warm".into()));
        assert!(!ui.compare.anchored(), "a fresh panel has given up nothing");

        ui.set_fader(&plugin.params, Fader::Band(0), 3.0);
        assert!(
            ui.compare.anchored(),
            "the first edit remembers the picture it walked away from"
        );

        // Later edits belong to the same excursion: a space steps onto the
        // untouched picture, the first band back where it was born.
        ui.set_fader(&plugin.params, Fader::Band(0), -2.0);
        ui.set_setting(&plugin.params, Setting::Size, 3);
        let live = ui.capture_picture(&plugin.params);
        let back = ui
            .compare
            .toggle(Some("warm".into()), live)
            .expect("the untouched picture is remembered");
        let nice_common::presets::Payload::Values(back) = back else {
            panic!("the panel remembers its own tongue");
        };
        let first = back
            .iter()
            .find(|(id, _)| id == "band_100")
            .map(|(_, value)| *value)
            .expect("the picture names its faders by id");
        assert_eq!(first, 0.0);

        // Enter settles it: the shown picture is the current one and the
        // next touch starts a fresh memory.
        assert_eq!(ui.compare.commit(), Some(Some("warm".into())));
        assert!(!ui.compare.anchored());
    }

    /// Walk the stack the one way its own doc asks for: read the tip, run it —
    /// here, say nothing, since these tests are about the stack and not about
    /// the parameters — and move the tip only for a step there was.
    fn walk(history: &mut History<Step>, direction: Direction) -> Option<Step> {
        let step = match direction {
            Direction::Undo => history.undo(),
            Direction::Redo => history.redo(),
        }
        .copied();
        if step.is_some() {
            history.commit(direction);
        }
        step
    }

    /// A rail gain, spelled shortly, because these tests name a great many of them.
    fn gain(fader: Fader, from: f32, to: f32) -> Step {
        Step::Gain { fader, from, to }
    }

    /// A switch click, likewise.
    fn click(setting: Setting, from: i32, to: i32) -> Step {
        Step::Switch { setting, from, to }
    }

    /// A row of rails wide enough to be the default window's.
    fn rails() -> Rails {
        let x = std::array::from_fn(|index| -300.0 + index as f32 * 90.0);
        Rails {
            cap_half_width: 16.0,
            x,
            top: 100.0,
            bottom: -100.0,
            strip_half: 40.0,
            rail_half: 2.5,
            cap_half_height: 8.0,
        }
    }

    fn plot() -> Plot {
        Plot {
            left: -400.0,
            right: 400.0,
            top: 0.0,
            bottom: -160.0,
            scale_x: -406.0,
        }
    }

    #[cfg(feature = "standalone")]
    #[test]
    fn undo_reports_a_failed_settings_save_instead_of_success() {
        use super::*;
        if std::env::var_os("NICE_UNDO_SAVE_FAILURE_CHILD").is_none() {
            let directory = frost::scratch::claim("nice-eq-undo-save-error");
            std::fs::create_dir(directory.join("nice-eq-settings.ron")).unwrap();
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "ui::tests::undo_reports_a_failed_settings_save_instead_of_success",
                    "--test-threads=1",
                    "--nocapture",
                ])
                .env("NICE_UNDO_SAVE_FAILURE_CHILD", "1")
                .current_dir(&directory)
                .output()
                .unwrap();
            let _ = std::fs::remove_dir_all(directory);
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            return;
        }
        crate::STANDALONE_MODE.store(true, Ordering::Relaxed);
        let plugin = crate::EqPlugin::default();
        let mut ui = EqUi::new(plugin.shared.clone(), std::sync::Arc::from([]));
        ui.history.record(Step::Gain {
            fader: Fader::Band(0),
            from: 0.0,
            to: 3.0,
        });
        ui.apply_history(&plugin.params, Direction::Undo);
        assert!(ui.history.can_redo(), "the in-memory undo still succeeds");
        assert!(!ui.message.is_empty());
        assert!(
            !ui.message.starts_with("Undo"),
            "save error was hidden: {}",
            ui.message
        );
    }

    #[test]
    fn undo_cancels_the_active_drag_until_the_pointer_is_released() {
        use super::*;
        let plugin = crate::EqPlugin::default();
        let mut ui = EqUi::new(plugin.shared.clone(), std::sync::Arc::from([]));
        ui.drag = Some(Drag::Fader(Fader::Band(0)));
        ui.history.record(Step::Gain {
            fader: Fader::Band(0),
            from: 0.0,
            to: 3.0,
        });
        ui.apply_history(&plugin.params, Direction::Undo);
        assert!(ui.drag.is_none());
        assert!(ui.armed.is_none());
        assert!(ui.history.can_redo());
        assert!(!ui.replay_pointer.down(true));
        assert!(!ui.replay_pointer.down(false));
        assert!(ui.replay_pointer.down(true));
    }

    #[test]
    fn axis_labels_are_reused_until_bounds_or_scale_change() {
        let mut cache = super::AxisCache::default();
        let mut plot = plot();
        let calls = std::cell::Cell::new(0);
        let measure = |text: &str| {
            calls.set(calls.get() + 1);
            text.len() as f32 * 6.0
        };
        cache.update(&plot, 1.0, measure);
        assert_eq!(calls.get(), 29);
        let placement = cache.printed.clone();
        cache.update(&plot, 1.0, measure);
        assert_eq!(calls.get(), 29, "an unchanged frame remeasured the labels");
        assert_eq!(placement, cache.printed);
        plot.right += 100.0;
        cache.update(&plot, 1.0, measure);
        assert_eq!(calls.get(), 58);
        cache.update(&plot, 0.75, measure);
        assert_eq!(calls.get(), 87);
    }

    #[test]
    fn every_rail_stands_over_its_own_frequency() {
        // A fader and the analyser below it are read together: the rail is the
        // hand on a frequency and the picture is what that frequency is doing,
        // so a rail standing anywhere else points at the wrong part of the
        // curve. The row's order comes with it for free — 100 Hz is the leftmost
        // thing on the axis this ladder reaches.
        for (w, h) in [(640.0f32, 460.0), (900.0, 560.0), (1_600.0, 1_000.0)] {
            let bands = dsp::Mode::G7.bands();
            let Layout {
                fit, rails, plot, ..
            } = Layout::new(w, h, bands);
            for (index, band) in bands.iter().enumerate() {
                assert!(
                    (rails.x[index] - plot.x_of(band.hz)).abs() < 1e-3,
                    "a rail stands at {}, not over {}",
                    rails.x[index],
                    band.hz
                );
                // Asked the other way round, which is what a pointer does.
                let hz = plot.hz_at(rails.x[index]);
                assert!(
                    (hz - band.hz).abs() / band.hz < 0.01,
                    "the rail at {} reads as {} Hz, not {}",
                    rails.x[index],
                    hz,
                    band.hz
                );
            }
            // The trim has no frequency to be placed by, so it takes the end of
            // the axis: last in the row, inside the frame the row ends at.
            assert!(rails.x[BANDS] > rails.x[BANDS - 1], "the trim left the row");
            assert!(
                rails.x[BANDS] + rails.strip_half <= plot.right + 0.5,
                "the trim's strip stands outside the analyser's frame"
            );
            assert!(
                rails.x[0] - rails.strip_half > -w / 2.0,
                "a rail left the panel"
            );
            // Columns are what a pointer chooses between, so no two of them may
            // meet, however the window is sized.
            for pair in rails.x.windows(2) {
                assert!(
                    pair[1] - pair[0] > 2.0 * rails.strip_half,
                    "two columns overlap: {} apart against a strip of {}",
                    pair[1] - pair[0],
                    2.0 * rails.strip_half
                );
            }
            // The panel's left hand column of numbers — the picture's dBFS scale
            // and the row's ±15 scale, right-aligned on `scale_x` — has to stand
            // clear of the first column's hit strip, or the scale is sitting on
            // the 100 Hz fader. It used to be placed by mirroring the trim's
            // margin off the right edge, and that was a number that stood still
            // while the rails moved: the strip arrived on top of the numerals as
            // soon as the axis floor came down to 50 Hz and slid them left. Here
            // the numerals end at a fixed x outside the frame, and the first rail
            // is always a tenth of the axis to its right, which grows with the
            // window: so the clearance is this, and not luck.
            assert!(
                plot.scale_x + 4.0 * fit <= rails.x[0] - rails.strip_half,
                "the decibel scale is under the first fader: {} against {}",
                plot.scale_x,
                rails.x[0] - rails.strip_half,
            );
            // And its numerals, three glyphs at the eight pixels to a glyph the
            // axis test states — above the six-tenths this face sets at its
            // largest size — are inside the gutter and so inside the window.
            assert!(
                plot.scale_x - 3.0 * 8.0 * fit > -w / 2.0,
                "the scale's numerals left the panel at {w} x {h}: {} against {}",
                plot.scale_x - 3.0 * 8.0 * fit,
                -w / 2.0,
            );
        }
    }

    #[test]
    fn a_fader_maps_its_travel_and_parks_at_its_ends() {
        let rails = rails();
        assert_eq!(rails.y_of(0.0), 0.0, "flat is the middle of the travel");
        assert!(rails.y_of(MAX_DB) > rails.y_of(-MAX_DB), "up must be up");
        for db in [-MAX_DB, -7.5, 0.0, 3.0, MAX_DB] {
            assert!((rails.db_at(rails.y_of(db)) - db).abs() < 1e-4, "{db} dB");
        }
        // A drag that leaves the rail is expected to stop at the end of it.
        assert_eq!(rails.db_at(1e5), MAX_DB);
        assert_eq!(rails.db_at(-1e5), -MAX_DB);
        // The ruler drawn beside every rail: ordered, in pairs either side of the
        // datum, and every mark inside the travel rather than on an end of it —
        // the ends belong to the ±15 numerals, and a stub on one would be two
        // claims about the same pixel.
        assert!(
            RULER_DB.windows(2).all(|pair| pair[1] > pair[0]),
            "the ruler is not ordered: {RULER_DB:?}"
        );
        for mark in RULER_DB {
            let y = rails.y_of(mark);
            assert!(
                y > rails.bottom && y < rails.top,
                "the {mark} dB stub is not on the travel"
            );
            assert!(
                (rails.y_of(-mark) + y).abs() < 1e-4,
                "{mark} dB and {} dB are not level with each other about flat",
                -mark
            );
        }
    }

    #[test]
    fn the_plot_maps_its_axis_back_and_forth() {
        let plot = plot();
        for hz in [50.0, 100.0, 1_000.0, 6_400.0, 20_000.0] {
            let x = plot.x_of(hz);
            assert!((plot.hz_at(x) - hz).abs() / hz < 0.01, "{hz} Hz");
        }
        // A decade is a fixed distance on a log axis, wherever it is. Both
        // samples are taken from the ladder's own ground: the floor of the axis
        // is where the axis starts, not a point on it, so a distance measured
        // from there is a clamped run and not a decade.
        let low = plot.x_of(1_000.0) - plot.x_of(100.0);
        let high = plot.x_of(20_000.0) - plot.x_of(2_000.0);
        assert!(
            (low - high).abs() < 1.0,
            "the decades are not even: {low} vs {high}"
        );
        // And what is off the ends lands on them instead of beyond.
        assert_eq!(plot.x_of(5.0), plot.left);
        assert_eq!(plot.x_of(90_000.0), plot.right);
        assert_eq!(plot.y_of(0.0), plot.top);
        assert_eq!(plot.y_of(VIEW_FLOOR_DB), plot.bottom);
        assert!(plot.y_of(-40.0) > plot.y_of(-70.0));
        // The cap: the analyser measures below the frame, and the frame gives it
        // the floor line and no more.
        assert_eq!(plot.y_of(-80.0), plot.bottom);
        assert_eq!(plot.y_of(-400.0), plot.bottom);
    }

    #[test]
    fn the_axis_labels_every_minor_it_has_room_for_without_overlapping() {
        // The reference points of a log axis are its decade steps, so those
        // always print and the minors between them print when they fit. Two
        // claims are load-bearing here and neither can be checked by eye: that a
        // numeral is never dropped to make room for a minor, and that no two of
        // them are printed on top of each other at any window size.
        //
        // A test has no font, so the widths come from a stated metric — eight
        // pixels to a glyph of the caption the panel actually prints. The face
        // sets six-tenths of its body as an advance and these numerals are twelve
        // of them at the largest `fit` the panel allows, so seven point two pixels
        // is the widest a glyph here is ever drawn. Eight is above it at every
        // window size, which is what makes the set this test prints a floor rather
        // than a guess; the assertions are about the rule either way.
        let width = |hz: f32| hz_caption(hz).len() as f32 * 8.0;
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
        // The list the ask named — 50 … 90, 200 … 900, 2 k … 9 k and 20 k — every
        // one of them stands on the axis, together with the decade steps the list
        // took as given and the decades' own first minors. Nothing draws a line
        // here that this does not, so this is the whole promise.
        let lined: Vec<f32> = minors.iter().map(|(hz, _)| *hz).collect();
        for hz in [50.0, 60.0, 70.0, 80.0, 90.0]
            .into_iter()
            .chain((2..=9).map(|mantissa| mantissa as f32 * 100.0))
            .chain((2..=9).map(|mantissa| mantissa as f32 * 1_000.0))
            .chain([20_000.0])
        {
            assert!(lined.contains(&hz), "{hz} Hz has no line on the axis");
        }
        // And the axis stops where it stops. The floor came up to 50 Hz, so the
        // tens under it are not marks on this panel at all, and the decade of
        // tens begins whole, at its own step.
        for hz in [20.0, 30.0, 40.0] {
            assert!(
                !lined.contains(&hz),
                "{hz} Hz is lined on an axis that starts at 50 Hz"
            );
        }
        let mut fewest = usize::MAX;
        let mut most = 0usize;
        for (w, h) in [(640.0f32, 460.0), (900.0, 560.0), (1_600.0, 1_000.0)] {
            let Layout { plot, .. } = Layout::new(w, h, dsp::Mode::G7.bands());
            let marks: Vec<(f32, f32, bool)> = minors
                .iter()
                .map(|(hz, step)| (plot.x_of(*hz), width(*hz), *step))
                .collect();
            let printed = printable(&marks, (plot.left, plot.right), 6.0);
            for (index, mark) in marks.iter().enumerate() {
                if mark.2 {
                    assert!(
                        printed.iter().any(|(at, _)| *at == index),
                        "a decade step lost its numeral at x {}",
                        mark.0
                    );
                }
            }
            for pair in printed.windows(2) {
                let needed = (marks[pair[0].0].1 + marks[pair[1].0].1) * 0.5;
                assert!(
                    pair[1].1 - pair[0].1 > needed,
                    "two numerals overlap: {} apart, {} needed",
                    pair[1].1 - pair[0].1,
                    needed
                );
            }
            for (index, centre) in &printed {
                let half = marks[*index].1 * 0.5;
                assert!(
                    *centre - half >= plot.left - 0.5 && *centre + half <= plot.right + 0.5,
                    "a numeral hangs over the frame at x {}",
                    marks[*index].0
                );
            }
            assert!(
                printed.len() > 4,
                "the axis carries {} numerals, fewer than the three it used to",
                printed.len()
            );
            fewest = fewest.min(printed.len());
            most = most.max(printed.len());
        }
        assert!(
            most > fewest,
            "the rule ignores the room it is given: {fewest} numerals and {most}"
        );
        // Why the rule exists at all: a decade's own minors crowd as the
        // mantissa climbs, so "label every one" is a promise the axis cannot
        // keep at its top.
        let plot = plot();
        let gap = |a: f32, b: f32| plot.x_of(b) - plot.x_of(a);
        assert!(
            gap(100.0, 200.0) > 3.0 * gap(800.0, 900.0),
            "{} against {}",
            gap(100.0, 200.0),
            gap(800.0, 900.0)
        );
    }

    #[test]
    fn every_setting_names_its_positions_and_opens_on_one_of_them() {
        let params = EqParams::default();
        for setting in Setting::ALL {
            assert!(!setting.caption().is_empty());
            assert!(!setting.tip().is_empty());
            let (min, max) = setting.bounds(&params);
            let positions = setting.positions();
            assert_eq!(
                max - min + 1,
                positions.len() as i32,
                "{} has a position the parameter does not",
                setting.caption()
            );
            let value = setting.param(&params).value();
            assert!(
                (min..=max).contains(&value),
                "{} opens outside its own range",
                setting.caption()
            );
            assert_ne!(setting.readout(&params, value), "?");
        }
    }

    #[test]
    fn stepping_a_switch_walks_its_positions_and_comes_back_round() {
        let params = EqParams::default();
        let start = Setting::Size.param(&params).value();
        let mut at = start;
        for _ in 0..crate::SIZE_LABELS.len() {
            at = EqUi::step_position(&params, Setting::Size, at, 1);
            assert!(
                (0..crate::SIZE_LABELS.len() as i32).contains(&at),
                "a step left the list of windows"
            );
        }
        assert_eq!(at, start, "a full turn of six positions should arrive home");
        assert_eq!(
            EqUi::step_position(&params, Setting::Size, 0, -1),
            crate::SIZE_LABELS.len() as i32 - 1,
            "the first position steps back to the last"
        );
    }

    #[test]
    fn the_labels_are_the_ladders_own_numbers() {
        let params = EqParams::default();
        let labels: Vec<String> = Fader::ALL
            .iter()
            .map(|fader| fader.label(&params))
            .collect();
        assert_eq!(
            labels,
            ["100", "200", "400", "800", "1.6k", "3.2k", "6.4k", "OUT"]
        );
    }

    #[test]
    fn the_plot_sits_under_the_faders_and_inside_the_window() {
        // The analyser was asked for *under* the sliders, and both have to
        // survive the smallest window the editor will accept. The assertions
        // read the same derivation the drawing does, so a layout that drifts
        // fails here instead of on screen.
        for (w, h) in [(640.0f32, 460.0), (900.0, 560.0), (1_600.0, 1_000.0)] {
            let Layout {
                fit,
                rails,
                plot,
                y_settings,
                ..
            } = Layout::new(w, h, dsp::Mode::G7.bands());
            assert!(plot.top < rails.bottom, "the plot is beside the faders");
            assert!(
                y_settings < rails.bottom,
                "the switches are beside the faders"
            );
            assert!(
                rails.top - rails.bottom > 100.0 * fit,
                "the travel is too short to aim at"
            );
            assert!(
                plot.top - plot.bottom > 60.0 * fit,
                "the plot is too flat to read"
            );
            assert!(
                plot.bottom > -h / 2.0,
                "the plot left the window: {} of {}",
                plot.bottom,
                -h / 2.0
            );
            let left = rails.x[0] - rails.strip_half;
            let right = rails.x[COLUMNS - 1] + rails.strip_half;
            assert!(left > -w / 2.0 && right < w / 2.0, "a fader left the panel");
        }
    }

    #[test]
    fn two_presses_of_one_rail_are_a_double_click_and_a_third_starts_again() {
        // The panel has no double-click event to be handed, only presses, so the
        // pair is counted here — and what the press does with it is write zero,
        // the position the whole ladder is measured from.
        let base = std::time::Instant::now();
        let at = |ms: u64| {
            base.checked_add(std::time::Duration::from_millis(ms))
                .expect("a clock this way past")
        };
        let mut click = RailClick::default();
        assert!(
            !click.press(Fader::Band(0), at(0)),
            "the first press of a pair is only a press"
        );
        assert!(
            click.press(Fader::Band(0), at(200)),
            "the same rail again inside the window is the second of a pair"
        );
        assert!(
            !click.press(Fader::Band(0), at(300)),
            "a third press begins again rather than continuing"
        );
        assert!(
            !click.press(Fader::Band(1), at(320)),
            "another rail is another pair"
        );
        assert!(
            click.press(Fader::Band(1), at(400)),
            "and it pairs like the first"
        );
        let mut slow = RailClick::default();
        assert!(!slow.press(Fader::Out, at(0)));
        assert!(
            !slow.press(Fader::Out, at(DOUBLE_CLICK_MS.as_millis() as u64 + 50)),
            "a slow second press is two separate clicks"
        );
    }

    #[test]
    fn the_meters_lie_under_the_plot_at_either_end_of_the_panel() {
        // The two meters are the ends of the signal this panel sits between, so
        // the row belongs under the analyser — in under the left end, out under
        // the right — rather than beside the title, and the faders keep their
        // travel to the band it takes. A `PeakMeter` draws its numerals on the
        // house row, 16 * fit under its bar, and its ticks 4 * fit above, so
        // both edges are what has to clear the plot's floor and the window's
        // own bottom.
        for (w, h) in [(640.0f32, 460.0), (900.0, 560.0), (1_600.0, 1_000.0)] {
            let Layout {
                fit, plot, meters, ..
            } = Layout::new(w, h, dsp::Mode::G7.bands());
            assert!(
                meters.y + 4.0 * fit < plot.bottom,
                "a meter is behind the spectrum: {} against {}",
                meters.y + 4.0 * fit,
                plot.bottom
            );
            assert!(
                plot.bottom - (meters.y + 4.0 * fit) > 10.0 * fit,
                "the spectrum is sitting on the meters: {} of clearance",
                plot.bottom - (meters.y + 4.0 * fit)
            );
            // The axis's own numerals are drawn on the line 13 * fit below the
            // picture's floor, between it and these ticks, so the two lines of
            // small type in this part of the panel have to clear each other. Half
            // the body size is the ink allowance, which is the same kind of stated
            // metric the widths are measured with.
            let axis_line = plot.bottom - 13.0 * fit;
            assert!(
                axis_line - 6.0 * fit > meters.y + 4.0 * fit,
                "the frequency numerals are on the meters' ticks: {} against {}",
                axis_line - 6.0 * fit,
                meters.y + 4.0 * fit
            );
            assert!(
                axis_line + 6.0 * fit < plot.bottom,
                "the frequency numerals are inside the picture they name"
            );
            // The house row hangs the baseline 16 * fit under the bar, and a
            // numeral prints eight more of itself under the line it rides on:
            // the deepest ink must still stand inside the window, which at the
            // closed band leaves it twelve clear of the edge.
            assert!(
                meters.y - (16.0 + 8.0) * fit > -h / 2.0,
                "a meter's numerals left the window: {} of {}",
                meters.y - 24.0 * fit,
                -h / 2.0
            );
            assert!(
                meters.input - meters.half > plot.left,
                "the input bar is not under the plot"
            );
            assert!(
                meters.output + meters.half <= plot.right,
                "the output bar overruns the frame"
            );
            assert!(
                meters.input - meters.half - meters.label_gap - 10.0 * fit > -w / 2.0,
                "the IN label left the panel"
            );
            assert!(
                meters.input + meters.half < meters.output - meters.half,
                "the two meters overlap"
            );
            // The scale prints nine numerals across a bar, one to each quarter
            // of it, and "−48" drawn at 16 * fit is some twenty of them wide:
            // below this width the numbers of the scale start to touch.
            assert!(
                meters.half / 4.0 > 20.0 * fit,
                "the scale's numerals have no room: {} for a digit",
                meters.half / 4.0
            );
            // The drop counter the standalone build prints stands at the centre
            // of the panel, so both ends of the row have to stay out of the
            // middle of it.
            assert!(
                meters.input + meters.half < 0.0,
                "the input bar reaches the drop counter"
            );
            assert!(
                meters.output - meters.half - meters.label_gap > 0.0,
                "the OUT label stands where the drop counter goes"
            );
        }
    }

    #[test]
    fn the_settings_row_ends_well_inside_the_panel() {
        // Five captions and five strips, and one readout — the window's length
        // and the bins it buys, which is the only part of the row that carries a
        // number and therefore the only part that can grow. It must end short of
        // the two arrows and the cog that close the row, whatever rate the
        // interface is running at. A test has no font, so the words are measured
        // with the metric the axis test states: seven pixels to a glyph, generous
        // to the six-tenths this face sets.
        let glyph = 7.0;
        for (w, h) in [(640.0f32, 460.0), (900.0, 560.0), (1_600.0, 1_000.0)] {
            let Layout { fit, plot, .. } = Layout::new(w, h, dsp::Mode::G7.bands());
            let segment = 17.0 * fit;
            let gap = 3.0 * fit;
            let mut end = plot.left;
            for setting in Setting::ALL {
                let positions = setting.positions().len();
                end += setting.caption().len() as f32 * glyph * fit
                    + 8.0 * fit
                    + positions as f32 * segment
                    + (positions - 1) as f32 * gap
                    + 22.0 * fit;
            }
            // The longest readout there is: the longest window's name, and
            // 48 kHz over 1 024 samples, which is the widest bin the panel can
            // be asked to spell out.
            end += "4k — 46.9 Hz bins".len() as f32 * glyph * fit + 8.0 * fit;
            // Short of the cog, and short of the two arrows that wanted this
            // row's last stretch: at the smallest window the longest row this
            // panel prints ends forty-eight pixels left of the cog's centre, the
            // plate takes sixteen of them, and what is left — thirty-two pixels —
            // is less than two arrows and the targets a pointer needs. They stand
            // on the title's line instead; see
            // `the_arrows_stand_at_the_corner_the_panel_has`.
            assert!(
                end < w / 2.0 - 26.0 * fit - 24.0 * fit,
                "the settings row runs into the cog at {w} x {h}: it ends at {end}"
            );
        }
    }

    /// The pair as the panel places it, so the test argues about the same numbers
    /// the drawing does.
    fn arrows(w: f32, fit: f32, y_title: f32) -> Pair {
        Pair::toolbar([w / 2.0 - 26.0 * fit - 42.0, y_title], Ink::default())
    }

    #[test]
    fn the_arrows_stand_at_the_corner_the_panel_has() {
        // Two glyphs the size of a fader's caption, at the corner of a panel that
        // scales and a pair that does not: the corner has to hold at every size
        // the window can be resized to, which is what these three are.
        for (w, h) in [(640.0f32, 460.0), (900.0, 560.0), (1_600.0, 1_000.0)] {
            let Layout {
                fit,
                y_title,
                rails,
                plot,
                ..
            } = Layout::new(w, h, dsp::Mode::G7.bands());
            let arrows = arrows(w, fit, y_title);
            // On the margin the cog and the analyser's frame end on, so the
            // corner reads as the panel's own edge rather than as a stray mark.
            assert_eq!(
                arrows.redo()[0],
                plot.right,
                "the redo stands where the frame ends"
            );
            // Inside the window, both ways, with its click box and not just its
            // ink: a target hanging off the edge is a target the pointer leaves.
            assert!(
                arrows.redo()[0] + arrows.touch <= w / 2.0,
                "the redo's box leaves the window at {w} x {h}"
            );
            assert!(
                arrows.at[0] - arrows.touch > -w / 2.0,
                "the undo's box leaves the window at {w} x {h}"
            );
            // Above the faders' hit strips: the pair answers a pointer aimed at
            // the corner, and nothing down the panel may answer it too.
            assert!(
                arrows.at[1] - arrows.touch > rails.top,
                "the arrows reach down into the faders at {w} x {h}: their floor is \
                 {}, the travel starts at {}",
                arrows.at[1] - arrows.touch,
                rails.top
            );
            // And clear of the title, which is the only other thing on the line.
            // Measured with the metric the axis test states — seven pixels to a
            // glyph of twelve — scaled to each size the panel prints them at.
            let glyph = |size: f32| 7.0 * (size / 12.0) * fit;
            let end = -w / 2.0
                + 26.0 * fit
                + "NICE EQ".len() as f32 * glyph(20.0)
                + 16.0 * fit
                + dsp::Mode::G7.label().len() as f32 * glyph(12.0);
            assert!(
                arrows.at[0] - arrows.touch > end + 16.0 * fit,
                "the arrows stand on the title at {w} x {h}: it ends at {end}, the \
                 undo's box starts at {}",
                arrows.at[0] - arrows.touch
            );
        }
    }

    #[test]
    fn one_drag_down_a_rail_is_one_step_back() {
        // The frames of one drag on the third rail. The panel wrote the rail on
        // every one of them, because that is what a continuous control means:
        // the value moved three times and the operator moved the fader once.
        let mut history = History::default();
        history.record(gain(Fader::Band(2), 0.0, -1.2));
        history.record(gain(Fader::Band(2), -1.2, -2.6));
        history.record(gain(Fader::Band(2), -2.6, -6.0));
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(gain(Fader::Band(2), 0.0, -6.0)),
            "one step back, to where the drag picked the rail up"
        );
        assert_eq!(
            walk(&mut history, Direction::Redo),
            Some(gain(Fader::Band(2), 0.0, -6.0)),
            "and one step on puts it down where the drag left it"
        );

        // A slip: the pointer went down on a rail, wobbled, and came up on the
        // value it found. The panel cannot know at the time, so it writes the
        // write; the stack is what knows it was nothing.
        history.record(gain(Fader::Band(0), 3.0, 3.0));
        assert!(
            history.can_undo(),
            "and a slip does not eat the step before it"
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(gain(Fader::Band(2), 0.0, -6.0)),
            "so Ctrl-Z still takes back the drag, not the wobble"
        );
    }

    #[test]
    fn a_run_of_writes_folds_onto_its_own_rail_and_a_click_stands_alone() {
        let mut history = History::default();
        // Two notches of the wheel on the output trim: one act.
        history.record(gain(Fader::Out, 0.0, -1.0));
        history.record(gain(Fader::Out, -1.0, -2.0));
        // A band rail, in between: a different control, so a different act even
        // though the numbers are the same shape.
        history.record(gain(Fader::Band(0), 0.0, -2.0));
        // And back to the trim. The run folded at the tip has ended, so this is
        // the operator's second act on that rail and takes back on its own.
        history.record(gain(Fader::Out, -2.0, -4.0));
        // Two clicks on one switch, which has positions and no travel.
        history.record(click(Setting::Style, 0, 1));
        history.record(click(Setting::Style, 1, 0));

        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(click(Setting::Style, 1, 0)),
            "the second click first, and not folded into the first"
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(click(Setting::Style, 0, 1))
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(gain(Fader::Out, -2.0, -4.0))
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(gain(Fader::Band(0), 0.0, -2.0))
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(gain(Fader::Out, 0.0, -2.0)),
            "both trim notches together, from the first of them"
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            None,
            "and no further back than that"
        );

        // A rail pushed up and pulled back down again: the frames were real, and
        // there is nothing there for Ctrl-Z to take back.
        let mut home = History::default();
        home.record(gain(Fader::Band(3), 2.0, 5.5));
        home.record(gain(Fader::Band(3), 5.5, 2.0));
        assert!(
            !home.can_undo(),
            "a rail walked out and back to itself leaves no step behind"
        );
    }

    #[test]
    fn a_step_names_the_control_and_where_it_left_it() {
        assert_eq!(gain(Fader::Band(2), 0.0, -3.5).label(), "BAND 3 -3.5 dB");
        assert_eq!(gain(Fader::Out, -3.5, 0.0).label(), "OUT +0.0 dB");
        assert_eq!(click(Setting::Tap, 0, 2).label(), "SOURCE Both");
        // A position the panel does not have — from a settings file, say — is
        // still a step, and still says which control it belongs to.
        assert_eq!(click(Setting::Mode, 0, 9).label(), "MODE ?");

        // The number the stack folds on: the rails by their column, the trim
        // last of them, and no number at all for a switch.
        assert_eq!(
            gain(Fader::Band(0), 0.0, 1.0).gesture().map(|(_, c, _)| c),
            Some(0)
        );
        assert_eq!(
            gain(Fader::Band(6), 0.0, 1.0).gesture().map(|(_, c, _)| c),
            Some(6)
        );
        assert_eq!(
            gain(Fader::Out, 0.0, 1.0).gesture().map(|(_, c, _)| c),
            Some((COLUMNS - 1) as u64),
            "the trim is a column too, so a notch on it never folds onto a band"
        );
        assert_eq!(click(Setting::Style, 0, 1).gesture(), None);
    }
}
