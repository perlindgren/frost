//! The wah editor view: a pedal bar you drag, an envelope strip, six knobs,
//! and three factory voices that are only ever a set of parameter writes.
//!
//! The layout is drawn in frost's window space: the origin sits at the
//! window's centre and the y axis points up, so hit tests compare against
//! `Context::mouse_position` in the same coordinates and nothing is ever
//! negated.
use crate::dsp::{VOICES, Voice};
use crate::{WahParams, WahSharedState};
use crossbeam::atomic::AtomicCell;
use frost::{Color, Context, Process, Scene, SceneNode, Shape};
use nice_common::chord::Chords;
use nice_common::history::buttons::{Ink, Pair};
use nice_common::history::{Command, Direction, History};
use nice_common::knob;
use nice_common::meter::PeakMeter;
use nice_plug::context::gui::GuiContext;
use std::sync::Arc;
use std::sync::atomic::Ordering;

#[cfg(feature = "standalone")]
use crate::settings::{Settings, WahPreferences};
#[cfg(feature = "standalone")]
use nice_common::ui::{AudioPanel, Event};

/// The heaviest cut the embedded font has: `FiraCode-VariableFont_wght.ttf`
/// carries a single `wght` axis spanning 300..700, so 700 is as black as it
/// gets.
const TEXT_WEIGHT: f32 = 700.0;

/// How long the audio thread may have gone quiet before the meters are
/// considered dead: a suspended host would otherwise keep the last frame
/// lit forever.
const METER_LIVE_MS: u64 = 250;

/// The knob drag that carries a parameter from one end of its range to the
/// other, in logical pixels; holding Shift stretches it for fine moves.
/// The two numbers — and the knob's whole look — now live in
/// `nice_common::knob`, shared with the phaser and every plugin to come.
const KNOB_TRAVEL: f32 = knob::TRAVEL;
const KNOB_TRAVEL_FINE: f32 = knob::TRAVEL_FINE;

const fn rgb(r: u8, g: u8, b: u8) -> Color {
    Color {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a: 1.0,
    }
}

const BG: Color = {
    Color {
        r: 32.0 / 255.0,
        g: 28.0 / 255.0,
        b: 44.0 / 255.0,
        a: 1.0,
    }
};
/// The face of every knob, button and rail.
const PANEL: Color = rgb(65, 57, 82);
/// The house green: the position the pedal and envelope actually put the
/// filter at.
const GREEN: Color = rgb(103, 237, 175);
/// The house amber: held peaks, the active voice, a grabbed control.
const AMBER: Color = rgb(250, 190, 115);
const TEXT: Color = rgb(235, 230, 241);
const MUTED: Color = rgb(150, 142, 166);

/// The six knobs, in the order the eye meets them left to right. Each names
/// itself and the parameter it owns, and nothing else about a knob lives
/// here — value, range and formatting all come off the parameter itself, so
/// a range change in `lib.rs` cannot leave the view disagreeing with the
/// DSP.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Knob {
    EnvAmount,
    Heel,
    Toe,
    Resonance,
    Taper,
    Out,
}

impl Knob {
    const ALL: [Knob; 6] = [
        Knob::EnvAmount,
        Knob::Heel,
        Knob::Toe,
        Knob::Resonance,
        Knob::Taper,
        Knob::Out,
    ];

    fn label(self) -> &'static str {
        match self {
            Knob::EnvAmount => "ENV",
            Knob::Heel => "HEEL",
            Knob::Toe => "TOE",
            Knob::Resonance => "RESO",
            Knob::Taper => "TAPER",
            Knob::Out => "OUT",
        }
    }

    fn param(self, params: &WahParams) -> &nice_plug::prelude::FloatParam {
        match self {
            Knob::EnvAmount => &params.env_amount,
            Knob::Heel => &params.heel_hz,
            Knob::Toe => &params.toe_hz,
            Knob::Resonance => &params.resonance,
            Knob::Taper => &params.taper,
            Knob::Out => &params.out_db,
        }
    }

    /// The same parameter's cell in the shared state: what the value *is*
    /// in standalone, and what `process()` publishes it from in a host.
    fn cell(self, shared: &WahSharedState) -> &AtomicCell<f32> {
        match self {
            Knob::EnvAmount => &shared.env_amount,
            Knob::Heel => &shared.heel_hz,
            Knob::Toe => &shared.toe_hz,
            Knob::Resonance => &shared.resonance,
            Knob::Taper => &shared.taper,
            Knob::Out => &shared.out_db,
        }
    }

    /// The one-line value shown under the knob. Each parameter speaks its
    /// own unit: percentages, Hz with a kHz turn-over, signed dB.
    fn readout(self, value: f32) -> String {
        match self {
            Knob::EnvAmount => format!("{:.0}%", value * 100.0),
            Knob::Heel | Knob::Toe => format_hz(value),
            Knob::Resonance => format!("Q {value:.1}"),
            Knob::Taper => format!("{value:+.2}"),
            Knob::Out => format!("{value:+.1} dB"),
        }
    }

    /// The tooltip's sentence, because a knob captioned `HEEL` deserves an
    /// explanation of what it heels *to*.
    fn tip(self) -> &'static str {
        match self {
            Knob::EnvAmount => "How far playing loudness walks the pedal",
            Knob::Heel => "Filter frequency with the pedal rocked back",
            Knob::Toe => "Filter frequency with the pedal shoved forward",
            Knob::Resonance => "How narrow and how loud the filter band is",
            Knob::Taper => "Sweep shape: negative heels early, positive toews",
            Knob::Out => "Output level after the filter",
        }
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

/// One thing the operator did to one control, in the two values that describe
/// it: what the control held before, and what it holds now.
///
/// Both are carried, and neither is looked up when the step runs, because the
/// world a step returns to may have moved on meanwhile — automation may have
/// touched the same parameter, or a preset been loaded — and a step that had to
/// ask what used to be there would find out too late that nothing remembers.
/// That is the rule [`nice_common::history`] is built on; what lives here is
/// only this panel's vocabulary, and the one difference between its kinds of
/// act.
///
/// A knob and the treadle are continuous: a drag is one act however many frames
/// the pointer took, and a run of wheel notches is one too, so both name the act
/// they belong to and let the stack fold the frames of one act into one step. A
/// voice button has no travel and five parameters, so it is a click: it names
/// nothing, and it carries all five numbers of both its values, because one
/// press is one thing the operator did and taking it back a parameter at a time
/// would walk the filter through the middle of a swap.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Step {
    Knob {
        knob: Knob,
        from: f32,
        to: f32,
    },
    Pedal {
        from: f32,
        to: f32,
    },
    /// Heel, toe, resonance, taper and trim: the five a voice owns, in the
    /// order [`Voice`] lists them.
    Voice {
        voice: usize,
        from: [f32; 5],
        to: [f32; 5],
    },
}

impl Step {
    /// Which knob a run of writes belongs to: the number the stack folds a run
    /// onto, spelled in one place so it cannot drift from the knob it names. A
    /// knob carries the number the eye meets it at, left to right.
    ///
    /// The treadle is not a knob and has a number of its own, [`Step::PEDAL`]; a
    /// voice click gets no number at all, because `gesture` gives it none. A
    /// number spelled for a click would name a group nothing may fold into, which
    /// loses a step instead of saving one.
    fn column(knob: Knob) -> u64 {
        match knob {
            Knob::EnvAmount => 0,
            Knob::Heel => 1,
            Knob::Toe => 2,
            Knob::Resonance => 3,
            Knob::Taper => 4,
            Knob::Out => 5,
        }
    }

    /// The treadle's number, one past the last knob's, so a run of pedal frames
    /// can never fold onto a knob's run however the two are interleaved.
    const PEDAL: u64 = Knob::ALL.len() as u64;
}

impl Command for Step {
    /// In the words the panel already prints: a knob's own caption with its own
    /// readout, the treadle's percentage, a voice's name.
    fn label(&self) -> String {
        match self {
            Step::Knob { knob, to, .. } => format!("{} {}", knob.label(), knob.readout(*to)),
            Step::Pedal { to, .. } => format!("POSITION {:.0}%", to * 100.0),
            // An index the panel does not produce is still a step about a voice
            // button, and still says which control it belongs to.
            Step::Voice { voice, .. } => format!(
                "VOICE {}",
                VOICES.get(*voice).map(|voice| voice.name).unwrap_or("?")
            ),
        }
    }

    fn gesture(&self) -> Option<(u8, u64, u64)> {
        match self {
            Step::Knob { knob, .. } => Some((0, Self::column(*knob), 0)),
            Step::Pedal { .. } => Some((0, Self::PEDAL, 0)),
            Step::Voice { .. } => None,
        }
    }

    fn fold(&mut self, later: &Self) {
        match (self, later) {
            (Step::Knob { to, .. }, Step::Knob { to: last, .. }) => *to = *last,
            (Step::Pedal { to, .. }, Step::Pedal { to: last, .. }) => *to = *last,
            // No arm for a voice button: `gesture` gives it no number, so the
            // stack never asks two of them to fold, and an arm here would say
            // that a second voice click quietly joins the first.
            _ => {}
        }
    }

    fn is_void(&self) -> bool {
        match self {
            Step::Knob { from, to, .. } => from == to,
            Step::Pedal { from, to } => from == to,
            Step::Voice { from, to, .. } => from == to,
        }
    }
}

/// What the pointer is over, so hovering and tooltips speak one vocabulary.
#[derive(Clone, Copy, PartialEq)]
enum Hover {
    Knob(Knob),
    Voice(usize),
    Pedal,
    /// The settings page's door, present only where the app owns its audio.
    Cog,
}

/// What the left button is currently dragging, if it is dragging anything.
#[derive(Clone, Copy)]
enum Drag {
    Knob(Knob),
    Pedal,
}

pub struct WahUi {
    shared: Arc<WahSharedState>,
    font: Arc<[u8]>,
    icon_font: Arc<[u8]>,
    /// The plugin's parameters, and the host's setter when there is a host.
    /// The parameters arrive for every window — their ranges shape every
    /// drag and readout — and the setter only arrives in a host, the one
    /// place where writing through it means anything.
    params: Option<Arc<WahParams>>,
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
    /// What this window can take back. The stack belongs to the window and
    /// not to the plugin, because it is the hand at this window's controls
    /// that is being undone: two instances of this panel on the same
    /// parameters each undo their own work, and neither is surprised by the
    /// other.
    history: History<Step>,
    /// The chord this panel's window heard, parked there by the event thread.
    /// Shared with the window, so a panel rebuilt after a lost device starts
    /// listening on the box its operator has already been pressing.
    chords: Arc<Chords>,
    /// Whether what is being written right now came out of the history rather
    /// than out of the operator's hand. Recording is off while it is set,
    /// which is the whole of what keeps an undo from recording itself and then
    /// offering the undo of the undo as a step. The flag is needed here because
    /// the walk runs through `set_knob` and `set_position`, and those record:
    /// they are the doors a wheel notch and a step back share.
    replaying: bool,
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
    panel: Option<AudioPanel<WahPreferences>>,
}

impl WahUi {
    pub fn new(shared: Arc<WahSharedState>, font: Arc<[u8]>) -> Self {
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
            history: History::default(),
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

    /// Receives the parameters to read their ranges and formats. Every
    /// number this view shows is read back every frame, so host automation
    /// moves the interface whether or not the user is touching it.
    pub fn set_params(&mut self, params: Arc<WahParams>) {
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

    /// Where a knob's value is authoritative: the shared cell in standalone,
    /// where the view is the only writer and nice-plug gives a parameter no
    /// public setter; the host's parameter everywhere else, where automation
    /// writes it and a paused host would leave a mirrored cell stale.
    fn knob_value(&self, params: &WahParams, knob: Knob) -> f32 {
        if crate::STANDALONE_MODE.load(Ordering::Relaxed) {
            knob.cell(&self.shared).load()
        } else {
            knob.param(params).value()
        }
    }

    fn position_value(&self, params: &WahParams) -> f32 {
        if crate::STANDALONE_MODE.load(Ordering::Relaxed) {
            self.shared.position.load()
        } else {
            params.position.value()
        }
    }

    /// One write to one parameter: clamp through that parameter's own range,
    /// ride the host's automation door when there is one, and always leave the
    /// cell saying the same thing — in a host the next block's mirror confirms
    /// it, in standalone the cell *is* the sound. Answers with the value that
    /// was actually written, because that is the value a step has to be written
    /// down as: the one the pointer asked for may never have existed on the
    /// knob, and a step holding it would move the filter somewhere the
    /// parameter cannot go.
    fn write_param(
        &self,
        param: &nice_plug::prelude::FloatParam,
        cell: &AtomicCell<f32>,
        value: f32,
    ) -> f32 {
        let range = param.range();
        let value = range.unnormalize(range.normalize(value).clamp(0.0, 1.0));
        if let Some(context) = &self.context {
            context.param_setter().set_parameter(param, value);
        }
        cell.store(value);
        value
    }

    /// A knob, moved to `value` and written down: the number it held before
    /// comes off the control, the number after comes off the door, and both go
    /// into the step. A drag does not come through here — it measures from where
    /// the hand grabbed, not from wherever the frame before left the value — but
    /// a wheel notch and the history both do, which is why a host hears a step
    /// back as the one gesture it is and the panel has one door for a knob move.
    fn set_knob(&mut self, params: &WahParams, knob: Knob, value: f32) {
        let from = self.knob_value(params, knob);
        let param = knob.param(params);
        if let Some(context) = &self.context {
            context.param_setter().begin_set_parameter(param);
        }
        let to = self.write_param(param, knob.cell(&self.shared), value);
        if let Some(context) = &self.context {
            context.param_setter().end_set_parameter(param);
        }
        self.record(Step::Knob { knob, from, to });
    }

    /// The treadle, moved and written down, with the same shape as a knob's: a
    /// step back walks the pedal to a number rather than nudging it, so the
    /// gesture opens and closes around the one write.
    fn set_position(&mut self, params: &WahParams, value: f32) {
        let from = self.position_value(params);
        if let Some(context) = &self.context {
            context.param_setter().begin_set_parameter(&params.position);
        }
        let to = self.write_param(&params.position, &self.shared.position, value);
        if let Some(context) = &self.context {
            context.param_setter().end_set_parameter(&params.position);
        }
        self.record(Step::Pedal { from, to });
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
    fn cancel_drag(&mut self, params: &WahParams) {
        if let Some(drag) = self.drag.take()
            && let Some(context) = &self.context
        {
            match drag {
                Drag::Knob(kind) => context.param_setter().end_set_parameter(kind.param(params)),
                Drag::Pedal => context.param_setter().end_set_parameter(&params.position),
            }
        }
        self.armed = None;
        self.replay_pointer.cancel();
        self.history.break_gesture();
    }

    /// Walk one step of the history, whichever way was asked for.
    ///
    /// The tip is read, run, and only then is the stack told to move: a step the
    /// panel refused has not happened, and a stack that moved anyway would leave
    /// the operator standing one step away from the picture in front of them.
    /// Running it means the doors the operator's own hand uses, with recording
    /// off for the duration, so a host hears a write as a write and the walk
    /// does not write itself down.
    fn apply_history(&mut self, params: &WahParams, direction: Direction) {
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
            (Step::Knob { knob, from, .. }, Direction::Undo) => self.set_knob(params, knob, from),
            (Step::Knob { knob, to, .. }, Direction::Redo) => self.set_knob(params, knob, to),
            (Step::Pedal { from, .. }, Direction::Undo) => self.set_position(params, from),
            (Step::Pedal { to, .. }, Direction::Redo) => self.set_position(params, to),
            (Step::Voice { from, .. }, Direction::Undo) => self.write_voice(params, &from),
            (Step::Voice { to, .. }, Direction::Redo) => self.write_voice(params, &to),
        }
        self.replaying = false;
        self.history.commit(direction);
        // A walk is an act too, and the numbers it leaves the panel on are as
        // much what the player left this with as the ones their hand left: one
        // save for the walk, and never one per frame of it.
        self.save_preferences();
    }

    /// The five numbers a voice owns — heel, toe, resonance, taper and trim, in
    /// the order [`Voice`] lists them — as the panel holds them now. A voice
    /// button moves all five at once, so a step back needs all five of what was
    /// there before, read the way every other number here is read: off the cell
    /// in standalone, off the parameter in a host.
    fn voice_values(&self, params: &WahParams) -> [f32; 5] {
        [
            self.knob_value(params, Knob::Heel),
            self.knob_value(params, Knob::Toe),
            self.knob_value(params, Knob::Resonance),
            self.knob_value(params, Knob::Taper),
            self.knob_value(params, Knob::Out),
        ]
    }

    /// A voice is five parameter writes — that is the whole of it, which is why
    /// a voice button, a host preset and a hand-edit of the settings file all
    /// mean the same thing to this plugin. The five come through this one door,
    /// whether a button asked for them or the history is putting them back, and
    /// it records nothing: what a button did is written down by `apply_voice`,
    /// and what the history did is not a thing the operator did.
    fn write_voice(&self, params: &WahParams, values: &[f32; 5]) {
        let setter = self.context.as_ref().map(|context| context.param_setter());
        for (param, value) in [
            (&params.heel_hz, values[0]),
            (&params.toe_hz, values[1]),
            (&params.resonance, values[2]),
            (&params.taper, values[3]),
            (&params.out_db, values[4]),
        ] {
            if let Some(setter) = &setter {
                setter.begin_set_parameter(param);
                setter.set_parameter(param, value);
                setter.end_set_parameter(param);
            }
        }
        // The cells take the same writes either way: in a host the next block's
        // mirror confirms them, in standalone they are the sound.
        self.shared.heel_hz.store(values[0]);
        self.shared.toe_hz.store(values[1]);
        self.shared.resonance.store(values[2]);
        self.shared.taper.store(values[3]);
        self.shared.out_db.store(values[4]);
    }

    /// The voice button: the five writes, one step, one save. The step is what
    /// makes it a button rather than five knob moves — the five numbers it found
    /// and the five it left go down together, so Ctrl-Z puts a whole voice back
    /// at once instead of walking the filter through the middle of the swap.
    fn apply_voice(&mut self, params: &WahParams, index: usize) {
        let voice = VOICES[index];
        let from = self.voice_values(params);
        let to = [
            voice.heel_hz,
            voice.toe_hz,
            voice.q,
            voice.taper,
            voice.trim_db,
        ];
        self.write_voice(params, &to);
        self.record(Step::Voice {
            voice: index,
            from,
            to,
        });
        self.save_preferences();
    }

    /// Standalone persistence: what the player sets is what the next launch
    /// seeds from. The audio fields ride along untouched because this only
    /// ever reads and writes the flattened preferences half of the file.
    fn save_preferences(&mut self) {
        #[cfg(feature = "standalone")]
        if crate::STANDALONE_MODE.load(Ordering::Relaxed) {
            let shared = &self.shared;
            let mut settings = Settings::load().0;
            settings.position = Some(shared.position.load());
            settings.env_amount = Some(shared.env_amount.load());
            settings.heel_hz = Some(shared.heel_hz.load());
            settings.toe_hz = Some(shared.toe_hz.load());
            settings.resonance = Some(shared.resonance.load());
            settings.taper = Some(shared.taper.load());
            settings.out_db = Some(shared.out_db.load());
            if let Err(error) = settings.save() {
                self.message = error;
            }
        }
    }

    /// A voice reads as active when every parameter it owns already sits at
    /// the voice's number. Host automation can drag a voice away, and then
    /// the button honestly stops being lit — which is exactly what it means.
    fn voice_active(&self, params: &WahParams, voice: &Voice) -> bool {
        let close = |a: f32, b: f32| (a - b).abs() <= 0.01f32.max(a.abs() * 0.001);
        close(self.knob_value(params, Knob::Heel), voice.heel_hz)
            && close(self.knob_value(params, Knob::Toe), voice.toe_hz)
            && close(self.knob_value(params, Knob::Resonance), voice.q)
            && close(self.knob_value(params, Knob::Taper), voice.taper)
            && close(self.knob_value(params, Knob::Out), voice.trim_db)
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

/// Where the pedal bar lives this frame, shared between drawing and hit
/// testing so the two can never drift apart.
struct PedalBar {
    x_left: f32,
    half: f32,
    y: f32,
    half_height: f32,
}

impl PedalBar {
    /// The rail x for a position in `0.0..=1.0`.
    fn x_of(&self, t: f32) -> f32 {
        self.x_left + t * 2.0 * self.half
    }

    /// The position for a rail x, clamped because the drag may leave the
    /// bar's ends and is expected to stop at them.
    fn t_at(&self, x: f32) -> f32 {
        ((x - self.x_left) / (2.0 * self.half)).clamp(0.0, 1.0)
    }

    fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x_left - 12.0
            && x <= self.x_left + 2.0 * self.half + 12.0
            && (y - self.y).abs() <= self.half_height + 10.0
    }
}

impl Process for WahUi {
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
            self.text(ctx, 0.0, 0.0, "NICE WAH".into(), 24.0, MUTED);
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
        let y_meter = h / 2.0 - 92.0 * fit;
        let y_knob = 6.0 * fit;
        let pedal = PedalBar {
            x_left: -w / 2.0 + 84.0 * fit,
            half: w / 2.0 - 84.0 * fit - 84.0 * fit,
            y: -h / 2.0 + 52.0 * fit,
            half_height: 15.0 * fit,
        };
        let knob_radius = 24.0 * fit;
        let knob_pitch = ((w - 80.0 * fit) / 6.0).min(132.0 * fit);
        let knob_x = |i: usize| (i as f32 - 2.5) * knob_pitch;

        // The voice buttons are as wide as their names, right-aligned on
        // the title row.
        let voice_size = 13.0 * fit;
        let voice_height = 15.0 * fit;
        let mut voice_x = [0.0; VOICES.len()];
        let mut voice_half = [0.0; VOICES.len()];
        {
            let mut x = w / 2.0 - 24.0 * fit;
            for (i, voice) in VOICES.iter().enumerate().rev() {
                voice_half[i] = self.text_width(ctx, voice.name, voice_size) / 2.0 + 11.0 * fit;
                voice_x[i] = x - voice_half[i];
                x -= 2.0 * voice_half[i] + 8.0 * fit;
            }
        }
        // The settings cog sits in the empty corner below the TOE label —
        // the title row's right end belongs to the voice buttons — and only
        // where the app owns its audio: a plugin's devices belong to its
        // host, so there would be nothing behind the door to open.
        let cog = crate::STANDALONE_MODE.load(Ordering::Relaxed);
        let (cog_x, cog_y) = (w / 2.0 - 26.0, -h / 2.0 + 24.0);
        // The two arrows, so that a step back does not depend on knowing a chord
        // or on reaching a keyboard: the same pair the rack draws, out of the
        // same font. This panel's top-right corner belongs to the voice buttons —
        // in the plugin build as much as in the app — and the cog that owns the
        // bottom one is only drawn where the app owns its audio, so it cannot be
        // the home of a pair that is drawn every frame either way. They stand on
        // the title's line instead, counted back from the voices in fixed pixels:
        // twenty for the redo's own twelve-wide box plus eight of air to the
        // first plate, and one pitch of twenty-six more for the undo. The row was
        // laid out from the last voice leftwards, so `voice_x[0]` is the leftmost
        // plate and `voice_half[0]` is where its click box ends. The size is fixed
        // rather than scaled, as the cog's is, so the pair is a twenty-pixel target
        // wherever the panel is drawn. `the_arrows_stand_where_the_voices_leave_room`
        // keeps the count honest.
        let arrows = Pair {
            at: [voice_x[0] - voice_half[0] - 20.0 - 26.0, y_title],
            pitch: 26.0,
            size: 20.0,
            touch: 12.0,
            ink: Ink {
                // The depth this panel's text and plates are drawn at: the arrows
                // are the title line's own chrome, and the tooltip — 0.61 — keeps
                // its place above them when it owns the pointer.
                z: 0.5,
                ..Default::default()
            },
        };

        // Meter values: the audio thread publishes linear readings and
        // stamps the frame it published one; a thread that has gone quiet
        // (a suspended host) drops the meters to silence rather than
        // freezing them lit.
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
        let env = if live {
            self.shared.env.load().clamp(0.0, 1.0)
        } else {
            0.0
        };
        let effective = if live {
            self.shared.effective.load().clamp(0.0, 1.0)
        } else {
            self.position_value(&params).clamp(0.0, 1.0)
        };
        let corner_hz = self.shared.corner_hz.load();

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
        // An arrow gets the first claim on a press: it stands where nothing else
        // is clickable, and a step taken here must not also grab a neighbour if
        // the title line ever grows one.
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
            for (i, _) in VOICES.iter().enumerate() {
                if (mx - voice_x[i]).abs() <= voice_half[i] && (my - y_title).abs() <= voice_height
                {
                    hover = Some(Hover::Voice(i));
                }
            }
            for (i, knob) in Knob::ALL.iter().enumerate() {
                if knob::contains([knob_x(i), y_knob], knob_radius, [mx, my]) {
                    hover = Some(Hover::Knob(*knob));
                }
            }
            if hover.is_none() && pedal.contains(mx, my) {
                hover = Some(Hover::Pedal);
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
        if pressed && let Some([mx, my]) = mouse {
            let grab = match hover {
                Some(Hover::Knob(knob)) => {
                    Some((Drag::Knob(knob), my, self.knob_value(&params, knob)))
                }
                Some(Hover::Pedal) => Some((Drag::Pedal, mx, self.position_value(&params))),
                _ => None,
            };
            if let Some((drag, anchor, start)) = grab {
                if let Some(context) = &self.context {
                    let setter = context.param_setter();
                    match drag {
                        Drag::Knob(knob) => setter.begin_set_parameter(knob.param(&params)),
                        Drag::Pedal => setter.begin_set_parameter(&params.position),
                    }
                }
                self.drag = Some(drag);
                self.drag_anchor = anchor;
                self.drag_start = start;
            }
        }
        // Move. Where there is a host, values ride the host's setter — the
        // only door automation can hear, and the one the host may record or
        // veto — and every build also stores into the shared cell, because
        // in standalone the cell *is* the parameter: nice-plug gives a
        // FloatParam no public setter, and a hostless app has no host to
        // write through.
        if let Some(drag) = self.drag
            && let Some([mx, my]) = mouse
        {
            let (param, cell, value) = match drag {
                Drag::Knob(knob) => {
                    let param = knob.param(&params);
                    let travel = if fine { KNOB_TRAVEL_FINE } else { KNOB_TRAVEL };
                    let range = param.range();
                    let t = (range.normalize(self.drag_start) + (my - self.drag_anchor) / travel)
                        .clamp(0.0, 1.0);
                    (param, knob.cell(&self.shared), range.unnormalize(t))
                }
                Drag::Pedal => (&params.position, &self.shared.position, pedal.t_at(mx)),
            };
            // And written down as this frame's share of one act. A frame is not
            // the act, so `from` is what the control held when this frame wrote
            // it and not where the hand grabbed: folding only ever moves `to`, so
            // the tip keeps the number the operator picked the control up from
            // anyway, and the frame that walks it back to that number arrives
            // with two different values, folds, and leaves a void tip for the
            // stack to take out. Spell `from` from the grab instead and the last
            // frame of a drag that undid itself is void on arrival, gets dropped
            // before it can fold, and leaves a step for a move that changed
            // nothing. `to` is what the door says it wrote, which is the only
            // number the control can actually be put back at.
            let from = match drag {
                Drag::Knob(knob) => self.knob_value(&params, knob),
                Drag::Pedal => self.position_value(&params),
            };
            let to = self.write_param(param, cell, value);
            self.record(match drag {
                Drag::Knob(knob) => Step::Knob { knob, from, to },
                Drag::Pedal => Step::Pedal { from, to },
            });
        }
        // Release closes the gesture the press opened, and a release over
        // what the press armed is a click on it.
        if released {
            self.history.break_gesture();
            if self.drag.is_some() {
                if let Some(context) = &self.context {
                    let setter = context.param_setter();
                    match self.drag {
                        Some(Drag::Knob(knob)) => setter.end_set_parameter(knob.param(&params)),
                        Some(Drag::Pedal) => setter.end_set_parameter(&params.position),
                        None => {}
                    }
                }
                self.drag = None;
                self.save_preferences();
            }
            if let Some(click) = self.armed.take().filter(|armed| Some(*armed) == hover) {
                match click {
                    Hover::Voice(i) => self.apply_voice(&params, i),
                    Hover::Cog => {
                        #[cfg(feature = "standalone")]
                        {
                            self.panel = None;
                            self.settings_page = true;
                        }
                    }
                    Hover::Knob(_) | Hover::Pedal => {}
                }
            }
            self.history.break_gesture();
        }
        // Wheel: one percentile of the range per line, the same delta a
        // mouse's notch is worth everywhere else.
        let wheel = if replayed { 0.0 } else { ctx.mouse_wheel() };
        if wheel != 0.0
            && let Some(Hover::Knob(knob)) = hover
        {
            let range = knob.param(&params).range();
            let here = self.knob_value(&params, knob);
            let t = (range.normalize(here) + wheel / 100.0).clamp(0.0, 1.0);
            // One notch is one act, and the door that writes it writes it down:
            // a run of them over one knob folds into one step back by the number
            // that knob carries, and the save happens once, with the notch.
            self.set_knob(&params, knob, range.unnormalize(t));
            self.save_preferences();
        }
        self.was_down = down;

        // ---- drawing, back to front ----
        let title_size = 21.0 * fit;
        let title = "NICE WAH";
        let title_w = self.text_width(ctx, title, title_size);
        self.text(
            ctx,
            -w / 2.0 + 24.0 * fit + title_w / 2.0,
            y_title,
            title.into(),
            title_size,
            TEXT,
        );
        for (i, voice) in VOICES.iter().enumerate() {
            let active = self.voice_active(&params, voice);
            let lit = active || matches!(self.hovered, Some(Hover::Voice(v)) if v == i);
            if active {
                ctx.rectangle(
                    voice_x[i],
                    y_title,
                    voice_half[i] + 2.0 * fit,
                    voice_height + 2.0 * fit,
                    AMBER,
                    0.49,
                );
            }
            ctx.rectangle(voice_x[i], y_title, voice_half[i], voice_height, PANEL, 0.5);
            // The name rides one notch above its panel — the only text in
            // this view that must not share its plate's layer.
            ctx.text(
                voice_x[i],
                y_title,
                &self.font,
                voice.name,
                voice_size,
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

        // Meters, and the envelope between them: input and output use the
        // shared dB scale, the envelope its own bare 0..1 bar because it is
        // not a level anybody would want in dBFS.
        let meter_half = (w * 0.17).min(165.0 * fit);
        let meter_x = w / 2.0 - 24.0 * fit - meter_half;
        self.input_meter
            .draw(ctx, &self.font, [-meter_x, y_meter], meter_half, fit, GREEN);
        self.output_meter
            .draw(ctx, &self.font, [meter_x, y_meter], meter_half, fit, GREEN);
        self.text(
            ctx,
            -meter_x,
            y_meter + 16.0 * fit,
            "INPUT".into(),
            13.0 * fit,
            MUTED,
        );
        self.text(
            ctx,
            meter_x,
            y_meter + 16.0 * fit,
            "OUTPUT".into(),
            13.0 * fit,
            MUTED,
        );
        let env_half = (w * 0.10).min(90.0 * fit);
        ctx.rectangle(
            0.0,
            y_meter,
            env_half,
            2.5 * fit,
            Color { a: 0.5, ..PANEL },
            0.5,
        );
        if env > 0.001 {
            ctx.rectangle(
                -env_half + env_half * env,
                y_meter,
                env_half * env,
                2.5 * fit,
                AMBER,
                0.55,
            );
        }
        self.text(
            ctx,
            0.0,
            y_meter + 16.0 * fit,
            "ENVELOPE".into(),
            13.0 * fit,
            MUTED,
        );

        // Knobs: the family's shared draw — face, bore, ticks, pointer,
        // caption and readout, all of it in `nice_common::knob`, so the
        // wah's row and the phaser's move together forever.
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

        // The pedal bar: the filled part is where the filter actually sits
        // (position plus the envelope's walk), and the pale tick is where
        // the pedal itself is — the difference between the two *is* the
        // envelope's answer, drawn.
        let grab_pedal =
            matches!(self.drag, Some(Drag::Pedal)) || matches!(self.hovered, Some(Hover::Pedal));
        ctx.rectangle(
            pedal.x_left + pedal.half,
            pedal.y,
            pedal.half,
            pedal.half_height,
            PANEL,
            0.5,
        );
        let x_eff = pedal.x_of(effective);
        if x_eff > pedal.x_left + 0.5 {
            ctx.rectangle(
                pedal.x_left + (x_eff - pedal.x_left) / 2.0,
                pedal.y,
                (x_eff - pedal.x_left) / 2.0,
                pedal.half_height,
                GREEN,
                0.52,
            );
        }
        let x_raw = pedal.x_of(self.position_value(&params).clamp(0.0, 1.0));
        ctx.rectangle(
            x_raw,
            pedal.y,
            8.0 * fit,
            pedal.half_height + 6.0 * fit,
            if grab_pedal { AMBER } else { TEXT },
            0.55,
        );
        let label_size = 12.0 * fit;
        self.text(
            ctx,
            pedal.x_left - 30.0 * fit,
            pedal.y,
            "HEEL".into(),
            label_size,
            MUTED,
        );
        self.text(
            ctx,
            pedal.x_left + 2.0 * pedal.half + 30.0 * fit,
            pedal.y,
            "TOE".into(),
            label_size,
            MUTED,
        );
        // The corner frequency is the audio thread's, because it is the one
        // that knows the sample rate; this is the player reading its own
        // pedal back.
        if live && corner_hz > 0.0 {
            self.text(
                ctx,
                pedal.x_left + pedal.half,
                pedal.y + pedal.half_height + 16.0 * fit,
                format_hz(corner_hz),
                15.0 * fit,
                GREEN,
            );
        }
        self.text(
            ctx,
            pedal.x_left + pedal.half,
            pedal.y - pedal.half_height - 18.0 * fit,
            format!("{:.0}%", self.position_value(&params) * 100.0),
            13.0 * fit,
            MUTED,
        );

        // The cog, last of the chrome: a plate, an icon, and — the one
        // door the plugin build does not have — the app's own audio.
        if cog {
            ctx.rectangle(cog_x, cog_y, 16.0, 16.0, PANEL, 0.5);
            ctx.text(
                cog_x,
                cog_y,
                &self.icon_font,
                "\u{f6aa}",
                24.0,
                400.0,
                if matches!(hover, Some(Hover::Cog)) {
                    AMBER
                } else {
                    rgb(180, 174, 193)
                },
                1.0,
            );
        }

        // The two arrows, last of the chrome: what the keyboard does with a
        // chord, this panel also offers to the pointer, so that a player who
        // dragged the treadle past the sweet spot has a thing to point at. They
        // are painted here, after every plate and every knob, so nothing comes
        // over them. The tooltip below is the one thing drawn later still, and
        // rightly: it owns the pointer's pixels when there is one.
        arrows.draw(ctx, &self.icon_font, &self.history, mouse);

        // The app's one line of news, and its drops counter: the two things
        // a host would otherwise be the player's only channel for.
        #[cfg(feature = "standalone")]
        {
            let message: String = self.message.chars().take(75).collect();
            if !message.is_empty() {
                let mx = cog_x - 140.0 * fit;
                self.text(ctx, mx, -h / 2.0 + 24.0, message, 12.0 * fit, AMBER);
            }
            let drops = self.shared.dropped.load(Ordering::Relaxed);
            if drops > 0 {
                self.text(
                    ctx,
                    cog_x,
                    -h / 2.0 + 6.0,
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
                Some(Hover::Knob(knob)) => Some(format!(
                    "{}: {}",
                    knob.tip(),
                    knob.readout(self.knob_value(&params, knob))
                )),
                Some(Hover::Voice(i)) => Some(format!(
                    "{} — write this voice's heel, toe, reso, taper and level",
                    VOICES[i].name
                )),
                Some(Hover::Pedal) => Some("Wah position — drag; Shift-free, absolute".into()),
                Some(Hover::Cog) => Some("Audio settings — devices, rates and buffers".into()),
                None => None,
            };
            if let Some(tip) = tip {
                nice_common::tooltip::draw(ctx, &self.font, &tip, fit);
            }
        }
    }
}

/// baseview's button names to frost's; anything frost has no word for is
/// simply not a button.
#[cfg(test)]
mod tests {
    use super::{Command, Direction, History, Ink, Knob, Pair, Step, VOICES, format_hz};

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

    /// A knob, spelled shortly, because these tests name a great many of them.
    fn dial(kind: Knob, from: f32, to: f32) -> Step {
        Step::Knob {
            knob: kind,
            from,
            to,
        }
    }

    /// The treadle, likewise.
    fn treadle(from: f32, to: f32) -> Step {
        Step::Pedal { from, to }
    }

    /// A voice button, with the five numbers it found and the five it left.
    fn voice(index: usize, from: [f32; 5], to: [f32; 5]) -> Step {
        Step::Voice {
            voice: index,
            from,
            to,
        }
    }

    #[cfg(feature = "standalone")]
    #[test]
    fn undo_reports_a_failed_settings_save_instead_of_success() {
        use super::*;
        if std::env::var_os("NICE_UNDO_SAVE_FAILURE_CHILD").is_none() {
            let directory = frost::scratch::claim("nice-wah-undo-save-error");
            std::fs::create_dir(directory.join("nice-wah-settings.ron")).unwrap();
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
        let plugin = crate::WahPlugin::default();
        let mut ui = WahUi::new(plugin.shared.clone(), std::sync::Arc::from([]));
        ui.history.record(Step::Knob {
            knob: Knob::ALL[0],
            from: 0.2,
            to: 0.7,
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
        let plugin = crate::WahPlugin::default();
        let mut ui = WahUi::new(plugin.shared.clone(), std::sync::Arc::from([]));
        ui.drag = Some(Drag::Knob(Knob::ALL[0]));
        ui.history.record(Step::Knob {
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

    #[test]
    fn hz_speaks_like_a_player() {
        assert_eq!(format_hz(340.0), "340 Hz");
        assert_eq!(format_hz(999.4), "999 Hz");
        assert_eq!(format_hz(1000.0), "1.0 kHz");
        assert_eq!(format_hz(4200.0), "4.2 kHz");
    }

    #[test]
    fn every_knob_has_a_caption_a_tip_and_a_readout() {
        for knob in Knob::ALL {
            assert!(!knob.label().is_empty());
            assert!(!knob.tip().is_empty());
            assert!(!knob.readout(0.5).is_empty());
        }
    }

    /// The pedal's two mappings must be inverses on the rail's interior and
    /// stay inside the rail outside it: a drag that leaves the bar's end is
    /// expected to park at the end, not wrap.
    #[test]
    fn pedal_maps_back_and_forth() {
        use super::PedalBar;
        let bar = PedalBar {
            x_left: -100.0,
            half: 100.0,
            y: 0.0,
            half_height: 15.0,
        };
        for t in [0.0, 0.25, 0.5, 0.75, 1.0] {
            assert!((bar.t_at(bar.x_of(t)) - t).abs() < 1e-6);
        }
        assert_eq!(bar.t_at(-1e6), 0.0);
        assert_eq!(bar.t_at(1e6), 1.0);
    }

    /// The voice row's left edge, laid out the way `process` lays it out:
    /// right-aligned on the title line, each plate its name's width plus the
    /// eleven pixels of plate the panel pads it with, walked from the last voice
    /// inwards. The names are measured at seven-tenths of an em to a glyph, which
    /// is wider than the six this face sets, so the row comes out wider than the
    /// panel's really is and every clearance below is an understatement.
    fn voice_left(w: f32, fit: f32) -> f32 {
        let glyph = 13.0 * fit * 0.7;
        let mut x = w / 2.0 - 24.0 * fit;
        for voice in VOICES.iter().rev() {
            x -= 2.0 * (voice.name.len() as f32 * glyph / 2.0 + 11.0 * fit) + 8.0 * fit;
        }
        x + 8.0 * fit
    }

    /// The pair, placed as `process` places it.
    fn arrows(w: f32, fit: f32, y_title: f32) -> Pair {
        Pair {
            at: [voice_left(w, fit) - 20.0 - 26.0, y_title],
            pitch: 26.0,
            size: 20.0,
            touch: 12.0,
            ink: Ink::default(),
        }
    }

    #[test]
    fn the_arrows_stand_where_the_voices_leave_room() {
        // Two glyphs of a fixed size on a row that scales, from the smallest
        // window the panel may be resized to (crate::MIN_SIZE) and up. The corner
        // they would have stood in belongs to the voice buttons in both builds, so
        // the claim here is not "the corner is free" but "no control that answers
        // a pointer is under these boxes, and the pair is inside the window".
        for (w, h) in [(560.0f32, 380.0), (860.0, 440.0), (1_600.0, 1_000.0)] {
            let fit = (w / 860.0).clamp(0.45, 1.0);
            let y_title = h / 2.0 - 30.0 * fit;
            let arrows = arrows(w, fit, y_title);
            let left = voice_left(w, fit);
            // The redo's click box stops short of the first voice plate's own box,
            // and the undo one pitch back of the redo: the voices keep every pixel
            // they answer on today. The placement leaves eight; the test asks for
            // seven, so the last place of a subtraction is not what makes it pass.
            assert!(
                arrows.redo()[0] + arrows.touch < left - 7.0,
                "the arrows reach into the voice buttons at {w} x {h}: the redo's box \
                 ends at {}, the first plate's box begins at {left}",
                arrows.redo()[0] + arrows.touch
            );
            // And not into each other either: two boxes of twenty-four wide on a
            // pitch of twenty-six.
            assert!(
                arrows.at[0] + arrows.touch < arrows.redo()[0] - arrows.touch,
                "the two boxes overlap at {w} x {h}"
            );
            // On the title's line, which is the line they are counted back along.
            assert_eq!(arrows.at[1], y_title, "the pair left the title's line");
            // Inside the window, with its box and not just its ink: a target
            // hanging off the edge is a target the pointer leaves.
            assert!(
                arrows.redo()[0] + arrows.touch < w / 2.0,
                "the redo's box leaves the window at {w} x {h}"
            );
            assert!(
                arrows.at[0] - arrows.touch > -w / 2.0,
                "the undo's box leaves the window at {w} x {h}"
            );
            // Clear of the title, the only other thing on the line — drawn
            // centred twenty-four pixels in from the left margin, twenty-one
            // pixels high, at the generous metric above.
            let title_end = -w / 2.0 + 24.0 * fit + "NICE WAH".len() as f32 * 21.0 * fit * 0.7;
            assert!(
                arrows.at[0] - arrows.touch > title_end + 8.0,
                "the arrows stand on the title at {w} x {h}: it ends at {title_end}, \
                 the undo's box begins at {}",
                arrows.at[0] - arrows.touch
            );
            // Above the knobs' hit squares, which reach four pixels beyond the
            // face's radius because that is what `knob::contains` asks for.
            let knobs_top = 6.0 * fit + 24.0 * fit + 4.0;
            assert!(
                arrows.at[1] - arrows.touch > knobs_top,
                "the arrows reach down onto the knobs at {w} x {h}: their floor is \
                 {}, the row's top is {}",
                arrows.at[1] - arrows.touch,
                knobs_top
            );
            // Above the meter captions, the next row down: they sit sixteen pixels
            // over the meter centres and reach half their own height above that.
            let captions_top = h / 2.0 - 92.0 * fit + 16.0 * fit + 13.0 * fit * 0.5;
            assert!(
                arrows.at[1] - arrows.touch > captions_top,
                "the arrows stand on the meter captions at {w} x {h}: their floor is \
                 {}, the captions reach {}",
                arrows.at[1] - arrows.touch,
                captions_top
            );
            // And at the panel's other end lie the treadle's hit box and the cog's
            // plate, so no press aimed at either can answer for an arrow.
            let pedal_top = -h / 2.0 + 52.0 * fit + 15.0 * fit + 10.0;
            let cog_top = -h / 2.0 + 24.0 + 16.0;
            assert!(
                arrows.at[1] - arrows.touch > pedal_top.max(cog_top),
                "the arrows reach the treadle or the cog at {w} x {h}: their floor is \
                 {}, the higher of the two tops is {}",
                arrows.at[1] - arrows.touch,
                pedal_top.max(cog_top)
            );
        }
    }

    #[test]
    fn one_drag_down_a_knob_is_one_step_back() {
        // The frames of one drag on the TOE knob. The panel wrote the parameter on
        // every one of them, because that is what a continuous control means, and
        // each frame names the number it found and the number it left: the fold
        // carries the first frame's `from` down the run, which is what makes the
        // three writes one act and puts the step's start where the hand grabbed.
        let mut history = History::default();
        history.record(dial(Knob::Toe, 4_000.0, 4_200.0));
        history.record(dial(Knob::Toe, 4_200.0, 4_600.0));
        history.record(dial(Knob::Toe, 4_600.0, 5_200.0));
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(dial(Knob::Toe, 4_000.0, 5_200.0)),
            "one step back, to where the drag picked the knob up"
        );
        assert_eq!(
            walk(&mut history, Direction::Redo),
            Some(dial(Knob::Toe, 4_000.0, 5_200.0)),
            "and one step on puts it down where the drag left it"
        );

        // A slip: the pointer went down on a knob, wobbled, and came up on the
        // value it found. The panel cannot know at the time, so it writes the
        // write; the stack is what knows it was nothing.
        history.record(dial(Knob::EnvAmount, 0.5, 0.5));
        assert!(
            history.can_undo(),
            "and a slip does not eat the step before it"
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(dial(Knob::Toe, 4_000.0, 5_200.0)),
            "so Ctrl-Z still takes back the drag, not the wobble"
        );
    }

    #[test]
    fn a_run_of_writes_folds_onto_its_own_knob_and_a_voice_button_stands_alone() {
        let mut history = History::default();
        // Two notches of the wheel on the output trim: one act.
        history.record(dial(Knob::Out, 0.0, -1.0));
        history.record(dial(Knob::Out, -1.0, -2.0));
        // A knob in between: a different control, so a different act even though
        // the numbers are the same shape.
        history.record(dial(Knob::Heel, 120.0, 300.0));
        // And back to the trim. The run folded at the tip has ended, so this is
        // the operator's second act on that knob and takes back on its own.
        history.record(dial(Knob::Out, -2.0, -4.0));
        // Two frames of the treadle, which is not a knob.
        history.record(treadle(0.2, 0.5));
        history.record(treadle(0.5, 0.8));
        // Two clicks on the voice buttons. They have positions and no travel, and
        // five parameters apiece, so they name no act and have no number to fold
        // on: however the clicks run together, one click cannot be folded into
        // another and a step lost.
        let tox = [350.0, 2_200.0, 2.2, 0.6, -4.0];
        let sky = [90.0, 4_000.0, 4.0, 0.0, 0.0];
        let clash = [350.0, 4_500.0, 3.5, -0.4, 3.0];
        history.record(voice(2, tox, clash));
        history.record(voice(1, clash, sky));

        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(voice(1, clash, sky)),
            "the second click first, and not folded into the first"
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(voice(2, tox, clash)),
            "five parameters moved as one act, and one act per press"
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(treadle(0.2, 0.8)),
            "both pedal frames together, from the first of them"
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(dial(Knob::Out, -2.0, -4.0))
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(dial(Knob::Heel, 120.0, 300.0))
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(dial(Knob::Out, 0.0, -2.0)),
            "both trim notches together, from the first of them"
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            None,
            "and no further back than that"
        );

        // Pressing the button whose voice is already loaded is nothing at all: the
        // five numbers it found are the five it left, and the stack drops it
        // without eating the step that came before.
        let mut lit = History::default();
        lit.record(dial(Knob::Toe, 2_200.0, 4_500.0));
        lit.record(voice(2, clash, clash));
        assert_eq!(
            walk(&mut lit, Direction::Undo),
            Some(dial(Knob::Toe, 2_200.0, 4_500.0)),
            "the lit voice's press leaves no step, and leaves the knob's alone"
        );

        // A knob dragged up and pulled back down again: the frames were real, and
        // there is nothing there for Ctrl-Z to take back.
        let mut home = History::default();
        home.record(dial(Knob::Resonance, 2.0, 5.5));
        home.record(dial(Knob::Resonance, 5.5, 2.0));
        assert!(
            !home.can_undo(),
            "a knob walked out and back to itself leaves no step behind"
        );
    }

    #[test]
    fn a_treadle_never_folds_onto_the_knob_it_follows() {
        // The number is what the stack folds on, so this pair is only two steps
        // while the pedal carries a number of its own: were it borrowing a dial's,
        // the pedal's move would vanish into the knob's and the wrong control
        // would come back.
        let mut history = History::default();
        history.record(dial(Knob::EnvAmount, 0.0, 0.1));
        history.record(treadle(0.0, 0.5));
        assert_eq!(walk(&mut history, Direction::Undo), Some(treadle(0.0, 0.5)));
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(dial(Knob::EnvAmount, 0.0, 0.1))
        );
        assert_eq!(walk(&mut history, Direction::Undo), None);
    }

    #[test]
    fn a_step_names_the_control_and_where_it_left_it() {
        assert_eq!(dial(Knob::Heel, 120.0, 320.0).label(), "HEEL 320 Hz");
        assert_eq!(dial(Knob::Toe, 4_000.0, 4_800.0).label(), "TOE 4.8 kHz");
        assert_eq!(dial(Knob::EnvAmount, 0.0, 0.45).label(), "ENV 45%");
        assert_eq!(dial(Knob::Resonance, 2.0, 4.0).label(), "RESO Q 4.0");
        assert_eq!(dial(Knob::Taper, 0.0, -0.4).label(), "TAPER -0.40");
        assert_eq!(dial(Knob::Out, 0.0, 1.5).label(), "OUT +1.5 dB");
        assert_eq!(treadle(0.2, 0.62).label(), "POSITION 62%");
        let tox = [350.0, 2_200.0, 2.2, 0.6, -4.0];
        let sky = [90.0, 4_000.0, 4.0, 0.0, 0.0];
        assert_eq!(
            voice(1, tox, sky).label(),
            "VOICE SKY BABY",
            "the name on the plate, which is what the player pressed"
        );
        // An index the panel does not produce is still a step about a voice
        // button, and still says which control it belongs to.
        assert_eq!(voice(9, tox, sky).label(), "VOICE ?");

        // The folding numbers: each knob carries its place in the row, so a notch
        // on one can never fold onto another.
        for (index, kind) in Knob::ALL.iter().enumerate() {
            assert_eq!(
                dial(*kind, 0.0, 1.0).gesture().map(|(_, column, _)| column),
                Some(index as u64),
                "{} does not carry a number of its own",
                kind.label()
            );
        }
        // And the treadle's is past the last dial's, while a voice click has none.
        assert_eq!(Step::PEDAL, Knob::ALL.len() as u64);
        assert_eq!(
            treadle(0.0, 1.0).gesture().map(|(_, column, _)| column),
            Some(Step::PEDAL),
            "the pedal is not a knob, and must not be folded as one"
        );
        assert_eq!(voice(0, tox, sky).gesture(), None);
    }
}
