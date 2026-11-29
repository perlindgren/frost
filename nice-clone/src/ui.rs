use crate::dsp::Oversampling;
use crate::{CloneParams, CloneSharedState};
use crossbeam::atomic::AtomicCell;
use frost::{Color, Context, Process, Scene, SceneNode, Shape};
use nice_common::chord::Chords;
use nice_common::dropdown::{Placement, draw_dropdown};
use nice_common::history::buttons::{Ink, Pair};
use nice_common::history::{Command, Direction, History};
use nice_common::knob;
use nice_common::meter::PeakMeter;
use nice_plug::context::gui::GuiContext;
use std::sync::Arc;
use std::sync::atomic::Ordering;

#[cfg(feature = "standalone")]
use crate::settings::{ClonePreferences, Settings};
#[cfg(feature = "standalone")]
use nice_common::ui::{AudioPanel, Event};

const TEXT_WEIGHT: f32 = 700.0;

const METER_LIVE_MS: u64 = 250;

const KNOB_TRAVEL: f32 = knob::TRAVEL;
const KNOB_TRAVEL_FINE: f32 = knob::TRAVEL_FINE;

/// The row of three dials: the line they are centred on, the pitch from one
/// centre to the next and the radius they are drawn at, all in scaled units.
/// The corner the two arrows stand in is measured against the row, so these are
/// spelled once here rather than twice.
const KNOB_LINE: f32 = 5.0;
const KNOB_COLUMN: f32 = 190.0;
const KNOB_RADIUS: f32 = 43.0;

/// The settings cog: how far in from the window's corner it stands, and how
/// wide a grab around it answers a press.
const COG_INSET: f32 = 30.0;
const COG_GRAB: f32 = 20.0;

/// The two arrows, in pixels that do not scale with the window, as the cog's
/// plate does not: the pair stays a twenty-four pixel target however big the
/// panel is drawn.
const ARROW_PITCH: f32 = 26.0;
const ARROW_SIZE: f32 = 20.0;
const ARROW_TOUCH: f32 = 12.0;
/// The clear air the pair keeps between its own click box and the cog's grab,
/// so a press aimed at either answers the one it landed on and not both.
const ARROW_GAP: f32 = 8.0;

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

const GREEN: Color = rgb(103, 237, 175);

const TEXT: Color = rgb(235, 230, 241);
const MUTED: Color = rgb(150, 142, 166);

/// How the panel scales with its window. Everything drawn on the panel is
/// measured in these units except the two arrows, whose target has to stay a
/// size a hand can hit whatever the window was dragged to.
fn fit(w: f32, h: f32) -> f32 {
    (w / 860.0).min(h / 440.0).clamp(0.45, 1.5)
}

/// The window's own tools, which stand in its top-right corner: the settings
/// cog, and the two arrows beside it. Placed in one place so that the drawing
/// and the test guarding the corner argue about the same numbers.
struct Chrome {
    /// The cog, inset from the corner the panel keeps for it.
    cog: [f32; 2],
    /// The undo and redo pair, to the left of the cog's grab and on its line,
    /// so the three read as one group of window tools.
    arrows: Pair,
}

fn chrome(w: f32, h: f32) -> Chrome {
    let fit = fit(w, h);
    let cog = [w / 2.0 - COG_INSET * fit, h / 2.0 - COG_INSET * fit];
    Chrome {
        cog,
        arrows: Pair {
            at: [
                cog[0] - COG_GRAB * fit - ARROW_PITCH - ARROW_TOUCH - ARROW_GAP,
                cog[1],
            ],
            pitch: ARROW_PITCH,
            size: ARROW_SIZE,
            touch: ARROW_TOUCH,
            ink: Ink {
                // The depth this panel's text and plates are drawn at, so the
                // arrows sit with the chrome they belong to and under the
                // oversampling menu, which owns the pointer while it is open.
                z: 0.5,
                ..Default::default()
            },
        },
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Knob {
    Gain,
    Treble,
    Output,
}
impl Knob {
    const ALL: [Self; 3] = [Self::Gain, Self::Treble, Self::Output];
    fn label(self) -> &'static str {
        match self {
            Self::Gain => "GAIN",
            Self::Treble => "TREBLE",
            Self::Output => "OUTPUT",
        }
    }
    fn param(self, params: &CloneParams) -> &nice_plug::prelude::FloatParam {
        match self {
            Self::Gain => &params.gain,
            Self::Treble => &params.treble,
            Self::Output => &params.output,
        }
    }
    fn cell(self, shared: &CloneSharedState) -> &AtomicCell<f32> {
        match self {
            Self::Gain => &shared.gain,
            Self::Treble => &shared.treble,
            Self::Output => &shared.output,
        }
    }
    fn readout(self, value: f32) -> String {
        format!("{:.0}%", value * 100.0)
    }
}

/// One thing the operator did to one control, in the two values that describe
/// it: what the control held before, and what it holds now.
///
/// Both are carried and neither is looked up at replay time, because the world
/// the step returns to has moved on by then — a step can be walked a hundred
/// frames later, or after automation has touched the same parameter, and a step
/// that had to ask what used to be there would find out too late that nothing
/// remembers. That is the rule [`nice_common::history`] is built on; what lives
/// here is only this panel's vocabulary and the one difference between its two
/// kinds of act.
///
/// A dial is a continuous thing — a drag is one act however many frames the
/// pointer took, and a run of wheel notches is one act too — so a [`Step::Turn`]
/// names the act it belongs to and the stack folds its frames into one step to
/// take back. The oversampling choice has positions and no travel: every pick
/// from the list is an act of its own, and every step back walks one pick, which
/// is why [`Step::Rate`] names nothing.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Step {
    /// A dial, at the two positions the act ran between.
    Turn { kind: Knob, from: f32, to: f32 },
    /// One pick from the oversampling list.
    Rate {
        from: Oversampling,
        to: Oversampling,
    },
}

impl Step {
    /// Which number the stack folds one dial's writes onto: the dial's place in
    /// `Knob::ALL`, looked up in one place so the number cannot drift from the
    /// dial it names.
    ///
    /// The oversampling choice takes no part here, and that is why there is no
    /// step in the signature to take a number from: [`Step::gesture`] gives a
    /// pick no number at all, and a number invented for one would either name an
    /// act-group nothing folds on or borrow a dial's, letting a pick be folded
    /// into a turn.
    fn column(kind: Knob) -> u64 {
        Knob::ALL.iter().position(|one| *one == kind).unwrap_or(0) as u64
    }
}

impl Command for Step {
    fn label(&self) -> String {
        match self {
            // The words the dial itself prints: its caption and its readout.
            Step::Turn { kind, to, .. } => format!("{} {}", kind.label(), kind.readout(*to)),
            // The word the chip prints, and the rate it prints beside it.
            Step::Rate { to, .. } => format!("OVERSAMPLING {}", to.label()),
        }
    }

    fn gesture(&self) -> Option<(u8, u64, u64)> {
        match self {
            Step::Turn { kind, .. } => Some((0, Self::column(*kind), 0)),
            Step::Rate { .. } => None,
        }
    }

    fn fold(&mut self, later: &Self) {
        match (self, later) {
            (Step::Turn { to, .. }, Step::Turn { to: last, .. }) => *to = *last,
            (Step::Rate { to, .. }, Step::Rate { to: last, .. }) => *to = *last,
            _ => {}
        }
    }

    fn is_void(&self) -> bool {
        match self {
            Step::Turn { from, to, .. } => from == to,
            Step::Rate { from, to } => from == to,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Hover {
    Knob(Knob),
    Cog,
    Oversampling,
}

#[derive(Clone, Copy)]
enum Drag {
    Knob(Knob),
}

pub struct CloneUi {
    shared: Arc<CloneSharedState>,
    font: Arc<[u8]>,
    icon_font: Arc<[u8]>,
    params: Option<Arc<CloneParams>>,
    context: Option<GuiContext>,
    input_meter: PeakMeter,
    output_meter: PeakMeter,
    was_down: bool,
    replay_pointer: nice_common::chord::ReplayPointer,
    drag: Option<Drag>,
    drag_anchor: f32,
    drag_start: f32,
    armed: Option<Hover>,
    oversampling_open: bool,
    oversampling_scroll: f32,
    oversampling_dragging: bool,
    settings_page: bool,
    /// What this window can take back. The stack belongs to the window and not
    /// to the plugin, because it is the hand at this window's controls that is
    /// being undone: two instances of this panel on the same parameters each
    /// undo their own work, and neither is surprised by the other.
    history: History<Step>,
    /// The chord this panel's window heard, parked there by the event thread.
    /// The box lives with the window rather than with the view, so a panel
    /// rebuilt for the same window starts listening where its operator has
    /// already been pressing.
    chords: Arc<Chords>,
    /// Whether what is being written right now came out of the history rather
    /// than out of the operator's hand. Recording is off while it is set, which
    /// is the whole of what keeps an undo from recording itself and then
    /// offering the undo of the undo as a step.
    replaying: bool,
    #[cfg(feature = "standalone")]
    message: String,
    #[cfg(feature = "standalone")]
    pressed: bool,
    #[cfg(feature = "standalone")]
    applied: Settings,
    #[cfg(feature = "standalone")]
    panel: Option<AudioPanel<ClonePreferences>>,
}

impl CloneUi {
    pub fn new(shared: Arc<CloneSharedState>, font: Arc<[u8]>) -> Self {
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
            armed: None,
            oversampling_open: false,
            oversampling_scroll: 0.0,
            oversampling_dragging: false,
            settings_page: false,
            history: Default::default(),
            chords: Arc::new(Chords::new()),
            replaying: false,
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

    pub fn set_params(&mut self, params: Arc<CloneParams>) {
        self.params = Some(params);
    }

    /// Receives the box the window parks its `Ctrl-Z` in. The panel cannot hear
    /// the chord itself — the events come to the window, and this end only ever
    /// sees a frame — so the window hands over the mailbox and the panel reads
    /// it once a frame, at the top.
    pub fn set_chords(&mut self, chords: Arc<Chords>) {
        self.chords = chords;
    }

    pub fn set_gui_context(&mut self, context: GuiContext) {
        self.context = Some(context);
    }

    fn text(&self, ctx: &mut Context, x: f32, y: f32, text: String, size: f32, color: Color) {
        ctx.text(x, y, &self.font, text, size, TEXT_WEIGHT, color, 0.5);
    }

    fn knob_value(&self, params: &CloneParams, knob: Knob) -> f32 {
        if crate::STANDALONE_MODE.load(Ordering::Relaxed) {
            knob.cell(&self.shared).load()
        } else {
            knob.param(params).value()
        }
    }

    fn oversampling(&self, params: &CloneParams) -> Oversampling {
        Oversampling::from_index(if crate::STANDALONE_MODE.load(Ordering::Relaxed) {
            self.shared.oversampling.load()
        } else {
            params.oversampling.value()
        })
    }

    /// The oversampling write, and the step it is worth: the rate the chip held
    /// before the pick, read first, and the rate that was actually stored.
    fn set_oversampling(&mut self, params: &CloneParams, mode: Oversampling) {
        let from = self.oversampling(params);
        if let Some(context) = &self.context {
            let setter = context.param_setter();
            setter.begin_set_parameter(&params.oversampling);
            setter.set_parameter(&params.oversampling, mode.index());
            setter.end_set_parameter(&params.oversampling);
        }
        self.shared.oversampling.store(mode.index());
        self.record(Step::Rate { from, to: mode });
        self.save_preferences();
    }

    fn save_preferences(&mut self) {
        #[cfg(feature = "standalone")]
        if crate::STANDALONE_MODE.load(Ordering::Relaxed) {
            let shared = &self.shared;
            let mut settings = Settings::load().0;
            settings.gain = Some(shared.gain.load());
            settings.treble = Some(shared.treble.load());
            settings.output = Some(shared.output.load());
            settings.oversampling =
                Some(Oversampling::from_index(shared.oversampling.load()).factor() as u32);
            if let Err(error) = settings.save() {
                self.message = error;
            }
        }
    }

    /// Device-independent settings are available inside a plugin host too.
    fn draw_plugin_settings(&mut self, ctx: &mut Context) {
        let Some(params) = self.params.clone() else {
            return;
        };
        let (w, h) = ctx.size();
        let fit = fit(w, h);
        let mouse = ctx.mouse_position();
        let down = ctx.mouse_button_down(frost::MouseButton::Left);
        let pressed = down && !self.was_down;
        self.was_down = down;
        let was_open = self.oversampling_open;
        let at = [60.0 * fit, 25.0 * fit];
        let half = [80.0 * fit, 16.0 * fit];
        let inside = |at: [f32; 2], half: [f32; 2]| {
            mouse
                .is_some_and(|p| (p[0] - at[0]).abs() <= half[0] && (p[1] - at[1]).abs() <= half[1])
        };
        self.text(
            ctx,
            0.0,
            h / 2.0 - 45.0 * fit,
            "NICE CLONE SETTINGS".into(),
            23.0 * fit,
            TEXT,
        );
        self.text(
            ctx,
            -100.0 * fit,
            at[1],
            "Oversampling".into(),
            14.0 * fit,
            MUTED,
        );
        ctx.rectangle(at[0], at[1], half[0], half[1], knob::PANEL, 0.48);
        self.text(
            ctx,
            at[0],
            at[1],
            format!("{} ▾", self.oversampling(&params).label()),
            16.0 * fit,
            knob::AMBER,
        );
        self.text(
            ctx,
            0.0,
            -30.0 * fit,
            "Lower rates use less CPU; higher rates reduce aliasing.".into(),
            12.0 * fit,
            MUTED,
        );
        let back = [0.0, -h / 2.0 + 40.0 * fit];
        ctx.rectangle(back[0], back[1], 55.0 * fit, 16.0 * fit, knob::PANEL, 0.48);
        self.text(ctx, back[0], back[1], "BACK".into(), 14.0 * fit, TEXT);
        if pressed && !was_open {
            if inside(at, half) {
                self.oversampling_open = true;
            }
            if inside(back, [55.0 * fit, 16.0 * fit]) {
                self.settings_page = false;
            }
        }
        if self.oversampling_open {
            let items: Vec<_> = Oversampling::ALL
                .iter()
                .map(|mode| (mode.label().to_owned(), mode.index().to_string()))
                .collect();
            let response = draw_dropdown(
                ctx,
                &self.font,
                [w, h],
                fit,
                Placement::Row(at, half),
                0.9,
                pressed && was_open,
                &items,
                self.oversampling(&params).index() as usize,
                "",
                "Oversampling",
                false,
                &mut self.oversampling_scroll,
                &mut self.oversampling_dragging,
            );
            if let Some(index) = response.picked {
                self.set_oversampling(&params, Oversampling::ALL[index]);
                self.oversampling_open = false;
            } else if pressed && was_open && !response.consumed {
                self.oversampling_open = false;
            }
        }
        if ctx.key_down(frost::KeyCode::Escape) {
            if was_open {
                self.oversampling_open = false;
            } else {
                self.settings_page = false;
            }
        }
    }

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

pub fn static_scene() -> Scene {
    Scene {
        root: SceneNode {
            shape: Some(Shape::Background { color: BG }),
            ..Default::default()
        },
        ..Default::default()
    }
}

impl CloneUi {
    /// The dial write itself: the host's door where there is one, and the shared
    /// cell in every build, because in standalone the cell *is* the sound. The
    /// value is taken through the parameter's own range on the way in, and the
    /// answer is what was actually written — a step has to be written down as a
    /// value the dial can hold, not as the one the pointer asked for.
    fn write_knob(&self, params: &CloneParams, kind: Knob, value: f32) -> f32 {
        let range = kind.param(params).range();
        let value = range.unnormalize(range.normalize(value).clamp(0.0, 1.0));
        if let Some(context) = &self.context {
            context
                .param_setter()
                .set_parameter(kind.param(params), value);
        }
        kind.cell(&self.shared).store(value);
        value
    }

    /// A dial moved by anything but a drag in progress: a wheel notch, or the
    /// history putting a value back. The gesture is opened and closed around the
    /// one write, so a host hears it as the single act it is, and the step is
    /// written from the value the dial held before it.
    fn set_knob(&mut self, params: &CloneParams, kind: Knob, value: f32) {
        let from = self.knob_value(params, kind);
        let param = kind.param(params);
        if let Some(context) = &self.context {
            context.param_setter().begin_set_parameter(param);
        }
        let to = self.write_knob(params, kind, value);
        if let Some(context) = &self.context {
            context.param_setter().end_set_parameter(param);
        }
        self.record(Step::Turn { kind, from, to });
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
    fn cancel_drag(&mut self, params: &CloneParams) {
        if let Some(drag) = self.drag.take()
            && let Some(context) = &self.context
        {
            match drag {
                Drag::Knob(kind) => context.param_setter().end_set_parameter(kind.param(params)),
            }
        }
        self.armed = None;
        self.replay_pointer.cancel();
        self.history.break_gesture();
    }

    /// Walk one step of the history, whichever way was asked for.
    ///
    /// The tip is read, run, and only then is the stack told to move: a walk with
    /// nothing on the tip has not happened, and a stack that moved anyway would
    /// leave the operator standing one step away from the picture in front of
    /// them. Running a step means the same doors the operator's own hand uses,
    /// with recording off for the duration, so that a host hears a write as a
    /// write and the walk does not write itself down.
    fn apply_history(&mut self, params: &CloneParams, direction: Direction) {
        let had_drag = self.drag.is_some();
        self.cancel_drag(params);
        let Some(step) = (match direction {
            Direction::Undo => self.history.undo(),
            Direction::Redo => self.history.redo(),
        })
        .copied() else {
            if had_drag {
                self.save_preferences();
            }
            return;
        };
        self.replaying = true;
        match (step, direction) {
            (Step::Turn { kind, from, .. }, Direction::Undo) => self.set_knob(params, kind, from),
            (Step::Turn { kind, to, .. }, Direction::Redo) => self.set_knob(params, kind, to),
            (Step::Rate { from, .. }, Direction::Undo) => self.set_oversampling(params, from),
            (Step::Rate { to, .. }, Direction::Redo) => self.set_oversampling(params, to),
        }
        self.replaying = false;
        self.history.commit(direction);
    }
}

impl Process for CloneUi {
    fn process(&mut self, ctx: &mut Context, _dt: f32) {
        #[cfg(feature = "standalone")]
        if let Some(error) = crate::standalone::control::take_error() {
            self.message = error;
            self.applied = Settings::default();
            self.panel = None;
        }
        if self.settings_page {
            // The page owns the whole frame, and so it owns both asks: a step
            // taken while the operator was choosing something else would arrive
            // as news when the page closed.
            self.chords.clear();
            #[cfg(feature = "standalone")]
            if crate::STANDALONE_MODE.load(Ordering::Relaxed) {
                self.draw_settings_page(ctx);
                return;
            }
            self.draw_plugin_settings(ctx);
            return;
        }
        let Some(params) = self.params.clone() else {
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
        let (w, h) = ctx.size();
        let fit = fit(w, h);
        let radius = KNOB_RADIUS * fit;
        let x = |i: usize| (i as f32 - 1.0) * KNOB_COLUMN * fit;
        let y = KNOB_LINE * fit;
        let Chrome {
            cog: cog_at,
            arrows,
        } = chrome(w, h);
        let oversampling_at = [80.0 * fit, h / 2.0 - 85.0 * fit];
        let oversampling_half = [60.0 * fit, 15.0 * fit];
        let menu_was_open = self.oversampling_open;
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
        // An arrow gets the first claim on a press, before anything is asked what
        // the pointer is on: the pair stands where nothing else is clickable, and
        // a step taken here must not also grab whatever the corner grows next to
        // it. The menu owns the pointer while it is open, so it answers nothing
        // then either.
        if pressed
            && !menu_was_open
            && let Some(at) = mouse
            && let Some(direction) = arrows.press(&self.history, at)
        {
            // Asked for, not done: the walk runs at the top of the next frame,
            // through the same door the chord uses.
            self.chords.note(direction);
        }
        let mut hover = None;
        if let Some(at) = mouse
            && !menu_was_open
        {
            for (i, kind) in Knob::ALL.iter().enumerate() {
                if knob::contains([x(i), y], radius, at) {
                    hover = Some(Hover::Knob(*kind));
                }
            }
            if (at[0] - cog_at[0]).abs() < COG_GRAB * fit
                && (at[1] - cog_at[1]).abs() < COG_GRAB * fit
            {
                hover = Some(Hover::Cog);
            }
        }
        if !menu_was_open
            && mouse.is_some_and(|at| {
                (at[0] - oversampling_at[0]).abs() <= oversampling_half[0]
                    && (at[1] - oversampling_at[1]).abs() <= oversampling_half[1]
            })
        {
            hover = Some(Hover::Oversampling);
        }
        if pressed {
            self.armed = hover;
            if let (Some(Hover::Knob(kind)), Some([_, my])) = (hover, mouse) {
                if let Some(context) = &self.context {
                    context
                        .param_setter()
                        .begin_set_parameter(kind.param(&params));
                }
                self.drag = Some(Drag::Knob(kind));
                self.drag_anchor = my;
                self.drag_start = self.knob_value(&params, kind);
            }
        }
        if let (Some(Drag::Knob(kind)), Some([_, my])) = (self.drag, mouse) {
            let range = kind.param(&params).range();
            let travel = if fine { KNOB_TRAVEL_FINE } else { KNOB_TRAVEL };
            let t = (range.normalize(self.drag_start) + (my - self.drag_anchor) / travel)
                .clamp(0.0, 1.0);
            // The frame's write, and the step it is a frame of. `from` is the
            // value this frame found, not the one the press found: folding only
            // ever moves `to`, so the step the stack is left holding still runs
            // from where the hand grabbed — and the frame that walks the dial
            // back to that number arrives with two different values, folds, and
            // leaves a void tip for the stack to take out. Spelled from the
            // grab instead, that last frame would be void on arrival, be
            // dropped before it could fold, and leave behind a step for a drag
            // that had changed nothing.
            let from = self.knob_value(&params, kind);
            let to = self.write_knob(&params, kind, range.unnormalize(t));
            self.record(Step::Turn { kind, from, to });
        }
        if released {
            self.history.break_gesture();
            if let Some(Drag::Knob(kind)) = self.drag.take() {
                if let Some(context) = &self.context {
                    context
                        .param_setter()
                        .end_set_parameter(kind.param(&params));
                }
                self.save_preferences();
            }
            let clicked = self.armed.take().filter(|armed| Some(*armed) == hover);
            if clicked == Some(Hover::Oversampling) {
                self.oversampling_open = true;
            }
            if clicked == Some(Hover::Cog) {
                self.settings_page = true;
                self.oversampling_open = false;
                #[cfg(feature = "standalone")]
                {
                    self.panel = None;
                    self.pressed = false;
                }
            }
            self.history.break_gesture();
        }
        let wheel = if replayed { 0.0 } else { ctx.mouse_wheel() };
        if self.drag.is_none()
            && wheel != 0.0
            && let Some(Hover::Knob(kind)) = hover
        {
            let range = kind.param(&params).range();
            let t = (range.normalize(self.knob_value(&params, kind))
                + wheel / if fine { 400.0 } else { 100.0 })
            .clamp(0.0, 1.0);
            // A notch goes through the same door as a click and as the history,
            // each one written from the value the last left behind. The stack is
            // what knows a run of them on one dial was one act.
            self.set_knob(&params, kind, range.unnormalize(t));
        }
        self.was_down = down;
        self.text(
            ctx,
            0.0,
            h / 2.0 - 44.0 * fit,
            "NICE CLONE".into(),
            25.0 * fit,
            TEXT,
        );
        self.text(
            ctx,
            0.0,
            -h / 2.0 + 28.0 * fit,
            "GERMANIUM OVERDRIVE".into(),
            12.0 * fit,
            MUTED,
        );
        ctx.text(
            cog_at[0],
            cog_at[1],
            &self.icon_font,
            nice_common::fonts::ICON_SETTINGS,
            20.0 * fit,
            TEXT_WEIGHT,
            TEXT,
            0.5,
        );
        self.text(
            ctx,
            -70.0 * fit,
            oversampling_at[1],
            "OVERSAMPLING".into(),
            12.0 * fit,
            MUTED,
        );
        ctx.rectangle(
            oversampling_at[0],
            oversampling_at[1],
            oversampling_half[0],
            oversampling_half[1],
            knob::PANEL,
            0.48,
        );
        self.text(
            ctx,
            oversampling_at[0],
            oversampling_at[1],
            format!("{} ▾", self.oversampling(&params).label()),
            14.0 * fit,
            if hover == Some(Hover::Oversampling) || self.oversampling_open {
                knob::AMBER
            } else {
                TEXT
            },
        );
        for (i, kind) in Knob::ALL.iter().enumerate() {
            let value = self.knob_value(&params, *kind);
            let touched = hover == Some(Hover::Knob(*kind))
                || matches!(self.drag, Some(Drag::Knob(k)) if k == *kind);
            knob::draw(
                ctx,
                &self.font,
                [x(i), y],
                radius,
                kind.param(&params).range().normalize(value),
                touched,
                kind.label(),
                kind.readout(value),
                fit,
            );
        }
        let now = crate::now_ms();
        let live =
            now.saturating_sub(self.shared.meter_updated.load(Ordering::Relaxed)) < METER_LIVE_MS;
        let db = |v: f32| {
            if live && v > 1e-7 {
                20.0 * v.log10()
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
        let meter_y = -h / 2.0 + 77.0 * fit;
        self.input_meter.draw(
            ctx,
            &self.font,
            [-190.0 * fit, meter_y],
            120.0 * fit,
            fit,
            GREEN,
        );
        self.output_meter.draw(
            ctx,
            &self.font,
            [190.0 * fit, meter_y],
            120.0 * fit,
            fit,
            GREEN,
        );
        self.text(
            ctx,
            -190.0 * fit,
            meter_y + 18.0 * fit,
            "INPUT".into(),
            11.0 * fit,
            MUTED,
        );
        self.text(
            ctx,
            190.0 * fit,
            meter_y + 18.0 * fit,
            "OUTPUT".into(),
            11.0 * fit,
            MUTED,
        );
        // The two arrows, last of the panel's own chrome: what the keyboard does
        // with a chord, this panel also offers to the pointer, so that a player
        // who wound the gain too far has a thing to point at. They stand beside
        // the cog rather than in the corner over it, because the cog owns that
        // corner in both builds and its grab reaches up past the title's line;
        // `the_arrows_stand_clear_of_the_cog_that_owns_the_corner` keeps the
        // clearance. Only the oversampling menu comes over them, and it is the one
        // thing here that takes the pointer for itself.
        arrows.draw(ctx, &self.icon_font, &self.history, mouse);
        // Shared selector draws last and owns all pointer/wheel input while open.
        if self.oversampling_open {
            let items: Vec<_> = Oversampling::ALL
                .iter()
                .map(|mode| (mode.label().to_owned(), mode.index().to_string()))
                .collect();
            let response = draw_dropdown(
                ctx,
                &self.font,
                [w, h],
                fit,
                Placement::Row(oversampling_at, oversampling_half),
                0.9,
                pressed,
                &items,
                self.oversampling(&params).index() as usize,
                "",
                "Oversampling",
                false,
                &mut self.oversampling_scroll,
                &mut self.oversampling_dragging,
            );
            if let Some(index) = response.picked {
                self.set_oversampling(&params, Oversampling::ALL[index]);
                self.oversampling_open = false;
            } else if (pressed && !response.consumed) || ctx.key_down(frost::KeyCode::Escape) {
                self.oversampling_open = false;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The margin `knob::contains` gives a round target beyond its drawn edge.
    /// The panel asks for a dial at its drawn radius, so this is the row's real
    /// reach — and it belongs to the hit test, which is why it lives here and
    /// not with the panel's own numbers.
    const KNOB_MARGIN: f32 = 4.0;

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

    /// A dial moved from one position to another, spelled shortly, because these
    /// tests name a great many of them.
    fn turn(kind: Knob, from: f32, to: f32) -> Step {
        Step::Turn { kind, from, to }
    }

    /// A pick from the oversampling list, likewise.
    fn rate(from: Oversampling, to: Oversampling) -> Step {
        Step::Rate { from, to }
    }

    #[test]
    fn undo_cancels_the_active_drag_until_the_pointer_is_released() {
        use super::*;
        let plugin = crate::ClonePlugin::default();
        let mut ui = CloneUi::new(plugin.shared.clone(), std::sync::Arc::from([]));
        ui.drag = Some(Drag::Knob(Knob::ALL[0]));
        ui.history.record(Step::Turn {
            kind: Knob::ALL[0],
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
    fn one_drag_across_a_dial_is_one_step_back() {
        // The frames of one drag on the gain. The panel wrote the parameter on
        // every one of them, because that is what a continuous control means:
        // the value moved three times and the operator moved the dial once.
        let mut history = History::default();
        history.record(turn(Knob::Gain, 0.5, 0.58));
        history.record(turn(Knob::Gain, 0.58, 0.63));
        history.record(turn(Knob::Gain, 0.63, 0.72));
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(turn(Knob::Gain, 0.5, 0.72)),
            "one step back, to where the drag picked the dial up"
        );
        assert!(
            !history.can_undo(),
            "the three frames are one step, and nothing lies beneath them"
        );
        assert_eq!(
            walk(&mut history, Direction::Redo),
            Some(turn(Knob::Gain, 0.5, 0.72)),
            "and one step on puts it down where the drag left it"
        );
        assert!(
            !history.can_redo(),
            "the tip is back at the last value the drag wrote"
        );
    }

    #[test]
    fn a_slip_leaves_the_step_before_it_alone() {
        let mut history = History::default();
        history.record(turn(Knob::Treble, 0.25, 0.4));
        // The pointer went down on the output dial, wobbled, and came up on the
        // value it found. The panel cannot know at the time that the hand moved
        // and came back, so it writes what the hand asked for; the stack is what
        // knows the write was nothing.
        history.record(turn(Knob::Output, 0.5, 0.5));
        assert!(
            history.can_undo(),
            "a slip that emptied the stack would be a lost control"
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(turn(Knob::Treble, 0.25, 0.4)),
            "so the walk takes back the treble, not the wobble"
        );

        // A dial wound up and back down again within one drag: the frames were
        // real, and there is nothing there for the walk to take back.
        let mut home = History::default();
        home.record(turn(Knob::Output, 0.3, 0.55));
        home.record(turn(Knob::Output, 0.55, 0.3));
        assert!(
            !home.can_undo(),
            "a dial walked out and back to itself leaves no step behind"
        );
    }

    #[test]
    fn a_run_of_writes_folds_onto_its_own_dial_and_a_pick_stands_alone() {
        let mut history = History::default();
        // Two notches of the wheel on the output dial: one act.
        history.record(turn(Knob::Output, 0.5, 0.6));
        history.record(turn(Knob::Output, 0.6, 0.7));
        // The treble, in between: a different dial, so a different act even
        // though the numbers are the same shape.
        history.record(turn(Knob::Treble, 0.5, 0.45));
        // And back to the output. The run folded at the tip has ended, so this is
        // the operator's second act on that dial and takes back on its own.
        history.record(turn(Knob::Output, 0.7, 0.8));
        // Two picks from the oversampling list, which has rates and no travel.
        history.record(rate(Oversampling::X8, Oversampling::X4));
        history.record(rate(Oversampling::X4, Oversampling::X2));

        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(rate(Oversampling::X4, Oversampling::X2)),
            "the second pick first, and not folded into the first"
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(rate(Oversampling::X8, Oversampling::X4))
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(turn(Knob::Output, 0.7, 0.8))
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(turn(Knob::Treble, 0.5, 0.45))
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(turn(Knob::Output, 0.5, 0.7)),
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
        // The words off the panel: the caption a dial carries and the readout
        // under it, the caption the chip carries and the rate in its box.
        assert_eq!(turn(Knob::Gain, 0.0, 0.5).label(), "GAIN 50%");
        assert_eq!(turn(Knob::Treble, 0.5, 0.25).label(), "TREBLE 25%");
        assert_eq!(turn(Knob::Output, 0.25, 1.0).label(), "OUTPUT 100%");
        assert_eq!(
            rate(Oversampling::X8, Oversampling::X4).label(),
            "OVERSAMPLING 4×"
        );

        // The number the stack folds on: the three dials by their place in the
        // row, and no number at all for a rate.
        assert_eq!(
            turn(Knob::Gain, 0.0, 1.0).gesture().map(|(_, c, _)| c),
            Some(0)
        );
        assert_eq!(
            turn(Knob::Treble, 0.0, 1.0).gesture().map(|(_, c, _)| c),
            Some(1)
        );
        assert_eq!(
            turn(Knob::Output, 0.0, 1.0).gesture().map(|(_, c, _)| c),
            Some(2)
        );
        assert_eq!(rate(Oversampling::Off, Oversampling::X2).gesture(), None);
    }

    #[test]
    fn the_arrows_stand_clear_of_the_cog_that_owns_the_corner() {
        // The smallest window the panel can be resized to, the one it opens at,
        // and one wider still: the cog scales with the window and the pair does
        // not, so the gap between them is only real if it holds at all three.
        for (w, h) in [
            (crate::MIN_SIZE.width, crate::MIN_SIZE.height),
            (crate::DEFAULT_SIZE.width, crate::DEFAULT_SIZE.height),
            (1_600.0, 1_000.0),
        ] {
            let fit = fit(w, h);
            let Chrome { cog, arrows } = chrome(w, h);
            // The cog's grab is the corner's own: nothing of the pair's click box
            // reaches it, so a press aimed at either answers the one it landed on.
            assert!(
                arrows.redo()[0] + arrows.touch <= cog[0] - COG_GRAB * fit - ARROW_GAP,
                "the pair leans on the cog at {w} x {h}: its box ends at {}, the grab \
                 starts at {}",
                arrows.redo()[0] + arrows.touch,
                cog[0] - COG_GRAB * fit
            );
            // The output dial's grab is the nearest thing beside them, and the
            // pair stands over the row it belongs to.
            let dial_grab = (KNOB_COLUMN + KNOB_RADIUS) * fit + KNOB_MARGIN;
            assert!(
                arrows.at[0] - arrows.touch > dial_grab,
                "the pair reaches over the output dial at {w} x {h}: its box starts at \
                 {}, the dial's grab ends at {dial_grab}",
                arrows.at[0] - arrows.touch
            );
            let dial_top = (KNOB_LINE + KNOB_RADIUS) * fit + KNOB_MARGIN;
            assert!(
                arrows.at[1] - arrows.touch > dial_top,
                "the pair reaches into the dials at {w} x {h}: its floor is {}, the row's \
                 grab tops out at {dial_top}",
                arrows.at[1] - arrows.touch
            );
            // Clear of the title as well, which is centred on the panel and so
            // reaches furthest right of anything else on this line. Measured with
            // the metric the house measures an unshaped word with: seven pixels to
            // a glyph of twelve points.
            let title_end = "NICE CLONE".len() as f32 * 7.0 * (25.0 / 12.0) * fit / 2.0;
            assert!(
                arrows.at[0] - arrows.touch > title_end + 16.0,
                "the pair stands on the title at {w} x {h}: it ends at {title_end}, the \
                 undo's box starts at {}",
                arrows.at[0] - arrows.touch
            );
            // And inside the window, click box and all, at every size: a target
            // the pointer can leave is a target that answers nothing.
            assert!(
                arrows.redo()[0] + arrows.touch < w / 2.0,
                "the redo's box leaves the window at {w} x {h}"
            );
            assert!(
                arrows.at[0] - arrows.touch > -w / 2.0,
                "the undo's box leaves the window at {w} x {h}"
            );
        }
    }
}
