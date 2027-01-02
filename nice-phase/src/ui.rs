//! The phaser editor view: five knobs, a row of stage plates and a feedback
//! switch, a second row for the two switches that choose how the sweep moves, a
//! meter pair with the LFO walking between them, and the sweep rail where the
//! stage frequency actually sits.
//!
//! The layout is drawn in frost's window space: the origin sits at the
//! window's centre and the y axis points up, so hit tests compare against
//! `Context::mouse_position` in the same coordinates and nothing is ever
//! negated.
use crate::dsp;
use crate::{FEEDBACK_POSITIONS, PhaseParams, PhaseSharedState};
use crossbeam::atomic::AtomicCell;
use frost::{Color, Context, Process, Scene, SceneNode, Shape};
use nice_common::chord::Chords;
use nice_common::history::buttons::{Ink, Pair};
use nice_common::history::{Command, Direction, History};
use nice_common::knob;
use nice_common::meter::PeakMeter;
use nice_plug::context::gui::GuiContext;
use nice_plug::prelude::IntParam;
use nice_plugin::controls;
use std::sync::Arc;
use std::sync::atomic::Ordering;

#[cfg(feature = "standalone")]
use crate::settings::{PhasePreferences, Settings};
#[cfg(feature = "standalone")]
use nice_common::ui::{AudioPanel, Event};

/// The heaviest cut the embedded font has: `FiraCode-VariableFont_wght.ttf`
/// carries a single `wght` axis spanning 300..700, so 700 is as black as it
/// gets.
const TEXT_WEIGHT: f32 = 700.0;

/// The knob drag that carries a parameter from one end of its range to the
/// other, in logical pixels; holding Shift stretches it for fine moves.
/// The two numbers — and the knob's whole look — live in
/// `nice_common::knob`, shared with the wah.
const KNOB_TRAVEL: f32 = knob::TRAVEL;
const KNOB_TRAVEL_FINE: f32 = knob::TRAVEL_FINE;

// The palette collects the colours now; the names here are the ones the panel
// grew up with, each bound to the role it was always drawing.
const BG: Color = nice_common::style::STAGE;
/// The face of every knob, button and rail.
const PANEL: Color = nice_common::style::PANEL;
/// The house green: where the sweep actually is.
const GREEN: Color = nice_common::style::GREEN;
/// The house amber: held peaks, the active mode, a grabbed control.
const AMBER: Color = nice_common::style::AMBER;
const TEXT: Color = nice_common::style::TEXT;
const MUTED: Color = nice_common::style::MUTED;

/// The five knobs, in the order the eye meets them left to right. Each
/// names itself and the parameter it owns, and nothing else about a knob
/// lives here — value, range and formatting all come off the parameter
/// itself, so a range change in `lib.rs` cannot leave the view disagreeing
/// with the DSP. The feedback switch is not among them: a switch has two
/// positions and no travel, so it is drawn and hit-tested as its own thing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Knob {
    Speed,
    Mode,
    Depth,
    Mix,
    Out,
}

impl Knob {
    const ALL: [Knob; 5] = [Knob::Speed, Knob::Mode, Knob::Depth, Knob::Mix, Knob::Out];

    fn label(self) -> &'static str {
        match self {
            Knob::Speed => "SPEED",
            Knob::Mode => "MODE",
            Knob::Depth => "DEPTH",
            Knob::Mix => "MIX",
            Knob::Out => "OUT",
        }
    }

    fn param(self, params: &PhaseParams) -> &nice_plug::prelude::FloatParam {
        match self {
            Knob::Speed => &params.speed,
            Knob::Mode => &params.mode,
            Knob::Depth => &params.depth,
            Knob::Mix => &params.mix,
            Knob::Out => &params.out_db,
        }
    }

    /// The same parameter's cell in the shared state: what the value *is*
    /// in standalone, and what `process()` publishes it from in a host.
    fn cell(self, shared: &PhaseSharedState) -> &AtomicCell<f32> {
        match self {
            Knob::Speed => &shared.speed,
            Knob::Mode => &shared.mode,
            Knob::Depth => &shared.depth,
            Knob::Mix => &shared.mix,
            Knob::Out => &shared.out_db,
        }
    }

    /// The one-line value shown under the knob. Each parameter speaks its
    /// own unit: the modulator in Hz, the selector by what it selects — the
    /// sections summed and the angle that names them — the summer in
    /// percentages, the trim in signed dB.
    fn readout(self, value: f32) -> String {
        match self {
            Knob::Speed => format_speed(value),
            Knob::Mode => stage_readout(dsp::stages_of(value)),
            Knob::Depth | Knob::Mix => format!("{:.0}%", value * 100.0),
            Knob::Out => format!("{value:+.1} dB"),
        }
    }

    /// The tooltip's sentence, because a knob captioned `DEPTH` deserves to
    /// say what it deepens.
    fn tip(self) -> &'static str {
        match self {
            Knob::Speed => "How fast the sweep walks the stage frequency",
            Knob::Mode => "How many allpass sections the output is summed after",
            Knob::Depth => "How deep the notches are swept from their rest position",
            Knob::Mix => "Dry/wet blend — the hardware summer keeps its half dry",
            Knob::Out => "Output level after the blend",
        }
    }
}

/// What the selector is set to, spoken the way the plates beside the title
/// speak it: the sections summed, then the angle that names them.
fn stage_readout(stages: usize) -> String {
    format!("{stages} · {}°", dsp::angle_deg(stages))
}

/// One plate's caption: the stage count first, because that is what the knob
/// selects, and the angle after it, because that is the name this family has
/// always gone by.
fn stage_plate(stages: usize) -> String {
    format!("{stages} {}°", dsp::angle_deg(stages))
}

/// The two words that say what the switch's two plates are for. The plates
/// themselves say `OFF` and `ON`, which is a position without a subject.
const FEEDBACK_CAPTION: &str = "FEEDBACK";
/// The modulator shape's caption. Its plates spell their positions out —
/// `SINE`, `TRIANGLE` — because the whole point of the switch is which curve is
/// walking the rail, and a `0`/`1` would hide the finding.
const SHAPE_CAPTION: &str = "LFO";
/// The sweep's caption, naming the scale the rail is walked on.
const LAW_CAPTION: &str = "SWEEP";

/// The modulator's rate the way a player sets it: `0.25 Hz`, `3.5 Hz`, `12 Hz`.
fn format_speed(value: f32) -> String {
    if value < 1.0 {
        format!("{value:.2} Hz")
    } else if value < 10.0 {
        format!("{value:.1} Hz")
    } else {
        format!("{value:.0} Hz")
    }
}

/// A frequency the way a player says it: `340 Hz`, `4.0 kHz`.
fn format_hz(value: f32) -> String {
    if value.abs() >= 1000.0 {
        format!("{:.1} kHz", value / 1000.0)
    } else {
        format!("{value:.0} Hz")
    }
}

/// What the pointer is over, so hovering and tooltips speak one vocabulary.
#[derive(Clone, Copy, PartialEq)]
enum Hover {
    Knob(Knob),
    Mode(usize),
    /// One of the feedback switch's two plates, named by the position it
    /// offers rather than by its place in the row.
    Feedback(bool),
    /// One plate of the modulator switch or of the sweep-law switch, named by
    /// the integer its position carries — the same integer the parameter holds,
    /// so a lit plate and a written parameter are one fact and not two.
    Shape(i32),
    Law(i32),
    /// The settings page's door, present only where the app owns its audio.
    Cog,
}

/// What the left button is currently dragging, if it is dragging anything.
/// The selector is a click, never a drag — its own knob drags, the name
/// buttons snap.
#[derive(Clone, Copy)]
enum Drag {
    Knob(Knob),
}

/// One thing the operator did to one control, in the two values that describe
/// it: what the control held before, and what it holds now. Both are carried,
/// because the world a step returns to may have moved on — a step is walked
/// whenever the chord is heard, which can be long after the act and after
/// automation has been at the same parameter — and nothing here remembers what
/// used to be there. This is the rule [`nice_common::history`] is built on;
/// what lives here is only this panel's vocabulary.
///
/// A knob is a continuous thing, so [`Step::Dial`] names the knob it belongs to
/// and a run of writes to one knob folds into one step: the release of a drag
/// and every notch of the wheel that follows it are the operator setting *that
/// knob*, once. A mode plate and a switch plate have positions and no travel, so
/// [`Step::Mode`] and [`Step::Feedback`] name nothing and every click takes back
/// on its own.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Step {
    Dial {
        knob: Knob,
        from: f32,
        to: f32,
    },
    Mode {
        from: usize,
        to: usize,
    },
    Feedback {
        from: bool,
        to: bool,
    },
    /// The two modelling switches. Both carry the parameter's integer rather
    /// than a `bool` or a `dsp` type, because what a step owes the world is the
    /// number the parameter holds, and the shape and the law both have two
    /// positions that a `bool` would name wrongly the moment a third appears.
    Shape {
        from: i32,
        to: i32,
    },
    Law {
        from: i32,
        to: i32,
    },
}

impl Command for Step {
    fn label(&self) -> String {
        match self {
            // The knob's own readout, so a step says `SPEED 3.5 Hz` and
            // `OUT -2.0 dB` in the units the panel prints under them.
            Step::Dial { knob, to, .. } => format!("{} {}", knob.label(), knob.readout(*to)),
            Step::Mode { to, .. } => format!(
                "MODE {}",
                dsp::STAGES
                    .get(*to)
                    .map(|stages| stage_plate(*stages))
                    .unwrap_or_else(|| "?".into())
            ),
            Step::Feedback { to, .. } => {
                format!("FEEDBACK {}", FEEDBACK_POSITIONS[*to as usize])
            }
            Step::Shape { to, .. } => format!("LFO {}", dsp::LfoShape::LABELS[*to as usize]),
            Step::Law { to, .. } => format!("SWEEP {}", dsp::SweepLaw::LABELS[*to as usize]),
        }
    }

    fn gesture(&self) -> Option<(u8, u64, u64)> {
        match self {
            Step::Dial { knob, .. } => Some((
                0,
                Knob::ALL.iter().position(|one| *one == *knob).unwrap_or(0) as u64,
                0,
            )),
            Step::Mode { .. } | Step::Feedback { .. } | Step::Shape { .. } | Step::Law { .. } => {
                None
            }
        }
    }

    fn fold(&mut self, later: &Self) {
        match (self, later) {
            (Step::Dial { to, .. }, Step::Dial { to: last, .. }) => *to = *last,
            (Step::Mode { to, .. }, Step::Mode { to: last, .. }) => *to = *last,
            (Step::Feedback { to, .. }, Step::Feedback { to: last, .. }) => *to = *last,
            (Step::Shape { to, .. }, Step::Shape { to: last, .. }) => *to = *last,
            (Step::Law { to, .. }, Step::Law { to: last, .. }) => *to = *last,
            _ => {}
        }
    }

    fn is_void(&self) -> bool {
        match self {
            Step::Dial { from, to, .. } => from == to,
            Step::Mode { from, to } => from == to,
            Step::Feedback { from, to } => from == to,
            Step::Shape { from, to } => from == to,
            Step::Law { from, to } => from == to,
        }
    }
}

pub struct PhaseUi {
    shared: Arc<PhaseSharedState>,
    font: Arc<[u8]>,
    icon_font: Arc<[u8]>,
    /// The plugin's parameters, and the host's setter when there is a host.
    /// The parameters arrive for every window — their ranges shape every
    /// drag and readout — and the setter only arrives in a host, the one
    /// place where writing through it means anything.
    params: Option<Arc<PhaseParams>>,
    context: Option<GuiContext>,
    input_meter: PeakMeter,
    output_meter: PeakMeter,
    was_down: bool,
    replay_pointer: nice_common::chord::ReplayPointer,
    drag: Option<Drag>,
    /// The pointer coordinate and parameter value at the moment a drag
    /// grabbed: moves are deltas from there, so the value under the finger
    /// never jumps, however the knob was last set.
    drag_anchor: f32,
    drag_start: f32,
    hovered: Option<Hover>,
    /// What the current press started on. A release over the same thing is
    /// a click; a release anywhere else was a drag that wandered off.
    armed: Option<Hover>,
    /// What the operator did to this panel, newest last, so Ctrl-Z has
    /// something to take back. It lives here rather than with the window
    /// because a step is written by the same code that writes a parameter, and
    /// it is not saved: undo is this sitting-down's doing, not the patch's.
    history: History<Step>,
    /// The box the window drops an heard chord into. The window owns it, not
    /// this panel, so a rebuild after an audio device went away starts on a
    /// fresh stack and an old mailbox.
    chords: Arc<Chords>,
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
    panel: Option<AudioPanel<PhasePreferences>>,
}

impl PhaseUi {
    pub fn new(shared: Arc<PhaseSharedState>, font: Arc<[u8]>) -> Self {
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
            history: Default::default(),
            chords: Arc::new(Chords::new()),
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

    /// Receives the parameters to read their ranges and formats. Every
    /// number this view shows is read back every frame, so host automation
    /// moves the interface whether or not the user is touching it.
    pub fn set_params(&mut self, params: Arc<PhaseParams>) {
        self.params = Some(params);
    }

    /// Receives the host's write door on top of the parameters. Writes go
    /// through it wherever it exists; where it does not, the shared cells
    /// below are the truth and carry the writes instead.
    pub fn set_gui_context(&mut self, context: GuiContext) {
        self.context = Some(context);
    }

    /// Receives the mailbox the window drops a heard Ctrl-Z into. The chord is
    /// heard on the window's event stream, where the keyboard arrives, and the
    /// panel takes it here when it next draws: a step moves audio, so it walks
    /// at the top of a frame and not in the middle of an event.
    pub fn set_chords(&mut self, chords: Arc<Chords>) {
        self.chords = chords;
    }

    fn text(&self, ctx: &mut Context, x: f32, y: f32, text: String, size: f32, color: Color) {
        ctx.text(x, y, &self.font, text, size, TEXT_WEIGHT, color, 0.5);
    }

    fn text_width(&self, ctx: &Context, text: &str, size: f32) -> f32 {
        ctx.text_width(&self.font, text, size, TEXT_WEIGHT)
    }

    /// One plate on the title row: the amber halo it wears while the control is
    /// on it, its face, and its caption riding one notch above the face — the
    /// only text in this view that must not share its plate's layer. Stage
    /// plates and switch plates are drawn here once, because they are the same
    /// object with different words on them.
    fn draw_plate(
        &self,
        ctx: &mut Context,
        plate: Plate,
        text: String,
        style: &PlateStyle,
        active: bool,
        lit: bool,
    ) {
        if active {
            ctx.rectangle(
                plate.x,
                style.y,
                plate.half + 2.0 * style.fit,
                style.height + 2.0 * style.fit,
                AMBER,
                0.49,
            );
        }
        ctx.rectangle(plate.x, style.y, plate.half, style.height, PANEL, 0.5);
        ctx.text(
            plate.x,
            style.y,
            &self.font,
            text,
            style.size,
            TEXT_WEIGHT,
            if active {
                AMBER
            } else if lit {
                TEXT
            } else {
                MUTED
            },
            0.51,
        );
    }

    /// Where a knob's value is authoritative: the shared cell in standalone,
    /// where the view is the only writer and nice-plug gives a parameter no
    /// public setter; the host's parameter everywhere else, where automation
    /// writes it and a paused host would leave a mirrored cell stale.
    fn knob_value(&self, params: &PhaseParams, knob: Knob) -> f32 {
        controls::value(
            knob.param(params),
            crate::STANDALONE_MODE.load(Ordering::Relaxed),
            || knob.cell(&self.shared).load(),
        )
    }

    /// The one door a value goes out through. Where there is a host the value
    /// rides its setter — the only door automation can hear, and the one the
    /// host may record or veto — and every build stores into the shared cell
    /// too, because in standalone the cell *is* the parameter: nice-plug gives
    /// a `FloatParam` no public setter, and a hostless app has no host to write
    /// through. The `begin` and `end` of a gesture belong to the caller, so a
    /// drag stays one gesture to the host while this stays one write.
    fn write_knob(&self, params: &PhaseParams, knob: Knob, value: f32) {
        controls::write_plain(self.context.as_ref(), knob.param(params), value, |value| {
            knob.cell(&self.shared).store(value)
        });
    }

    /// Say that the operator just set a control. A slip — the wheel on a knob
    /// already at the end of its travel, a drag that came back to where it
    /// started — is dropped by the stack, which is what makes Ctrl-Z mean "the
    /// last thing that actually changed something".
    ///
    /// There is no flag to keep a replay out of here, and none is needed: these
    /// calls sit on the pointer's own acts — the release of a drag, a notch of
    /// the wheel, a click on a name — and a walk runs none of them. It writes
    /// through [`PhaseUi::write_knob`] and [`PhaseUi::apply_mode`], which record
    /// nothing.
    fn record(&mut self, step: Step) {
        self.history.record_control(step, self.drag.is_some());
    }

    /// Close the active automation gesture before replay and require release
    /// before another pointer edit can start.
    fn cancel_drag(&mut self, params: &PhaseParams) {
        if let Some(Drag::Knob(kind)) = self.drag.take() {
            controls::end(self.context.as_ref(), kind.param(params));
            // Phase records a drag on release rather than once per frame.
            // An interrupted drag must reach the stack before Undo chooses
            // its tip, otherwise it would undo an older, unrelated edit.
            self.history.break_gesture();
            self.history.record(Step::Dial {
                knob: kind,
                from: self.drag_start,
                to: kind.cell(&self.shared).load(),
            });
        }
        self.armed = None;
        self.replay_pointer.cancel();
        self.history.break_gesture();
    }

    /// Walk one step of the history, whichever way was asked for.
    ///
    /// The tip is read, run, and only then is the stack told to move: a step
    /// that was not run has not happened, and a stack that moved anyway would
    /// leave the operator one step away from the picture in front of them.
    /// Running one is the same write the operator's own hand makes, so a host
    /// hears a walk as the parameter change it is.
    fn apply_history(&mut self, params: &PhaseParams, direction: Direction) {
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
        match (step, direction) {
            (Step::Dial { knob, from, .. }, Direction::Undo) => self.write_knob(params, knob, from),
            (Step::Dial { knob, to, .. }, Direction::Redo) => self.write_knob(params, knob, to),
            (Step::Mode { from, .. }, Direction::Undo) => self.apply_mode(params, from),
            (Step::Mode { to, .. }, Direction::Redo) => self.apply_mode(params, to),
            (Step::Feedback { from, .. }, Direction::Undo) => self.apply_feedback(params, from),
            (Step::Feedback { to, .. }, Direction::Redo) => self.apply_feedback(params, to),
            (Step::Shape { from, .. }, Direction::Undo) => self.apply_shape(params, from),
            (Step::Shape { to, .. }, Direction::Redo) => self.apply_shape(params, to),
            (Step::Law { from, .. }, Direction::Undo) => self.apply_law(params, from),
            (Step::Law { to, .. }, Direction::Redo) => self.apply_law(params, to),
        }
        self.history.commit(direction);
        // The walk ends an act like any other, so it is where the settings file
        // is written: what the player left this panel with is what the next
        // launch seeds from, and a step back leaves the panel with something too.
        self.save_preferences();
    }

    /// A mode button is one parameter write — that is the whole of it, which
    /// is why a button, a host preset and a hand-edit of the settings file
    /// all mean the same thing to this plugin. The settings file is not written
    /// here: the act that ends with this call writes it, once, so that a drag, a
    /// notch and a walk through the record each say their piece once and not once
    /// per frame.
    fn apply_mode(&mut self, params: &PhaseParams, index: usize) {
        controls::set_plain(self.context.as_ref(), &params.mode, index as f32, |_| {});
        self.shared.mode.store(index as f32);
    }

    /// Where a switch stands, by the same rule the knobs follow: the cell in
    /// standalone, the host's parameter everywhere else. Clamped into the
    /// parameter's own range rather than matched against a position list, so a
    /// hand-edited file holding a nine or a minus three still lights one plate
    /// instead of leaving the panel with a switch pointing at nothing.
    fn switch_index(&self, param: &IntParam, cell: &AtomicCell<i32>) -> i32 {
        let (low, high) = controls::int_bounds(param);
        controls::value(
            param,
            crate::STANDALONE_MODE.load(Ordering::Relaxed),
            || cell.load(),
        )
        .clamp(low, high)
    }

    /// A switch plate is one parameter write, exactly as a mode plate is: one
    /// door for a click, a host preset and a hand-edit of the settings file, so
    /// the three cannot drift apart. The settings file is written by the act
    /// that ends here, not by the door.
    fn apply_switch(&mut self, param: &IntParam, cell: &AtomicCell<i32>, index: i32) {
        let (low, high) = controls::int_bounds(param);
        let index = index.clamp(low, high);
        controls::set_plain(self.context.as_ref(), param, index, |_| {});
        cell.store(index);
    }

    /// Where the feedback switch stands, spoken as the boolean the DSP takes:
    /// "off the first position" rather than "equal to one".
    fn feedback_on(&self, params: &PhaseParams) -> bool {
        self.feedback_active_index(params) != 0
    }

    /// Which of the feedback switch's plates is lit.
    fn feedback_active_index(&self, params: &PhaseParams) -> i32 {
        self.switch_index(&params.feedback, &self.shared.feedback)
    }

    /// Which plate of the modulator switch and of the sweep-law switch is lit.
    fn shape_index(&self, params: &PhaseParams) -> i32 {
        self.switch_index(&params.lfo_shape, &self.shared.lfo_shape)
    }

    fn law_index(&self, params: &PhaseParams) -> i32 {
        self.switch_index(&params.sweep_law, &self.shared.sweep_law)
    }

    fn apply_feedback(&mut self, params: &PhaseParams, on: bool) {
        let shared = self.shared.clone();
        self.apply_switch(&params.feedback, &shared.feedback, on as i32);
    }

    fn apply_shape(&mut self, params: &PhaseParams, index: i32) {
        let shared = self.shared.clone();
        self.apply_switch(&params.lfo_shape, &shared.lfo_shape, index);
    }

    fn apply_law(&mut self, params: &PhaseParams, index: i32) {
        let shared = self.shared.clone();
        self.apply_switch(&params.sweep_law, &shared.sweep_law, index);
    }

    /// Standalone persistence: what the player sets is what the next launch
    /// seeds from. The audio fields ride along untouched because this only
    /// ever reads and writes the flattened preferences half of the file.
    fn save_preferences(&mut self) {
        #[cfg(feature = "standalone")]
        if crate::STANDALONE_MODE.load(Ordering::Relaxed) {
            let shared = &self.shared;
            let mut settings = Settings::load().0;
            settings.speed = Some(shared.speed.load());
            settings.mode = Some(shared.mode.load());
            settings.feedback = Some(shared.feedback.load());
            settings.lfo_shape = Some(shared.lfo_shape.load());
            settings.sweep_law = Some(shared.sweep_law.load());
            settings.depth = Some(shared.depth.load());
            settings.mix = Some(shared.mix.load());
            settings.out_db = Some(shared.out_db.load());
            if let Err(error) = settings.save() {
                self.message = error;
            }
        }
    }

    /// A stage plate reads as active when the selector lands on it — by
    /// [`dsp::stage_index`], the same rounding the audio thread uses, so the
    /// lit plate is the plate the notches are obeying.
    fn mode_active(&self, params: &PhaseParams, index: usize) -> bool {
        dsp::stage_index(self.knob_value(params, Knob::Mode)) == index
    }

    /// The shared audio-settings page: the same panel nice-nam, nice-tuner
    /// and nice-wah run, with this app's preferences flattened into it.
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

/// Where the sweep rail lives this frame, shared between drawing and
/// reporting so the two can never drift apart. The rail spans the sweep —
/// one rail for every position the selector offers, because the trimmer and
/// the pot are shared hardware whatever the tap (`DECISIONS.md` §3) — and,
/// because both a sweep control and a frequency response are heard in octaves,
/// its axis is logarithmic.
struct Rail {
    x_left: f32,
    half: f32,
    y: f32,
    half_height: f32,
    lo_hz: f32,
    hi_hz: f32,
}

impl Rail {
    fn new(x_left: f32, half: f32, y: f32, half_height: f32) -> Self {
        Self {
            x_left,
            half,
            y,
            half_height,
            lo_hz: dsp::SWEEP_LO_HZ,
            hi_hz: dsp::SWEEP_HI_HZ,
        }
    }

    /// The rail x for a frequency on its log axis. Clamped: a sweep
    /// at the end of its travel parks at the end of the rail.
    fn x_of(&self, hz: f32) -> f32 {
        // A comparison that NaN loses is a comparison that parks the
        // needle mid-rail rather than dividing by its nonsense.
        if self.hi_hz.partial_cmp(&self.lo_hz) != Some(std::cmp::Ordering::Greater)
            || hz <= 0.0
            || self.lo_hz <= 0.0
        {
            return self.x_left + self.half;
        }
        let t = (hz / self.lo_hz).ln() / (self.hi_hz / self.lo_hz).ln();
        self.x_left + t.clamp(0.0, 1.0) * 2.0 * self.half
    }

    /// The frequency for a rail x — the exact inverse of `x_of` inside
    /// the rail, kept for the test that proves the mapping is
    /// invertible; the needle itself only ever travels outward from
    /// the audio thread's numbers.
    #[cfg(test)]
    fn hz_at(&self, x: f32) -> f32 {
        let t = ((x - self.x_left) / (2.0 * self.half)).clamp(0.0, 1.0);
        self.lo_hz * (self.hi_hz / self.lo_hz).powf(t)
    }
}

/// One plate on the title row: where its centre sits and how far its face
/// reaches either side of it.
#[derive(Clone, Copy, Default)]
struct Plate {
    x: f32,
    half: f32,
}

impl Plate {
    /// Whether a pointer x is over the plate. The y half of the question belongs
    /// to the row's height and is asked where the row is hit-tested.
    fn holds(&self, x: f32) -> bool {
        (x - self.x).abs() <= self.half
    }
}

/// What every plate on the title row costs: the row it stands on, the glyph
/// size it prints at, the height of its face, and the window's fit factor the
/// halo's margin is measured against. One of these per frame, handed to every
/// plate in the row.
struct PlateStyle {
    y: f32,
    size: f32,
    height: f32,
    fit: f32,
}

/// The row beside the title: the stage plates, then the feedback switch and the
/// word that names it — walked right to left from the row's right edge, so the
/// group keeps its shape whatever the strings are asked to say.
///
/// The view measures the strings and hands the widths here; the arithmetic that
/// decides what can be clicked is then a function of numbers, and has a test
/// without needing a window.
struct TitleRow {
    stage: [Plate; dsp::STAGES.len()],
    feedback: [Plate; FEEDBACK_POSITIONS.len()],
    /// The caption's centre, sitting left of the plates it names.
    caption_x: f32,
    /// The row's leftmost pixel, so a test can ask whether the row has walked
    /// into the title.
    left: f32,
}

/// Walk the title row. `pad` is a plate's breathing room beyond its own text and
/// `gap` the air between neighbours; both are the view's business, and a test can
/// spend them at whatever the smallest window allows.
fn title_row(
    right: f32,
    pad: f32,
    gap: f32,
    stage_text: [f32; dsp::STAGES.len()],
    feedback_text: [f32; FEEDBACK_POSITIONS.len()],
    caption_text: f32,
) -> TitleRow {
    let mut row = TitleRow {
        stage: [Plate::default(); dsp::STAGES.len()],
        feedback: [Plate::default(); FEEDBACK_POSITIONS.len()],
        caption_x: 0.0,
        left: right,
    };
    // One walk, the plates first because they are the row's reason, the switch
    // next, and the caption last because a caption is what is left over when
    // the things it names have taken their place.
    let mut x = right;
    for (plate, text) in row.stage.iter_mut().zip(stage_text).rev() {
        plate.half = text / 2.0 + pad;
        plate.x = x - plate.half;
        x -= 2.0 * plate.half + gap;
    }
    for (plate, text) in row.feedback.iter_mut().zip(feedback_text).rev() {
        plate.half = text / 2.0 + pad;
        plate.x = x - plate.half;
        x -= 2.0 * plate.half + gap;
    }
    row.caption_x = x - caption_text / 2.0;
    row.left = row.caption_x - caption_text / 2.0;
    row
}

/// The row under the title: the two switches that choose *how* the sweep moves,
/// each with its own caption. They are not on the title row because that row is
/// already the four stage plates, the feedback switch and its word, and every
/// string in it grows with the window's fit factor — measured at the smallest
/// window, a third switch walked the row's own left edge into the plugin's name.
/// The modelling switches have a row to themselves and the room that implies.
struct ModelRow {
    shape: [Plate; dsp::LfoShape::LABELS.len()],
    law: [Plate; dsp::SweepLaw::LABELS.len()],
    shape_caption_x: f32,
    law_caption_x: f32,
    left: f32,
}

/// Walk the modelling row, one switch at a time from the right: `LFO
/// SINE|TRIANGLE`, then `SWEEP LOG|LINEAR`. The same arithmetic as the title
/// row's, in a loop, because a caption belongs to the plates it names and each
/// switch therefore pays for its own.
fn model_row(
    right: f32,
    pad: f32,
    gap: f32,
    shape_text: [f32; dsp::LfoShape::LABELS.len()],
    law_text: [f32; dsp::SweepLaw::LABELS.len()],
    shape_caption: f32,
    law_caption: f32,
) -> ModelRow {
    let mut row = ModelRow {
        shape: [Plate::default(); dsp::LfoShape::LABELS.len()],
        law: [Plate::default(); dsp::SweepLaw::LABELS.len()],
        shape_caption_x: 0.0,
        law_caption_x: 0.0,
        left: right,
    };
    let mut x = right;
    for (plates, texts, caption, caption_x) in [
        (
            &mut row.law as &mut [Plate],
            law_text.as_slice(),
            law_caption,
            &mut row.law_caption_x,
        ),
        (
            &mut row.shape,
            shape_text.as_slice(),
            shape_caption,
            &mut row.shape_caption_x,
        ),
    ] {
        for (plate, text) in plates.iter_mut().zip(texts).rev() {
            plate.half = text / 2.0 + pad;
            plate.x = x - plate.half;
            x -= 2.0 * plate.half + gap;
        }
        *caption_x = x - caption / 2.0;
        x -= caption + gap;
    }
    row.left = x + gap;
    row
}

impl Process for PhaseUi {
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
            // The page owns the panel, including the chord: an ask heard here is
            // emptied out rather than kept, because a step that walked the
            // controls while the operator was choosing an audio device would
            // arrive as news when the page closed.
            self.chords.clear();
            self.draw_settings_page(ctx);
            return;
        }
        let (w, h) = ctx.size();
        let fit = (w / 860.0).clamp(0.45, 1.0);
        let Some(params) = self.params.clone() else {
            self.text(ctx, 0.0, 0.0, "NICE PHASE".into(), 24.0, MUTED);
            return;
        };
        // One step, if the operator asked for one — by the chord the window
        // heard on its event stream, or by a click on the arrows at the panel's
        // corner. It runs here, above everything the frame reads, so the picture
        // drawn below is the picture after the walk. Requests are handled in event order.
        let ask = self.chords.take();
        let replayed = ask.is_some();
        if let Some(direction) = ask {
            self.apply_history(&params, direction);
        }
        // Geometry first: every row's position comes from the window, and
        // both the drawing and the hit tests below read these numbers, so
        // what you can click is exactly what you can see.
        let y_title = h / 2.0 - 30.0 * fit;
        // The family's foot: the bar twenty-eight of fit above the bottom
        // edge, the house numerals sixteen under it - the same row every
        // other panel's meters stand on, and the row the chrome above was
        // moved off so the foot could hold it alone.
        let y_meter = -h / 2.0 + 28.0 * fit;
        let y_knob = 6.0 * fit;
        let knob_radius = 24.0 * fit;
        let knob_pitch = ((w - 80.0 * fit) / 5.0).min(132.0 * fit);
        let knob_x = |i: usize| (i as f32 - 2.0) * knob_pitch;
        let stages = dsp::stages_of(self.knob_value(&params, Knob::Mode));
        let rail = Rail::new(
            -w / 2.0 + 84.0 * fit,
            w / 2.0 - 84.0 * fit - 84.0 * fit,
            -h / 2.0 + (52.0 * fit).max(64.0),
            7.0 * fit,
        );

        // The stage plates and the feedback switch share the title row, each as
        // wide as what it says, the group right-aligned on the title row's end.
        // Fira Code is monospace, so one measured glyph covers every string the
        // row can be asked to print; the walk itself is [`title_row`], which is
        // arithmetic and therefore tested.
        let plate_size = 13.0 * fit;
        let plate_height = 15.0 * fit;
        let glyph = self.text_width(ctx, "0", plate_size);
        let width_of = |text: &str| glyph * text.chars().count() as f32;
        let stage_text = dsp::STAGES.map(|stages| width_of(&stage_plate(stages)));
        let feedback_text = FEEDBACK_POSITIONS.map(width_of);
        let row = title_row(
            w / 2.0 - 24.0 * fit,
            11.0 * fit,
            8.0 * fit,
            stage_text,
            feedback_text,
            width_of(FEEDBACK_CAPTION),
        );
        // The modelling switches get the band between the title and the meters:
        // the title row is full, and these two have the longest words on the
        // panel, since a position that says `TRIANGLE` or `LINEAR` is a position
        // that needs no legend.
        let y_model = y_title - 24.0 * fit;
        let models = model_row(
            w / 2.0 - 24.0 * fit,
            11.0 * fit,
            8.0 * fit,
            dsp::LfoShape::LABELS.map(width_of),
            dsp::SweepLaw::LABELS.map(width_of),
            width_of(SHAPE_CAPTION),
            width_of(LAW_CAPTION),
        );
        let plate_style = PlateStyle {
            y: y_title,
            size: plate_size,
            height: plate_height,
            fit,
        };
        // The settings cog and the history pair ride a chrome line of their
        // own under the model row, right-aligned under the rows above: the
        // family hangs its window furniture from the top of the panel, and
        // the foot stands free for the meters. The cog answers only where
        // the app owns its audio — a plugin's devices belong to its host,
        // so there would be nothing behind the door to open.
        let cog = crate::STANDALONE_MODE.load(Ordering::Relaxed);
        let y_chrome = y_model - 38.0 * fit;
        let (cog_x, cog_y) = (w / 2.0 - 24.0 * fit - 16.0, y_chrome);
        // Shared Rack-sized icons; Load/Save inherit these dimensions too.
        let arrows = Pair::toolbar(
            [cog_x - 84.0, cog_y],
            Ink {
                // With the cog's glyph and not under the plates: this panel
                // draws its chrome at 0.5 and its icons at 1.0.
                z: 1.0,
                ..Default::default()
            },
        );

        // Meter values: the audio thread publishes linear readings and
        // stamps the frame it published one; a thread that has gone quiet
        // (a suspended host) drops the meters to silence rather than
        // freezing them lit — both rules live once in `nice_common::meter::feed`.
        let now = nice_common::timing::now_ms();
        let live = self.shared.meters.live(now);
        self.shared
            .meters
            .tick(&mut self.input_meter, &mut self.output_meter, now);
        // The modulator's own position and where it parked the stage frequency,
        // both the audio thread's, because it is the one that ran them.
        let lfo = if live {
            self.shared.lfo.load().rem_euclid(1.0)
        } else {
            0.5
        };
        let center_hz = self.shared.center_hz.load();

        // Pointer bookkeeping: an edge on press, a delta against the same
        // frame's position for drags, hover straight from containment.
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
        // An arrow gets the first claim on a press: it stands in a corner of its
        // own, and a step asked for here must not also be read as a grab of
        // whatever else the corner ever grows.
        if pressed
            && let Some([mx, my]) = mouse
            && let Some(direction) = arrows.press(&self.history, [mx, my])
        {
            // Asked for, not done: the walk runs at the top of the next frame,
            // through the same door the chord uses.
            self.chords.note(direction);
        }

        let mut hover = None;
        if let Some([mx, my]) = mouse {
            // The modelling row first, so the title row — the row whose band the
            // two overlap — answers a pointer that stands between them: the
            // nearer row wins its own ground.
            if (my - y_model).abs() <= plate_height {
                for (i, plate) in models.shape.iter().enumerate() {
                    if plate.holds(mx) {
                        hover = Some(Hover::Shape(i as i32));
                    }
                }
                for (i, plate) in models.law.iter().enumerate() {
                    if plate.holds(mx) {
                        hover = Some(Hover::Law(i as i32));
                    }
                }
            }
            // The title row answers as one row: whatever shares its height is
            // fair game, stage plates and switch plates alike.
            if (my - y_title).abs() <= plate_height {
                for (i, plate) in row.stage.iter().enumerate() {
                    if plate.holds(mx) {
                        hover = Some(Hover::Mode(i));
                    }
                }
                for (i, plate) in row.feedback.iter().enumerate() {
                    if plate.holds(mx) {
                        hover = Some(Hover::Feedback(i != 0));
                    }
                }
            }
            for (i, kind) in Knob::ALL.iter().enumerate() {
                if knob::contains([knob_x(i), y_knob], knob_radius, [mx, my]) {
                    hover = Some(Hover::Knob(*kind));
                }
            }
            if cog && hover.is_none() && (mx - cog_x).abs() <= 16.0 && (my - cog_y).abs() <= 16.0 {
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
            && let Some(Hover::Knob(kind)) = hover
        {
            controls::begin(self.context.as_ref(), kind.param(&params));
            self.drag = Some(Drag::Knob(kind));
            self.drag_anchor = my;
            self.drag_start = self.knob_value(&params, kind);
        }
        // Move. Every write leaves through [`PhaseUi::write_knob`], which is the
        // host's setter where there is a host and the shared cell in every
        // build; the gesture the press opened stays open across the frames. The
        // selector snaps to whole modes mid-drag, so the host never records a
        // mode number that only rounds into meaning.
        if let Some(Drag::Knob(kind)) = self.drag
            && let Some([_, my]) = mouse
        {
            let param = kind.param(&params);
            let travel = if fine { KNOB_TRAVEL_FINE } else { KNOB_TRAVEL };
            let range = param.range();
            let t = (range.normalize(self.drag_start) + (my - self.drag_anchor) / travel)
                .clamp(0.0, 1.0);
            let value = range.unnormalize(t);
            let value = if kind == Knob::Mode {
                dsp::stage_index(value) as f32
            } else {
                value
            };
            self.write_knob(&params, kind, value);
        }
        // Release closes the gesture the press opened, and a release over
        // what the press armed is a click on it.
        if released {
            self.history.break_gesture();
            if let Some(Drag::Knob(kind)) = self.drag {
                controls::end(self.context.as_ref(), kind.param(&params));
                self.drag = None;
                self.save_preferences();
                // One act, written down once: the value the press found and the
                // one the pointer left it at, however many frames it travelled
                // between. A drag that came back to where it started is a slip,
                // and the stack is what knows it was nothing.
                let to = self.knob_value(&params, kind);
                self.record(Step::Dial {
                    knob: kind,
                    from: self.drag_start,
                    to,
                });
            }
            if let Some(click) = self.armed.take().filter(|armed| Some(*armed) == hover) {
                match click {
                    Hover::Mode(i) => {
                        let from = dsp::stage_index(self.knob_value(&params, Knob::Mode));
                        self.apply_mode(&params, i);
                        // A click on a plate is an act of its own: the strip has
                        // positions and no travel, so two clicks are two steps
                        // back rather than one jump to where the hand began.
                        self.record(Step::Mode { from, to: i });
                        self.save_preferences();
                    }
                    Hover::Feedback(wanted) => {
                        // The same promise one plate over: a click on `ON` when
                        // the switch already said `ON` was written down and is
                        // nothing, and one on the other plate takes back on its
                        // own rather than folding into the last thing touched.
                        let from = self.feedback_on(&params);
                        self.apply_feedback(&params, wanted);
                        self.record(Step::Feedback { from, to: wanted });
                        self.save_preferences();
                    }
                    Hover::Shape(wanted) => {
                        let from = self.shape_index(&params);
                        self.apply_shape(&params, wanted);
                        self.record(Step::Shape { from, to: wanted });
                        self.save_preferences();
                    }
                    Hover::Law(wanted) => {
                        let from = self.law_index(&params);
                        self.apply_law(&params, wanted);
                        self.record(Step::Law { from, to: wanted });
                        self.save_preferences();
                    }
                    Hover::Cog => {
                        #[cfg(feature = "standalone")]
                        {
                            self.panel = None;
                            self.settings_page = true;
                        }
                    }
                    Hover::Knob(_) => {}
                }
            }
            self.history.break_gesture();
        }
        // Wheel: one percentile of the range per line, the same delta a
        // mouse's notch is worth everywhere else — except on the selector,
        // where a percentile of four modes is no motion at all, so a notch
        // is one mode.
        let wheel = if replayed { 0.0 } else { ctx.mouse_wheel() };
        if wheel != 0.0
            && let Some(Hover::Knob(kind)) = hover
        {
            let param = kind.param(&params);
            let range = param.range();
            let from = self.knob_value(&params, kind);
            let value = if kind == Knob::Mode {
                let last = (dsp::STAGES.len() - 1) as f32;
                (from + wheel.signum()).clamp(0.0, last)
            } else {
                let t = (range.normalize(from) + wheel / 100.0).clamp(0.0, 1.0);
                range.unnormalize(t)
            };
            controls::begin(self.context.as_ref(), param);
            self.write_knob(&params, kind, value);
            controls::end(self.context.as_ref(), param);
            self.save_preferences();
            // A notch is a write like any other, so a run of them folds into the
            // step this knob is already the tip of: Ctrl-Z after six notches
            // takes six back, which is the thing the operator did.
            self.record(Step::Dial {
                knob: kind,
                from,
                to: value,
            });
        }
        self.was_down = down;

        // ---- drawing, back to front ----
        let title_size = 21.0 * fit;
        let title = "NICE PHASE";
        let title_w = self.text_width(ctx, title, title_size);
        self.text(
            ctx,
            -w / 2.0 + 24.0 * fit + title_w / 2.0,
            y_title,
            title.into(),
            title_size,
            TEXT,
        );
        for (index, stages) in dsp::STAGES.iter().enumerate() {
            let active = self.mode_active(&params, index);
            let lit = active || matches!(self.hovered, Some(Hover::Mode(v)) if v == index);
            self.draw_plate(
                ctx,
                row.stage[index],
                stage_plate(*stages),
                &plate_style,
                active,
                lit,
            );
        }
        // The feedback switch, its two plates one position each and the word
        // beside them that says what they are positions of. The lit plate is the
        // position the parameter holds, wherever that came from — this click, a
        // host's automation, or a preset the player loaded an hour ago.
        self.text(
            ctx,
            row.caption_x,
            y_title,
            FEEDBACK_CAPTION.into(),
            plate_size,
            MUTED,
        );
        for (index, label) in FEEDBACK_POSITIONS.iter().enumerate() {
            let on = index as i32;
            let active = self.feedback_active_index(&params) == on;
            let lit = active || matches!(self.hovered, Some(Hover::Feedback(v)) if v as i32 == on);
            self.draw_plate(
                ctx,
                row.feedback[index],
                (*label).into(),
                &plate_style,
                active,
                lit,
            );
        }

        // The modelling row, one band under the title: which curve walks the
        // rail, and on which scale the rail is walked. Both plates say what they
        // are, so the captions beside them are the row's only other ink.
        let model_style = PlateStyle {
            y: y_model,
            ..plate_style
        };
        for (plates, labels, caption_x, caption, active_index, hovered) in [
            (
                &models.shape as &[_],
                &dsp::LfoShape::LABELS as &[_],
                models.shape_caption_x,
                SHAPE_CAPTION,
                self.shape_index(&params),
                self.hovered.and_then(|h| match h {
                    Hover::Shape(v) => Some(v),
                    _ => None,
                }),
            ),
            (
                &models.law,
                &dsp::SweepLaw::LABELS,
                models.law_caption_x,
                LAW_CAPTION,
                self.law_index(&params),
                self.hovered.and_then(|h| match h {
                    Hover::Law(v) => Some(v),
                    _ => None,
                }),
            ),
        ] {
            self.text(ctx, caption_x, y_model, caption.into(), plate_size, MUTED);
            for (index, label) in labels.iter().enumerate() {
                let active = active_index == index as i32;
                let lit = active || hovered == Some(index as i32);
                self.draw_plate(
                    ctx,
                    plates[index],
                    (*label).into(),
                    &model_style,
                    active,
                    lit,
                );
            }
        }

        // Meters, on that foot and anchored outward: `IN` at the left
        // border and the input rail after it, `OUT` at the right border and
        // its rail before it, the channel between the rails the only part
        // of the row that grows with the window. The LFO keeps its bare
        // bar in the middle - a phase angle is not a level anybody would
        // want in dBFS - and swings from the centre out, the way either
        // shape leaves its midpoint.
        let lfo_half = (w * 0.10).min(90.0 * fit);
        let in_word = "IN";
        let out_word = "OUT";
        let in_w = self.text_width(ctx, in_word, 13.0 * fit);
        let out_w = self.text_width(ctx, out_word, 13.0 * fit);
        let (meter_half, meter_x) = meter_row(w, fit, in_w, out_w, lfo_half);
        self.input_meter.draw_rail(
            ctx,
            &self.font,
            [-meter_x, y_meter],
            meter_half,
            fit,
            nice_common::meter::INCOMING,
            nice_common::meter::RAIL_TOP_DB,
        );
        self.output_meter.draw_rail(
            ctx,
            &self.font,
            [meter_x, y_meter],
            meter_half,
            fit,
            nice_common::meter::OUTGOING,
            nice_common::meter::RAIL_TOP_DB,
        );
        let word_edge = 14.0 * fit;
        self.text(
            ctx,
            -w / 2.0 + word_edge + in_w / 2.0,
            y_meter,
            in_word.into(),
            13.0 * fit,
            MUTED,
        );
        self.text(
            ctx,
            w / 2.0 - word_edge - out_w / 2.0,
            y_meter,
            out_word.into(),
            13.0 * fit,
            MUTED,
        );
        ctx.rectangle(
            0.0,
            y_meter,
            lfo_half,
            2.5 * fit,
            Color { a: 0.5, ..PANEL },
            0.5,
        );
        let swing = (lfo - 0.5) * 2.0; // −1 = trough, +1 = crest
        if swing.abs() > 0.005 {
            ctx.rectangle(
                lfo_half * swing / 2.0,
                y_meter,
                lfo_half * swing.abs() / 2.0,
                2.5 * fit,
                AMBER,
                0.55,
            );
        }
        self.text(
            ctx,
            0.0,
            y_meter + 16.0 * fit,
            "SPEED".into(),
            13.0 * fit,
            MUTED,
        );

        // Knobs: the family's shared draw — face, bore, ticks, pointer,
        // caption and readout, all of it in `nice_common::knob`, so the
        // phaser's row and the wah's move together forever.
        for (i, kind) in Knob::ALL.iter().enumerate() {
            let (kx, ky) = (knob_x(i), y_knob);
            let param = kind.param(&params);
            let value = self.knob_value(&params, *kind);
            let t = param.range().normalize(value).clamp(0.0, 1.0);
            let touched = matches!(self.hovered, Some(Hover::Knob(k)) if k == *kind)
                || matches!(self.drag, Some(Drag::Knob(k)) if k == *kind);
            knob::draw(
                ctx,
                &self.font,
                [kx, ky],
                knob_radius,
                t,
                touched,
                kind.label(),
                kind.readout(value),
                fit,
            );
        }

        // The sweep rail: the sweep as the axis, pale ticks where the filter
        // says its cancellations actually stand this block, and a green needle
        // at the stage frequency. The positions are the audio thread's exact
        // arithmetic — it knows the sample rate and the tap's live position,
        // mid-move included. A cell that reads zero is a cancellation the chain
        // does not reach today — a two-section chain has one hole where a
        // ten-section one has five — and is not drawn; so is a notch outside
        // the rail, which draws what it spans.
        ctx.rectangle(
            rail.x_left + rail.half,
            rail.y,
            rail.half,
            rail.half_height,
            PANEL,
            0.5,
        );
        if live {
            for cell in self.shared.notches.iter() {
                let notch = cell.load();
                if notch > rail.lo_hz && notch < rail.hi_hz {
                    ctx.rectangle(
                        rail.x_of(notch),
                        rail.y,
                        1.5 * fit,
                        rail.half_height + 5.0 * fit,
                        Color { a: 0.8, ..GREEN },
                        0.52,
                    );
                }
            }
        }
        let x_center = rail.x_of(center_hz);
        if live && center_hz > 0.0 {
            ctx.rectangle(
                x_center,
                rail.y,
                8.0 * fit,
                rail.half_height + 6.0 * fit,
                GREEN,
                0.55,
            );
        }
        let label_size = 12.0 * fit;
        self.text(
            ctx,
            rail.x_left - 30.0 * fit,
            rail.y,
            format_hz(rail.lo_hz),
            label_size,
            MUTED,
        );
        self.text(
            ctx,
            rail.x_left + 2.0 * rail.half + 30.0 * fit,
            rail.y,
            format_hz(rail.hi_hz),
            label_size,
            MUTED,
        );
        // The stage frequency is the audio thread's, because it is the one
        // that knows the sample rate; this is the player reading the sweep
        // back.
        if live && center_hz > 0.0 {
            self.text(
                ctx,
                rail.x_left + rail.half,
                rail.y + rail.half_height + 16.0 * fit,
                format_hz(center_hz),
                15.0 * fit,
                GREEN,
            );
        }
        self.text(
            ctx,
            rail.x_left + rail.half,
            rail.y - rail.half_height - 18.0 * fit,
            stage_readout(stages),
            13.0 * fit,
            MUTED,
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
                nice_common::fonts::TOOLBAR_ICON_SIZE,
                400.0,
                if matches!(hover, Some(Hover::Cog)) {
                    AMBER
                } else {
                    nice_common::style::LIVE
                },
                1.0,
            );
        }
        // The arrows, after the cog and last over the chrome line they share
        // with it, so that a press meant for a step answers the step first,
        // with the cog's plate and every row below it drawn under them.
        nice_common::presets::draw_pending(ctx, &self.icon_font, &arrows);
        arrows.draw(ctx, &self.icon_font, &self.history, mouse);

        // The app's one line of news, and its drops counter: the two things
        // a host would otherwise be the player's only channel for.
        #[cfg(feature = "standalone")]
        {
            // The line of news takes the aisle between the meter row and the
            // sweep rail: the foot belongs to the meters now and the chrome
            // has gone up to its line, so the news stands where the sweep's
            // numbers leave off, and the drops tally at its right end.
            let message: String = self.message.chars().take(75).collect();
            let y_news = -h / 2.0 + 44.0 * fit;
            if !message.is_empty() {
                self.text(ctx, 0.0, y_news, message, 12.0 * fit, AMBER);
            }
            let drops = self.shared.dropped.load(Ordering::Relaxed);
            if drops > 0 {
                self.text(
                    ctx,
                    w / 2.0 - 26.0 * fit,
                    y_news,
                    format!("DROPS {drops}"),
                    10.0 * fit,
                    MUTED,
                );
            }
        }

        // A tooltip last, above everything, for whatever the pointer rests
        // on while nothing is being dragged.
        if self.drag.is_none() {
            let tip = match hover {
                Some(Hover::Knob(kind)) => Some(format!(
                    "{}: {}",
                    kind.tip(),
                    kind.readout(self.knob_value(&params, kind))
                )),
                Some(Hover::Mode(index)) => {
                    let stages = dsp::STAGES[index];
                    Some(format!(
                        "{} allpass sections — the plates call this {}°, it is {} notches across {}: write the selector",
                        stages,
                        dsp::angle_deg(stages),
                        dsp::notch_count(stages),
                        sweep_range(),
                    ))
                }
                Some(Hover::Feedback(on)) => Some(format!(
                    "Feedback {}: {}",
                    FEEDBACK_POSITIONS[on as usize],
                    if on {
                        format!(
                            "closed — {:.0}% of the wet output back into the network. The holes cannot move, but they fill in and the band around them blooms",
                            dsp::FEEDBACK_RATIO * 100.0
                        )
                    } else {
                        "open — the chain runs as the summer hands it out: the holes at their deepest, and the most headroom left".into()
                    }
                )),
                Some(Hover::Shape(index)) => Some(format!(
                    "Modulator {} — {}",
                    dsp::LfoShape::LABELS[index as usize],
                    match dsp::LfoShape::from_index(index) {
                        dsp::LfoShape::Sine =>
                            "dwells at both ends of the rail and moves fastest through the middle: where this plugin sounded before the shape was a switch, and the smoother of the two",
                        dsp::LfoShape::Triangle =>
                            "the rail at one constant velocity, turning around instantly at the ends: the shape a charging and discharging capacitor makes, which is what this family's oscillator is said to be — a reading nobody here has measured (DECISIONS §10)",
                    }
                )),
                Some(Hover::Law(index)) => {
                    let high = high_half_of_travel(index);
                    Some(format!(
                        "Sweep {} — {high:.0}% of its travel above the rail's middle, {}",
                        dsp::SweepLaw::LABELS[index as usize],
                        match dsp::SweepLaw::from_index(index) {
                            dsp::SweepLaw::Log =>
                                "because the travel is equal ratios in equal steps: an octave per slice of the dial. What this plugin has always run, and the audio convention",
                            dsp::SweepLaw::Linear =>
                                "because the travel is equal hertz in equal steps, and most of the hertz are up there. Where a JFET's own frequency equation points — a derivation from a device model, not a measurement (DECISIONS §10)",
                        }
                    ))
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

/// The share of one cycle's *travel* a law leaves above the rail's own middle,
/// in percent — the number the sweep tooltip speaks, and arithmetic rather than a
/// claim: the middle of a logarithmic rail is its geometric mean, and the log law
/// is symmetric about it by construction, so the log answer is exactly half.
/// Under the linear law the modulator walks the hertz evenly, and on a rail whose
/// top is sixteen times its bottom four fifths of the hertz lie above that mean.
/// Travel rather than time, because time follows travel exactly only under the
/// triangle.
fn high_half_of_travel(law: i32) -> f32 {
    let (lo, hi) = (dsp::SWEEP_LO_HZ, dsp::SWEEP_HI_HZ);
    match dsp::SweepLaw::from_index(law) {
        dsp::SweepLaw::Log => 50.0,
        dsp::SweepLaw::Linear => (hi - lo.sqrt() * hi.sqrt()) / (hi - lo) * 100.0,
    }
}

/// The sweep spoken once, for the tooltip and for anyone else who wants the
/// range without unpacking the constants by hand. One rail serves every
/// position, so there is one range to speak and nothing to pass in.
fn sweep_range() -> String {
    format!(
        "{}–{}",
        format_hz(dsp::SWEEP_LO_HZ),
        format_hz(dsp::SWEEP_HI_HZ)
    )
}

/// baseview's button names to frost's; anything frost has no word for is
/// simply not a button.
/// The meter row's law, measured inward from the borders the family's way:
/// word at the edge, air, rail — each rail anchored at the border it reads
/// from, so the margins hold whatever the window and every pixel the window
/// gains stands in the channel between the rails, where the modulator
/// swings. The rails share one half-width — the family's meter half, the
/// cap this panel has always set on its bars — and both bow to the centre
/// bar before crossing it. Returns the shared half and each rail's centre
/// distance from the middle of the glass.
fn meter_row(w: f32, fit: f32, in_w: f32, out_w: f32, bar_half: f32) -> (f32, f32) {
    let (edge, air) = (14.0 * fit, 8.0 * fit);
    let margin = edge + in_w.max(out_w) + air;
    let half = (165.0 * fit).min((w / 2.0 - margin - bar_half - air).max(0.0) / 2.0);
    (half, w / 2.0 - margin - half)
}

#[cfg(test)]
mod tests {
    use super::{
        Command, Direction, FEEDBACK_CAPTION, FEEDBACK_POSITIONS, History, Ink, Knob, LAW_CAPTION,
        Pair, Plate, SHAPE_CAPTION, Step, dsp, format_hz, format_speed, high_half_of_travel,
        meter_row, model_row, stage_plate, stage_readout, sweep_range, title_row,
    };

    #[test]
    fn undo_records_an_unreleased_phase_drag_before_replaying_it() {
        use super::*;
        let plugin = crate::PhasePlugin::default();
        let mut ui = PhaseUi::new(plugin.shared.clone(), std::sync::Arc::from([]));
        let kind = Knob::ALL[0];
        ui.drag_start = 0.2;
        ui.drag = Some(Drag::Knob(kind));
        ui.write_knob(&plugin.params, kind, 0.7);
        ui.apply_history(&plugin.params, Direction::Undo);
        assert_eq!(kind.cell(&ui.shared).load(), 0.2);
        assert!(ui.history.can_redo());
        assert!(
            !ui.history.can_undo(),
            "the interrupted drag was the only act"
        );
    }

    #[test]
    fn undo_cancels_the_active_drag_until_the_pointer_is_released() {
        use super::*;
        let plugin = crate::PhasePlugin::default();
        let mut ui = PhaseUi::new(plugin.shared.clone(), std::sync::Arc::from([]));
        ui.drag_start = ui.knob_value(&plugin.params, Knob::ALL[0]);
        ui.drag = Some(Drag::Knob(Knob::ALL[0]));
        ui.history.record(Step::Dial {
            knob: Knob::ALL[0],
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

    /// The modelling row's tooltip speaks one number, and it is arithmetic: the
    /// share of a cycle's travel a law leaves above the rail's own middle. The log
    /// law is symmetric about that middle by construction; the linear law is not,
    /// and the difference — a sweep that halves the band against one that only
    /// grazes the bass — is the whole reason the switch exists.
    #[test]
    fn the_linear_law_spends_most_of_its_travel_above_the_middle() {
        assert_eq!(high_half_of_travel(dsp::SweepLaw::Log.index()), 50.0);
        let linear = high_half_of_travel(dsp::SweepLaw::Linear.index());
        assert!(
            linear > 50.0,
            "a linear sweep lingers above its middle: {linear}"
        );
        // The same number from the hertz themselves, so the tooltip cannot drift
        // from the rail it describes.
        let (lo, hi) = (dsp::SWEEP_LO_HZ, dsp::SWEEP_HI_HZ);
        let middle = (lo * hi).sqrt();
        assert!(
            (linear - (hi - middle) / (hi - lo) * 100.0).abs() < 1e-3,
            "the tooltip speaks the hertz, not a taste: {linear}"
        );
    }

    #[test]
    fn hz_speaks_like_a_player() {
        assert_eq!(format_hz(340.0), "340 Hz");
        assert_eq!(format_hz(999.4), "999 Hz");
        assert_eq!(format_hz(1000.0), "1.0 kHz");
        assert_eq!(format_hz(4200.0), "4.2 kHz");
    }

    #[test]
    fn speed_speaks_like_a_metronome() {
        assert_eq!(format_speed(0.05), "0.05 Hz");
        assert_eq!(format_speed(0.999), "1.00 Hz");
        assert_eq!(format_speed(3.5), "3.5 Hz");
        assert_eq!(format_speed(12.4), "12 Hz");
    }

    #[test]
    fn every_knob_has_a_caption_a_tip_and_a_readout() {
        for kind in Knob::ALL {
            assert!(!kind.label().is_empty());
            assert!(!kind.tip().is_empty());
            assert!(!kind.readout(0.5).is_empty());
        }
    }

    #[test]
    fn the_selector_knob_reads_the_stages_and_their_label() {
        // The MODE caption under the knob is what the audio thread sums after,
        // with the angle the plates print beside it — not a mode number, and
        // not a name any more.
        assert_eq!(Knob::Mode.readout(0.0), "2 · 45°");
        assert_eq!(Knob::Mode.readout(1.0), "4 · 90°");
        assert_eq!(Knob::Mode.readout(2.0), "6 · 135°");
        assert_eq!(Knob::Mode.readout(3.0), "10 · 225°");
        // Rounds to the nearest position, the way the drag and the audio
        // thread both do, and every plate agrees with the knob.
        assert_eq!(Knob::Mode.readout(1.49), "4 · 90°");
        for (index, stages) in dsp::STAGES.iter().enumerate() {
            assert_eq!(Knob::Mode.readout(index as f32), stage_readout(*stages));
            assert_eq!(
                stage_plate(*stages),
                format!("{stages} {}°", dsp::angle_deg(*stages))
            );
        }
    }

    /// The rail's two mappings must be inverses inside the rail and stay
    /// inside it outside: a needle at the end of the sweep parks at the end
    /// of the bar, and the axis is octaves, not hertz.
    #[test]
    fn the_rail_is_logarithmic_and_back_again() {
        use super::Rail;
        let rail = Rail::new(-100.0, 100.0, 0.0, 7.0);
        assert_eq!(rail.lo_hz, dsp::SWEEP_LO_HZ);
        assert_eq!(rail.hi_hz, dsp::SWEEP_HI_HZ);
        assert_eq!(rail.x_of(dsp::SWEEP_LO_HZ), -100.0);
        assert_eq!(rail.x_of(dsp::SWEEP_HI_HZ), 100.0);
        // The geometric middle of a log axis is its centre, not its average.
        let middle = (dsp::SWEEP_LO_HZ * dsp::SWEEP_HI_HZ).sqrt();
        assert!((rail.x_of(middle) - 0.0).abs() < 1e-3);
        for hz in [150.0, 400.0, 900.0] {
            assert!((rail.hz_at(rail.x_of(hz)) - hz).abs() < 1e-3);
        }
        // Outside the sweep the needle parks; it never wraps or extrapolates.
        assert_eq!(rail.x_of(10.0), -100.0);
        assert_eq!(rail.x_of(1e6), 100.0);
        // And the one rail belongs to every position: the sweep is shared
        // hardware, so no tap may redraw the axis under the player's eye.
        assert!(sweep_range().contains('–'));
    }

    #[test]
    fn every_position_prints_the_same_sweep() {
        // `DECISIONS.md` §3 on the panel: the plates differ in stages and
        // notches, never in the rail they sweep.
        for stages in dsp::STAGES {
            assert!(!stage_plate(stages).is_empty());
            assert!(stage_plate(stages).ends_with('°'));
            assert!(sweep_range().contains('–'));
        }
    }

    /// The title row is walked right to left: the stage plates, then the
    /// switch's two, then the word that names them. The row must neither
    /// overlap itself nor run into the title at the smallest window, or a
    /// plate becomes a target the pointer cannot land on.
    #[test]
    fn the_title_row_walks_left_without_touching_the_title() {
        // Text widths are estimated at the widest plausible glyph — a
        // monospace face is 0.6 em, and this spends a quarter again — so the
        // row that fits here fits the one the view draws.
        let glyph = 0.75;
        for (w, h) in [
            (crate::MIN_SIZE.width, crate::MIN_SIZE.height),
            (860.0f32, 440.0),
            (1_600.0, 1_000.0),
        ] {
            let fit = (w / 860.0).clamp(0.45, 1.0);
            let size = 13.0 * fit;
            let width_of = |text: &str| glyph * size * text.chars().count() as f32;
            let stage_text = dsp::STAGES.map(|stages| width_of(&stage_plate(stages)));
            let feedback_text = FEEDBACK_POSITIONS.map(width_of);
            let row = title_row(
                w / 2.0 - 24.0 * fit,
                11.0 * fit,
                8.0 * fit,
                stage_text,
                feedback_text,
                width_of(FEEDBACK_CAPTION),
            );
            // Right to left, and every plate clear of its neighbour's halo,
            // which is two fits wider than the face on each side.
            let mut edges: Vec<&Plate> = row.stage.iter().chain(row.feedback.iter()).collect();
            edges.sort_by(|a, b| b.x.total_cmp(&a.x));
            for pair in edges.windows(2) {
                assert!(
                    pair[0].x - pair[0].half > pair[1].x + pair[1].half,
                    "two plates of the title row overlap at {w} x {h}"
                );
            }
            assert!(
                row.feedback[1].x > row.feedback[0].x,
                "`ON` sits right of `OFF` at {w} x {h}, the way it reads"
            );
            // The whole row clears the title: the title is ten glyphs at
            // twenty-one fits, centred one-and-a-half glyphs from the left
            // edge with the same padding as the row's own right margin.
            let title_right = -w / 2.0 + 24.0 * fit + glyph * 21.0 * fit * 10.0;
            assert!(
                row.left > title_right,
                "the title row reaches the title at {w} x {h}: it begins at {}, \
                 the title ends at {}",
                row.left,
                title_right
            );
            // And it stays inside the window's left edge, of course.
            assert!(row.left > -w / 2.0, "off the left at {w} x {h}");
        }
    }

    /// The modelling row is the panel's newest piece of furniture and the one
    /// with the longest words, so it gets the same measurement as the title row:
    /// plates that do not overlap, captions behind the plates they name, and a
    /// left edge that stays inside the window. It sits a band under the title, so
    /// unlike the title row it has no name to avoid — its own ceiling is the
    /// meter captions, and that is the view's arithmetic, not this row's.
    #[test]
    fn the_model_row_walks_left_and_keeps_its_captions_behind() {
        let glyph = 0.75;
        for (w, h) in [
            (crate::MIN_SIZE.width, crate::MIN_SIZE.height),
            (860.0f32, 440.0),
            (1_600.0, 1_000.0),
        ] {
            let fit = (w / 860.0).clamp(0.45, 1.0);
            let size = 13.0 * fit;
            let width_of = |text: &str| glyph * size * text.chars().count() as f32;
            let row = model_row(
                w / 2.0 - 24.0 * fit,
                11.0 * fit,
                8.0 * fit,
                dsp::LfoShape::LABELS.map(width_of),
                dsp::SweepLaw::LABELS.map(width_of),
                width_of(SHAPE_CAPTION),
                width_of(LAW_CAPTION),
            );
            let mut edges: Vec<&Plate> = row.shape.iter().chain(row.law.iter()).collect();
            edges.sort_by(|a, b| b.x.total_cmp(&a.x));
            for pair in edges.windows(2) {
                assert!(
                    pair[0].x - pair[0].half > pair[1].x + pair[1].half,
                    "two plates of the modelling row overlap at {w} x {h}"
                );
            }
            // Each switch reads left to right in its own parameter order, and its
            // caption is the last thing on its left — `SWEEP LOG LINEAR`, not a
            // word that could belong to either neighbour.
            assert!(
                row.shape[1].x > row.shape[0].x && row.law[1].x > row.law[0].x,
                "a switch's second position sits right of its first at {w} x {h}"
            );
            assert!(
                row.shape[0].x - row.shape[0].half
                    > row.shape_caption_x + width_of(SHAPE_CAPTION) / 2.0,
                "the LFO caption crowds its plates at {w} x {h}"
            );
            assert!(
                row.law[0].x - row.law[0].half > row.law_caption_x + width_of(LAW_CAPTION) / 2.0,
                "the sweep caption crowds its plates at {w} x {h}"
            );
            assert!(
                row.law_caption_x - width_of(LAW_CAPTION) / 2.0
                    > row.shape[1].x + row.shape[1].half,
                "the two switches overlap each other at {w} x {h}"
            );
            assert!(row.left > -w / 2.0, "off the left at {w} x {h}");
        }
    }

    /// Walk the stack the one way it asks for: read the tip, and move it only
    /// for a step there was.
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

    /// A knob write, spelled shortly, because these tests name a great many.
    fn dial(knob: Knob, from: f32, to: f32) -> Step {
        Step::Dial { knob, from, to }
    }

    #[test]
    fn one_drag_over_a_knob_is_one_step_back() {
        let mut history = History::default();
        // The frames of one drag on SPEED. The parameter was written on every
        // one of them, because that is what a knob is: it moved three times and
        // the operator moved one control once.
        history.record(dial(Knob::Speed, 0.5, 1.2));
        history.record(dial(Knob::Speed, 1.2, 2.4));
        history.record(dial(Knob::Speed, 2.4, 3.5));
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(dial(Knob::Speed, 0.5, 3.5)),
            "one step back, to where the press found the knob"
        );
        assert_eq!(
            walk(&mut history, Direction::Redo),
            Some(dial(Knob::Speed, 0.5, 3.5)),
            "and one step on puts it where the release left it"
        );

        // A notch that went nowhere — the knob was already at the end of its
        // travel — was written, and is not a thing that happened.
        history.record(dial(Knob::Depth, 0.8, 0.8));
        assert!(history.can_undo(), "and it does not eat the step before it");
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(dial(Knob::Speed, 0.5, 3.5)),
            "so Ctrl-Z still takes back the drag, not the notch"
        );
    }

    #[test]
    fn a_run_of_notches_folds_onto_its_knob_and_a_mode_click_does_not() {
        let mut history = History::default();
        history.record(dial(Knob::Mix, 0.2, 0.3));
        history.record(dial(Knob::Mix, 0.3, 0.4));
        // A different knob is a different act, even in the same run of minutes.
        history.record(dial(Knob::Out, 0.0, -1.5));
        // And back to MIX: the run folded at the tip has ended, so this is the
        // second act on that knob and takes back on its own.
        history.record(dial(Knob::Mix, 0.4, 0.6));
        // Two clicks on the strip of names.
        history.record(Step::Mode { from: 0, to: 1 });
        history.record(Step::Mode { from: 1, to: 2 });

        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(Step::Mode { from: 1, to: 2 })
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(Step::Mode { from: 0, to: 1 }),
            "two clicks, two steps: the strip has positions and no travel"
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(dial(Knob::Mix, 0.4, 0.6))
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(dial(Knob::Out, 0.0, -1.5))
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(dial(Knob::Mix, 0.2, 0.4)),
            "both notches of one knob together, from the first of them"
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            None,
            "and no further back"
        );

        // A knob wound up and wound back again: the writes were real, and there
        // is nothing there for Ctrl-Z to take back.
        let mut home = History::default();
        home.record(dial(Knob::Out, 0.0, 3.0));
        home.record(dial(Knob::Out, 3.0, 0.0));
        assert!(
            !home.can_undo(),
            "a knob turned out of itself and back leaves no step behind"
        );
    }

    #[test]
    fn a_step_names_the_control_in_the_units_the_panel_prints() {
        assert_eq!(dial(Knob::Speed, 0.0, 3.5).label(), "SPEED 3.5 Hz");
        assert_eq!(dial(Knob::Out, 0.0, -2.0).label(), "OUT -2.0 dB");
        assert_eq!(dial(Knob::Depth, 0.0, 0.42).label(), "DEPTH 42%");
        assert_eq!(
            Step::Mode { from: 0, to: 1 }.label(),
            format!("MODE {}", stage_plate(dsp::STAGES[1])),
            "the step says what the plate says"
        );
        assert_eq!(Step::Mode { from: 0, to: 3 }.label(), "MODE 10 225°");
        // A switch step names the position in the same words the plates and the
        // host's generic UI both print.
        assert_eq!(
            Step::Feedback {
                from: false,
                to: true
            }
            .label(),
            "FEEDBACK ON"
        );
        assert_eq!(
            Step::Feedback {
                from: true,
                to: false
            }
            .label(),
            "FEEDBACK OFF",
            "the step is named by where it leaves the switch"
        );

        // The number the stack folds on is one per knob, in the order the knobs
        // stand; and no number at all for a click, on a plate or a switch.
        for (index, kind) in Knob::ALL.iter().enumerate() {
            assert_eq!(
                dial(*kind, 0.0, 1.0).gesture().map(|(_, column, _)| column),
                Some(index as u64)
            );
        }
        assert_eq!(Step::Mode { from: 0, to: 1 }.gesture(), None);
        assert_eq!(
            Step::Feedback {
                from: false,
                to: true
            }
            .gesture(),
            None
        );
    }

    #[test]
    fn a_switch_click_is_one_click_back() {
        use super::*;
        let plugin = crate::PhasePlugin::default();
        let mut ui = PhaseUi::new(plugin.shared.clone(), std::sync::Arc::from([]));
        // The cell is what the panel and the audio thread read in standalone,
        // and the only door a hostless write has: nice-plug gives a parameter no
        // public setter outside a host's `GuiContext`.
        assert_eq!(ui.shared.feedback.load(), 0, "the switch ships open");
        ui.apply_feedback(&plugin.params, true);
        ui.record(Step::Feedback {
            from: false,
            to: true,
        });
        assert_eq!(ui.shared.feedback.load(), 1, "the closed switch is written");
        ui.apply_history(&plugin.params, Direction::Undo);
        assert_eq!(ui.shared.feedback.load(), 0, "and one step opens it again");
        assert!(
            !ui.history.can_undo(),
            "the click was the only thing that happened at this panel"
        );
        ui.apply_history(&plugin.params, Direction::Redo);
        assert_eq!(ui.shared.feedback.load(), 1, "and one step on closes it");
        assert!(
            !ui.history.can_redo(),
            "and the walk is back where the panel stands"
        );
    }

    #[test]
    fn a_switch_click_on_the_position_it_is_on_is_nothing() {
        // Ctrl-Z must take back the last thing that changed something, so a
        // click that left the switch where it stood — a player tapping `ON`
        // twice — may not become a step, and may not eat the step before it.
        use super::*;
        let plugin = crate::PhasePlugin::default();
        let mut ui = PhaseUi::new(plugin.shared.clone(), std::sync::Arc::from([]));
        ui.history.record(Step::Mode { from: 0, to: 2 });
        ui.apply_feedback(&plugin.params, true);
        ui.record(Step::Feedback {
            from: false,
            to: true,
        });
        ui.apply_feedback(&plugin.params, true);
        ui.record(Step::Feedback {
            from: true,
            to: true,
        });
        assert_eq!(
            walk(&mut ui.history, Direction::Undo),
            Some(Step::Feedback {
                from: false,
                to: true
            }),
            "the real click takes back, the tap does not"
        );
        assert_eq!(
            walk(&mut ui.history, Direction::Undo),
            Some(Step::Mode { from: 0, to: 2 })
        );
    }

    #[test]
    fn two_switch_clicks_are_two_steps_back() {
        use super::*;
        let mut history = History::default();
        history.record(Step::Feedback {
            from: false,
            to: true,
        });
        history.record(Step::Feedback {
            from: true,
            to: false,
        });
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(Step::Feedback {
                from: true,
                to: false
            }),
            "a switch has positions and no travel, so clicks do not fold"
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(Step::Feedback {
                from: false,
                to: true
            })
        );
    }

    /// The pair as the panel places it, so the test argues about the numbers the
    /// drawing uses rather than about a copy of the idea.
    fn arrows(w: f32, h: f32) -> (f32, Pair) {
        let fit = (w / 860.0).clamp(0.45, 1.0);
        let y_chrome = h / 2.0 - 92.0 * fit;
        let cog_x = w / 2.0 - 24.0 * fit - 16.0;
        (
            cog_x,
            Pair::toolbar([cog_x - 84.0, y_chrome], Ink::default()),
        )
    }

    #[test]
    fn the_chrome_line_clears_the_rows_around_it() {
        // The cog and the pair, placed as `process` places them on the chrome
        // line under the model row: the boxes answer only themselves, sit
        // inside the window, and leave both the model plates above and the
        // knobs below to their own pixels.
        for (w, h) in [
            (crate::MIN_SIZE.width, crate::MIN_SIZE.height),
            (860.0f32, 440.0),
            (1_600.0, 1_000.0),
        ] {
            let fit = (w / 860.0).clamp(0.45, 1.0);
            let (cog_x, arrows) = arrows(w, h);
            let y_chrome = arrows.at[1];
            // The cog answers a pointer anywhere within sixteen pixels of
            // its centre; a press meant for an arrow must not open the
            // audio page — nor the other way round.
            assert!(
                arrows.redo()[0] + arrows.touch < cog_x - 16.0,
                "the redo's box reaches under the cog at {w} x {h}: it ends at {}, \
                 the cog begins at {}",
                arrows.redo()[0] + arrows.touch,
                cog_x - 16.0
            );
            assert!(
                arrows.at[0] + arrows.touch < arrows.redo()[0] - arrows.touch,
                "the two arrows crowd each other at {w} x {h}"
            );
            // Above: the model row's plates, whose ink reaches seven and a
            // half fits under its line. The boxes stop short of it.
            let y_model = h / 2.0 - 54.0 * fit;
            assert!(
                y_chrome + arrows.touch < y_model - 7.0 * fit,
                "the chrome reaches the model row at {w} x {h}: its ceiling is {}, \
                 the plates reach {}",
                y_chrome + arrows.touch,
                y_model - 7.0 * fit
            );
            // Below: the knobs' hit squares, which reach four pixels beyond
            // the face's radius because that is what `knob::contains` asks.
            let knobs_top = 6.0 * fit + 24.0 * fit + 4.0;
            assert!(
                y_chrome - arrows.touch > knobs_top,
                "the chrome reaches the knobs at {w} x {h}: its floor is {}, \
                 the row's top is {}",
                y_chrome - arrows.touch,
                knobs_top
            );
            // Inside the window on every side, click box included: a target
            // the pointer slides off is a target nobody hits.
            assert!(
                arrows.at[0] - arrows.touch > -w / 2.0,
                "off the left at {w} x {h}"
            );
            assert!(cog_x + 16.0 < w / 2.0, "off the right at {w} x {h}");
        }
    }

    /// The meters' foot, measured: word at the border, air, rail - the rail
    /// anchored there whatever the window, the channel between the rails the
    /// only stretch that scales, and the modulator's bar keeping its own
    /// room at the centre before a rail may crowd it.
    #[test]
    fn the_meter_row_anchors_at_the_borders_and_yields_to_the_lfo() {
        let (in_w, out_w) = (18.0, 26.0);
        let mut channel = 0.0;
        for w in [crate::MIN_SIZE.width, 860.0f32, 1_600.0] {
            let fit = (w / 860.0).clamp(0.45, 1.0);
            let bar = (w * 0.10).min(90.0 * fit);
            let (half, meter_x) = meter_row(w, fit, in_w, out_w, bar);
            let edge = 14.0 * fit;
            // The rail's outer end keeps word, air and edge off its border.
            let outer = meter_x + half;
            assert!(
                (w / 2.0 - outer - (edge + out_w + 8.0 * fit)).abs() < 1e-3,
                "{w}: the output rail drifted off its border"
            );
            // The word, printed at its edge, keeps the air between it and
            // the rail's outer end.
            assert!(
                outer <= w / 2.0 - edge - out_w - 7.0 * fit,
                "{w}: the rail reaches the word's box"
            );
            // The channel between the rails is the lfo's, with air, and it
            // grows with the window - the rails do not.
            let next = meter_x - half;
            assert!(
                next > bar + 7.0 * fit,
                "{w}: the rail crowds the modulator's bar"
            );
            assert!(
                2.0 * next > channel,
                "{w}: the channel did not grow with the window"
            );
            channel = 2.0 * next;
            assert!(half > 0.0, "{w}: the rails gave up the glass entirely");
        }
    }
}
