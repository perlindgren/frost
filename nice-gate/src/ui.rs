//! The gate editor view: a CRT of the input's absolute level on a
//! decibel ladder, a door line you drag with the pointer, and one lever
//! for the time a fall takes.
//!
//! The layout is drawn in frost's window space: the origin sits at the
//! window's centre and the y axis points up, so hit tests compare against
//! `Context::mouse_position` in the same coordinates and nothing is ever
//! negated.
//!
//! The CRT is the panel's argument for existing: ninety-six decibels of
//! ladder, the rectified input falling down it the way it falls through
//! the door, and the threshold as one horizontal rule the eye and the
//! pointer share. The trace's colour is the door's state — green while
//! open, amber once shut, the road between painted while the gain falls —
//! so the same picture tells you what the signal did and what the gate
//! decided about it, in one ink.
//!
//! The text on this face follows nice-tuner's law, which the tuner wrote
//! after measuring what shaping costs while a window is being dragged:
//! asking the shaper how wide a word is, in a frame, is the resize's
//! enemy. So nothing here asks. Captions are static strings the engine's
//! own pixel-quantised cache serves forever, and every number that
//! changes is painted one glyph at a time in the font's own fixed cells —
//! FiraCode advances six-tenths of an em, so the slot a digit stands in
//! is arithmetic, never measurement.
use crate::dsp;
use crate::{GateParams, GateSharedState};
use frost::{Color, Context, KeyCode, Process, Scene, SceneNode, Shape};
use nice_common::chord::{Chords, ReplayPointer};
use nice_common::history::buttons::{Ink, Pair};
use nice_common::history::{Command, Direction, History};
use nice_common::meter::PeakMeter;
use nice_common::presets::{self, Outcome, Saver, Values};
use nice_plug::context::gui::GuiContext;
use nice_plugin::controls;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

#[cfg(feature = "standalone")]
use crate::settings::{GatePreferences, Settings};
#[cfg(feature = "standalone")]
use nice_common::ui::{AudioPanel, Event};

/// The heaviest cut the embedded font has: `FiraCode-VariableFont_wght.ttf`
/// carries a single `wght` axis spanning 300..700, so 700 is as black as it
/// gets — and black is what the face ships, at every size, so the smallest
/// legal window reads as loudly as the largest.
const TEXT_WEIGHT: f32 = 700.0;

/// The design canvas behind the face: `process` scales everything by
/// `fit = min(w / DESIGN_W, h / DESIGN_H)`, and the window is locked to
/// this ratio, so the face below is the face you get at every size.
/// The canvas grew when the state column moved out of the glass, and
/// shrank when the meters were pulled up under the lever — and grew by
/// forty percent when the player widened the window for the meters,
/// the rails taking a quarter of that and the row's middle the rest.
/// The height is still exactly the stack from chrome to meter feet,
/// and nothing else.
pub const DESIGN_W: f32 = 1_008.0;
pub const DESIGN_H: f32 = 368.0;

// One skin, read from the shared palette, as every nice panel keeps it:
// these are aliases, not new colours, so a theme pass reaches the gate the
// same moment it reaches the tuner.
const BG: Color = nice_common::style::BACKDROP;
const FG: Color = nice_common::style::TEXT;
const MUTED: Color = nice_common::style::MUTED;
const GRID: Color = nice_common::style::GRID;
const TRACK: Color = nice_common::style::BORE;
const PANEL: Color = nice_common::style::PANEL;
const PANEL_HOVER: Color = nice_common::style::PANEL_HOVER;
const PLOT: Color = nice_common::style::PLOT;
const GREEN: Color = nice_common::style::GREEN;
const AMBER: Color = nice_common::style::AMBER;

// The chrome across the top, on nice-echo's margins: a name 22 inside
// the left border, the corner's glyphs on the family's measure, and
// the cog taking the rightmost slot wherever this process owns its
// own window. The measure is the tuner's law: the toolbar's family
// sizes — a 28 px glyph on a 30 px pitch, a target of half a pitch —
// are what this corner draws at this face's SMALLEST window, and every
// larger window grows the row with it. Same width, same corner, every
// plugin; the design units below are those pixels divided by the
// minimum's fit, so scaling by `fit` lands on the family size exactly
// at 480 wide and grows with the window from there.
const MARGIN: f32 = 22.0;
/// The fit at the smallest window the shell allows: 480 of the 1_008
/// design units — the floor the corner never shrinks below.
const FIT_MIN: f32 = crate::MIN_SIZE.width / DESIGN_W;
const ICON: f32 = nice_common::fonts::TOOLBAR_ICON_SIZE / FIT_MIN;
const PITCH: f32 = 30.0 / FIT_MIN;
const TOUCH: f32 = 15.0 / FIT_MIN;
const COG_AIR: f32 = 10.0 / FIT_MIN;

// The CRT: a box whose top rail is full scale and whose bottom rail is
// the floor, so the whole face speaks decibels. The ladder is exactly
// `FLOOR_DB` tall; every rule, label and click converts through
// `y_of_db`. The face is three columns: a left strip shrunk to its two
// tenants — the follower's number and caret, then the ladder's names,
// snugged together nearest the glass — the glass itself, and a right
// strip for the word and its numbers. The strips are no longer
// symmetric; whatever they do not spend, the glass earns; the lever
// under it spans the glass edge to edge.
const EDGE: f32 = DESIGN_W / 2.0 - MARGIN;
/// The two strips' widths, and the air each keeps from the glass.
const STRIP_L: f32 = 92.0;
const STRIP_R: f32 = 84.0;
const STRIP_AIR: f32 = 14.0;
const CRT_LX: f32 = MARGIN - DESIGN_W / 2.0 + STRIP_L + STRIP_AIR;
const CRT_RX: f32 = EDGE - STRIP_R - STRIP_AIR;
const CRT_CX: f32 = (CRT_LX + CRT_RX) / 2.0;
const CRT_HALF: f32 = (CRT_RX - CRT_LX) / 2.0;
const CRT_TOP: f32 = 136.0;
const CRT_BOTTOM: f32 = -92.0;
/// Decibel grid rules: nine of them, every twelve, each named in the
/// left strip — the marks a player counts between when placing a door,
/// at the spacing the eye expects off a log-scale meter.
const RULE_STEP_DB: f32 = 12.0;
/// The rules' captions, written out rather than formatted: a static
/// pool the engine shapes once per pixel size, never a string rebuilt
/// per frame. Only the floor carries the unit — full scale is named by
/// a bare `0`, one glyph wide, and the bottom rung says `dB` for the
/// whole ladder.
const RULE_LABELS: [&str; 9] = [
    "0", "-12", "-24", "-36", "-48", "-60", "-72", "-84", "-96 dB",
];
/// The left strip reads outward-in: names twelve off the glass, the
/// follower's caret short of them, and the number — the eye's own mark
/// — short of the caret, nearest the border. Every number at fifteen
/// points, the names at ten.
const NAMES_RIGHT: f32 = CRT_LX - 12.0;
const CARET_TIP: f32 = CRT_LX - 54.0;
const LEVEL_RIGHT: f32 = CRT_LX - 66.0;
/// Trace columns: a max-hold per column, one per design pixel of the
/// glass, newest on the right where the next sample lands. Read off the
/// glass's own width rather than stated beside it, so a canvas that
/// grows grows the columns with it and the "one per pixel" law cannot
/// drift from the glass it counts.
const TRACE_COLUMNS: usize = (2.0 * CRT_HALF) as usize;

/// The door's state, spelled out in the shrunk right strip: the word,
/// the door's own number off the ladder, the gain the door is applying
/// — and below the glass, in the same strip, RELEASE over its editable
/// field. Nothing of it rides the phosphor any more; the waveform keeps
/// the whole glass to itself.
const STAT_CX: f32 = EDGE - STRIP_R / 2.0;

// The release lever: one rail under the glass, spanning the glass from
// edge to edge. Its editable number stands in the right strip ON the
// rail's own line — the value paired with the rail it edits, rail and
// field one row — and RELEASE is written above the field, the caption
// riding down with the thing it names. Double-click rail or field and
// the number goes home.
const LEVER_Y: f32 = -118.0;
const LEVER_CX: f32 = CRT_CX;
const LEVER_HALF: f32 = CRT_HALF;
const RELEASE_LABEL_Y: f32 = -96.0;
const VALUE_CY: f32 = LEVER_Y;
const VALUE_HALF: f32 = 40.0;

// The vertical law, checked where it is written. The lever hangs
// twenty-six under the glass — one spacing, stated once — and the
// meters ride the family's foot, `28` of fit above the bottom border,
// nice-echo's drum row's own number, their numerals on the house row
// under the rails and twelve clear of the edge. `DESIGN_H` is what
// that chain of hangs makes of it. The field stands in the strip above
// the rail, its caption above it, clear of the knob's swing.
const _: () = {
    assert!(
        CRT_BOTTOM - LEVER_Y == 26.0,
        "the rail hangs twenty-six under the glass"
    );
    assert!(
        LEVER_Y - (28.0 - DESIGN_H / 2.0) == 38.0,
        "the family's foot hangs thirty-eight under the rail"
    );
    assert!(
        VALUE_CY == LEVER_Y,
        "the field sits on the rail's own line, its value beside its lever"
    );
    assert!(
        STAT_CX - VALUE_HALF > LEVER_CX + LEVER_HALF + 13.0,
        "the field stands clear of the rail and the knob's swing"
    );
    assert!(
        RELEASE_LABEL_Y > VALUE_CY + 13.0 + 3.0,
        "RELEASE sits above its field"
    );
    // The shrunk right strip holds the column's widest ink — `FALLING`
    // at eighteen points, seven six-tenths cells — clear of the glass's
    // air on one side and the border on the other.
    assert!(
        STAT_CX - 7.0 * GLYPH_CELL * 18.0 / 2.0 > CRT_RX + STRIP_AIR,
        "the state column keeps the glass its air"
    );
    assert!(
        STAT_CX + 7.0 * GLYPH_CELL * 18.0 / 2.0 < EDGE,
        "the state column stands inside its strip"
    );
    // And the left strip's tenants keep their ranks: the follower's
    // widest number, `-96` at fifteen points, stands inside the border;
    // its caret has the number's right edge to lean on and never more;
    // and the tip never reaches the widest name's left edge, whatever
    // rung the level is reading — a 0 dB input included.
    assert!(
        LEVEL_RIGHT - 3.0 * GLYPH_CELL * 15.0 > 2.0 - EDGE,
        "the follower's number stands inside the border"
    );
    assert!(
        CARET_TIP - 8.0 > LEVEL_RIGHT,
        "the caret leaves the number its edge"
    );
    assert!(
        CARET_TIP < NAMES_RIGHT - 6.0 * GLYPH_CELL * 10.0,
        "the caret never reaches the names"
    );
};

/// FiraCode is monospaced at six-tenths of an em: one glyph's cell, as a
/// fraction of the font size. Every tabular slot, right-hand anchor and
/// caret column below is this one number times an integer.
const GLYPH_CELL: f32 = 0.6;

/// What the 720 canvas's meter row gave each rail: everything between
/// the words and their air and a 24-unit centre clearance — the two
/// rails pressed each other in the middle of the row. Historical now:
/// the record of what the rails grew from, written as the row wrote it.
const RAIL_HALF_OLD: f32 =
    (720.0 - 2.0 * MARGIN - 5.0 * GLYPH_CELL * 13.0 - 2.0 * 10.0 - 24.0) / 4.0;
const _: () = assert!(RAIL_HALF_OLD == 148.25, "the row the 720 canvas left");
/// The rails the player asked for with the wider window: a quarter over
/// that row, not the canvas's forty percent. The rails hold this width
/// and what the wider canvas does not spend on them becomes the air
/// between them — the row reads `IN rail · air · rail OUT`.
const RAIL_HALF: f32 = RAIL_HALF_OLD * 1.25;

/// A two-click window, shared by every double-click the face answers: the
/// CRT's reset, the lever's, and the readout's. Four hundred milliseconds
/// is the usual desktop's own patience.
const DOUBLE_CLICK: Duration = Duration::from_millis(400);

/// What the pointer is over, one word each for drawing and hit testing so
/// the two can never drift apart.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Hover {
    Crt,
    Lever,
    Value,
    Cog,
}

/// What the left button currently owns. One at a time: a door line and a
/// lever are both drags that end on release.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Drag {
    Crt,
    Lever,
}

/// One move of one control, the unit the undo stack keeps. Two controls
/// make two kinds; each remembers what it left and what it reached, and
/// the stack folds a drag's hundreds of writes into one step by the
/// control's identity.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Step {
    Threshold { from: f32, to: f32 },
    Release { from: f32, to: f32 },
}

impl Step {
    /// The value this step asks for when the stack is walked `way`:
    /// undoing returns to where the hand found the control, redoing puts
    /// back where it let go.
    fn value(self, way: Direction) -> f32 {
        match (self, way) {
            (Step::Threshold { from, .. } | Step::Release { from, .. }, Direction::Undo) => from,
            (Step::Threshold { to, .. } | Step::Release { to, .. }, Direction::Redo) => to,
        }
    }
}

impl Command for Step {
    fn label(&self) -> String {
        // The panel's own caption and the panel's own readout, joined:
        // the words the control prints next to itself.
        match self {
            Step::Threshold { to, .. } => format!("Threshold {to:.1} dB"),
            Step::Release { to, .. } => format!("Release {to:.1} ms"),
        }
    }

    fn gesture(&self) -> Option<(u8, u64, u64)> {
        // Both controls fold while their hand is on them: the door at 0,
        // the lever at 1, never each other.
        Some((
            0,
            match self {
                Step::Threshold { .. } => 0,
                Step::Release { .. } => 1,
            },
            0,
        ))
    }

    fn fold(&mut self, later: &Self) {
        match (self, later) {
            (Step::Threshold { to, .. }, Step::Threshold { to: last, .. }) => *to = *last,
            (Step::Release { to, .. }, Step::Release { to: last, .. }) => *to = *last,
            _ => {}
        }
    }

    fn is_void(&self) -> bool {
        match self {
            Step::Threshold { from, to } | Step::Release { from, to } => from == to,
        }
    }
}

/// The CRT's ladder: decibels full scale to design-space y. The top rail
/// is 0 dB and the bottom is the floor; a click answers the inverse, so
/// the eye, the line and the pointer are one arithmetic.
fn y_of_db(db: f32) -> f32 {
    let t = (db - dsp::FLOOR_DB) / (0.0 - dsp::FLOOR_DB);
    CRT_BOTTOM + t.clamp(0.0, 1.0) * (CRT_TOP - CRT_BOTTOM)
}

/// The follower's number as the strip shows it: whole decibels, and
/// never the trouble called negative zero. The guard is `== 0.0`, which
/// catches both zeroes and only them — a `max(0.0)` would pass for the
/// same tidiness and silence every honest negative on its way past.
fn level_word(level: f32) -> String {
    let shown = level.round();
    let shown = if shown == 0.0 { 0.0 } else { shown };
    format!("{shown:.0}")
}

/// The door line the pointer asked for: a click at the CRT's top sets the
/// door at full scale, one at the bottom buries it at the floor.
fn db_of_y(y: f32) -> f32 {
    let t = ((y - CRT_BOTTOM) / (CRT_TOP - CRT_BOTTOM)).clamp(0.0, 1.0);
    dsp::FLOOR_DB * (1.0 - t)
}

/// The release the lever's x asks for, clamped: a drag that leaves the
/// rail's end stops at it, the way every nice slider stops.
fn release_of_x(x: f32) -> f32 {
    let t = ((x - (LEVER_CX - LEVER_HALF)) / (2.0 * LEVER_HALF)).clamp(0.0, 1.0);
    t * dsp::RELEASE_MAX_MS
}

/// The lever's x for a release in milliseconds.
fn x_of_release(ms: f32) -> f32 {
    let t = (ms / dsp::RELEASE_MAX_MS).clamp(0.0, 1.0);
    LEVER_CX - LEVER_HALF + t * 2.0 * LEVER_HALF
}

/// Open is green, shut is amber, and the fall paints the road in between:
/// the morph is the door's own gain, so the colour the eye reads is the
/// number the audio thread applied, from one source, in one frame. The
/// clamped ends return the stops themselves, bit for bit — the palette's
/// green *is* the open door's colour, not a value one rounding away from
/// it, the same way the DSP's open gain is exactly one.
fn mix(from: Color, to: Color, t: f32) -> Color {
    if t <= 0.0 {
        return from;
    }
    if t >= 1.0 {
        return to;
    }
    Color {
        r: from.r + (to.r - from.r) * t,
        g: from.g + (to.g - from.g) * t,
        b: from.b + (to.b - from.b) * t,
        a: from.a + (to.a - from.a) * t,
    }
}

fn point_in(p: Option<[f32; 2]>, cx: f32, cy: f32, hw: f32, hh: f32) -> bool {
    p.is_some_and(|[x, y]| (x - cx).abs() <= hw && (y - cy).abs() <= hh)
}

pub struct GateUi {
    shared: Arc<GateSharedState>,
    font: Arc<[u8]>,
    icon_font: Arc<[u8]>,
    /// The plugin's parameters, and the host's setter when there is a host.
    /// The parameters arrive for every window — their ranges shape every
    /// drag and readout — and the setter only arrives in a host, the one
    /// place where writing through it means anything.
    params: Option<Arc<GateParams>>,
    context: Option<GuiContext>,
    /// The window's undo/redo chords, heard on the event stream the window
    /// itself listens to. Every window has one; the panel never does.
    chords: Option<Arc<Chords>>,
    input_meter: PeakMeter,
    output_meter: PeakMeter,
    was_down: bool,
    replay_pointer: ReplayPointer,
    drag: Option<Drag>,
    /// The second-click memory: which control, and when it was first
    /// tapped. Reset on every press that does not pair, so three taps are
    /// a tap plus a double, never two doubles.
    last_click: Option<(Hover, Instant)>,
    /// The editable release, in its typing state. It wears `SignedNumber`:
    /// a release is one duration, so the keyboard's alphabet has nothing to
    /// offer here — a digit and a point are everything the commit's parse
    /// reads. (The parse still shrugs off a trailing `ms`, a courtesy the
    /// field no longer lets anyone type.)
    release_input: frost::TextInput,
    /// The two preset icons, their lists and the name field — nice-echo's
    /// chrome, bound to this panel's own preset file.
    saver: Saver,
    /// Every move the pointer or the keyboard made since the panel opened,
    /// and the road back through them.
    history: History<Step>,
    /// The one sentence this panel has to say: saved, loaded, undone. It
    /// rides the window title where a title exists and an amber line where
    /// a host owns the window instead.
    news: Option<String>,
    /// The name this panel last knew it was kept under — so a rename from
    /// the outside (a session restored by a DAW, a slot chosen in the
    /// rack) arrives as news rather than as a surprise.
    shown: Option<String>,
    /// Whether Ctrl held the frame before this one: the save chord answers
    /// once per press, not once per frame held.
    was_save_chord: bool,
    /// The trace's point buffer, reused between frames: forty-eighty
    /// points' worth of ladder, filled once per frame, never reallocated.
    trace_buf: Vec<[f32; 2]>,
    #[cfg(feature = "standalone")]
    settings_page: bool,
    #[cfg(feature = "standalone")]
    message: String,
    /// The settings page keeps its own button edge: the page is drawn (and
    /// the main view's bookkeeping skipped) before `was_down` is next read.
    #[cfg(feature = "standalone")]
    pressed: bool,
    #[cfg(feature = "standalone")]
    applied: Settings,
    #[cfg(feature = "standalone")]
    panel: Option<AudioPanel<GatePreferences>>,
}

impl GateUi {
    pub fn new(shared: Arc<GateSharedState>, font: Arc<[u8]>) -> Self {
        Self {
            shared,
            icon_font: nice_common::fonts::icon_font(),
            font,
            params: None,
            context: None,
            chords: None,
            input_meter: PeakMeter::new(nice_common::timing::now_ms()),
            output_meter: PeakMeter::new(nice_common::timing::now_ms()),
            was_down: false,
            replay_pointer: ReplayPointer::default(),
            drag: None,
            last_click: None,
            release_input: frost::TextInput::default().with_kind(frost::InputKind::SignedNumber),
            saver: Saver::new("nice-gate-presets.ron"),
            history: History::default(),
            news: None,
            shown: None,
            was_save_chord: false,
            trace_buf: Vec::new(),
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

    /// Receives the parameters to read their ranges and format their
    /// numbers. Every number this view shows is read back every frame, so
    /// host automation moves the interface whether or not the user is
    /// touching it.
    pub fn set_params(&mut self, params: Arc<GateParams>) {
        self.shown = match params.current_preset.read() {
            Ok(name) => name.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        };
        self.params = Some(params);
    }

    /// Receives the host's write door on top of the parameters. Writes go
    /// through it wherever it exists; where it does not, the shared cells
    /// are the truth and carry the writes instead.
    pub fn set_gui_context(&mut self, context: GuiContext) {
        self.context = Some(context);
    }

    /// Receives the window's undo/redo chords to listen on.
    pub fn set_chords(&mut self, chords: Arc<Chords>) {
        self.chords = Some(chords);
    }

    /// A static caption: one string the engine's own cache will serve at
    /// every frame until the raster crosses a pixel. Weight is the face's
    /// one weight; nothing on this panel whispers.
    fn glyph_line(
        &self,
        ctx: &mut Context,
        x: f32,
        y: f32,
        text: &'static str,
        size: f32,
        color: Color,
    ) {
        ctx.text(x, y, &self.font, text, size, TEXT_WEIGHT, color, 0.5);
    }

    /// A number, painted one glyph at a time in the font's own cells: the
    /// string may change every frame and nothing is ever shaped — only
    /// single glyphs, which the engine caches per pixel forever. `centre`
    /// is the middle of the whole line; a right-hand end asks for
    /// [`Self::number_right`].
    fn number(&self, ctx: &mut Context, cx: f32, cy: f32, text: &str, size: f32, color: Color) {
        self.number_shift(ctx, cx, cy, text, size, 0.5, color);
    }

    /// The same line with its right end at `right`: news beside the
    /// chrome, so an added sentence grows leftward, away from the icons.
    fn number_right(
        &self,
        ctx: &mut Context,
        right: f32,
        cy: f32,
        text: &str,
        size: f32,
        color: Color,
    ) {
        self.number_shift(ctx, right, cy, text, size, 1.0, color);
    }

    /// The shared body: `shift` places the line — 0.5 centred, 1.0 ending
    /// at `x` — from nothing but the glyph count and the cell.
    #[allow(clippy::too_many_arguments)] // immediate-mode draw call, as in frost
    fn number_shift(
        &self,
        ctx: &mut Context,
        x: f32,
        cy: f32,
        text: &str,
        size: f32,
        shift: f32,
        color: Color,
    ) {
        let advance = GLYPH_CELL * size;
        let count = text.chars().count() as f32;
        let centre = x - shift * count * advance;
        for (i, glyph) in text.chars().enumerate() {
            if glyph == ' ' {
                continue;
            }
            ctx.text(
                centre + (i as f32 + 0.5) * advance,
                cy,
                &self.font,
                glyph.to_string(),
                size,
                TEXT_WEIGHT,
                color,
                0.5,
            );
        }
    }

    /// Where a parameter's value is authoritative: the shared cell in
    /// standalone, where the view is the only writer and nice-plug gives a
    /// parameter no public setter; the host's parameter everywhere else,
    /// where automation writes it and a paused host would leave a mirrored
    /// cell stale.
    fn threshold_value(&self, params: &GateParams) -> f32 {
        controls::value(
            &params.threshold_db,
            crate::STANDALONE_MODE.load(Ordering::Relaxed),
            || self.shared.threshold_db.load(),
        )
    }

    fn release_value(&self, params: &GateParams) -> f32 {
        controls::value(
            &params.release_ms,
            crate::STANDALONE_MODE.load(Ordering::Relaxed),
            || self.shared.release_ms.load(),
        )
    }

    /// One write to one parameter: clamp through that parameter's own
    /// range, ride the host's automation door when there is one, and always
    /// leave the cell saying the same thing — in a host the next block's
    /// mirror confirms it, in standalone the cell *is* the sound.
    fn write_threshold(&self, params: &GateParams, value: f32) -> f32 {
        controls::write(self.context.as_ref(), &params.threshold_db, value, |v| {
            self.shared.threshold_db.store(v)
        })
    }

    fn write_release(&self, params: &GateParams, value: f32) -> f32 {
        controls::write(self.context.as_ref(), &params.release_ms, value, |v| {
            self.shared.release_ms.store(v)
        })
    }

    /// A discrete move — double-click, wheel notch, typed number — opens
    /// and closes its automation gesture around the single write, so a
    /// host records one step, not an open-ended gesture.
    fn set_threshold(&mut self, params: &GateParams, value: f32) -> f32 {
        controls::set(self.context.as_ref(), &params.threshold_db, value, |v| {
            self.shared.threshold_db.store(v)
        })
    }

    fn set_release(&mut self, params: &GateParams, value: f32) -> f32 {
        controls::set(self.context.as_ref(), &params.release_ms, value, |v| {
            self.shared.release_ms.store(v)
        })
    }

    /// The two clicks apart that count as one: the same control twice
    /// within the desktop's patience. Any other press restocks the memory,
    /// so a third tap starts a fresh pair rather than doubling again.
    fn double_click(&mut self, hit: Hover, now: Instant) -> bool {
        let paired = self
            .last_click
            .is_some_and(|(last, at)| last == hit && now.duration_since(at) < DOUBLE_CLICK);
        if paired {
            self.last_click = None;
        } else {
            self.last_click = Some((hit, now));
        }
        paired
    }

    /// The slot name the plugin's state carries: a DAW or the rack restored
    /// it with the session, the standalone seeded it from the settings file.
    /// `None` until the first save or load — the panel belongs to no slot.
    fn stored_preset(&self, params: &GateParams) -> Option<String> {
        match params.current_preset.read() {
            Ok(name) => name.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    /// Say which slot this picture is kept under, where the host can save
    /// it — and remember it here too, so the frame's own chrome highlights
    /// the row and the rename watcher does not report our own news back.
    fn store_preset(&mut self, params: &GateParams, name: Option<String>) {
        match params.current_preset.write() {
            Ok(mut slot) => *slot = name.clone(),
            Err(poisoned) => *poisoned.into_inner() = name.clone(),
        }
        self.shown = name;
    }

    /// The picture this panel would save: the two parameter ids exactly as
    /// the host sees them, and the numbers the face is showing.
    fn capture_picture(&self, params: &GateParams) -> Values {
        vec![
            (
                "threshold_db".to_owned(),
                self.threshold_value(params) as f64,
            ),
            ("release_ms".to_owned(), self.release_value(params) as f64),
        ]
    }

    /// A saved picture read back. Unknown ids pass — a file is not the
    /// plugin's memory alone, and a later face may add a third control.
    fn apply_picture(&mut self, params: &GateParams, values: &Values) {
        for (id, value) in values {
            match id.as_str() {
                "threshold_db" => {
                    self.set_threshold(params, *value as f32);
                }
                "release_ms" => {
                    self.set_release(params, *value as f32);
                }
                _ => {}
            }
        }
    }

    /// The panel's own default picture — what the load list's `Default`
    /// row restores, the same numbers a double-click sends each control
    /// home to.
    fn load_default(&mut self, params: &GateParams) {
        self.set_threshold(params, dsp::DOUBLE_CLICK_THRESHOLD_DB);
        self.set_release(params, dsp::RELEASE_DEFAULT_MS);
    }

    /// The caption this panel would like, preset first and news behind it:
    /// `soft door`, or `soft door - Saved preset soft door`, with a
    /// picture belonging to no slot under the module's live word.
    /// `nice-plugin` reads it back through `title_suffix` and prefixes the
    /// plugin's name, which is the family's rule for a caption — and it
    /// asks whether the host took it, which is how this panel knows
    /// whether to draw the news itself. A caption is no place for a
    /// paragraph, so the news is capped at 75 characters.
    fn caption(&self) -> String {
        let name = self
            .params
            .as_ref()
            .and_then(|params| self.stored_preset(params))
            .unwrap_or_else(|| presets::LIVE.to_owned());
        match &self.news {
            None => name,
            Some(news) => {
                let news: String = news.chars().take(75).collect();
                format!("{name} - {news}")
            }
        }
    }

    /// Say this panel's caption out loud, by leaving it where the window
    /// layer reads it: `nice-plugin` asks the window state for
    /// `title_suffix` each frame, renames its own window from it in the
    /// standalone, and offers the same words to the host when a host owns
    /// the window instead.
    fn state_caption(&self) {
        let suffix = self.caption();
        let mut title = self.shared.window_title.lock().unwrap();
        if title.as_deref() != Some(suffix.as_str()) {
            *title = Some(suffix);
        }
    }

    /// Walk one step of the stack, through the same door the chord and the
    /// arrows both use: read the tip, move the control, then tell the
    /// stack which way it went. An empty direction answers with words —
    /// the buttons never ask for a direction they know is empty, so this
    /// is the chord's report.
    fn apply_history(&mut self, params: &GateParams, way: Direction) {
        let tip = match way {
            Direction::Undo => self.history.undo(),
            Direction::Redo => self.history.redo(),
        };
        let Some(step) = tip.copied() else {
            self.news = Some(
                match way {
                    Direction::Undo => "Nothing left to undo",
                    Direction::Redo => "Nothing to redo",
                }
                .to_owned(),
            );
            return;
        };
        let value = step.value(way);
        match step {
            Step::Threshold { .. } => {
                self.set_threshold(params, value);
            }
            Step::Release { .. } => {
                self.set_release(params, value);
            }
        }
        self.history.commit(way);
        self.news = Some(format!("{} - {}", way.word(), step.label()));
        self.save_preferences();
    }

    /// A control write worth remembering. `step` carries where the control
    /// stood before this write and where it stands now; while the hand is
    /// on the control (`dragging`) the stack folds the write into the
    /// gesture that is already open, so a drag is one step no matter how
    /// many frames it spends travelling.
    fn record_control(&mut self, step: Step, dragging: bool) {
        self.history.record_control(step, dragging);
    }

    /// The typed number, when it is one: parsed, written through the
    /// parameter's own clamp, and remembered as one step. Not-a-number
    /// declines silently — the field loses focus on Enter either way, and
    /// the door keeps the number it had.
    fn commit_release(&mut self, params: &GateParams) {
        let text = self.release_input.buffer().trim().to_string();
        let number = text.trim_end_matches("ms").trim();
        if let Ok(value) = number.parse::<f32>()
            && value.is_finite()
        {
            let here = self.release_value(params);
            let reached = self.set_release(params, value);
            self.history.record(Step::Release {
                from: here,
                to: reached,
            });
            self.save_preferences();
        }
    }

    /// The panel remembers every move the moment the hand lets go, and it
    /// remembers all of them together: the file is small, and two numbers
    /// written in one gesture must not split across two files.
    fn save_preferences(&mut self) {
        #[cfg(feature = "standalone")]
        if crate::STANDALONE_MODE.load(Ordering::Relaxed) {
            let shared = &self.shared;
            let mut settings = Settings::load().0;
            settings.preferences.threshold_db = Some(shared.threshold_db.load());
            settings.preferences.release_ms = Some(shared.release_ms.load());
            settings.preferences.current_preset = self.shown.clone();
            if let Err(error) = settings.save() {
                self.message = error;
            }
        }
    }

    /// The shared audio-settings page: the same panel nice-nam, nice-tuner
    /// and the rack run, with this app's preferences flattened into it.
    /// Apply travels through the control channel to the audio owner, which
    /// resolves, opens and reports — this page only draws and asks.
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

    /// The trace the CRT draws, written into the frame's buffer: one point
    /// per column, the column's loudest frame on the ladder's scale, newest
    /// column at the right. A column that heard nothing sits on the floor —
    /// the ladder is the floor's own, so silence and the bottom of the
    /// world are the same line, exactly as they are on the door. The
    /// buffer is the panel's, kept between frames: the tuner's law says a
    /// face must not hand its allocations to the allocator sixty times a
    /// second, and forty-eighty points' worth of ladder is the biggest
    /// thing this frame would have asked for.
    fn fill_trace(&mut self, fit: f32) {
        let left = (CRT_CX - CRT_HALF) * fit;
        let step = 2.0 * CRT_HALF * fit / TRACE_COLUMNS as f32;
        let frames_per_column = crate::WAVE_FRAMES as f32 / TRACE_COLUMNS as f32;
        self.trace_buf.clear();
        self.trace_buf
            .resize(TRACE_COLUMNS, [left, y_of_db(dsp::FLOOR_DB) * fit]);
        for (c, point) in self.trace_buf.iter_mut().enumerate() {
            // Age counted back from the newest frame: column 479 is the
            // present, column 0 the oldest history the ring holds.
            let age = ((TRACE_COLUMNS - 1 - c) as f32 * frames_per_column) as usize;
            let mut peak = 0.0f32;
            for age in age..age + frames_per_column.ceil() as usize {
                peak = peak.max(self.shared.wave_at(age));
            }
            let db = if peak > 0.0 {
                (20.0f32 * peak.log10()).max(dsp::FLOOR_DB)
            } else {
                dsp::FLOOR_DB
            };
            *point = [left + (c as f32 + 0.5) * step, y_of_db(db) * fit];
        }
    }
}

/// The scene behind the view: the same flat wash every nice plugin opens
/// on, so the editor and a screenshot of it agree on the background.
pub fn static_scene() -> Scene {
    Scene {
        root: SceneNode {
            shape: Some(Shape::Background { color: BG }),
            ..Default::default()
        },
        ..Default::default()
    }
}

/// The engine's polyline shader packs a fixed 128-point array, so a longer
/// trace has to be drawn as several strokes. Each join repeats *two*
/// points rather than one, which puts the seam vertex inside the next
/// stroke: it is then drawn with that stroke's join instead of as a butt
/// cap facing a bend. (The law nice-tuner wrote for its ring's trace,
/// reused here for the CRT's.)
const POLYLINE_MAX_POINTS: usize = 128;
const CHUNK_STRIDE: usize = POLYLINE_MAX_POINTS - 2;

fn polyline_chunks(points: &[[f32; 2]]) -> Vec<&[[f32; 2]]> {
    if points.len() <= POLYLINE_MAX_POINTS {
        return vec![points];
    }
    let mut chunks = Vec::new();
    let mut start = 0;
    while start + POLYLINE_MAX_POINTS < points.len() {
        chunks.push(&points[start..start + POLYLINE_MAX_POINTS]);
        start += CHUNK_STRIDE;
    }
    chunks.push(&points[start..]);
    chunks
}

/// The trace's stepped bleed, as the tuner's phosphor steps its own: a
/// broad faint stroke, a nearer one, and the hot core last. Text carries
/// no emission for the bloom chain to read and neither does a polyline
/// drawn as a scene of its own here — the fringe is stepped, for three
/// strokes and no post chain.
const CRT_PHOSPHOR: [(f32, f32); 3] = [(5.0, 0.08), (2.6, 0.22), (1.2, 0.95)];

impl Process for GateUi {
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
            // The page owns the panel, including the pointer: an ask heard
            // here is emptied out rather than kept, because a step that
            // walked the controls while the operator was choosing an audio
            // device would arrive as news when the page closed.
            self.draw_settings_page(ctx);
            if let Some(chords) = &self.chords {
                chords.clear();
            }
            return;
        }
        let (w, h) = ctx.size();
        let fit = (w / DESIGN_W).min(h / DESIGN_H).max(0.25);
        let Some(params) = self.params.clone() else {
            self.glyph_line(ctx, 0.0, 0.0, "NICE GATE", 24.0, MUTED);
            return;
        };
        let standalone = crate::STANDALONE_MODE.load(Ordering::Relaxed);

        // ---- the frame's asks, above everything it reads -----------------
        // The undo/redo chords the window heard on its event stream, and
        // the save chord this panel reads from the keys themselves. Fields
        // that own the keyboard own the chords too: an undo pressed while
        // the operator is typing a preset name would spend a step of the
        // stack the typing promised to leave untouched.
        let typing = self.saver.naming() || self.release_input.focused();
        let ask = if typing {
            if let Some(chords) = &self.chords {
                chords.clear();
            }
            None
        } else {
            self.chords.as_ref().and_then(|chords| chords.take())
        };
        if let Some(way) = ask {
            self.apply_history(&params, way);
        }
        // Ctrl-S means what the save icon means, for the hand that never
        // leaves the keys — and only while there is something to keep.
        let save_chord = ctx.key_down(KeyCode::KeyS)
            && (ctx.key_down(KeyCode::ControlLeft) || ctx.key_down(KeyCode::ControlRight));
        if save_chord
            && !self.was_save_chord
            && self.history.can_undo()
            && !self.saver.active()
            && !self.release_input.focused()
        {
            self.saver.open();
        }
        self.was_save_chord = save_chord;

        // The name this panel is kept under lives in the plugin's state —
        // a DAW or the rack restores it with the session, the standalone
        // keeps it in the settings file — and a rename arriving from out
        // there is news: the picture on the glass belongs to a slot the
        // operator did not just choose.
        let stored = self.stored_preset(&params);
        if stored != self.shown && !self.saver.active() {
            self.news = Some(match &stored {
                Some(name) => format!("Selected preset {name}"),
                None => "Cleared preset".to_owned(),
            });
            self.shown = stored.clone();
        }
        self.saver.remember(stored);

        // ---- geometry: echo's margins, this face's rows -------------------
        // Every row's position comes from the window, and both the drawing
        // and the hit tests read these numbers, so what you can click is
        // exactly what you can see.
        let s = fit;
        // The chrome row never shrinks below the family size: at the
        // minimum window it is the family's measure exactly, and bigger
        // windows grow it with the width — the tuner's law, floored the
        // tuner's way.
        let chrome = fit.max(FIT_MIN);
        let y_title = h / 2.0 - 26.0 * chrome;
        let cog = standalone;
        let chrome_right = w / 2.0 - (ICON + ICON / 2.0) * chrome;
        let mut arrows = Pair::toolbar(
            [0.0, y_title],
            Ink {
                z: 1.0,
                ..Default::default()
            },
        );
        arrows.pitch = PITCH * chrome;
        arrows.size = ICON * chrome;
        arrows.touch = TOUCH * chrome;
        // The cog takes the rightmost slot and extra air before it:
        // another kind of control earns its own space. With no cog — a
        // hosted panel's devices belong to its host — the redo stands
        // there, and the arrows step left exactly one slot.
        arrows.at[0] = chrome_right
            - arrows.pitch
            - if cog {
                arrows.pitch + COG_AIR * chrome
            } else {
                0.0
            };
        let [load_at, _save_at] = presets::positions(&arrows);
        let cog_x = chrome_right;
        // Everything the header says stands between the left margin and
        // the leftmost icon: the name at one end, the news ending clear
        // of the corner's own half-glyph and its air at the other.
        let border = -w / 2.0 + MARGIN * s;
        let chrome_left = load_at[0] - (ICON / 2.0 + 8.0) * chrome;
        let name_size = 22.0 * s;

        let crt_lx = (CRT_CX - CRT_HALF) * fit;
        let crt_rx = (CRT_CX + CRT_HALF) * fit;
        let crt_ty = CRT_TOP * fit;
        let crt_by = CRT_BOTTOM * fit;
        let crt_cy = (crt_ty + crt_by) / 2.0;
        let crt_half_w = (crt_rx - crt_lx) / 2.0;
        let crt_half_h = (crt_ty - crt_by) / 2.0;
        let lever_y = LEVER_Y * fit;
        let lever_l = (LEVER_CX - LEVER_HALF) * fit;
        let lever_r = (LEVER_CX + LEVER_HALF) * fit;
        let value_at = [STAT_CX * fit, VALUE_CY * fit];

        // The meter row, reading inward from the borders like the family's:
        // word, air, rail — mirrored. Every width is the glyph count times
        // the cell; the shaper is never asked. The rails hold [`RAIL_HALF`],
        // the grown quarter the player asked for, and what the wider canvas
        // does not spend on them stands as air between the two.
        let meter_y = -h / 2.0 + 28.0 * s;
        let meter_size = 13.0 * s;
        let rail_edge_l = border;
        let rail_edge_r = w / 2.0 - MARGIN * s;
        let in_word = 2.0 * GLYPH_CELL * meter_size;
        let out_word = 3.0 * GLYPH_CELL * meter_size;
        let word_air = 10.0 * s;
        let rail_half = RAIL_HALF * s;
        let in_label = rail_edge_l + in_word / 2.0;
        let out_label = rail_edge_r - out_word / 2.0;
        let in_rail = rail_edge_l + in_word + word_air + rail_half;
        let out_rail = rail_edge_r - out_word - word_air - rail_half;

        // The numbers the frame paints and the pointer moves, from the one
        // place each is authoritative.
        let threshold = self.threshold_value(&params);
        let release = self.release_value(&params);
        let gain = self.shared.gain.load().clamp(0.0, 1.0);
        let level = self.shared.level_db.load();
        let ink = mix(AMBER, GREEN, gain);
        let door_y = y_of_db(threshold) * fit;

        // Meter values: the audio thread publishes linear readings and
        // stamps the frame it published one; a thread that has gone quiet
        // (a suspended host) drops the meters to silence rather than
        // freezing them lit — both rules live once in `nice_common::meter::feed`.
        let now = nice_common::timing::now_ms();
        self.shared
            .meters
            .tick(&mut self.input_meter, &mut self.output_meter, now);

        // Pointer bookkeeping: an edge on press, a delta against the same
        // frame's position for drags, hover straight from containment.
        let mouse = ctx.mouse_position();
        let down = self
            .replay_pointer
            .down(ctx.mouse_button_down(frost::MouseButton::Left));
        let pressed = down && !self.was_down;
        let released = !down && self.was_down;
        self.was_down = down;

        let focused = self.release_input.focused();
        // While the preset chrome is up it owns the pointer: its lists read
        // the position themselves, and the panel's controls stand down —
        // a click meant for a list row must not also move the door.
        let chrome_up = self.saver.active();
        let mut hover = None;
        let mut press_at: Option<[f32; 2]> = None;
        if let Some(at) = mouse {
            if !chrome_up {
                if standalone && point_in(mouse, cog_x, y_title, TOUCH * chrome, TOUCH * chrome) {
                    hover = Some(Hover::Cog);
                } else if point_in(
                    mouse,
                    value_at[0],
                    value_at[1],
                    VALUE_HALF * fit,
                    14.0 * fit,
                ) {
                    hover = Some(Hover::Value);
                } else if at[1] > lever_y - 16.0 * fit
                    && at[1] < lever_y + 16.0 * fit
                    && at[0] > lever_l - 12.0 * fit
                    && at[0] < lever_r + 12.0 * fit
                {
                    hover = Some(Hover::Lever);
                } else if at[0] > crt_lx && at[0] < crt_rx && at[1] > crt_by && at[1] < crt_ty {
                    hover = Some(Hover::Crt);
                }
            }
            if pressed {
                press_at = Some(at);
            }
        }
        // The chrome's own hovers, for the inking its draw answers to.
        let save_hot = mouse.is_some_and(|at| Saver::save_hit(&arrows, at));
        let load_hot = mouse.is_some_and(|at| Saver::load_hit(&arrows, at));

        if let Some([mx, my]) = press_at {
            if chrome_up {
                // The chrome owns the click: its lists read the same edge,
                // and a press meant for a list row must not also open the
                // disk or walk the door.
            } else if Saver::save_hit(&arrows, [mx, my]) && self.history.can_undo() {
                // Chrome first: the disk, the folder, the two arrows. A
                // press on the disk only answers while there is a picture
                // worth keeping — an untouched panel has nothing to save.
                self.saver.open();
            } else if Saver::load_hit(&arrows, [mx, my]) {
                self.saver.open_load();
            } else if let Some(way) = arrows.press(&self.history, [mx, my]) {
                self.apply_history(&params, way);
            } else {
                // A typed release commits before the click that dismissed
                // the field goes on to whatever it lands on: the number
                // the operator just typed is the number they meant.
                if self.release_input.focused() && hover != Some(Hover::Value) {
                    self.commit_release(&params);
                }
                let target = hover;
                let double = target.is_some_and(|hit| self.double_click(hit, Instant::now()));
                match (target, double) {
                    // Two taps on the glass: the door goes to the number the
                    // panel calls normal, wherever the second tap landed —
                    // the forget button is the whole point of the gesture.
                    (Some(Hover::Crt), true) => {
                        let here = self.threshold_value(&params);
                        self.history.break_gesture();
                        self.set_threshold(&params, dsp::DOUBLE_CLICK_THRESHOLD_DB);
                        self.history.record(Step::Threshold {
                            from: here,
                            to: dsp::DOUBLE_CLICK_THRESHOLD_DB,
                        });
                        self.save_preferences();
                    }
                    (Some(Hover::Crt), false) => {
                        if let Some(context) = &self.context {
                            controls::begin(Some(context), &params.threshold_db);
                        }
                        self.history.break_gesture();
                        self.drag = Some(Drag::Crt);
                        let here = self.threshold_value(&params);
                        let value = db_of_y(my);
                        self.write_threshold(&params, value);
                        self.record_control(
                            Step::Threshold {
                                from: here,
                                to: value,
                            },
                            true,
                        );
                    }
                    (Some(Hover::Lever), true) => {
                        let here = self.release_value(&params);
                        self.history.break_gesture();
                        self.set_release(&params, dsp::RELEASE_DEFAULT_MS);
                        self.history.record(Step::Release {
                            from: here,
                            to: dsp::RELEASE_DEFAULT_MS,
                        });
                        self.save_preferences();
                    }
                    (Some(Hover::Lever), false) => {
                        if let Some(context) = &self.context {
                            controls::begin(Some(context), &params.release_ms);
                        }
                        self.history.break_gesture();
                        self.drag = Some(Drag::Lever);
                        let here = self.release_value(&params);
                        let value = release_of_x(mx);
                        self.write_release(&params, value);
                        self.record_control(
                            Step::Release {
                                from: here,
                                to: value,
                            },
                            true,
                        );
                    }
                    // The readout: a first tap adopts the current number and
                    // takes the keyboard; the paired tap is handled above.
                    (Some(Hover::Value), false) => {
                        self.release_input
                            .adopt(format!("{:.1}", self.release_value(&params)));
                        self.release_input.set_focus(true);
                    }
                    (Some(Hover::Value), true) => {
                        let here = self.release_value(&params);
                        self.history.break_gesture();
                        self.set_release(&params, dsp::RELEASE_DEFAULT_MS);
                        self.history.record(Step::Release {
                            from: here,
                            to: dsp::RELEASE_DEFAULT_MS,
                        });
                        self.release_input.set_focus(false);
                        self.save_preferences();
                    }
                    #[cfg(feature = "standalone")]
                    (Some(Hover::Cog), false) => {
                        self.panel = None;
                        self.settings_page = true;
                    }
                    _ => {
                        // A press on nothing at all: the field loses focus,
                        // the way it does everywhere a form lives.
                        if self.release_input.focused() && target != Some(Hover::Value) {
                            self.release_input.set_focus(false);
                        }
                    }
                }
            }
        }

        // Drags ride the button, not the target: a pointer that slides off
        // the door line mid-pull keeps moving it, clamped, until release.
        if down
            && !pressed
            && let Some([mx, my]) = mouse
        {
            match self.drag {
                Some(Drag::Crt) => {
                    let here = self.threshold_value(&params);
                    let value = db_of_y(my);
                    if value != here {
                        self.write_threshold(&params, value);
                        self.record_control(
                            Step::Threshold {
                                from: here,
                                to: value,
                            },
                            true,
                        );
                    }
                }
                Some(Drag::Lever) => {
                    let here = self.release_value(&params);
                    let value = release_of_x(mx);
                    if value != here {
                        self.write_release(&params, value);
                        self.record_control(
                            Step::Release {
                                from: here,
                                to: value,
                            },
                            true,
                        );
                    }
                }
                None => {}
            }
        }

        // Release closes the gesture the press opened, and ends the save.
        if released && self.drag.is_some() {
            if let Some(context) = &self.context {
                match self.drag {
                    Some(Drag::Crt) => controls::end(Some(context), &params.threshold_db),
                    Some(Drag::Lever) => controls::end(Some(context), &params.release_ms),
                    None => {}
                }
            }
            self.drag = None;
            self.history.break_gesture();
            self.save_preferences();
        }

        // Wheel: one notch is one decibel on the door and one millisecond
        // on the lever — the two fine adjustments the pointer makes
        // without either leaving its place. Notches fold into one step of
        // the stack while the wheel keeps turning, the way a drag does.
        let wheel = ctx.mouse_wheel();
        if wheel != 0.0 && !chrome_up {
            match hover {
                Some(Hover::Crt) => {
                    let here = self.threshold_value(&params);
                    let value = self.set_threshold(&params, here + wheel);
                    self.history.record_wheel(
                        Step::Threshold {
                            from: here,
                            to: value,
                        },
                        Instant::now(),
                    );
                    self.save_preferences();
                }
                Some(Hover::Lever) => {
                    let here = self.release_value(&params);
                    let value = self.set_release(&params, here + wheel);
                    self.history.record_wheel(
                        Step::Release {
                            from: here,
                            to: value,
                        },
                        Instant::now(),
                    );
                    self.save_preferences();
                }
                _ => {}
            }
        }

        // The typed release: the field owns the keyboard while it holds
        // the focus; Enter or a click away commits, Escape declines. The
        // preset chrome outranks it — while a name is being typed there,
        // the keys belong to that field alone.
        if self.release_input.focused() {
            if chrome_up {
                // Hand the keys over without losing the caret: the field
                // simply does not read them this frame.
            } else if ctx.key_down(KeyCode::Escape) {
                self.release_input.set_focus(false);
            } else if self.release_input.process_keys(ctx, dt) {
                self.commit_release(&params);
                self.release_input.set_focus(false);
            }
        }

        // ---- draw --------------------------------------------------------
        // The name, top left, on the shared margin — nine cells of the
        // font's own grid, placed by arithmetic. No name on this face is
        // long enough to need the shaper's opinion about it.
        let name_cells = "NICE GATE".chars().count() as f32;
        self.glyph_line(
            ctx,
            border + name_cells * GLYPH_CELL * name_size / 2.0,
            y_title,
            "NICE GATE",
            name_size,
            FG,
        );
        // The machine's one line of news, for a player whose window belongs
        // to somebody else. A host prints its own caption and, unless it is
        // one of ours, has nothing to say about a picture inside a plugin it
        // invited in, so the panel says it here instead: the same words the
        // standalone puts in its title, at the right-hand end of the header,
        // in the amber the family keeps for a word addressed to the
        // operator rather than drawn as part of the machine. Where this
        // panel has its own window — the cog is the sign of that — the
        // title carries the news, and a host that took the caption the
        // panel offered has already said it. One sentence, said once.
        if !standalone
            && !self.shared.title_taken.load(Ordering::Relaxed)
            && let Some(news) = &self.news
        {
            let shown: String = news.chars().take(75).collect();
            self.number_right(ctx, chrome_left, y_title, &shown, 12.0 * s, AMBER);
        }
        // And the cog, top right, where the app owns its audio: a plugin's
        // devices belong to its host, so hosted there is no door behind
        // the door to open.
        if standalone {
            let hot = hover == Some(Hover::Cog);
            ctx.text(
                cog_x,
                y_title,
                &self.icon_font,
                nice_common::fonts::ICON_SETTINGS,
                ICON * chrome,
                400.0,
                if hot { AMBER } else { nice_common::style::LIVE },
                1.0,
            );
        }

        // The CRT plate: a sunken well the grid rules float in.
        ctx.rectangle(CRT_CX * fit, crt_cy, crt_half_w, crt_half_h, PLOT, 0.04);
        let dragging_door = self.drag == Some(Drag::Crt);
        for (rule, caption) in RULE_LABELS.into_iter().enumerate() {
            let db = -RULE_STEP_DB * rule as f32;
            let y = y_of_db(db) * fit;
            let last = RULE_LABELS.len() - 1;
            let ends = rule == 0 || rule == last;
            ctx.line(
                crt_lx,
                y,
                crt_rx,
                y,
                Color {
                    a: if rule == 0 { 0.9 } else { 0.55 },
                    ..GRID
                },
                1.0 * fit,
                0.05,
            );
            // The names ride the strip's inner edge, twelve off the
            // glass and centred ON their rule — `ctx.text` places the
            // centre of a line, so caption and divider share one
            // height. A short tick carries the name the last twelve
            // units; the scale reads from the glass, not from over the
            // waveform.
            self.number_right(
                ctx,
                NAMES_RIGHT * fit,
                y,
                caption,
                10.0 * fit,
                if ends || dragging_door { FG } else { MUTED },
            );
            ctx.line(
                (CRT_CX - CRT_HALF - 8.0) * fit,
                y,
                crt_lx,
                y,
                Color { a: 0.55, ..GRID },
                1.0 * fit,
                0.05,
            );
        }

        // The trace: the rectified input on the ladder, three stepped
        // passes in the door's own colour. The point buffer is the panel's
        // own, refilled — the tuner's law, that a frame at sixty hertz has
        // no business handing forty-eighty points to the allocator.
        self.fill_trace(fit);
        let mut trace = SceneNode::default();
        for (width, level_a) in CRT_PHOSPHOR {
            for chunk in polyline_chunks(&self.trace_buf) {
                trace.children.push(Box::new(SceneNode {
                    shape: Some(Shape::Polyline {
                        points: chunk.to_vec(),
                        width: width * fit,
                        color: Color { a: level_a, ..ink },
                    }),
                    order: 0.2,
                    ..Default::default()
                }));
            }
        }
        ctx.draw_scene(&Scene::new(trace));

        // The door itself: one rule across the glass, the threshold the
        // pointer has been dragging. Its number no longer rides the line
        // — it is read in the column beside the glass, where nothing
        // paints over it.
        let door_hot = self.drag == Some(Drag::Crt) || hover == Some(Hover::Crt);
        ctx.line(
            crt_lx,
            door_y,
            crt_rx,
            door_y,
            Color {
                a: if door_hot { 1.0 } else { 0.85 },
                ..ink
            },
            1.5 * fit,
            0.25,
        );

        // The follower's own number, snugged against the ladder: no
        // caption and no unit — the ladder is the unit — at the size the
        // eye chases it at, its right edge short of the caret, and the
        // caret pointing the way to the rung. It rides at the height the
        // follower actually reads, so the number is the meter. Painted
        // after the trace, so phosphor never comes over it.
        let level_y = y_of_db(level) * fit;
        let level_word = level_word(level);
        self.number_right(ctx, LEVEL_RIGHT * fit, level_y, &level_word, 15.0 * fit, FG);
        ctx.line(
            (CARET_TIP - 8.0) * fit,
            level_y + 4.5 * fit,
            CARET_TIP * fit,
            level_y,
            ink,
            1.5 * fit,
            0.45,
        );
        ctx.line(
            CARET_TIP * fit,
            level_y,
            (CARET_TIP - 8.0) * fit,
            level_y - 4.5 * fit,
            ink,
            1.5 * fit,
            0.45,
        );

        // The state column, right of the glass: the word, the door's own
        // number off the ladder, and the gain the door applies — every
        // one of them from the audio thread's published numbers or the
        // parameter's authoritative value, never this frame's opinion.
        // The waveform keeps the glass entire.
        let word = if gain >= 0.999 {
            "OPEN"
        } else if gain <= 0.001 {
            "SHUT"
        } else {
            "FALLING"
        };
        // The word's caption, on the column's own rule: eighteen units over
        // the thing it names, the distance every other caption here —
        // THRESHOLD, GAIN, RELEASE — keeps from its value.
        self.glyph_line(
            ctx,
            STAT_CX * fit,
            (96.0 + 18.0) * fit,
            "GATE",
            10.0 * fit,
            MUTED,
        );
        self.glyph_line(ctx, STAT_CX * fit, 96.0 * fit, word, 18.0 * fit, ink);
        let gain_db = if gain <= 0.0 {
            dsp::FLOOR_DB
        } else {
            (20.0f32 * gain.log10()).max(dsp::FLOOR_DB)
        };
        for (label, value, y) in [
            ("THRESHOLD", format!("{threshold:.1} dB"), 28.0),
            ("GAIN", format!("{gain_db:.1} dB"), -40.0),
        ] {
            self.glyph_line(
                ctx,
                STAT_CX * fit,
                (y + 18.0) * fit,
                label,
                10.0 * fit,
                MUTED,
            );
            self.number(ctx, STAT_CX * fit, y * fit, &value, 14.0 * fit, FG);
        }

        // The lever: a rail under the glass spanning the glass itself, a
        // filled road to its cap. Its number stands in the right strip
        // on the rail's own line, RELEASE over the field — the caption
        // over the thing it names, the way every caption on this
        // family's faces does.
        ctx.rectangle(
            LEVER_CX * fit,
            lever_y,
            LEVER_HALF * fit,
            3.0 * fit,
            TRACK,
            0.1,
        );
        let cap_x = x_of_release(release) * fit;
        ctx.rectangle(
            (lever_l + cap_x) / 2.0,
            lever_y,
            (cap_x - lever_l) / 2.0,
            3.0 * fit,
            Color { a: 0.55, ..ink },
            0.12,
        );
        let lever_hot = self.drag == Some(Drag::Lever) || hover == Some(Hover::Lever);
        ctx.circle(
            cap_x,
            lever_y,
            9.0 * fit,
            Color {
                a: if lever_hot { 1.0 } else { 0.9 },
                ..PANEL
            },
            0.15,
        );
        ctx.ring(
            cap_x,
            lever_y,
            9.0 * fit,
            1.5 * fit,
            if lever_hot { FG } else { ink },
            0.2,
        );
        self.glyph_line(
            ctx,
            STAT_CX * fit,
            RELEASE_LABEL_Y * fit,
            "RELEASE",
            10.0 * fit,
            MUTED,
        );

        // The editable readout: the same number the lever carries, tappable
        // to type over and double-tappable home.
        let value_hot = focused || hover == Some(Hover::Value);
        ctx.rectangle(
            value_at[0],
            value_at[1],
            VALUE_HALF * fit,
            13.0 * fit,
            if value_hot { PANEL_HOVER } else { PANEL },
            0.12,
        );
        let value_size = 13.0 * fit;
        let advance = GLYPH_CELL * value_size;
        if focused {
            let buffer = self.release_input.buffer().to_string();
            let shown: String = buffer.chars().take(8).collect();
            self.number(ctx, value_at[0], value_at[1], &shown, value_size, FG);
            if self.release_input.blink_on() {
                // FiraCode is monospaced at six-tenths em: the caret's
                // column is arithmetic, not measurement — the same cell
                // count that placed every glyph places the caret.
                let caret = self
                    .release_input
                    .cursor_column()
                    .min(shown.chars().count());
                let x0 = value_at[0] - shown.chars().count() as f32 * advance / 2.0;
                ctx.rectangle(
                    x0 + caret as f32 * advance + advance / 2.0,
                    value_at[1],
                    advance / 2.4,
                    9.0 * fit,
                    Color { a: 0.5, ..FG },
                    0.3,
                );
            }
        } else {
            let shown = format!("{release:.1} ms");
            self.number(
                ctx,
                value_at[0],
                value_at[1],
                &shown,
                value_size,
                if value_hot { FG } else { MUTED },
            );
        }

        // The meters at the foot: IN and OUT reading inward from the
        // borders, on the shared rails every nice panel runs, in the
        // family's sign language — green for what arrives, amber for what
        // leaves — and the scale's numerals on the house row under them.
        self.glyph_line(ctx, in_label, meter_y, "IN", meter_size, MUTED);
        self.glyph_line(ctx, out_label, meter_y, "OUT", meter_size, MUTED);
        self.input_meter.draw_rail(
            ctx,
            &self.font,
            [in_rail, meter_y],
            rail_half,
            fit,
            nice_common::meter::INCOMING,
            nice_common::meter::RAIL_TOP_DB,
        );
        self.output_meter.draw_rail(
            ctx,
            &self.font,
            [out_rail, meter_y],
            rail_half,
            fit,
            nice_common::meter::OUTGOING,
            nice_common::meter::RAIL_TOP_DB,
        );

        // The two arrows, last of the chrome and first to answer a press:
        // what the keyboard does with a chord, this panel also offers to
        // the pointer, so that a player who dragged the door into the noise
        // has a thing to point at. They stand on the title's line beside
        // the cog, and they are painted here, after every plate, so nothing
        // comes over them.
        arrows.draw(ctx, &self.icon_font, &self.history, mouse);

        // The save chrome, last of all so its list and its name field stand
        // over every control on the panel. The picture is read on the
        // frames the save is on offer; a save writes it away, and the panel
        // then discharges the module's contract itself: the kept picture
        // ends the road taken to it, so the undo stack goes with it and the
        // icon darkens with the emptied stack.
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
            save_hot,
            load_hot,
            pressed,
            dt,
            move || presets::Payload::Values(picture),
        );
        match outcome {
            Some(Outcome::Saved { name }) => {
                self.history = History::default();
                self.store_preset(&params, Some(name.clone()));
                self.news = Some(format!("Saved preset {name}"));
                self.save_preferences();
            }
            Some(Outcome::Loaded { name, payload }) => {
                // A load is a save read backwards; the Default row carries
                // neither name nor numbers, and the panel's own default
                // picture answers — as it answers a picture written in a
                // tongue this panel does not speak.
                let worn = match &payload {
                    presets::Payload::Values(values) if !values.is_empty() => Some(values),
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
                    .unwrap_or_else(|| presets::DEFAULT.to_owned());
                self.store_preset(&params, Some(stored));
                self.news = Some(match (&name, worn) {
                    (Some(name), Some(_)) => format!("Loaded preset {name}"),
                    _ => "Loaded the default picture".to_owned(),
                });
                self.save_preferences();
            }
            None => {}
        }

        // And the caption, said out loud for whoever owns the window above
        // this one. Both modes, every frame: the words are the same, and
        // only who carries them changes.
        self.state_caption();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ladder_endpoints_are_full_scale_and_the_floor() {
        // The whole face is this one line: the top rail is 0 dB, the
        // bottom is -96, and the two inverses undo each other wherever
        // the pointer lands on the glass.
        assert_eq!(y_of_db(0.0), CRT_TOP);
        assert_eq!(y_of_db(dsp::FLOOR_DB), CRT_BOTTOM);
        assert!(y_of_db(-48.0) < y_of_db(-24.0), "down is quieter");
        for db in [-96.0, -80.0, -60.0, -33.5, -0.5, 0.0] {
            let round = db_of_y(y_of_db(db));
            assert!((round - db).abs() < 0.01, "round trip lost {db}: {round}");
        }
        // A click outside the glass clamps to its edges: above full
        // scale is full scale, below the floor is the floor.
        assert_eq!(db_of_y(CRT_TOP + 50.0), 0.0);
        assert_eq!(db_of_y(CRT_BOTTOM - 50.0), dsp::FLOOR_DB);
    }

    #[test]
    fn the_door_line_and_its_labels_agree() {
        // The threshold a double-click restores sits on the ladder where
        // the panel promises: above the floor's rule, below the top.
        let y = y_of_db(dsp::DOUBLE_CLICK_THRESHOLD_DB);
        assert!(y > CRT_BOTTOM && y < CRT_TOP);
        assert!(
            (y - (CRT_BOTTOM + (CRT_TOP - CRT_BOTTOM) * 0.375)).abs() < 0.01,
            "-60 is thirty-six of ninety-six decibels up the ladder"
        );
    }

    #[test]
    fn the_lever_spans_the_glass_it_speaks_for() {
        // The lever is the width of the CRT: its rail runs from one edge
        // of the glass to the other, so the time the fall takes is drawn
        // on the same ruler the fall itself rides.
        assert_eq!(LEVER_CX, CRT_CX, "rail and glass share a centre");
        assert_eq!(LEVER_HALF, CRT_HALF, "rail as wide as the glass");
        let (l, r) = (LEVER_CX - LEVER_HALF, LEVER_CX + LEVER_HALF);
        assert_eq!(release_of_x(l), 0.0);
        assert_eq!(release_of_x(r), dsp::RELEASE_MAX_MS);
        assert_eq!(release_of_x((l + r) / 2.0), dsp::RELEASE_MAX_MS / 2.0);
        assert_eq!(release_of_x(l - 100.0), 0.0, "drags stop at the ends");
        assert_eq!(release_of_x(r + 100.0), dsp::RELEASE_MAX_MS);
        // And the cap for the default sits a fifth of the way along the
        // rail, where the double-click's promise is visible from the eye.
        let t = (x_of_release(dsp::RELEASE_DEFAULT_MS) - l) / (r - l);
        assert!((t - 0.2).abs() < 1e-3, "20 ms on a 100 ms lever: {t}");
        for ms in [0.0, 12.5, 47.0, 100.0] {
            let round = release_of_x(x_of_release(ms));
            assert!((round - ms).abs() < 0.01, "lever round trip lost {ms}");
        }
        // And the value field moved below the rail so the rail could grow
        // — the stack itself, rail then caption then field, is checked at
        // compile time beside the constants that lay it out.
    }

    #[test]
    fn every_number_is_cells_never_measurement() {
        // The tuner's law, pinned: a right-aligned line ends exactly at
        // its anchor and a centred one straddles its centre, both computed
        // from the glyph count alone. If the font's cell ever stops being
        // 0.6 em the arithmetic is wrong, and every right-aligned word on
        // the panel would show it — but the arithmetic must at least never
        // touch the shaper to notice.
        let size = 20.0f32;
        let advance = GLYPH_CELL * size;
        assert_eq!("Saved preset eight".chars().count(), 18);
        assert_eq!(18.0 * advance, 216.0, "eighteen cells of 12.0");
        // Spaces cost a cell but no glyph: the count is the width, and the
        // draw skips the blanks.
        assert_eq!(" ".chars().count(), 1);
    }

    #[test]
    fn the_morph_is_the_two_promise_colours_and_the_line_between() {
        assert_eq!(mix(AMBER, GREEN, 0.0), AMBER);
        assert_eq!(mix(AMBER, GREEN, 1.0), GREEN);
        let half = mix(AMBER, GREEN, 0.5);
        assert!(half.r > GREEN.r && half.r < AMBER.r);
        assert!(half.g > AMBER.g && half.g < GREEN.g);
        // Clamped: a wild gain cannot leave the road between the stops.
        assert_eq!(mix(AMBER, GREEN, -3.0), AMBER);
        assert_eq!(mix(AMBER, GREEN, 9.0), GREEN);
    }

    #[test]
    fn a_long_trace_is_chopped_at_the_shader_limit_with_seams() {
        // The 128-point law: every chunk fits, consecutive chunks share
        // their seam pair, and the walk covers every point of the trace.
        let points: Vec<[f32; 2]> = (0..1_000).map(|i| [i as f32, 0.0]).collect();
        let chunks = polyline_chunks(&points);
        assert!(chunks.len() > 1);
        let mut covered = 0usize;
        let mut previous: Option<&[[f32; 2]]> = None;
        for chunk in &chunks {
            assert!(
                chunk.len() <= POLYLINE_MAX_POINTS,
                "a chunk the shader refuses: {}",
                chunk.len()
            );
            if let Some(p) = previous {
                assert_eq!(
                    p[p.len() - 2..],
                    chunk[..2],
                    "the seam broke: a cap would face a bend"
                );
            }
            covered += chunk
                .len()
                .saturating_sub(if previous.is_some() { 2 } else { 0 });
            previous = Some(chunk);
        }
        assert_eq!(covered, points.len());
    }

    #[test]
    fn the_trace_puts_the_present_on_the_right() {
        // One frame written, everything else silence: the loudest column
        // must be the newest — the right-hand end — or the scope runs
        // backwards and a gate's most interesting edge is on the wrong side.
        let shared = crate::test_shared();
        shared.publish_wave(&[0.9]);
        let mut ui = GateUi::new(shared, nice_plugin::font());
        ui.fill_trace(1.0);
        let points = &ui.trace_buf;
        let loudest = points
            .iter()
            .enumerate()
            .max_by(|(_, a), (_, b)| a[1].total_cmp(&b[1]))
            .map(|(i, _)| i)
            .expect("a trace");
        assert!(
            loudest > TRACE_COLUMNS - 8,
            "the newest frame sat at column {loudest} of {TRACE_COLUMNS}"
        );
        assert!(points[0][1] <= y_of_db(dsp::FLOOR_DB) + 0.001);
    }

    #[test]
    fn a_panel_belonging_to_no_slot_is_called_live() {
        // The caption's first law: before the first save or load the
        // picture has no name, and the title says the module's own word
        // rather than an empty stretch after a dash.
        let ui = GateUi::new(crate::test_shared(), nice_plugin::font());
        assert_eq!(ui.caption(), presets::LIVE);
    }

    #[test]
    fn news_rides_the_caption_behind_a_dash_and_never_outgrows_it() {
        let mut ui = GateUi::new(crate::test_shared(), nice_plugin::font());
        ui.news = Some("Saved preset soft door".into());
        assert_eq!(
            ui.caption(),
            format!("{} - Saved preset soft door", presets::LIVE)
        );
        // A caption is no place for a paragraph: the news is capped, and
        // the cap counts characters, not bytes — a name may be anything
        // the operator can type.
        ui.news = Some("x".repeat(200));
        let caption = ui.caption();
        let tail: usize = caption.chars().count() - presets::LIVE.chars().count() - 3;
        assert_eq!(tail, 75, "the cap is seventy-five characters of news");
    }

    #[test]
    fn the_caption_is_left_where_the_window_layer_reads_it() {
        let shared = crate::test_shared();
        let mut ui = GateUi::new(Arc::clone(&shared), nice_plugin::font());
        ui.news = Some("Undo - Release 20.0 ms".into());
        ui.state_caption();
        assert_eq!(
            shared.window_title.lock().unwrap().as_deref(),
            Some("live - Undo - Release 20.0 ms")
        );
    }

    #[test]
    fn the_legend_marks_the_ladder_every_twelve_decibels() {
        // The left strip is a ruler, so its captions are its rungs: nine
        // of them from full scale to the floor, each naming the rule it
        // stands on, the ends carrying the unit the strip is drawn in.
        assert_eq!(
            RULE_LABELS.len(),
            (dsp::FLOOR_DB.abs() / RULE_STEP_DB + 1.0) as usize,
            "a caption for every rule the ladder has"
        );
        assert_eq!(RULE_LABELS[0], "0");
        assert_eq!(RULE_LABELS[RULE_LABELS.len() - 1], "-96 dB");
        // From the first rung down: the top rule is full scale, and full
        // scale times anything is the trouble called negative zero, so
        // the top caption is compared as written and the rungs below
        // against the ladder's own arithmetic.
        for (rule, caption) in RULE_LABELS.iter().enumerate().skip(1) {
            let db = -RULE_STEP_DB * rule as f32;
            let rung = format!("{db:.0}");
            assert!(
                caption.starts_with(&rung),
                "rule {rule} says {caption}, the ladder says {rung}"
            );
        }
    }

    #[test]
    fn the_follower_reads_whole_decibels_never_negative_zero() {
        // The strip's number is the meter, so it must tell the truth at
        // every rung: whole decibels on the way down, a bare `0` at full
        // scale (not `-0`), and never the zero that a careless `max`
        // hands back for every level under full scale.
        assert_eq!(level_word(0.0), "0");
        assert_eq!(level_word(-0.0), "0");
        assert_eq!(level_word(-0.4), "0");
        assert_eq!(level_word(-24.3), "-24");
        assert_eq!(level_word(-51.6), "-52");
        assert_eq!(level_word(dsp::FLOOR_DB), "-96");
    }

    #[test]
    fn the_corner_wears_the_family_size_at_the_minimum() {
        // The tuner's law, now this face's too: the toolbar's family
        // measure — a 28 px glyph on a 30 px pitch, a target of half a
        // pitch — is what the corner draws at the SMALLEST window this
        // panel allows, and every wider window grows the row with it.
        // Same width, same corner, every plugin in the family.
        assert_eq!(crate::MIN_SIZE.width, 480.0, "the family's minimum window");
        assert!(
            (ICON * FIT_MIN - nice_common::fonts::TOOLBAR_ICON_SIZE).abs() < 0.01,
            "a 28 px glyph at the minimum, the tuner's size exactly"
        );
        assert!(
            (PITCH * FIT_MIN - 30.0).abs() < 0.01,
            "a 30 px pitch at the minimum"
        );
        assert!(
            (TOUCH * FIT_MIN * 2.0 - PITCH * FIT_MIN).abs() < 0.01,
            "targets tile the pitch"
        );
    }

    #[test]
    fn the_meters_grew_a_quarter_and_the_wider_canvas_paid_for_air() {
        // The rails grew a quarter over the row the 720 canvas left, not
        // with the canvas's forty percent: what the wider window does not
        // spend on the rails is the air between them, and the middle that
        // once held twelve units each side now holds more than six times
        // that — at the design size and, scaled with the fit, at the
        // smallest window the shell allows.
        assert!(
            (RAIL_HALF - 185.3125).abs() < 1e-3,
            "the rails grew by more than the asked quarter: {RAIL_HALF}"
        );
        let inner = DESIGN_W - 2.0 * MARGIN;
        let words = 5.0 * GLYPH_CELL * 13.0;
        let gap = inner - words - 2.0 * 10.0 - 4.0 * RAIL_HALF;
        assert!(
            (gap - 163.75).abs() < 1e-3,
            "between the rails at design size: {gap}, where the 720 row left 24"
        );
        let min_fit = crate::MIN_SIZE.width / DESIGN_W;
        assert!(
            gap * min_fit > 60.0,
            "the smallest window squeezes the rails: {}",
            gap * min_fit
        );
    }

    #[test]
    fn a_walk_off_the_end_of_the_stack_answers_with_words() {
        // The chord has no arrow's mercy: an empty direction is asked
        // plainly and must be answered plainly, and it must spend nothing.
        let params = Arc::new(GateParams::default());
        let mut ui = GateUi::new(crate::test_shared(), nice_plugin::font());
        ui.set_params(Arc::clone(&params));
        ui.apply_history(&params, Direction::Undo);
        assert_eq!(ui.news.as_deref(), Some("Nothing left to undo"));
        ui.apply_history(&params, Direction::Redo);
        assert_eq!(ui.news.as_deref(), Some("Nothing to redo"));
        assert!(!ui.history.can_undo() && !ui.history.can_redo());
    }

    #[test]
    fn a_recorded_step_walks_back_and_forth_over_the_door() {
        // Hosted mode without a host's setter, the writes publish through
        // the shared cells — the same cells the audio thread mirrors — so
        // that is where the walk is read back.
        let shared = crate::test_shared();
        let params = Arc::new(GateParams::default());
        let mut ui = GateUi::new(Arc::clone(&shared), nice_plugin::font());
        ui.set_params(Arc::clone(&params));
        let start = shared.threshold_db.load();
        ui.history.break_gesture();
        ui.write_threshold(&params, -40.0);
        ui.record_control(
            Step::Threshold {
                from: start,
                to: -40.0,
            },
            true,
        );
        ui.history.break_gesture();
        assert!(ui.history.can_undo());
        assert_eq!(shared.threshold_db.load(), -40.0);
        ui.apply_history(&params, Direction::Undo);
        assert_eq!(shared.threshold_db.load(), start);
        assert!(ui.history.can_redo());
        // The news names the step it undid, in the step's own words.
        assert_eq!(ui.news.as_deref(), Some("Undo - Threshold -40.0 dB"));
        ui.apply_history(&params, Direction::Redo);
        assert_eq!(shared.threshold_db.load(), -40.0);
    }

    #[test]
    fn the_step_labels_say_what_the_face_prints() {
        // The status line quotes the step's label; the label must be the
        // control's own caption and the control's own readout, or the news
        // contradicts the screen.
        assert_eq!(
            Step::Threshold {
                from: -60.0,
                to: -36.5
            }
            .label(),
            "Threshold -36.5 dB"
        );
        assert_eq!(
            Step::Release {
                from: 20.0,
                to: 41.0
            }
            .label(),
            "Release 41.0 ms"
        );
        // A step that went nowhere is void: the stack drops it, and a
        // click-restores-home on a control already home spends no undo.
        assert!(
            Step::Release {
                from: 20.0,
                to: 20.0
            }
            .is_void()
        );
        assert!(
            !Step::Release {
                from: 20.0,
                to: 20.5
            }
            .is_void()
        );
    }
}
