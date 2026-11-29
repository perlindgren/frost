//! The Nice Brain Lag Multi editor view.
//!
//! **This is the family's face, worn by this machine.** It gives every control
//! a place on screen and a readout, so the plugin, its parameters, the host's
//! automation and the standalone settings page can all be exercised. The tape
//! path it drives is the real one — three heads, wow and flutter, the saturating
//! record loop, the spring tank — and what this layout shows of the machine is
//! honest: the Mode knob points at the panel position the DSP is actually
//! using and names in words what that position routes, and every readout is
//! the parameter's own value, read back each frame. The
//! conventions are the family's: absolute coordinates scaled by a `fit` factor,
//! hit tests run against the same frame's geometry the drawing used, and a
//! value read from the same place the control is written, so the two cannot
//! disagree.
//!
//! frost's window space has its origin at the window's centre and the y axis
//! pointing up, so hit tests compare against `Context::mouse_position` in the
//! same coordinates and nothing is ever negated.
use crate::{EchoParams, EchoSharedState};
use crossbeam::atomic::AtomicCell;
use frost::{Color, Context, Process, Scene, SceneNode, Shape};
use nice_common::chord::Chords;
use nice_common::history::buttons::{Ink, Pair};
use nice_common::history::{Command, Direction, History};
use nice_common::knob::{self, AMBER, BORE, GREEN, MUTED, PANEL, TEXT};
use nice_common::meter::PeakMeter;
use nice_plug::context::gui::GuiContext;
use nice_plug::prelude::{FloatParam, IntParam, IntRange};
use std::sync::Arc;
use std::sync::atomic::Ordering;

#[cfg(feature = "standalone")]
use crate::settings::{EchoPreferences, Settings};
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
/// by forgetting to add it to a table. Reverb Volume sits in the output column
/// because in this model that is where it works: the spring is summed at the
/// output and never re-enters the tape loop, so its knob belongs beside the
/// other two that decide what leaves the machine.
const GROUPS: [&str; 3] = ["ECHO", "TONE", "OUTPUT"];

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

/// The continuous controls. Each names itself, the parameter it owns and its
/// place in the layout, and nothing else about a dial lives here — value, range
/// and formatting come off the parameter itself, so a range change in `lib.rs`
/// cannot leave the view disagreeing with the DSP.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dial {
    RepeatRate,
    Intensity,
    EchoVolume,
    Treble,
    Bass,
    ReverbVolume,
}

impl Dial {
    const ALL: [Dial; 6] = [
        Dial::RepeatRate,
        Dial::Intensity,
        Dial::EchoVolume,
        Dial::Treble,
        Dial::Bass,
        Dial::ReverbVolume,
    ];

    fn label(self) -> &'static str {
        match self {
            Dial::RepeatRate => "REPEAT RATE",
            Dial::Intensity => "INTENSITY",
            Dial::EchoVolume => "ECHO VOLUME",
            Dial::Treble => "TREBLE",
            Dial::Bass => "BASS",
            Dial::ReverbVolume => "REVERB VOL",
        }
    }

    fn tip(self) -> &'static str {
        match self {
            Dial::RepeatRate => "Tape speed — slow tape stretches the delay, fast tape shortens it",
            Dial::Intensity => {
                "How much of the echo returns to the record head; past about three quarters the loop feeds itself and howls"
            }
            Dial::EchoVolume => "How much echo head in the output",
            Dial::Treble => "Treble on the record path — centred is passthrough",
            Dial::Bass => "Bass on the record path — centred is passthrough",
            Dial::ReverbVolume => {
                "How much spring tank in the output; the mode knob decides whether there is any to hear"
            }
        }
    }

    fn param<'a>(&self, params: &'a EchoParams) -> &'a FloatParam {
        match self {
            Dial::RepeatRate => &params.repeat_rate,
            Dial::Intensity => &params.intensity,
            Dial::EchoVolume => &params.echo_volume,
            Dial::Treble => &params.treble,
            Dial::Bass => &params.bass,
            Dial::ReverbVolume => &params.reverb_volume,
        }
    }

    fn cell<'a>(&self, shared: &'a EchoSharedState) -> &'a AtomicCell<f32> {
        match self {
            Dial::RepeatRate => &shared.repeat_rate,
            Dial::Intensity => &shared.intensity,
            Dial::EchoVolume => &shared.echo_volume,
            Dial::Treble => &shared.treble,
            Dial::Bass => &shared.bass,
            Dial::ReverbVolume => &shared.reverb_volume,
        }
    }

    fn readout(self, value: f32) -> String {
        match self {
            // The far playback head in milliseconds: the number the machine's
            // own delay time is quoted as (A-1 puts it at about 340 ms at the
            // slowest speed), so the knob reads in the unit the talk is in.
            Dial::RepeatRate => format!("{:.0} ms", crate::dsp::tap_seconds(value, 2) * 1000.0),
            _ => format!("{:.0}%", value * 100.0),
        }
    }
}

/// The switches — what the original builds as physical switching: the twelve-
/// position Mode selector, the two-position Echo switch, and the three-way
/// output-level selector for the machine's H, M and L jacks. The Mode selector
/// has no slot: twelve names do not fit a column, so it gets a stepped rotary
/// of its own at the bottom — turned by drag or wheel, detenting through the
/// twelve positions the way the panel switch does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Switch {
    Mode,
    Echo,
    OutputLevel,
}

impl Switch {
    const ALL: [Switch; 3] = [Switch::Mode, Switch::Echo, Switch::OutputLevel];

    fn label(self) -> &'static str {
        match self {
            Switch::Mode => "MODE",
            Switch::Echo => "ECHO SWITCH",
            Switch::OutputLevel => "OUTPUT LEVEL",
        }
    }

    fn tip(self) -> &'static str {
        match self {
            Switch::Mode => {
                "Which playback heads and whether the spring reach the output, on the panel's own twelve positions"
            }
            Switch::Echo => "NORMAL keeps the dry signal in with the echo; ECHO is 100 % echo",
            Switch::OutputLevel => "The three output jacks, trimmed eight dB apart: H, M, L",
        }
    }

    /// The names on the positions, in the order the parameter's integers run.
    fn positions(self) -> &'static [&'static str] {
        match self {
            Switch::Mode => &crate::MODE_LABELS[..],
            Switch::Echo => &crate::ECHO_SWITCH_LABELS[..],
            Switch::OutputLevel => &crate::OUTPUT_LEVEL_LABELS[..],
        }
    }

    fn param<'a>(&self, params: &'a EchoParams) -> &'a IntParam {
        match self {
            Switch::Mode => &params.mode,
            Switch::Echo => &params.echo_switch,
            Switch::OutputLevel => &params.output_level,
        }
    }

    fn cell<'a>(&self, shared: &'a EchoSharedState) -> &'a AtomicCell<i32> {
        match self {
            Switch::Mode => &shared.mode,
            Switch::Echo => &shared.echo_switch,
            Switch::OutputLevel => &shared.output_level,
        }
    }

    /// The first and last integer this switch's parameter accepts.
    fn bounds(self, params: &EchoParams) -> (i32, i32) {
        match self.param(params).range() {
            IntRange::Linear { min, max } => (min, max),
            IntRange::Reversed(range) => match *range {
                IntRange::Linear { min, max } => (min, max),
                IntRange::Reversed(inner) => match *inner {
                    IntRange::Linear { min, max } => (min, max),
                    IntRange::Reversed(_) => (0, 0),
                },
            },
        }
    }

    /// The name of the position a value is on, clamped because a hand-edited
    /// settings file may hold anything.
    fn readout(self, params: &EchoParams, value: i32) -> String {
        let (min, max) = self.bounds(params);
        let index = (value.clamp(min, max) - min) as usize;
        self.positions()
            .get(index)
            .copied()
            .unwrap_or("?")
            .to_string()
    }
}

/// Which panel position a mode-knob drag has wound to: the drag's travel
/// since the press, added in normalised space to the position the press
/// started on and snapped to the nearest detent — a stepped rotary refuses
/// to settle between two positions. Clamped at both ends, because the
/// switch has stops and a hand dragged past either should stay on the last
/// real position, not wrap or run off the panel.
fn mode_detent(travel: f32, delta_px: f32, start: f32) -> usize {
    let last = (crate::dsp::MODES - 1) as f32;
    let t = (start + delta_px / travel).clamp(0.0, 1.0);
    ((t * last).round() as usize).min(crate::dsp::MODES - 1)
}

/// One thing the operator did to one control, in the two values that describe
/// it: what the control held before, and what it holds now.
///
/// Both are carried, and neither is looked up at replay time, because the world
/// the step returns to may have moved on: a step can be walked a hundred frames
/// later, after automation has touched the same parameter, and a step that had
/// to ask what used to be there would find out too late that nothing remembers.
/// That is the rule [`nice_common::history`] is built on; what lives here is
/// only this panel's vocabulary and the split between its two kinds of act.
///
/// A dial is travel and the Mode knob is a turn, so both name the act they
/// belong to and the stack folds the frames or detents of one hand into the one
/// step worth taking back. The two switches in the columns have positions and no
/// travel — a click of a toggle is a whole act — so they name nothing, every
/// click stands alone, and a step back walks one position.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Step {
    Dial { dial: Dial, from: f32, to: f32 },
    Switch { switch: Switch, from: i32, to: i32 },
}

impl Step {
    /// Which of the panel's controls this step stands on, in the one number the
    /// stack folds on: the dials counted as they are declared and the switches
    /// counted after them, so a turn of the Mode knob can never be taken for a
    /// dial. Only the two kinds that fold are ever asked, but a number looked up
    /// in one place cannot drift from the control it names.
    fn column(self) -> u64 {
        match self {
            Step::Dial { dial, .. } => {
                Dial::ALL.iter().position(|one| *one == dial).unwrap_or(0) as u64
            }
            Step::Switch { switch, .. } => {
                Dial::ALL.len() as u64
                    + Switch::ALL
                        .iter()
                        .position(|one| *one == switch)
                        .unwrap_or(0) as u64
            }
        }
    }
}

impl Command for Step {
    fn label(&self) -> String {
        match self {
            // The panel's own caption and the panel's own readout, joined: the
            // words the control prints next to itself, which are the words the
            // operator just watched move.
            Step::Dial { dial, to, .. } => format!("{} {}", dial.label(), dial.readout(*to)),
            Step::Switch { switch, to, .. } => format!(
                "{} {}",
                switch.label(),
                usize::try_from(*to)
                    .ok()
                    .and_then(|position| switch.positions().get(position))
                    .copied()
                    .unwrap_or("?")
            ),
        }
    }

    fn gesture(&self) -> Option<(u8, u64, u64)> {
        match self {
            Step::Dial { .. }
            | Step::Switch {
                switch: Switch::Mode,
                ..
            } => Some((0, self.column(), 0)),
            Step::Switch { .. } => None,
        }
    }

    fn fold(&mut self, later: &Self) {
        match (self, later) {
            (Step::Dial { to, .. }, Step::Dial { to: last, .. }) => *to = *last,
            (Step::Switch { to, .. }, Step::Switch { to: last, .. }) => *to = *last,
            _ => {}
        }
    }

    fn is_void(&self) -> bool {
        match self {
            Step::Dial { from, to, .. } => from == to,
            Step::Switch { from, to, .. } => from == to,
        }
    }
}

/// What the pointer is on. A control of the view's own making: the cog is not a
/// parameter in this sense, so it is named beside them.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Hit {
    Dial(Dial),
    Switch(Switch),
    Cog,
}

/// Where a control sits, and what it is: the layout as data. Each control names
/// its own column and row, so the compiler — not a table that can be forgotten
/// — is what makes a new parameter appear on screen. `None` means the control
/// sits outside the three-column grid: the Mode selector, a stepped rotary at
/// the bottom centre, turned by drag or wheel rather than clicked.
trait Placement {
    fn slot(&self) -> Option<(usize, usize)>;
}

impl Placement for Dial {
    fn slot(&self) -> Option<(usize, usize)> {
        match self {
            Dial::RepeatRate => Some((0, 0)),
            Dial::Intensity => Some((0, 1)),
            Dial::EchoVolume => Some((0, 2)),
            Dial::Treble => Some((1, 0)),
            Dial::Bass => Some((1, 1)),
            Dial::ReverbVolume => Some((2, 0)),
        }
    }
}

impl Placement for Switch {
    fn slot(&self) -> Option<(usize, usize)> {
        match self {
            Switch::Mode => None,
            Switch::Echo => Some((2, 1)),
            Switch::OutputLevel => Some((2, 2)),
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
    /// A switch draws one segment per position instead of a fill; a dial has
    /// no positions.
    positions: Option<usize>,
    active: usize,
    hit: Hit,
}

#[derive(Clone, Copy)]
enum Drag {
    Dial(Dial),
    /// The Mode rotary: a drag winds through the twelve detents, and every
    /// detent it crosses is written as it is crossed — the way turning a
    /// panel switch makes the machine change as your hand moves. The position
    /// the press found rides along with it, because that, and not the previous
    /// detent, is where the one step the turn leaves in the history starts.
    Mode(i32),
}

pub struct EchoUi {
    shared: Arc<EchoSharedState>,
    icon_font: Arc<[u8]>,
    font: Arc<[u8]>,
    params: Option<Arc<EchoParams>>,
    context: Option<GuiContext>,
    input_meter: PeakMeter,
    output_meter: PeakMeter,
    was_down: bool,
    replay_pointer: nice_common::chord::ReplayPointer,
    drag: Option<Drag>,
    /// The pointer coordinate and the dial's own value at the moment a drag
    /// grabbed: moves are deltas from there, so the value under the finger never
    /// jumps, however the control was last set — and it is the same number a
    /// drag's step starts from.
    drag_anchor: f32,
    drag_start: f32,
    hovered: Option<Hit>,
    /// What the current press started on. A release over the same thing is a
    /// click; a release anywhere else was a drag that wandered off.
    armed: Option<Hit>,
    /// What this window can take back. The stack belongs to the window and not
    /// to the plugin, because it is the hand at this window's controls that is
    /// being undone: two instances of this panel over one set of parameters each
    /// undo their own work, and neither is surprised by the other.
    history: History<Step>,
    /// The chord this panel's window heard, parked there by the event thread.
    /// Shared with the window, so a view rebuilt after a lost device starts
    /// listening on the box its operator has already been pressing.
    chords: Arc<Chords>,
    /// Whether what is being written right now came out of the history rather
    /// than out of the operator's hand. Recording is off while it is set, which
    /// is the whole of what keeps an undo from writing itself down and then
    /// handing back its own taking-back as the next step.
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
    panel: Option<AudioPanel<EchoPreferences>>,
}

impl EchoUi {
    pub fn new(shared: Arc<EchoSharedState>, font: Arc<[u8]>) -> Self {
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
    pub fn set_params(&mut self, params: Arc<EchoParams>) {
        self.params = Some(params);
    }

    /// Receives the host's write door on top of the parameters. Writes go
    /// through it wherever it exists; where it does not, the shared cells are
    /// the truth and carry the writes instead.
    pub fn set_gui_context(&mut self, context: GuiContext) {
        self.context = Some(context);
    }

    /// Receives the box the window parks its `Ctrl-Z` in. The view cannot hear
    /// the chord itself — the key events come to the window, and this end only
    /// ever sees a frame — so the window hands over the mailbox and the view
    /// reads it once a frame, at the top, before it reads anything else.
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
    fn dial_value(&self, params: &EchoParams, dial: Dial) -> f32 {
        if crate::STANDALONE_MODE.load(Ordering::Relaxed) {
            dial.cell(&self.shared).load()
        } else {
            dial.param(params).value()
        }
    }

    fn switch_value(&self, params: &EchoParams, switch: Switch) -> i32 {
        if crate::STANDALONE_MODE.load(Ordering::Relaxed) {
            switch.cell(&self.shared).load()
        } else {
            switch.param(params).value()
        }
    }

    /// A dial write worth remembering: the door the wheel walks and the door a
    /// replay of the history walks, with the value the control held read *before*
    /// the write so that the step carries both of its values. The settings file
    /// is written after it, from here and not from the caller, because what the
    /// history puts back is as much what the player left this panel with as what
    /// their own hand left there.
    fn set_dial(&mut self, params: &EchoParams, dial: Dial, value: f32) {
        let from = self.dial_value(params, dial);
        let to = self.write_dial(params, dial, value);
        self.record(Step::Dial { dial, from, to });
        self.save_preferences();
    }

    /// The write on its own: clamp through the parameter's own range, ride the
    /// host's automation door when there is one, and always leave the cell saying
    /// the same thing — in a host the next block's mirror confirms it, in
    /// standalone the cell *is* the sound. A drag goes through here rather than
    /// through [`Self::set_dial`], because the step a drag belongs to starts where
    /// the press found the dial, not where last frame left it. Answers with the
    /// value that was actually written, because that is the value a step has to be
    /// written down as: the number the pointer asked for may never have existed on
    /// the parameter, and a step holding it would move the dial somewhere it
    /// cannot go.
    fn write_dial(&self, params: &EchoParams, dial: Dial, value: f32) -> f32 {
        let param = dial.param(params);
        let t = param.range().normalize(value).clamp(0.0, 1.0);
        let value = param.range().unnormalize(t);
        if let Some(context) = &self.context {
            context.param_setter().set_parameter(param, value);
        }
        dial.cell(&self.shared).store(value);
        value
    }

    fn set_switch(&mut self, params: &EchoParams, switch: Switch, position: i32) {
        let from = self.switch_value(params, switch);
        let param = switch.param(params);
        if let Some(context) = &self.context {
            context.param_setter().begin_set_parameter(param);
        }
        let to = self.write_switch(params, switch, position);
        if let Some(context) = &self.context {
            context.param_setter().end_set_parameter(param);
        }
        self.record(Step::Switch { switch, from, to });
        self.save_preferences();
    }

    /// A switch write without the automation door's begin/end pair, the settings
    /// file or the record: a drag brackets its whole travel in one pair of those
    /// and saves once at the release, rather than announcing every detent
    /// it crosses as a separate gesture the host would have to undo one by
    /// one. A turn of the Mode knob writes through here and records its one step
    /// itself, from the position the press found. Answers with the position that
    /// was actually written, clamped into the parameter's own range so a stale
    /// cell or a hand-edited file cannot put a switch in a position it does not
    /// have.
    fn write_switch(&mut self, params: &EchoParams, switch: Switch, position: i32) -> i32 {
        let param = switch.param(params);
        let (min, max) = switch.bounds(params);
        let position = position.clamp(min, max);
        if let Some(context) = &self.context {
            context.param_setter().set_parameter(param, position);
        }
        switch.cell(&self.shared).store(position);
        position
    }

    /// Write a step down, unless it was the history that moved the value: a step
    /// that recorded itself would leave the operator undoing an undo, and the step
    /// back they asked for would be the thing that got taken back.
    fn record(&mut self, step: Step) {
        if !self.replaying {
            self.history.record_control(step, self.drag.is_some());
        }
    }

    /// Close the active automation gesture before replay and require release
    /// before another pointer edit can start.
    fn cancel_drag(&mut self, params: &EchoParams) {
        if let Some(drag) = self.drag.take()
            && let Some(context) = &self.context
        {
            match drag {
                Drag::Dial(dial) => context.param_setter().end_set_parameter(dial.param(params)),
                Drag::Mode(_) => context
                    .param_setter()
                    .end_set_parameter(Switch::Mode.param(params)),
            }
        }
        self.armed = None;
        self.replay_pointer.cancel();
        self.history.break_gesture();
    }

    /// Walk one step of the history, whichever way was asked for.
    ///
    /// The tip is read, run, and only then is the stack told to move: a step there
    /// was none of has not happened, and a stack that moved anyway would leave the
    /// operator standing one step away from the picture in front of them. Running
    /// it means the same two doors the operator's own hand uses, with recording off
    /// for the duration — so a host hears a replay as the writes they are, while
    /// the walk itself is never written down again.
    fn apply_history(&mut self, params: &EchoParams, direction: Direction) {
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
            (Step::Dial { dial, from, .. }, Direction::Undo) => self.set_dial(params, dial, from),
            (Step::Dial { dial, to, .. }, Direction::Redo) => self.set_dial(params, dial, to),
            (Step::Switch { switch, from, .. }, Direction::Undo) => {
                self.set_switch(params, switch, from)
            }
            (Step::Switch { switch, to, .. }, Direction::Redo) => {
                self.set_switch(params, switch, to)
            }
        }
        self.replaying = false;
        self.history.commit(direction);
    }

    /// Standalone persistence: what the player sets is what the next launch
    /// seeds from. The audio fields ride along untouched because this only ever
    /// reads and writes the flattened preferences half of the file.
    fn save_preferences(&mut self) {
        #[cfg(feature = "standalone")]
        if crate::STANDALONE_MODE.load(Ordering::Relaxed) {
            let shared = &self.shared;
            let mut settings = Settings::load().0;
            settings.mode = Some(shared.mode.load());
            settings.repeat_rate = Some(shared.repeat_rate.load());
            settings.intensity = Some(shared.intensity.load());
            settings.echo_volume = Some(shared.echo_volume.load());
            settings.reverb_volume = Some(shared.reverb_volume.load());
            settings.treble = Some(shared.treble.load());
            settings.bass = Some(shared.bass.load());
            settings.echo_switch = Some(shared.echo_switch.load());
            settings.output_level = Some(shared.output_level.load());
            if let Err(error) = settings.save() {
                self.message = error;
            }
        }
    }

    /// The next (or, with `step` of `-1`, previous) position of a switch,
    /// wrapping — the way a thumb comes back round a rotary switch.
    fn step_position(params: &EchoParams, switch: Switch, current: i32, step: i32) -> i32 {
        let (min, max) = switch.bounds(params);
        let span = max - min + 1;
        min + (current.clamp(min, max) - min + step).rem_euclid(span)
    }

    /// This frame's rows, read from the controls' own slots: three groups across
    /// the window, each a caption and its controls. Built once and read by both
    /// the hit tests and the drawing, so the two cannot drift apart. The Mode
    /// knob is not in here — it has no slot, and gets its own geometry.
    fn rows(&self, params: &EchoParams, layout: &Layout) -> Vec<Row> {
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
                positions: None,
                active: 0,
                hit: Hit::Dial(dial),
            });
        }
        for switch in Switch::ALL {
            let Some((column, index)) = switch.slot() else {
                continue;
            };
            let (min, max) = switch.bounds(params);
            let value = self.switch_value(params, switch).clamp(min, max);
            let span = (max - min).max(1) as f32;
            rows.push(Row {
                label: switch.label(),
                readout: switch.readout(params, value),
                x: layout.column_x(column),
                y: layout.row_y(index),
                half: layout.bar_half,
                fill: (value - min) as f32 / span,
                positions: Some((max - min + 1) as usize),
                active: (value - min) as usize,
                hit: Hit::Switch(switch),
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
    /// The Mode knob, bottom centre: the one control outside the grid, with
    /// a number and a caption stacked under it the way the family's knobs
    /// stack a readout, so the geometry lives with the rest of the geometry.
    mode_radius: f32,
    mode_y: f32,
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
            mode_radius: 34.0 * fit,
            mode_y: -height / 2.0 + 120.0 * fit,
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

impl Process for EchoUi {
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
            // The page owns the panel, the chord included: an ask heard here is
            // emptied out rather than kept, because a step that walked the
            // controls while the operator was choosing an audio device would
            // arrive as news when the page closed.
            self.chords.clear();
            self.draw_settings_page(ctx);
            return;
        }
        let Some(params) = self.params.clone() else {
            self.text(ctx, 0.0, 0.0, "NICE BRAIN LAG MULTI".into(), 24.0, MUTED);
            return;
        };
        // One step, if the operator asked for one — by the chord the window heard
        // on its event stream, or by a click on the arrows at the panel's right
        // hand end. It runs here, above everything the frame reads, so the picture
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
        let mode_x = 0.0;
        let mode_y = layout.mode_y;
        let mode_radius = layout.mode_radius;

        // The two arrows, so that a step back does not depend on knowing a chord or
        // on reaching a keyboard: the same pair the rack draws, out of the same
        // font. This panel's top-right corner belongs to the cog — the cog stands
        // on the title's line, and it is the one control here that only exists in a
        // standalone build — so a pair painted in every build counts back from its
        // plate instead of standing on it: the cog's own sixteen pixels, the twelve
        // of a touch box, the twenty-six between the arrows, and four of air.
        // `the_arrows_stand_beside_the_cog_the_panel_has` holds that at every size
        // the window can be resized to. The size is fixed rather than scaled, as
        // the cog's is, so the pair is a twenty-four pixel target wherever the
        // panel is drawn.
        let arrows = Pair {
            at: [cog_x - 58.0, y_title],
            pitch: 26.0,
            size: 20.0,
            touch: 12.0,
            ink: Ink {
                // Where this panel's chrome — the cog's plate above all — is drawn,
                // so the arrows sit with it rather than under it.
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

        // An arrow gets the first claim on a press: it stands where nothing else is
        // clickable, and a step taken here must not also grab whatever the corner
        // ever grows next to it.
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
            for row in &rows {
                if (mx - row.x).abs() <= layout.column_half && (my - row.y).abs() <= 11.0 * fit {
                    hover = Some(row.hit);
                }
            }
            if hover.is_none() && knob::contains([mode_x, mode_y], mode_radius, [mx, my]) {
                hover = Some(Hit::Switch(Switch::Mode));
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
                self.drag_start = self.dial_value(&params, dial);
                self.drag = Some(Drag::Dial(dial));
                if let Some(context) = &self.context {
                    context
                        .param_setter()
                        .begin_set_parameter(dial.param(&params));
                }
            } else if hover == Some(Hit::Switch(Switch::Mode)) {
                // The knob is grabbed where it points: the drag is a delta from
                // this detent, exactly as a dial's is from its value — and the
                // detent itself rides along in the grab, because it is where the
                // one step this turn leaves behind starts.
                let last = crate::dsp::MODES as i32 - 1;
                let detent = self.switch_value(&params, Switch::Mode).clamp(0, last);
                self.drag = Some(Drag::Mode(detent));
                if let Some(context) = &self.context {
                    context.param_setter().begin_set_parameter(&params.mode);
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
                    let t = (param.range().normalize(self.drag_start)
                        + (mx - self.drag_anchor) / travel)
                        .clamp(0.0, 1.0);
                    let value = param.range().unnormalize(t);
                    // The frame's write, and the step it is a frame of. `from`
                    // is the value this frame found, not the one the press
                    // found: folding only ever moves `to`, so the step the stack
                    // is left holding still runs from where the hand grabbed —
                    // and the frame that walks the dial back to that number
                    // arrives with two different values, folds, and leaves a
                    // void tip for the stack to take out. Spelled from the grab
                    // instead, that last frame would be void on arrival, be
                    // dropped before it could fold, and leave behind a step for
                    // a drag that had changed nothing.
                    let from = self.dial_value(&params, dial);
                    let to = self.write_dial(&params, dial, value);
                    self.record(Step::Dial { dial, from, to });
                }
                Drag::Mode(from) => {
                    // Every detent the hand crosses is written as it is
                    // crossed; the sound follows the knob mid-turn. The step is
                    // written once for the turn, because the frames of a turn are
                    // one act. Record the preceding detent, so returning to
                    // the starting value can fold the step back to nothing.
                    let last = crate::dsp::MODES as i32 - 1;
                    let detent =
                        mode_detent(travel, mx - self.drag_anchor, from as f32 / last as f32);
                    let previous = self.switch_value(&params, Switch::Mode);
                    if detent as i32 != previous {
                        let to = self.write_switch(&params, Switch::Mode, detent as i32);
                        self.record(Step::Switch {
                            switch: Switch::Mode,
                            from: previous,
                            to,
                        });
                    }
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
                        Drag::Mode(_) => setter.end_set_parameter(&params.mode),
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
                    Hit::Switch(switch) => {
                        // A release over the mode knob that never turned
                        // it says nothing: a rotary switches nothing until
                        // it is turned, and every detent a real turn
                        // crossed was written while the drag was still
                        // moving. The column switches cycle, the way a
                        // small switch under a thumb does.
                        if switch != Switch::Mode {
                            let current = self.switch_value(&params, switch);
                            let position = Self::step_position(&params, switch, current, 1);
                            self.set_switch(&params, switch, position);
                        }
                    }
                    Hit::Dial(_) => {}
                }
            }
            self.history.break_gesture();
        }
        // Wheel: one percentile of the range per line for a dial, the same
        // delta a mouse's notch is worth everywhere else; for the mode knob,
        // one detent per line, wrapping.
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
                }
                Some(Hit::Switch(switch)) => {
                    let current = self.switch_value(&params, switch);
                    let step = if wheel > 0.0 { 1 } else { -1 };
                    let next = Self::step_position(&params, switch, current, step);
                    self.set_switch(&params, switch, next);
                }
                Some(Hit::Cog) | None => {}
            }
        }
        self.was_down = down;

        // ---- drawing, back to front ----
        let title_size = 21.0 * fit;
        let title = "NICE BRAIN LAG MULTI";
        let title_w = self.text_width(ctx, title, title_size);
        self.text(
            ctx,
            -w / 2.0 + 22.0 * fit + title_w / 2.0,
            y_title,
            title.into(),
            title_size,
            TEXT,
        );
        let subtitle = "MODELLED ON THE ROLAND RE-201 SPACE ECHO";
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
            match row.positions {
                Some(positions) => {
                    // A switch: one segment per position, the current one lit.
                    let gap = 3.0 * fit;
                    let segment =
                        (2.0 * row.half - gap * (positions - 1) as f32) / positions as f32;
                    for position in 0..positions {
                        let sx =
                            row.x - row.half + segment / 2.0 + position as f32 * (segment + gap);
                        let on = position == row.active;
                        ctx.rectangle(
                            sx,
                            row.y,
                            segment / 2.0,
                            6.0 * fit,
                            if on { GREEN } else { BORE },
                            0.4,
                        );
                    }
                }
                None => {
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
                }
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

        // The Mode knob, bottom centre, because twelve positions belong to
        // no one group. The pointer and the lit detent both mark the
        // position the DSP is using — knob and sound read the same cell —
        // and the two lines under it name the position and say, in words
        // the mode table itself writes, what that position routes.
        let mode_hot = self.hovered == Some(Hit::Switch(Switch::Mode))
            || matches!(self.drag, Some(Drag::Mode(_)));
        let mode_value = self
            .switch_value(&params, Switch::Mode)
            .clamp(0, crate::dsp::MODES as i32 - 1) as usize;
        let mode_angle = |t: f32| (t * 270.0 - 135.0).to_radians();
        self.text(
            ctx,
            mode_x,
            mode_y + mode_radius + 14.0 * fit,
            Switch::Mode.label().into(),
            13.0 * fit,
            if mode_hot { AMBER } else { MUTED },
        );
        // The detent ring: twelve marks on the family's sweep, the current
        // one lit the way the panel's own switch clicks into a notch.
        for position in 0..crate::dsp::MODES {
            let a = mode_angle(position as f32 / (crate::dsp::MODES - 1) as f32);
            let on = position == mode_value;
            ctx.line(
                mode_x + a.sin() * mode_radius * 1.06,
                mode_y + a.cos() * mode_radius * 1.06,
                mode_x + a.sin() * mode_radius * 1.22,
                mode_y + a.cos() * mode_radius * 1.22,
                if on {
                    if mode_hot { AMBER } else { GREEN }
                } else {
                    MUTED
                },
                if on { 2.5 * fit } else { 2.0 * fit },
                0.45,
            );
        }
        ctx.circle(mode_x, mode_y, mode_radius, PANEL, 0.5);
        ctx.circle(mode_x, mode_y, mode_radius * 0.66, BORE, 0.52);
        let a = mode_angle(mode_value as f32 / (crate::dsp::MODES - 1) as f32);
        ctx.line(
            mode_x,
            mode_y,
            mode_x + a.sin() * mode_radius * 0.9,
            mode_y + a.cos() * mode_radius * 0.9,
            if mode_hot { AMBER } else { TEXT },
            3.0 * fit,
            0.55,
        );
        // The panel number, then what the position routes — the caption
        // built from the mask the mixer itself reads, so label and sound
        // cannot disagree.
        self.text(
            ctx,
            mode_x,
            mode_y - mode_radius - 18.0 * fit,
            Switch::Mode.readout(&params, mode_value as i32),
            16.0 * fit,
            if mode_hot { AMBER } else { TEXT },
        );
        self.text(
            ctx,
            mode_x,
            mode_y - mode_radius - 36.0 * fit,
            crate::dsp::mode_caption(mode_value as i32),
            12.0 * fit,
            if mode_hot { AMBER } else { MUTED },
        );

        // The cog: a plate, an icon, and — the one door the plugin build does not
        // have — the app's own audio.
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

        // The two arrows, last of the chrome and first to answer a press: what the
        // keyboard does with a chord, this panel also offers to the pointer, so
        // that a player who wound the Intensity into a howl has a thing to point
        // at. They stand on the title's line beside the cog, and they are painted
        // here, after every plate, so nothing comes over them.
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

        // A tooltip last, above everything, for whatever the pointer rests on
        // while nothing is being dragged.
        if self.drag.is_none() {
            let tip = match hover {
                Some(Hit::Dial(dial)) => Some(format!(
                    "{}: {}",
                    dial.tip(),
                    dial.readout(self.dial_value(&params, dial))
                )),
                // The mode knob carries its own sentence under the dial, and a
                // pointer that rests there should hear the same sentence: the
                // number the panel is on *and* what that position routes.
                Some(Hit::Switch(Switch::Mode)) => Some(format!(
                    "{}: {} — {}",
                    Switch::Mode.tip(),
                    Switch::Mode.readout(&params, self.switch_value(&params, Switch::Mode)),
                    crate::dsp::mode_caption(self.switch_value(&params, Switch::Mode))
                )),
                Some(Hit::Switch(switch)) => Some(format!(
                    "{}: {}",
                    switch.tip(),
                    switch.readout(&params, self.switch_value(&params, switch))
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
    use super::{
        Command, Dial, Direction, History, Ink, Layout, Pair, Placement, Step, Switch, mode_detent,
    };

    #[test]
    fn undo_cancels_the_active_drag_until_the_pointer_is_released() {
        use super::*;
        let plugin = crate::EchoPlugin::default();
        let mut ui = EchoUi::new(plugin.shared.clone(), std::sync::Arc::from([]));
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
        for switch in Switch::ALL {
            assert!(!switch.label().is_empty());
            assert!(!switch.tip().is_empty());
            assert!(!switch.positions().is_empty());
        }
    }

    #[test]
    fn no_two_controls_share_a_slot() {
        // The layout is the controls' own choice of column and row. Two claiming
        // one slot would draw one over the other, and a player would spend the
        // rest of the session dragging a control they cannot see.
        let mut slots: Vec<(usize, usize)> = Dial::ALL
            .iter()
            .filter_map(|dial| dial.slot())
            .chain(Switch::ALL.iter().filter_map(|switch| switch.slot()))
            .collect();
        let count = slots.len();
        slots.sort_unstable();
        slots.dedup();
        assert_eq!(slots.len(), count, "two controls were given the same slot");
        // The Mode knob is the one control outside the grid, and it is drawn
        // by name — so exactly one control may opt out.
        let outside = Dial::ALL
            .iter()
            .filter(|dial| dial.slot().is_none())
            .count()
            + Switch::ALL
                .iter()
                .filter(|switch| switch.slot().is_none())
                .count();
        assert_eq!(outside, 1);
    }

    #[test]
    fn the_mode_knob_lands_on_the_detent_a_drag_points_at() {
        // The knob turns by pixels, but the panel it stands for clicks between
        // twelve positions. If the rounding were off by one detent, the pointer
        // and the sound would part company — the dial would point at a
        // position the mixer is not routing, the one disagreement a stepped
        // knob can have with its panel, and the rounding is where it lives.
        let travel = 200.0; // DIAL_TRAVEL at the design width's fit
        let at = |position: usize| position as f32 / (crate::dsp::MODES - 1) as f32;

        // A drag shorter than half a detent (200 px over 11 of them) has not
        // reached the next one, and must not pretend it has.
        assert_eq!(mode_detent(travel, 0.0, at(5)), 5, "a still knob holds");
        assert_eq!(mode_detent(travel, 5.0, at(5)), 5, "5 px is not a detent");
        assert_eq!(mode_detent(travel, -5.0, at(5)), 5);
        // Past half a detent, it has arrived.
        assert_eq!(mode_detent(travel, 10.0, at(5)), 6);
        assert_eq!(mode_detent(travel, -10.0, at(5)), 4);
        // Ends stop instead of wrapping: the panel switch has no position above
        // twelve, and a drag that wrapped would put the sound somewhere the
        // pointer never passed. A turn past the end parks on the end.
        assert_eq!(mode_detent(travel, -400.0, at(5)), 0);
        assert_eq!(mode_detent(travel, 400.0, at(5)), crate::dsp::MODES - 1);
        assert_eq!(
            mode_detent(travel, -50.0, at(0)),
            0,
            "position 1 has no below"
        );
        assert_eq!(mode_detent(travel, 50.0, at(11)), crate::dsp::MODES - 1);
    }

    #[test]
    fn the_mode_knob_stays_inside_the_window_at_every_size() {
        // The knob sits below the grid with a number and a caption stacked under
        // it, so it has three things to keep in the window: its own label above,
        // its caption below, and the grid's last row it must not crowd. The
        // margins are the drawn extents, not guesses — `ctx.text` centres a
        // block on its anchor, so half a cap height reaches past each one.
        for (width, height) in [(620.0, 400.0), (900.0, 520.0), (2_000.0, 1_200.0)] {
            let layout = Layout::new(width, height);
            let fit = layout.fit;
            // MODE label: anchored a label's gap above the rim, half a 13 px
            // glyph past that.
            let label_top = layout.mode_y + layout.mode_radius + 14.0 * fit + 7.0 * fit;
            let last_row = layout.row_y(2);
            assert!(
                label_top < last_row - 6.0 * fit,
                "the mode knob crowds the last grid row at {width}x{height}: {label_top} >= {last_row}"
            );
            // Caption: anchored under the number, half a 12 px glyph below it.
            let caption_bottom = layout.mode_y - layout.mode_radius - 36.0 * fit - 6.0 * fit;
            assert!(
                caption_bottom > -height / 2.0,
                "the mode caption falls off the bottom at {width}x{height}: {caption_bottom}"
            );
        }
    }

    #[test]
    fn the_view_reaches_every_parameter_the_host_sees() {
        // The dials and the switches are what a player can reach without a
        // host. A parameter missing from them is a number only a host can move;
        // two controls driving one parameter is a pair that fights when either
        // is dragged. The pairing is by the parameter object itself, so it
        // cannot be satisfied by a name that happens to match.
        use nice_plug::prelude::{Param, Params};

        let plugin = crate::EchoPlugin::default();
        let params = &plugin.params;
        let map = params.param_map();

        let mut view: Vec<&str> = Dial::ALL
            .iter()
            .map(|dial| dial.param(params).name())
            .collect();
        view.extend(Switch::ALL.iter().map(|switch| switch.param(params).name()));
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
        let plugin = crate::EchoPlugin::default();
        for dial in Dial::ALL {
            assert_eq!(
                dial.param(&plugin.params).value(),
                dial.cell(&plugin.shared).load(),
                "{} does not drive its own cell",
                dial.label()
            );
        }
        for switch in Switch::ALL {
            assert_eq!(
                switch.param(&plugin.params).value(),
                switch.cell(&plugin.shared).load(),
                "{} does not drive its own cell",
                switch.label()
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

    /// Walk the stack the one way its own doc asks for: read the tip, run it —
    /// here, say nothing, since these tests are about the stack and not about the
    /// parameters — and move the tip only for a step there was.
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

    /// A dial's travel, spelled shortly, because these tests name a great many of
    /// them.
    fn dial(dial: Dial, from: f32, to: f32) -> Step {
        Step::Dial { dial, from, to }
    }

    /// A click on one of the two switches standing in the columns.
    fn click(switch: Switch, from: i32, to: i32) -> Step {
        Step::Switch { switch, from, to }
    }

    /// A detent crossed on the Mode knob.
    fn turn(from: i32, to: i32) -> Step {
        Step::Switch {
            switch: Switch::Mode,
            from,
            to,
        }
    }

    #[test]
    fn one_drag_across_a_dial_is_one_step_back() {
        // The frames of one drag on Intensity. The view wrote the parameter on
        // every one of them, because that is what a continuous control means: the
        // value moved three times and the operator moved the knob once.
        let mut history = History::default();
        history.record(dial(Dial::Intensity, 0.4, 0.5));
        history.record(dial(Dial::Intensity, 0.5, 0.62));
        history.record(dial(Dial::Intensity, 0.62, 0.8));
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(dial(Dial::Intensity, 0.4, 0.8)),
            "one step back, to where the drag picked the knob up"
        );
        assert_eq!(
            walk(&mut history, Direction::Redo),
            Some(dial(Dial::Intensity, 0.4, 0.8)),
            "and one step on puts it down where the drag left it"
        );

        // A slip: the pointer went down on a dial, wobbled, and came up on the
        // value it found. The view cannot know that at the time, so it writes the
        // write; the stack is what knows it was nothing.
        history.record(dial(Dial::Treble, 0.5, 0.5));
        assert!(
            history.can_undo(),
            "and a slip does not eat the step before it"
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(dial(Dial::Intensity, 0.4, 0.8)),
            "so Ctrl-Z still takes back the drag, not the wobble"
        );
    }

    #[test]
    fn a_turn_of_the_mode_knob_is_one_step_back() {
        // Three detents crossed in one turn of the knob. Each one moved the sound
        // as it was reached — that is the point of a stepped rotary — and each one
        // is a frame of the same act.
        let mut history = History::default();
        history.record(turn(3, 4));
        history.record(turn(4, 6));
        history.record(turn(6, 7));
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(turn(3, 7)),
            "the knob goes back to the position the hand took it from"
        );
        assert_eq!(
            walk(&mut history, Direction::Redo),
            Some(turn(3, 7)),
            "and comes to the position it was let go on"
        );

        // A turn out and a turn back: every detent was real, and there is nothing
        // there for Ctrl-Z to take back.
        let mut home = History::default();
        home.record(turn(7, 9));
        home.record(turn(9, 7));
        assert!(
            !home.can_undo(),
            "a knob wound out and back to itself leaves no step behind"
        );
    }

    #[test]
    fn a_run_of_writes_folds_onto_its_own_dial_and_a_click_stands_alone() {
        let mut history = History::default();
        // Two wheel notches on the bass dial: one act.
        history.record(dial(Dial::Bass, 0.5, 0.55));
        history.record(dial(Dial::Bass, 0.55, 0.6));
        // The treble in between: a different control, so a different act even
        // though the numbers are the same shape.
        history.record(dial(Dial::Treble, 0.5, 0.45));
        // And back to the bass. The run that folded at the tip has ended, so this
        // is the operator's second act on that dial and takes back on its own.
        history.record(dial(Dial::Bass, 0.6, 0.7));
        // Two clicks on the output-level selector, which has positions and no
        // travel.
        history.record(click(Switch::OutputLevel, 0, 1));
        history.record(click(Switch::OutputLevel, 1, 2));

        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(click(Switch::OutputLevel, 1, 2)),
            "the second click first, and not folded into the first"
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(click(Switch::OutputLevel, 0, 1)),
            "two clicks on one switch are two steps back"
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(dial(Dial::Bass, 0.6, 0.7))
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(dial(Dial::Treble, 0.5, 0.45))
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(dial(Dial::Bass, 0.5, 0.6)),
            "both notches together, from the first of them"
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            None,
            "and no further back than that"
        );
    }

    #[test]
    fn a_step_names_the_control_and_where_it_left_it() {
        // The words the control prints beside itself, which are the words the
        // operator just watched move.
        assert_eq!(dial(Dial::Intensity, 0.0, 0.42).label(), "INTENSITY 42%");
        assert_eq!(click(Switch::Echo, 0, 1).label(), "ECHO SWITCH Echo");
        assert_eq!(click(Switch::OutputLevel, 2, 0).label(), "OUTPUT LEVEL H");
        assert_eq!(turn(0, 6).label(), "MODE 7");
        // The repeat rate is the one dial whose readout is not a percentage, and
        // its label is the same caption with the milliseconds the panel prints.
        assert_eq!(
            dial(Dial::RepeatRate, 0.0, 0.5).label(),
            format!("REPEAT RATE {}", Dial::RepeatRate.readout(0.5))
        );
        // A position the panel does not have — from a settings file, say, at
        // either end of the integers — is still a step, and still says which
        // control it belongs to.
        assert_eq!(turn(0, 40).label(), "MODE ?");
        assert_eq!(click(Switch::Echo, 0, -2).label(), "ECHO SWITCH ?");

        // The number the stack folds on: the dials as they are declared, the
        // switches counted after them, and no number at all for a click.
        assert_eq!(
            dial(Dial::RepeatRate, 0.0, 1.0)
                .gesture()
                .map(|(_, c, _)| c),
            Some(0)
        );
        assert_eq!(
            dial(Dial::ReverbVolume, 0.0, 1.0)
                .gesture()
                .map(|(_, c, _)| c),
            Some((Dial::ALL.len() - 1) as u64)
        );
        assert_eq!(
            turn(0, 1).gesture().map(|(_, c, _)| c),
            Some(Dial::ALL.len() as u64),
            "the Mode knob stands after every dial, so a turn never folds onto one"
        );
        assert_eq!(
            click(Switch::Echo, 0, 1).gesture(),
            None,
            "a toggle has no travel to fold"
        );
        assert_eq!(click(Switch::OutputLevel, 0, 1).gesture(), None);
    }

    /// The pair as the panel places it, so the test argues about the same numbers
    /// the drawing does.
    fn arrows(w: f32, fit: f32, y_title: f32) -> Pair {
        Pair {
            at: [w / 2.0 - 26.0 * fit - 58.0, y_title],
            pitch: 26.0,
            size: 20.0,
            touch: 12.0,
            ink: Ink::default(),
        }
    }

    #[test]
    fn the_arrows_stand_beside_the_cog_the_panel_has() {
        // This panel's top-right corner belongs to the cog: it is drawn on the
        // title's line at `w/2 − 26·fit`, and it is the one control here that only
        // exists in a standalone build, while the arrows are drawn in both. So the
        // pair counts back from the cog's plate, and the numbers it counts are the
        // ones this test re-states — the cog's own ±16 box, the pair's twelve of
        // touch box, the twenty-six between the two arrows, and four of air — at
        // every size the window can be resized to, the smallest of them first.
        for (width, height) in [(620.0f32, 400.0), (900.0, 520.0), (2_000.0, 1_200.0)] {
            let layout = Layout::new(width, height);
            let fit = layout.fit;
            let y_title = height / 2.0 - 26.0 * fit;
            let cog_x = width / 2.0 - 26.0 * fit;
            let arrows = arrows(width, fit, y_title);
            // Clear of the cog's plate and of the box a press is accepted over, so
            // a pointer aimed at the one never asks for the other.
            assert!(
                arrows.redo()[0] + arrows.touch <= cog_x - 16.0,
                "the redo's box reaches the cog at {width} x {height}: it ends at {}, \
                 the cog's box starts at {}",
                arrows.redo()[0] + arrows.touch,
                cog_x - 16.0
            );
            // Inside the window with its box, both ways: a target hanging off the
            // edge is a target the pointer leaves.
            assert!(
                arrows.redo()[0] + arrows.touch <= width / 2.0,
                "the redo's box leaves the window at {width} x {height}"
            );
            assert!(
                arrows.at[0] - arrows.touch > -width / 2.0,
                "the undo's box leaves the window at {width} x {height}"
            );
            // Above the first row's hit box, which is as high as the controls reach
            // and the only hit box near the line: the pair answers a pointer aimed
            // at the corner, and nothing down the panel may answer it too.
            let row_top = layout.row_y(0) + 11.0 * fit;
            assert!(
                arrows.at[1] - arrows.touch > row_top,
                "the arrows reach down into the first row at {width} x {height}: their \
                 floor is {}, the row's box tops out at {}",
                arrows.at[1] - arrows.touch,
                row_top
            );
            // And clear of the title and its subtitle, the only other things on the
            // line. Measured with the metric this crate's other geometry tests
            // state — seven pixels to a twelve-pixel glyph — scaled to the size
            // each of them is printed at.
            let glyph = |size: f32| 7.0 * (size / 12.0) * fit;
            let margin = -width / 2.0 + 22.0 * fit;
            let title = margin + "NICE BRAIN LAG MULTI".len() as f32 * glyph(21.0);
            let subtitle =
                margin + "MODELLED ON THE ROLAND RE-201 SPACE ECHO".len() as f32 * glyph(12.0);
            assert!(
                arrows.at[0] - arrows.touch > title.max(subtitle) + 16.0 * fit,
                "the arrows stand on the title at {width} x {height}: it ends at {title}, \
                 the subtitle at {subtitle}, the undo's box starts at {}",
                arrows.at[0] - arrows.touch
            );
        }
    }
}
