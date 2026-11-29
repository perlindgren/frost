//! The Ecomplex editor view.
//!
//! **This is the family's face, worn by this machine.** It gives every control
//! a place on screen and a readout, so the plugin, its parameters, the host's
//! automation and the standalone settings page can all be exercised. The tape
//! path it drives is the real one — one drum, one playback head, a tube front
//! end that the single input enters at unity, and wow coupled to the tape
//! speed the TIME knob
//! sets — and what this layout shows of the machine is honest: every readout is
//! the parameter's own value, read back each frame, so host automation moves the
//! numbers whether or not a hand is touching anything. The
//! conventions are the family's: absolute coordinates scaled by a `fit` factor,
//! hit tests run against the same frame's geometry the drawing used, and a
//! value read from the same place the control is written, so the two cannot
//! disagree.
//!
//! frost's window space has its origin at the window's centre and the y axis
//! pointing up, so hit tests compare against `Context::mouse_position` in the
//! same coordinates and nothing is ever negated.
use crate::{EcomplexParams, EcomplexSharedState};
use crossbeam::atomic::AtomicCell;
use frost::{Color, Context, Process, Scene, SceneNode, Shape};
use nice_common::chord::Chords;
use nice_common::history::buttons::{Ink, Pair};
use nice_common::history::{Command, Direction, History};
use nice_common::knob::{self, AMBER, BORE, GREEN, MUTED, PANEL, TEXT};
use nice_common::meter::PeakMeter;
use nice_plug::context::gui::GuiContext;
use nice_plug::prelude::FloatParam;
use std::sync::Arc;
use std::sync::atomic::Ordering;

#[cfg(feature = "standalone")]
use crate::settings::{EcomplexPreferences, Settings};
#[cfg(feature = "standalone")]
use nice_common::ui::{AudioPanel, Event};

/// The heaviest cut the embedded font has: `FiraCode-VariableFont_wght.ttf`
/// carries a single `wght` axis spanning 300..700, so 700 is as black as it
/// gets.
const TEXT_WEIGHT: f32 = 700.0;

/// How long the audio thread may have gone quiet before the meters are
/// considered dead: a suspended host would otherwise keep the last frame lit
/// forever.
const METER_LIVE_MS: u64 = 250;

/// The pointer travel that carries a dial from one end of its range to the
/// other, in logical pixels; Shift stretches it for fine moves. The family's
/// numbers rather than this window's, so a drag feels the same in any of these
/// plugins whatever it is dragging.
const DIAL_TRAVEL: f32 = knob::TRAVEL;
const DIAL_TRAVEL_FINE: f32 = knob::TRAVEL_FINE;

/// The three groups across the window. The controls name their own slot, so
/// this list is only the captions — a control cannot be left out of the layout
/// by forgetting to add it to a table. The columns follow the signal path,
/// which is what makes them more than decoration: COLOR owns the input column
/// alone, because the single input enters the front end at unity and it is the
/// one control deciding what reaches the tape — the drive of the tube stage,
/// not an equaliser, and no trim sits in front of it. TIME, RECOUNT and
/// TIMBRE are the loop itself — its speed, how much of each repeat is recorded
/// again, and the low-pass every pass goes through. VOLUME stands alone in the
/// output column because the dry signal is always there and it is the only
/// control deciding how loudly the repeats answer it.
const GROUPS: [&str; 3] = ["INPUT", "TAPE", "OUTPUT"];

const fn rgb(r: u8, g: u8, b: u8) -> Color {
    Color {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a: 1.0,
    }
}

/// The window's ground — the one colour in this file `knob` does not hand out,
/// because the family paints its backgrounds its own way. `rgb` stays for this
/// and for the cog's resting tint, a hand-mixed third of the way from MUTED to
/// TEXT that no name in the palette covers.
const BG: Color = rgb(32, 28, 44);

/// The continuous controls — all there are. The machine's two input trims are
/// deliberately not among them: the one input enters the front end at unity
/// and COLOR is the only drive (see `dsp`). Nothing else to route — no mode
/// switch, no spring. Each names itself, the
/// parameter it owns and its place in the layout, and nothing else about a dial
/// lives here — value, range and formatting come off the parameter itself, so a
/// range change in `lib.rs` cannot leave the view disagreeing with the DSP.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dial {
    Color,
    DelayTime,
    Recount,
    Timbre,
    EchoVolume,
}

impl Dial {
    const ALL: [Dial; 5] = [
        Dial::Color,
        Dial::DelayTime,
        Dial::Recount,
        Dial::Timbre,
        Dial::EchoVolume,
    ];

    fn label(self) -> &'static str {
        match self {
            Dial::Color => "COLOR",
            Dial::DelayTime => "TIME",
            Dial::Recount => "RECOUNT",
            Dial::Timbre => "TIMBRE",
            Dial::EchoVolume => "VOLUME",
        }
    }

    fn tip(self) -> &'static str {
        match self {
            Dial::Color => {
                "Drive on the tube-style front end; zero is clean, more softens the peaks"
            }
            Dial::DelayTime => "Tape speed — slower tape lengthens the delay and deepens the wow",
            Dial::Recount => {
                "How much of the repeat returns to the record head; past about three quarters the loop feeds itself"
            }
            Dial::Timbre => {
                "The tone of the repeats — the low-pass every pass through the loop goes through"
            }
            Dial::EchoVolume => {
                "Level of the repeats against the dry, which is always there; there is no dry-kill"
            }
        }
    }

    fn param<'a>(&self, params: &'a EcomplexParams) -> &'a FloatParam {
        match self {
            Dial::Color => &params.color,
            Dial::DelayTime => &params.delay_time,
            Dial::Recount => &params.recount,
            Dial::Timbre => &params.timbre,
            Dial::EchoVolume => &params.echo_volume,
        }
    }

    fn cell<'a>(&self, shared: &'a EcomplexSharedState) -> &'a AtomicCell<f32> {
        match self {
            Dial::Color => &shared.color,
            Dial::DelayTime => &shared.delay_time,
            Dial::Recount => &shared.recount,
            Dial::Timbre => &shared.timbre,
            Dial::EchoVolume => &shared.echo_volume,
        }
    }

    fn readout(self, value: f32) -> String {
        match self {
            // The delay time in milliseconds: the number the machine's own
            // delay is quoted as (A-1 puts the middle of the range near
            // 350 ms), so the knob reads in the unit the talk is in.
            Dial::DelayTime => format!("{:.0} ms", crate::dsp::delay_seconds(value) * 1000.0),
            _ => format!("{:.0}%", value * 100.0),
        }
    }
}

/// One thing the operator did to one dial, in the two values that describe
/// it: what the dial held before, and what it holds now.
///
/// Both are carried, and neither is looked up at replay time, because the
/// world the step returns to may have moved on: a step can be walked a
/// hundred frames later, after automation has touched the same parameter, and
/// a step that had to ask what used to be there would find out too late that
/// nothing remembers. This is the rule [`nice_common::history`] is built on;
/// what lives here is only this panel's vocabulary.
///
/// There is one kind of step because there is one kind of control: all five
/// are dials, continuous, so a drag's frames and a run of wheel notches on
/// one dial fold into the one act the hand took. No control on this panel is
/// stepped or on/off, so no step here needs to stand alone the way a click
/// does.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Step {
    Dial { dial: Dial, from: f32, to: f32 },
}

impl Step {
    /// The one number the stack folds a run of writes onto: the dial's place
    /// in [`Dial::ALL`], which is the control's identity rather than its slot
    /// on the screen — the TAPE column holds three dials, and a number taken
    /// from the layout would fold a TIME drag together with a RECOUNT drag
    /// and silently lose one of them. Every dial can be handed to this
    /// because every step names one; there is no kind without a number to
    /// misspell a step for.
    fn fold_key(dial: Dial) -> u64 {
        match dial {
            Dial::Color => 0,
            Dial::DelayTime => 1,
            Dial::Recount => 2,
            Dial::Timbre => 3,
            Dial::EchoVolume => 4,
        }
    }
}

impl Command for Step {
    fn label(&self) -> String {
        // The panel's own caption and the dial's own readout: the words the
        // history prints are the line the player is looking at.
        match self {
            Step::Dial { dial, to, .. } => format!("{} {}", dial.label(), dial.readout(*to)),
        }
    }

    fn gesture(&self) -> Option<(u8, u64, u64)> {
        match self {
            Step::Dial { dial, .. } => Some((0, Self::fold_key(*dial), 0)),
        }
    }

    fn fold(&mut self, later: &Self) {
        match (self, later) {
            (Step::Dial { to, .. }, Step::Dial { to: last, .. }) => *to = *last,
        }
    }

    fn is_void(&self) -> bool {
        match self {
            Step::Dial { from, to, .. } => from == to,
        }
    }
}

/// What the pointer is on. A control of the view's own making: the cog is not a
/// parameter in this sense, so it is named beside them.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Hit {
    Dial(Dial),
    Cog,
}

/// Where a control sits, and what it is: the layout as data. Each control names
/// its own column and row, so the compiler — not a table that can be forgotten
/// — is what makes a new parameter appear on screen. `None` would mean the
/// control sits outside the three-column grid; on this machine every control
/// has a place inside it, and the slot test is what keeps that claim true as
/// the layout grows.
trait Placement {
    fn slot(&self) -> Option<(usize, usize)>;
}

impl Placement for Dial {
    fn slot(&self) -> Option<(usize, usize)> {
        match self {
            Dial::Color => Some((0, 0)),
            Dial::DelayTime => Some((1, 0)),
            Dial::Recount => Some((1, 1)),
            Dial::Timbre => Some((1, 2)),
            Dial::EchoVolume => Some((2, 0)),
        }
    }
}

/// One control as it sits on screen this frame: where it is, what it says, and
/// what owns it. Drawing and hit testing read the same list, so what can be
/// clicked is what can be seen.
struct Row {
    label: &'static str,
    readout: String,
    x: f32,
    y: f32,
    half: f32,
    /// The fraction of the bar to fill: a dial's place in its range.
    fill: f32,
    hit: Hit,
}

#[derive(Clone, Copy)]
enum Drag {
    Dial(Dial),
}

pub struct EcomplexUi {
    shared: Arc<EcomplexSharedState>,
    icon_font: Arc<[u8]>,
    font: Arc<[u8]>,
    params: Option<Arc<EcomplexParams>>,
    context: Option<GuiContext>,
    input_meter: PeakMeter,
    output_meter: PeakMeter,
    was_down: bool,
    replay_pointer: nice_common::chord::ReplayPointer,
    drag: Option<Drag>,
    /// The pointer coordinate and control value at the moment a drag grabbed:
    /// moves are deltas from there, so the value under the finger never jumps,
    /// however the control was last set.
    drag_anchor: f32,
    drag_start: f32,
    hovered: Option<Hit>,
    /// What the current press started on. A release over the same thing is a
    /// click; a release anywhere else was a drag that wandered off.
    armed: Option<Hit>,
    /// What this window can take back. The stack belongs to the window and
    /// not to the plugin, because it is the hand at this window's controls
    /// that is being undone: two instances of this panel on the same
    /// parameters each undo their own work, and neither is surprised by the
    /// other.
    history: History<Step>,
    /// The chord this panel's window heard, parked there by the event thread.
    /// Shared with the window, so a panel rebuilt after a refused device
    /// change starts listening on the box its operator has already been
    /// pressing.
    chords: Arc<Chords>,
    /// Whether what is being written right now came out of the history rather
    /// than out of the operator's hand. Recording is off while it is set,
    /// which is the whole of what keeps an undo from recording itself and
    /// then offering the undo of the undo as a step.
    replaying: bool,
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
    panel: Option<AudioPanel<EcomplexPreferences>>,
}

impl EcomplexUi {
    pub fn new(shared: Arc<EcomplexSharedState>, font: Arc<[u8]>) -> Self {
        Self {
            shared,
            icon_font: nice_common::fonts::icon_font(),
            font,
            params: None,
            context: None,
            input_meter: PeakMeter::new(crate::now_ms()),
            output_meter: PeakMeter::new(crate::now_ms()),
            was_down: false,
            replay_pointer: Default::default(),
            drag: None,
            drag_anchor: 0.0,
            drag_start: 0.0,
            hovered: None,
            armed: None,
            history: Default::default(),
            chords: Arc::new(Chords::new()),
            replaying: false,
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
    pub fn set_params(&mut self, params: Arc<EcomplexParams>) {
        self.params = Some(params);
    }

    /// Receives the host's write door on top of the parameters. Writes go
    /// through it wherever it exists; where it does not, the shared cells are
    /// the truth and carry the writes instead.
    pub fn set_gui_context(&mut self, context: GuiContext) {
        self.context = Some(context);
    }

    /// Receives the box the window parks its `Ctrl-Z` in. The panel cannot
    /// hear the chord itself — the events come to the window, and this end
    /// only ever sees a frame — so the window hands over the mailbox and the
    /// panel reads it once a frame, at the top.
    pub fn set_chords(&mut self, chords: Arc<Chords>) {
        self.chords = chords;
    }

    fn text(&self, ctx: &mut Context, x: f32, y: f32, text: String, size: f32, color: Color) {
        ctx.text(x, y, &self.font, text, size, TEXT_WEIGHT, color, 0.5);
    }

    fn text_width(&self, ctx: &Context, text: &str, size: f32) -> f32 {
        ctx.text_width(&self.font, text, size, TEXT_WEIGHT)
    }

    /// Where a control's value is authoritative: the shared cell in standalone,
    /// where the view is the only writer and nice-plug gives a parameter no
    /// public setter; the host's parameter everywhere else, where automation
    /// writes it and a paused host would leave a mirrored cell stale.
    fn dial_value(&self, params: &EcomplexParams, dial: Dial) -> f32 {
        if crate::STANDALONE_MODE.load(Ordering::Relaxed) {
            dial.cell(&self.shared).load()
        } else {
            dial.param(params).value()
        }
    }

    /// A dial write: clamp through the parameter's own range, ride the host's
    /// automation door when there is one, and always leave the cell saying the
    /// same thing — in a host the next block's mirror confirms it, in standalone
    /// the cell *is* the sound. Answers with the value that was actually
    /// written, because that is the value a step has to be written down as:
    /// the one the pointer asked for may never have existed on the range, and
    /// a step holding it would move the dial somewhere the parameter cannot
    /// go.
    fn write_dial(&self, params: &EcomplexParams, dial: Dial, value: f32) -> f32 {
        let param = dial.param(params);
        let t = param.range().normalize(value).clamp(0.0, 1.0);
        let value = param.range().unnormalize(t);
        if let Some(context) = &self.context {
            context.param_setter().set_parameter(param, value);
        }
        dial.cell(&self.shared).store(value);
        value
    }

    /// The funnel every one-shot write goes through — the wheel's notch and
    /// the history's walk: the value the dial held, the write as a gesture of
    /// its own, and the step it is written down as. A drag does not come
    /// through here; it writes frame on frame and writes its step from the
    /// value the press found.
    fn set_dial(&mut self, params: &EcomplexParams, dial: Dial, value: f32) {
        let from = self.dial_value(params, dial);
        let param = dial.param(params);
        if let Some(context) = &self.context {
            context.param_setter().begin_set_parameter(param);
        }
        let to = self.write_dial(params, dial, value);
        if let Some(context) = &self.context {
            context.param_setter().end_set_parameter(param);
        }
        self.record(Step::Dial { dial, from, to });
    }

    /// Write a step down, unless it was the history that moved the value: a
    /// step that recorded itself would leave the operator undoing an undo,
    /// and the step back they asked for would be the thing that got taken
    /// back.
    fn record(&mut self, step: Step) {
        if !self.replaying {
            self.history.record_control(step, self.drag.is_some());
        }
    }

    /// Close the active automation gesture before replay and require release
    /// before another pointer edit can start.
    fn cancel_drag(&mut self, params: &EcomplexParams) {
        if let Some(drag) = self.drag.take()
            && let Some(context) = &self.context
        {
            match drag {
                Drag::Dial(dial) => context.param_setter().end_set_parameter(dial.param(params)),
            }
        }
        self.armed = None;
        self.replay_pointer.cancel();
        self.history.break_gesture();
    }

    /// Walk one step of the history, whichever way was asked for.
    ///
    /// The tip is read, run, and only then is the stack told to move: a step
    /// the panel refused has not happened, and a stack that moved anyway
    /// would leave the operator standing one step away from the picture in
    /// front of them. Running it means the same door the operator's own hand
    /// uses — the funnel — with recording off for the duration, and it ends
    /// an act the way their hand ends one: one save of the settings, because
    /// the values a walk leaves the dials at are as much what the player left
    /// the plugin with as the ones their own hand left.
    fn apply_history(&mut self, params: &EcomplexParams, direction: Direction) {
        let had_drag = self.drag.is_some();
        self.cancel_drag(params);
        let Some(step) = (match direction {
            Direction::Undo => self.history.undo(),
            Direction::Redo => self.history.redo(),
        })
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
            (Step::Dial { dial, from, .. }, Direction::Undo) => self.set_dial(params, dial, from),
            (Step::Dial { dial, to, .. }, Direction::Redo) => self.set_dial(params, dial, to),
        }
        self.replaying = false;
        self.history.commit(direction);
        self.save_preferences();
    }

    /// Standalone persistence: what the player sets is what the next launch
    /// seeds from. The audio fields ride along untouched because this only ever
    /// reads and writes the flattened preferences half of the file.
    fn save_preferences(&mut self) {
        #[cfg(feature = "standalone")]
        if crate::STANDALONE_MODE.load(Ordering::Relaxed) {
            let shared = &self.shared;
            let mut settings = Settings::load().0;
            settings.color = Some(shared.color.load());
            settings.delay_time = Some(shared.delay_time.load());
            settings.recount = Some(shared.recount.load());
            settings.timbre = Some(shared.timbre.load());
            settings.echo_volume = Some(shared.echo_volume.load());
            if let Err(error) = settings.save() {
                self.message = error;
            }
        }
    }

    /// This frame's rows, read from the controls' own slots: three groups across
    /// the window, each a caption and its controls. Built once and read by both
    /// the hit tests and the drawing, so the two cannot drift apart.
    fn rows(&self, params: &EcomplexParams, layout: &Layout) -> Vec<Row> {
        let mut rows: Vec<Row> = Vec::new();
        for dial in Dial::ALL {
            let Some((column, index)) = dial.slot() else {
                continue;
            };
            let value = self.dial_value(params, dial);
            let fill = dial.param(params).range().normalize(value).clamp(0.0, 1.0);
            rows.push(Row {
                label: dial.label(),
                readout: dial.readout(value),
                x: layout.column_x(column),
                y: layout.row_y(index),
                half: layout.bar_half,
                fill,
                hit: Hit::Dial(dial),
            });
        }
        // Top row first, then left to right: the order the eye meets them, and
        // the order a tabbing pointer should follow.
        rows.sort_by(|a, b| {
            b.y.partial_cmp(&a.y)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(a.x.partial_cmp(&b.x).unwrap_or(std::cmp::Ordering::Equal))
        });
        rows
    }

    /// The shared audio-settings page: the same panel nice-nam, nice-tuner,
    /// nice-wah and the rack run, with this app's preferences flattened into it.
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
            );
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
        // No extra rows. Every application control here is a plugin parameter,
        // and a parameter is set on the main view — where the host's automation
        // door is — and remembered in this same file. Giving the panel a second
        // door to one number is how a settings file ends up disagreeing with the
        // sound, which is why nice-nam's `extras` is empty too.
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

/// The frame's geometry, computed once so the drawing and the hit tests cannot
/// drift apart.
struct Layout {
    width: f32,
    fit: f32,
    y_head: f32,
    column_half: f32,
    bar_half: f32,
}

impl Layout {
    fn new(width: f32, height: f32) -> Self {
        let fit = (width / 900.0).clamp(0.45, 1.0);
        let span = width / 2.0 - 22.0 * fit;
        Self {
            width,
            fit,
            y_head: height / 2.0 - 150.0 * fit,
            column_half: span / GROUPS.len() as f32 - 10.0 * fit,
            bar_half: (span / GROUPS.len() as f32 - 10.0 * fit) * 0.42,
        }
    }

    fn column_x(&self, index: usize) -> f32 {
        let span = self.width / 2.0 - 22.0 * self.fit;
        (index as f32 + 0.5) / GROUPS.len() as f32 * 2.0 * span - span
    }

    fn row_y(&self, index: usize) -> f32 {
        self.y_head - (index as f32 + 1.0) * 33.0 * self.fit
    }

    /// Lay the meter row out from both borders inward.
    ///
    /// `in_label` and `out_label` are the measured widths of the two labels and
    /// `numeral` half the width of the widest numeral the meter paints — the
    /// widget centres a numeral on its tick, so the `-48` at one end and the `0`
    /// at the other reach half a numeral past the bar. A bar drawn to the border
    /// therefore hangs outside the window, so the row is built from the borders
    /// in and what does not fit comes off the bars, never over the edge.
    fn meter_row(&self, in_label: f32, out_label: f32, numeral: f32) -> MeterRow {
        // The control columns' own gutter, so `IN` starts where the first
        // column starts.
        let edge = 22.0 * self.fit;
        let gap = 16.0 * self.fit;
        // What the row has always wanted: 250 px of bar at the 900 px design
        // size. A window too narrow for that, its labels and its numerals takes
        // the difference out of both bars, which is what keeps the right one on
        // screen instead of over the edge.
        let wanted = self.width / 4.0 - 100.0 * self.fit;
        let available =
            (self.width - 2.0 * edge - 3.0 * gap - in_label - out_label - 4.0 * numeral) / 4.0;
        let half = wanted.min(available).max(0.0);
        let left = -self.width / 2.0 + edge;
        let right = self.width / 2.0 - edge;
        MeterRow {
            half,
            in_label: left + in_label / 2.0,
            in_bar: left + in_label + gap + numeral + half,
            out_bar: right - numeral - half,
            out_label: right - 2.0 * numeral - 2.0 * half - gap - out_label / 2.0,
        }
    }
}

/// The meter row's four places, both bars the same length by construction. A
/// bar's scale reaches `numeral` past its end — the width the caller handed to
/// [`Layout::meter_row`], which is what it draws there.
struct MeterRow {
    /// Half the length of either bar.
    half: f32,
    in_label: f32,
    in_bar: f32,
    out_label: f32,
    out_bar: f32,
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

impl Process for EcomplexUi {
    fn process(&mut self, ctx: &mut Context, _dt: f32) {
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
            // The page owns the panel, including the chord: an ask heard here
            // is emptied out rather than kept, because a step that walked the
            // dials while the operator was choosing an audio device would
            // arrive as news when the page closed.
            self.chords.clear();
            self.draw_settings_page(ctx);
            return;
        }
        let Some(params) = self.params.clone() else {
            self.text(ctx, 0.0, 0.0, "NICE BRAIN LAG TUBE".into(), 24.0, MUTED);
            return;
        };
        // One step, if the operator asked for one — by the chord the window
        // heard on its event stream, or by a click on the arrows beside the
        // cog. It runs here, above everything the frame reads, so the picture
        // drawn below is the picture after the walk. Requests are handled in event order.
        let ask = self.chords.take();
        let replayed = ask.is_some();
        if let Some(direction) = ask {
            self.apply_history(&params, direction);
        }
        let (w, h) = ctx.size();
        let layout = Layout::new(w, h);
        let fit = layout.fit;

        // ---- geometry, once, shared by drawing and hit testing ----
        let y_title = h / 2.0 - 26.0 * fit;
        let y_meter = h / 2.0 - 78.0 * fit;
        let cog = crate::STANDALONE_MODE.load(Ordering::Relaxed);
        let cog_x = w / 2.0 - 26.0 * fit;
        // The two arrows, so that a step back does not depend on knowing a
        // chord or on reaching a keyboard: the same pair the rack draws, out
        // of the same font. The cog owns this panel's top-right corner, on
        // the title's line, and its grab reaches sixteen pixels each way from
        // its centre — the pair cannot stand over it without moving the cog,
        // which is not the pair's to move. So it stands on the cog's line,
        // counted back from that grab in fixed pixels: sixteen of cog, six of
        // air, twelve of the redo's own box, and twenty-six of pitch to the
        // undo. `the_arrows_stand_beside_the_cog_that_owns_the_corner` states
        // those numbers at every size the window can be resized to. The sizes
        // are fixed rather than scaled, as the cog's plate is, so the pair is
        // a twenty-four pixel target wherever the panel is drawn; the place
        // exists in both builds because the title line does, and in a host —
        // where no cog is drawn — the pair has the corner to itself.
        let arrows = Pair {
            at: [cog_x - 60.0, y_title],
            pitch: 26.0,
            size: 20.0,
            touch: 12.0,
            ink: Ink {
                // The cog's own depth, so the arrows belong to the chrome
                // they stand beside rather than under the plates of the rows.
                z: 1.0,
                ..Default::default()
            },
        };

        let rows = self.rows(&params, &layout);

        // ---- pointer bookkeeping: an edge on press, a delta against this
        // frame's position for drags, hover straight from containment ----
        let mouse = ctx.mouse_position();
        let down = self
            .replay_pointer
            .down(ctx.mouse_button_down(frost::MouseButton::Left));
        let pressed = down && !self.was_down;
        let released = !down && self.was_down;
        if pressed {
            self.history.break_gesture();
        }
        let fine =
            ctx.key_down(frost::KeyCode::ShiftLeft) || ctx.key_down(frost::KeyCode::ShiftRight);

        // The arrows get the first claim on a press: they stand where nothing
        // else is clickable, and a step taken here must not also arm a
        // control if the corner ever grows a neighbour.
        if pressed
            && let Some([mx, my]) = mouse
            && let Some(direction) = arrows.press(&self.history, [mx, my])
        {
            // Asked for, not done: the walk runs at the top of the next
            // frame, through the same door the chord uses.
            self.chords.note(direction);
        }

        let mut hover = None;
        if let Some([mx, my]) = mouse {
            for row in &rows {
                if (mx - row.x).abs() <= layout.column_half && (my - row.y).abs() <= 11.0 * fit {
                    hover = Some(row.hit);
                }
            }
            if cog && hover.is_none() && (mx - cog_x).abs() <= 16.0 && (my - y_title).abs() <= 16.0
            {
                hover = Some(Hit::Cog);
            }
        }
        self.hovered = hover;

        if pressed {
            self.armed = hover;
            self.drag_anchor = mouse.map(|[mx, _]| mx).unwrap_or(0.0);
            if let Some(Hit::Dial(dial)) = hover {
                self.drag_start = dial
                    .param(&params)
                    .range()
                    .normalize(self.dial_value(&params, dial));
                self.drag = Some(Drag::Dial(dial));
                if let Some(context) = &self.context {
                    context
                        .param_setter()
                        .begin_set_parameter(dial.param(&params));
                }
            }
        }
        // A drag is a delta from where the press started, in normalised space,
        // so the number under the pointer never jumps however the control was
        // last set.
        if let Some(dragged) = self.drag
            && let Some([mx, _]) = mouse
        {
            let travel = if fine { DIAL_TRAVEL_FINE } else { DIAL_TRAVEL } * fit;
            match dragged {
                Drag::Dial(dial) => {
                    let param = dial.param(&params);
                    let t = (self.drag_start + (mx - self.drag_anchor) / travel).clamp(0.0, 1.0);
                    let value = param.range().unnormalize(t);
                    // The frame's write, and the step it is a frame of. The
                    // drag writes through the door that does not see the stack,
                    // and `from` is the value this frame found, not the one the
                    // press found: folding only ever moves `to`, so the step the
                    // stack is left holding still runs from where the hand
                    // grabbed — and the frame that walks the dial back to that
                    // number arrives with two different values, folds, and
                    // leaves a void tip for the stack to take out. Spelled from
                    // the grab instead, that last frame would be void on
                    // arrival, be dropped before it could fold, and leave behind
                    // a step for a drag that had changed nothing.
                    let from = self.dial_value(&params, dial);
                    let to = self.write_dial(&params, dial, value);
                    self.record(Step::Dial { dial, from, to });
                }
            }
        }
        if released {
            self.history.break_gesture();
            if let Some(dragged) = self.drag.take() {
                if let Some(context) = &self.context {
                    let setter = context.param_setter();
                    match dragged {
                        Drag::Dial(dial) => setter.end_set_parameter(dial.param(&params)),
                    }
                }
                self.save_preferences();
            }
            if let Some(click) = self.armed.take().filter(|armed| Some(*armed) == hover) {
                match click {
                    Hit::Cog => {
                        #[cfg(feature = "standalone")]
                        {
                            self.panel = None;
                            self.settings_page = true;
                        }
                    }
                    Hit::Dial(_) => {}
                }
            }
            self.history.break_gesture();
        }
        // Wheel: one percentile of the range per line for a dial, the same
        // delta a mouse's notch is worth everywhere else.
        let wheel = if replayed { 0.0 } else { ctx.mouse_wheel() };
        if wheel != 0.0 {
            match hover {
                Some(Hit::Dial(dial)) => {
                    let param = dial.param(&params);
                    let t = (param.range().normalize(self.dial_value(&params, dial))
                        + wheel / 100.0)
                        .clamp(0.0, 1.0);
                    let value = param.range().unnormalize(t);
                    self.set_dial(&params, dial, value);
                    self.save_preferences();
                }
                Some(Hit::Cog) | None => {}
            }
        }
        self.was_down = down;

        // ---- drawing, back to front ----
        let title_size = 21.0 * fit;
        let title = "NICE BRAIN LAG TUBE";
        let title_w = self.text_width(ctx, title, title_size);
        self.text(
            ctx,
            -w / 2.0 + 22.0 * fit + title_w / 2.0,
            y_title,
            title.into(),
            title_size,
            TEXT,
        );
        let subtitle = "MODELLED ON THE BINSON ECHOPLEX T.E.C. 1";
        let subtitle_w = self.text_width(ctx, subtitle, 12.0 * fit);
        self.text(
            ctx,
            -w / 2.0 + 22.0 * fit + subtitle_w / 2.0,
            y_title - 22.0 * fit,
            subtitle.into(),
            12.0 * fit,
            MUTED,
        );

        // Meter values: the audio thread publishes linear readings and stamps
        // the frame it published one; a thread that has gone quiet (a suspended
        // host) drops the meters to silence rather than freezing them lit.
        let now = crate::now_ms();
        let live = now.saturating_sub(
            self.shared
                .meter_updated
                .load(std::sync::atomic::Ordering::Relaxed),
        ) < METER_LIVE_MS;
        let db = |value: f32| {
            if live && value > 1e-7 {
                20.0 * value.log10()
            } else {
                -120.0
            }
        };
        self.input_meter.tick(
            db(self.shared.input_rms.load()),
            db(self.shared.input_peak.load()),
            now,
        );
        self.output_meter.tick(
            db(self.shared.output_rms.load()),
            db(self.shared.output_peak.load()),
            now,
        );
        // The meter row, measured before it is placed: `PeakMeter::draw` paints
        // its scale at 16 px with `-48` as its widest numeral, and a width taken
        // from the same shaping is what the row subtracts at each end.
        let (in_label, out_label) = ("IN", "OUT");
        let scale = 12.0 * fit;
        let row = layout.meter_row(
            self.text_width(ctx, in_label, scale),
            self.text_width(ctx, out_label, scale),
            self.text_width(ctx, "-48", 16.0 * fit) / 2.0,
        );
        self.text(ctx, row.in_label, y_meter, in_label.into(), scale, MUTED);
        self.input_meter
            .draw(ctx, &self.font, [row.in_bar, y_meter], row.half, fit, GREEN);
        self.text(ctx, row.out_label, y_meter, out_label.into(), scale, MUTED);
        self.output_meter.draw(
            ctx,
            &self.font,
            [row.out_bar, y_meter],
            row.half,
            fit,
            AMBER,
        );

        for (index, head) in GROUPS.iter().enumerate() {
            let head_w = self.text_width(ctx, head, 13.0 * fit);
            self.text(
                ctx,
                layout.column_x(index) - layout.column_half + head_w / 2.0,
                layout.y_head,
                (*head).into(),
                13.0 * fit,
                MUTED,
            );
        }
        for row in &rows {
            let held = matches!(self.drag, Some(Drag::Dial(dial)) if row.hit == Hit::Dial(dial));
            let hot = held || self.hovered == Some(row.hit);
            let lw = self.text_width(ctx, row.label, 13.0 * fit);
            self.text(
                ctx,
                row.x - layout.column_half + lw / 2.0,
                row.y,
                row.label.into(),
                13.0 * fit,
                if hot { AMBER } else { TEXT },
            );
            ctx.rectangle(row.x, row.y, row.half, 3.0 * fit, BORE, 0.35);
            let fill = row.fill.clamp(0.0, 1.0);
            if fill > 0.0 {
                ctx.rectangle(
                    row.x - row.half + row.half * fill,
                    row.y,
                    row.half * fill,
                    3.0 * fit,
                    if hot { AMBER } else { GREEN },
                    0.45,
                );
            }
            let rw = self.text_width(ctx, &row.readout, 13.0 * fit);
            self.text(
                ctx,
                row.x + layout.column_half - rw / 2.0,
                row.y,
                row.readout.clone(),
                13.0 * fit,
                if hot { AMBER } else { TEXT },
            );
        }

        // The cog, at the corner the two arrows stand beside: a plate, an
        // icon, and — the one door the plugin build does not have — the app's
        // own audio.
        if cog {
            ctx.rectangle(cog_x, y_title, 16.0, 16.0, PANEL, 0.5);
            ctx.text(
                cog_x,
                y_title,
                &self.icon_font,
                "\u{f6aa}",
                24.0,
                400.0,
                if hover == Some(Hit::Cog) {
                    AMBER
                } else {
                    rgb(180, 174, 193)
                },
                1.0,
            );
        }

        // The two arrows, last of the chrome and first to answer a press:
        // what the keyboard does with a chord, this panel also offers to the
        // pointer, so that a player who dragged a dial too far has a thing to
        // point at. They stand on the cog's line, short of its grab; they are
        // painted here, after everything that shares the line, so no plate
        // can come over them.
        arrows.draw(ctx, &self.icon_font, &self.history, mouse);

        // The app's one line of news, and its drops counter: the two things a
        // host would otherwise be the player's only channel for.
        #[cfg(feature = "standalone")]
        {
            let message: String = self.message.chars().take(75).collect();
            if !message.is_empty() {
                self.text(
                    ctx,
                    cog_x - 140.0 * fit,
                    -h / 2.0 + 46.0 * fit,
                    message,
                    12.0 * fit,
                    AMBER,
                );
            }
            let drops = self.shared.dropped.load(Ordering::Relaxed);
            if drops > 0 {
                self.text(
                    ctx,
                    cog_x,
                    -h / 2.0 + 10.0 * fit,
                    format!("DROPS {drops}"),
                    10.0 * fit,
                    MUTED,
                );
            }
        }

        // A tooltip last, above everything — the two arrows included: it is a
        // popup, and a popup owns the pixels under it. It shows for whatever
        // the pointer rests on while nothing is being dragged.
        if self.drag.is_none() {
            let tip = match hover {
                Some(Hit::Dial(dial)) => Some(format!(
                    "{}: {}",
                    dial.tip(),
                    dial.readout(self.dial_value(&params, dial))
                )),
                Some(Hit::Cog) => Some("Audio settings — devices, rates and buffers".into()),
                None => None,
            };
            if let Some(tip) = tip {
                nice_common::tooltip::draw(ctx, &self.font, &tip, fit);
            }
        }
    }
}

/// baseview's button names to frost's; anything frost has no word for is simply
/// not a button.
#[cfg(test)]
mod tests {
    use super::{Command, Dial, Direction, History, Ink, Layout, Pair, Placement, Step};

    /// Walk the stack the one way its own doc asks for: read the tip, run
    /// it — here, say nothing, since these tests are about the stack and not
    /// about the parameters — and move the tip only for a step there was.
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

    /// A dial turned from one value to another, spelled shortly, because
    /// these tests name a great many of them.
    fn turn(dial: Dial, from: f32, to: f32) -> Step {
        Step::Dial { dial, from, to }
    }

    /// The pair as the panel places it, so the test argues about the same
    /// numbers the drawing does.
    fn arrows(w: f32, fit: f32, y_title: f32) -> Pair {
        Pair {
            at: [w / 2.0 - 26.0 * fit - 60.0, y_title],
            pitch: 26.0,
            size: 20.0,
            touch: 12.0,
            ink: Ink::default(),
        }
    }

    #[test]
    fn undo_cancels_the_active_drag_until_the_pointer_is_released() {
        use super::*;
        let plugin = crate::EcomplexPlugin::default();
        let mut ui = EcomplexUi::new(plugin.shared.clone(), std::sync::Arc::from([]));
        ui.drag = Some(Drag::Dial(Dial::ALL[0]));
        ui.history.record(Step::Dial {
            dial: Dial::ALL[0],
            from: 0.2,
            to: 0.7,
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
    fn every_control_has_a_caption_a_tip_and_a_place() {
        for dial in Dial::ALL {
            assert!(!dial.label().is_empty());
            assert!(!dial.tip().is_empty());
            assert!(!dial.readout(0.5).is_empty());
        }
    }

    #[test]
    fn no_two_controls_share_a_slot() {
        // The layout is the controls' own choice of column and row. Two claiming
        // one slot would draw one over the other, and a player would spend the
        // rest of the session dragging a control they cannot see.
        let mut slots: Vec<(usize, usize)> =
            Dial::ALL.iter().filter_map(|dial| dial.slot()).collect();
        let count = slots.len();
        slots.sort_unstable();
        slots.dedup();
        assert_eq!(slots.len(), count, "two controls were given the same slot");
        // Every control on this machine sits inside the grid: nothing here is
        // drawn off-grid by name, so nothing may opt out of a slot.
        assert!(
            Dial::ALL.iter().all(|dial| dial.slot().is_some()),
            "a control fell off the grid"
        );
    }

    #[test]
    fn the_view_reaches_every_parameter_the_host_sees() {
        // The dials are what a player can reach without a host. A parameter
        // missing from them is a number only a host can move; two controls
        // driving one parameter is a pair that fights when either is dragged.
        // The pairing is by the parameter object itself, so it cannot be
        // satisfied by a name that happens to match.
        use nice_plug::prelude::{Param, Params};

        let plugin = crate::EcomplexPlugin::default();
        let params = &plugin.params;
        let map = params.param_map();

        let view: Vec<&str> = Dial::ALL
            .iter()
            .map(|dial| dial.param(params).name())
            .collect();
        assert_eq!(
            view.len(),
            map.len(),
            "the view and the host do not offer the same number of controls"
        );
        let mut names = view.clone();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), view.len(), "two controls share one parameter");
    }

    #[test]
    fn each_control_drives_the_cell_of_its_own_parameter() {
        // A dial wired to the wrong cell would look exactly right and move
        // something else, and the two truths — the parameter and the cell — are
        // only reconciled at construction. Seeded from the defaults, every pair
        // must agree, control by control.
        let plugin = crate::EcomplexPlugin::default();
        for dial in Dial::ALL {
            assert_eq!(
                dial.param(&plugin.params).value(),
                dial.cell(&plugin.shared).load(),
                "{} does not drive its own cell",
                dial.label()
            );
        }
    }

    #[test]
    fn the_layout_stays_inside_the_window_at_every_size() {
        // These rows are absolute coordinates scaled by `fit`; a small window
        // must still land them inside itself, or the first thing a player meets
        // is controls they cannot reach.
        for (width, height) in [(620.0, 400.0), (900.0, 520.0), (2_000.0, 1_200.0)] {
            let layout = Layout::new(width, height);
            for column in 0..super::GROUPS.len() {
                let left = layout.column_x(column) - layout.column_half;
                let right = layout.column_x(column) + layout.column_half;
                assert!(left > -width / 2.0, "column {column} leaves the left");
                assert!(right < width / 2.0, "column {column} leaves the right");
            }
            assert!(layout.row_y(2) > -height / 2.0, "the last row falls off");
        }
    }

    #[test]
    fn the_meter_row_stays_inside_the_window_at_every_size() {
        // `PeakMeter::draw` centres a numeral on its tick, so the scale reaches
        // half a numeral past the bar's end. The row is built from the borders,
        // which makes staying inside a property of the layout rather than of one
        // lucky window width.
        //
        // The widths are the ones the view measures at the design size, scaled
        // by `fit` as the drawn text is; the second pass carries three times
        // the numeral, because a row that cannot hold its own scale is the case
        // that must shorten the bars rather than cross the border.
        for (width, height) in [
            (405.0, 400.0),
            (620.0, 400.0),
            (900.0, 520.0),
            (2_000.0, 1_200.0),
        ] {
            let layout = Layout::new(width, height);
            for wide in [1.0, 3.0] {
                let numeral = 15.0 * wide * layout.fit;
                let row = layout.meter_row(21.0 * layout.fit, 30.0 * layout.fit, numeral);
                let right = row.out_bar + row.half + numeral;
                let left = row.in_bar - row.half - numeral;
                assert!(
                    right <= width / 2.0,
                    "the output meter leaves the right at {width}: {right} > {}",
                    width / 2.0
                );
                assert!(
                    left >= -width / 2.0,
                    "the input meter leaves the left at {width}: {left}"
                );
                assert!(
                    row.in_bar + row.half < row.out_bar - row.half,
                    "the two bars cross at {width}"
                );
                assert!(
                    row.in_label < row.in_bar - row.half && row.out_label < row.out_bar,
                    "a label sits on top of its own bar at {width}"
                );
            }
        }
        // And at the size the row was designed for, nothing was given up to make
        // room: the bars are the 250 px they have always been.
        let design = Layout::new(900.0, 520.0).meter_row(21.0, 30.0, 15.0);
        assert!(
            (design.half - 125.0).abs() < 0.01,
            "the design width lost meter length: {}",
            design.half
        );
    }

    #[test]
    fn one_drag_down_a_dial_is_one_step_back() {
        // The frames of one drag on the time dial. The panel wrote the dial
        // on every one of them, because that is what a continuous control
        // means: the value moved three times and the operator moved the knob
        // once.
        let mut history = History::default();
        history.record(turn(Dial::DelayTime, 0.5, 0.54));
        history.record(turn(Dial::DelayTime, 0.54, 0.62));
        history.record(turn(Dial::DelayTime, 0.62, 0.7));
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(turn(Dial::DelayTime, 0.5, 0.7)),
            "one step back, to where the drag picked the dial up"
        );
        assert_eq!(
            walk(&mut history, Direction::Redo),
            Some(turn(Dial::DelayTime, 0.5, 0.7)),
            "and one step on puts it down where the drag left it"
        );

        // A slip: the pointer went down on a dial, wobbled, and came up on
        // the value it found. The panel cannot know at the time, so it writes
        // the write; the stack is what knows it was nothing.
        history.record(turn(Dial::Color, 0.2, 0.2));
        assert!(
            history.can_undo(),
            "and a slip does not eat the step before it"
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(turn(Dial::DelayTime, 0.5, 0.7)),
            "so Ctrl-Z still takes back the drag, not the wobble"
        );
    }

    #[test]
    fn a_run_of_writes_folds_onto_its_own_dial_and_a_return_to_it_stands_alone() {
        let mut history = History::default();
        // Two notches of the wheel on the output dial: one act.
        history.record(turn(Dial::EchoVolume, 0.5, 0.51));
        history.record(turn(Dial::EchoVolume, 0.51, 0.52));
        // Another dial, in between: a different control, so a different act
        // even though the numbers are the same shape.
        history.record(turn(Dial::Recount, 0.4, 0.45));
        // And back to the output. The run folded at the tip has ended, so
        // this is the operator's second act on that dial and takes back on
        // its own.
        history.record(turn(Dial::EchoVolume, 0.52, 0.54));

        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(turn(Dial::EchoVolume, 0.52, 0.54)),
            "the second act on the dial first, and not folded into the first"
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(turn(Dial::Recount, 0.4, 0.45))
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(turn(Dial::EchoVolume, 0.5, 0.52)),
            "both notches together, from the first of them"
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            None,
            "and no further back than that"
        );

        // A dial turned up and turned back down again: the writes were real,
        // and there is nothing there for Ctrl-Z to take back.
        let mut home = History::default();
        home.record(turn(Dial::Timbre, 0.5, 0.8));
        home.record(turn(Dial::Timbre, 0.8, 0.5));
        assert!(
            !home.can_undo(),
            "a dial walked out and back to itself leaves no step behind"
        );
    }

    #[test]
    fn a_step_names_the_control_and_where_it_left_it() {
        // The panel's own caption and the dial's own readout, so the words
        // the history prints are the words on the panel.
        assert_eq!(turn(Dial::Color, 0.0, 0.4).label(), "COLOR 40%");
        assert_eq!(turn(Dial::EchoVolume, 0.5, 1.0).label(), "VOLUME 100%");
        assert_eq!(turn(Dial::DelayTime, 1.0, 0.0).label(), "TIME 40 ms");

        // The number the stack folds on: every dial its own, in the order
        // `Dial::ALL` lists them, so a run on one dial can never fold onto a
        // run on another.
        let keys: Vec<u64> = Dial::ALL
            .iter()
            .map(|dial| {
                turn(*dial, 0.0, 1.0)
                    .gesture()
                    .map(|(_, key, _)| key)
                    .expect("a dial is a continuous act, so it names one")
            })
            .collect();
        assert_eq!(
            keys,
            vec![0, 1, 2, 3, 4],
            "the fold keys are the dials, one apiece"
        );
    }

    #[test]
    fn the_arrows_stand_beside_the_cog_that_owns_the_corner() {
        // The cog holds this panel's top-right corner, on the title's line,
        // and its grab is the sixteen fixed pixels each way the hover test
        // answers over; the pair stands to its left, counted back from that
        // grab — sixteen of cog, six of air, twelve of the redo's box, and
        // twenty-six of pitch to the undo. The corner has to hold at every
        // size the window can be resized to, which is what these three are.
        for (width, height) in [(620.0f32, 400.0), (900.0, 520.0), (2_000.0, 1_200.0)] {
            let layout = Layout::new(width, height);
            let fit = layout.fit;
            let y_title = height / 2.0 - 26.0 * fit;
            let cog_x = width / 2.0 - 26.0 * fit;
            let arrows = arrows(width, fit, y_title);
            // Short of the cog's grab: a press aimed at the cog walks the
            // cog, and one aimed at the redo walks the history, and no press
            // answers both.
            assert!(
                arrows.redo()[0] + arrows.touch < cog_x - 16.0,
                "the redo's box touches the cog's grab at {width} x {height}: it ends at {}, the grab starts at {}",
                arrows.redo()[0] + arrows.touch,
                cog_x - 16.0,
            );
            // Inside the window, both ways, with its click box and not just
            // its ink: a target hanging off the edge is a target the pointer
            // leaves.
            assert!(
                arrows.redo()[0] + arrows.touch <= width / 2.0,
                "the redo's box leaves the window at {width} x {height}"
            );
            assert!(
                arrows.at[0] - arrows.touch > -width / 2.0,
                "the undo's box leaves the window at {width} x {height}"
            );
            // Above the first row of dials' hit strip: the pair answers a
            // pointer aimed at the corner, and nothing down the panel may
            // answer it too.
            assert!(
                arrows.at[1] - arrows.touch > layout.row_y(0) + 11.0 * fit,
                "the arrows reach down into the dials at {width} x {height}: their floor is \
                 {}, the first row's strip tops at {}",
                arrows.at[1] - arrows.touch,
                layout.row_y(0) + 11.0 * fit,
            );
            // And clear of the title, which is the only other thing on the
            // line. Measured with the metric the family's tests state — seven
            // pixels to a glyph of twelve — scaled to the size the panel
            // prints the title at.
            let glyph = 7.0 * (21.0 / 12.0) * fit;
            let end = -width / 2.0 + 22.0 * fit + "NICE BRAIN LAG TUBE".len() as f32 * glyph;
            assert!(
                arrows.at[0] - arrows.touch > end + 16.0 * fit,
                "the arrows stand on the title at {width} x {height}: it ends at {end}, the \
                 undo's box starts at {}",
                arrows.at[0] - arrows.touch,
            );
        }
    }
}
