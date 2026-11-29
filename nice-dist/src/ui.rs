use crate::controls::Variant;
use crate::{DistParams, DistSharedState};
use crossbeam::atomic::AtomicCell;
use frost::{Color, Context, Process, Scene, SceneNode, Shape};
use nice_common::chord::Chords;
use nice_common::dropdown::{Placement, draw_dropdown};
use nice_common::history::buttons::{Ink, Pair};
use nice_common::history::{Command, Direction, History};
use nice_common::knob;
use nice_common::meter::PeakMeter;
use nice_common::oversample::Oversampling;
use nice_plug::context::gui::GuiContext;
use std::sync::Arc;
use std::sync::atomic::Ordering;

#[cfg(feature = "standalone")]
use crate::settings::{DistPreferences, Settings};
#[cfg(feature = "standalone")]
use nice_common::ui::{AudioPanel, Event};

const TEXT_WEIGHT: f32 = 700.0;

const METER_LIVE_MS: u64 = 250;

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

const GREEN: Color = rgb(103, 237, 175);

const TEXT: Color = rgb(235, 230, 241);
const MUTED: Color = rgb(150, 142, 166);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Knob {
    Drive,
    Tone,
    Output,
}
impl Knob {
    const ALL: [Self; 3] = [Self::Drive, Self::Tone, Self::Output];
    fn label(self, model: Variant) -> &'static str {
        if model == Variant::Clone {
            return match self {
                Self::Drive => "GAIN",
                Self::Tone => "TREBLE",
                Self::Output => "OUTPUT",
            };
        }
        if model == Variant::Cat {
            return match self {
                Self::Drive => "DISTORTION",
                Self::Tone => "FILTER",
                Self::Output => "VOLUME",
            };
        }
        match self {
            Self::Drive => "DRIVE",
            Self::Tone => "TONE",
            Self::Output => "LEVEL",
        }
    }
    fn param(self, params: &DistParams) -> &nice_plug::prelude::FloatParam {
        match self {
            Self::Drive => &params.drive,
            Self::Tone => &params.tone,
            Self::Output => &params.output,
        }
    }
    fn cell(self, shared: &DistSharedState) -> &AtomicCell<f32> {
        match self {
            Self::Drive => &shared.drive,
            Self::Tone => &shared.tone,
            Self::Output => &shared.output,
        }
    }
    fn readout(self, value: f32) -> String {
        format!("{:.0}%", value * 100.0)
    }
    /// The knob's place in the row, which is the number the history folds a run
    /// of writes on. Looked up in `ALL` rather than counted out again, so the
    /// number cannot drift from the control it names.
    fn column(self) -> u64 {
        Self::ALL.iter().position(|one| *one == self).unwrap_or(0) as u64
    }
    /// The word a step calls this control by. The caption a knob wears changes
    /// with the model — the same pot is TONE on a BS808 and FILTER on a CAT —
    /// so a step says which of the three it is in the words the TS models wear,
    /// which are the parameter's own names and stand whatever model is current
    /// when the step is walked. A step has no business reaching into the
    /// machine to ask which model that is.
    fn word(self) -> &'static str {
        self.label(Variant::Bs808)
    }
}

/// One thing the operator did to one control, in the two values that describe
/// it: what the control held before, and what it holds now.
///
/// Both are carried, and neither is looked up at replay time, because the world
/// the step returns to may have moved on: a step can be walked a hundred frames
/// later, after automation has touched the same parameter, or after the model
/// has been changed under it, and a step that had to ask what used to be there
/// would find out too late that nothing remembers. This is the rule
/// [`nice_common::history`] is built on; what lives here is only this panel's
/// vocabulary and the one difference between its two kinds of act.
///
/// A knob is a continuous thing — a drag is one act however many frames the
/// pointer took, and so is a run of wheel notches — so a [`Step::Turn`] names
/// the act it belongs to and the stack folds the frames of one act into one
/// step to take back. The model pill and the oversampling pill have positions
/// and no travel: every click is an act of its own, and every step back walks
/// one position, which is why the other two variants name nothing.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Step {
    Turn { knob: Knob, from: f32, to: f32 },
    Model { from: i32, to: i32 },
    Quality { from: i32, to: i32 },
}

impl Command for Step {
    fn label(&self) -> String {
        match self {
            Step::Turn { knob, to, .. } => format!("{} {}", knob.word(), knob.readout(*to)),
            // The two pills print their own words: the caption and the value in
            // the model's case, one string in the oversampling's.
            Step::Model { to, .. } => format!("MODEL {}", Variant::from_index(*to).label()),
            Step::Quality { to, .. } => format!("OS {}", Oversampling::from_index(*to).label()),
        }
    }

    fn gesture(&self) -> Option<(u8, u64, u64)> {
        match self {
            Step::Turn { knob, .. } => Some((0, knob.column(), 0)),
            Step::Model { .. } | Step::Quality { .. } => None,
        }
    }

    fn fold(&mut self, later: &Self) {
        match (self, later) {
            (Step::Turn { to, .. }, Step::Turn { to: last, .. }) => *to = *last,
            (Step::Model { to, .. }, Step::Model { to: last, .. }) => *to = *last,
            (Step::Quality { to, .. }, Step::Quality { to: last, .. }) => *to = *last,
            _ => {}
        }
    }

    fn is_void(&self) -> bool {
        match self {
            Step::Turn { from, to, .. } => from == to,
            Step::Model { from, to } | Step::Quality { from, to } => from == to,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Hover {
    Knob(Knob),
    Cog,
    Variant,
    Oversampling,
}

#[derive(Clone, Copy)]
enum Drag {
    Knob(Knob),
}

pub struct DistUi {
    shared: Arc<DistSharedState>,
    font: Arc<[u8]>,
    icon_font: Arc<[u8]>,
    params: Option<Arc<DistParams>>,
    context: Option<GuiContext>,
    input_meter: PeakMeter,
    output_meter: PeakMeter,
    was_down: bool,
    replay_pointer: nice_common::chord::ReplayPointer,
    drag: Option<Drag>,
    drag_anchor: f32,
    drag_start: f32,
    armed: Option<Hover>,
    variant_open: bool,
    variant_scroll: f32,
    variant_dragging: bool,
    settings_page: bool,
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
    #[cfg(feature = "standalone")]
    message: String,
    #[cfg(feature = "standalone")]
    pressed: bool,
    #[cfg(feature = "standalone")]
    applied: Settings,
    #[cfg(feature = "standalone")]
    panel: Option<AudioPanel<DistPreferences>>,
}

impl DistUi {
    pub fn new(shared: Arc<DistSharedState>, font: Arc<[u8]>) -> Self {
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
            variant_open: false,
            variant_scroll: 0.0,
            variant_dragging: false,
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

    pub fn set_params(&mut self, params: Arc<DistParams>) {
        self.params = Some(params);
    }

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

    fn knob_value(&self, params: &DistParams, knob: Knob) -> f32 {
        if crate::STANDALONE_MODE.load(Ordering::Relaxed) {
            knob.cell(&self.shared).load()
        } else {
            knob.param(params).value()
        }
    }

    fn variant(&self, params: &DistParams) -> Variant {
        Variant::from_index(if crate::STANDALONE_MODE.load(Ordering::Relaxed) {
            self.shared.variant.load()
        } else {
            params.variant.value()
        })
    }

    fn oversampling(&self, params: &DistParams) -> Oversampling {
        Oversampling::from_index(if crate::STANDALONE_MODE.load(Ordering::Relaxed) {
            self.shared.oversampling.load()
        } else {
            params.oversampling.value()
        })
    }
    /// The oversampling write, which the pill's cycle and the history both come
    /// through: the value the circuit runs and the value the step carries are
    /// then one value, and one door is the only place a step can be written
    /// down without one kind of write going unrecorded.
    fn set_oversampling(&mut self, params: &DistParams, mode: Oversampling) {
        let from = self.oversampling(params).index();
        let to = mode.index();
        if let Some(context) = &self.context {
            let setter = context.param_setter();
            setter.begin_set_parameter(&params.oversampling);
            setter.set_parameter(&params.oversampling, to);
            setter.end_set_parameter(&params.oversampling);
        }
        self.shared.oversampling.store(to);
        self.record(Step::Quality { from, to });
        self.save_preferences();
    }
    fn cycle_oversampling(&mut self, params: &DistParams) {
        let mode = Oversampling::ALL[(self.oversampling(params).index() as usize + 1) % 4];
        self.set_oversampling(params, mode);
    }
    fn set_variant(&mut self, params: &DistParams, mode: Variant) {
        let from = self.variant(params).index();
        let to = mode.index();
        if let Some(context) = &self.context {
            let setter = context.param_setter();
            setter.begin_set_parameter(&params.variant);
            setter.set_parameter(&params.variant, to);
            setter.end_set_parameter(&params.variant);
        }
        self.shared.variant.store(to);
        self.record(Step::Model { from, to });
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
    fn cancel_drag(&mut self, params: &DistParams) {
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
    /// The tip is read, run, and only then is the stack told to move: a step the
    /// panel refused has not happened, and a stack that moved anyway would leave
    /// the operator standing one step away from the picture in front of them.
    /// Running it means the same doors the operator's own hand uses, with
    /// recording off for the duration, so a host hears a write as a write and
    /// the walk does not write itself down.
    fn apply_history(&mut self, params: &DistParams, direction: Direction) {
        let had_drag = self.drag.is_some();
        self.cancel_drag(params);
        let Some(step) = match direction {
            Direction::Undo => self.history.undo(),
            Direction::Redo => self.history.redo(),
        }
        .copied() else {
            // Nothing that way, and this panel has no status line to say so
            // with: the arrow for an empty half of the stack is dim, and the
            // chord answers nothing at all.
            if had_drag {
                self.save_preferences();
            }
            return;
        };
        self.replaying = true;
        match (step, direction) {
            (Step::Turn { knob, from, .. }, Direction::Undo) => self.set_knob(params, knob, from),
            (Step::Turn { knob, to, .. }, Direction::Redo) => self.set_knob(params, knob, to),
            (Step::Model { from, .. }, Direction::Undo) => {
                self.set_variant(params, Variant::from_index(from))
            }
            (Step::Model { to, .. }, Direction::Redo) => {
                self.set_variant(params, Variant::from_index(to))
            }
            (Step::Quality { from, .. }, Direction::Undo) => {
                self.set_oversampling(params, Oversampling::from_index(from))
            }
            (Step::Quality { to, .. }, Direction::Redo) => {
                self.set_oversampling(params, Oversampling::from_index(to))
            }
        }
        self.replaying = false;
        self.history.commit(direction);
    }

    fn save_preferences(&mut self) {
        #[cfg(feature = "standalone")]
        if crate::STANDALONE_MODE.load(Ordering::Relaxed) {
            let shared = &self.shared;
            let mut settings = Settings::load().0;
            settings.drive = Some(shared.drive.load());
            settings.tone = Some(shared.tone.load());
            settings.output = Some(shared.output.load());
            settings.oversampling =
                Some(Oversampling::from_index(shared.oversampling.load()).factor() as u32);
            settings.variant = Some(Variant::from_index(shared.variant.load()).number());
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
        let fit = (w / 860.0).min(h / 440.0).clamp(0.45, 1.5);
        let mouse = ctx.mouse_position();
        let down = ctx.mouse_button_down(frost::MouseButton::Left);
        let pressed = down && !self.was_down;
        self.was_down = down;
        let was_open = self.variant_open;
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
            "NICE DIST SETTINGS".into(),
            23.0 * fit,
            TEXT,
        );
        self.text(ctx, -100.0 * fit, at[1], "Model".into(), 14.0 * fit, MUTED);
        ctx.rectangle(at[0], at[1], half[0], half[1], knob::PANEL, 0.48);
        self.text(
            ctx,
            at[0],
            at[1],
            format!("{} ▾", self.variant(&params).label()),
            16.0 * fit,
            knob::AMBER,
        );
        self.text(
            ctx,
            0.0,
            -30.0 * fit,
            "BS808 / BS9 / OH-1 / SH-1 / CAT / CLONE — oversampled circuit models.".into(),
            12.0 * fit,
            MUTED,
        );
        let back = [0.0, -h / 2.0 + 40.0 * fit];
        ctx.rectangle(back[0], back[1], 55.0 * fit, 16.0 * fit, knob::PANEL, 0.48);
        self.text(ctx, back[0], back[1], "BACK".into(), 14.0 * fit, TEXT);
        if pressed && !was_open {
            if inside(at, half) {
                self.variant_open = true;
            }
            if inside(back, [55.0 * fit, 16.0 * fit]) {
                self.settings_page = false;
            }
        }
        if self.variant_open {
            let items: Vec<_> = Variant::ALL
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
                Variant::ALL
                    .iter()
                    .position(|v| *v == self.variant(&params))
                    .unwrap_or(0),
                "",
                "Model",
                false,
                &mut self.variant_scroll,
                &mut self.variant_dragging,
            );
            if let Some(index) = response.picked {
                self.set_variant(&params, Variant::ALL[index]);
                self.variant_open = false;
            } else if pressed && was_open && !response.consumed {
                self.variant_open = false;
            }
        }
        if ctx.key_down(frost::KeyCode::Escape) {
            if was_open {
                self.variant_open = false;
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

impl DistUi {
    /// A knob write: ride the host's automation door when there is one, and
    /// always leave the shared cell saying the same thing — in a host the next
    /// block's mirror confirms it, in standalone the cell *is* the sound. It
    /// answers with the value that was actually written, because that is the
    /// value a step has to be written down as: the one the pointer asked for may
    /// never have existed on the parameter, and a step holding it would move the
    /// knob somewhere the control cannot go.
    fn write_knob(&self, params: &DistParams, kind: Knob, value: f32) -> f32 {
        let param = kind.param(params);
        let t = param.range().normalize(value).clamp(0.0, 1.0);
        let value = param.range().unnormalize(t);
        if let Some(context) = &self.context {
            context.param_setter().set_parameter(param, value);
        }
        kind.cell(&self.shared).store(value);
        value
    }

    /// The door the history walks a knob through: the same write, with the
    /// gesture opened and closed around it as a hand's press and release would,
    /// and the step written down — unless the walk itself is what is writing.
    fn set_knob(&mut self, params: &DistParams, kind: Knob, value: f32) {
        let from = self.knob_value(params, kind);
        let param = kind.param(params);
        if let Some(context) = &self.context {
            context.param_setter().begin_set_parameter(param);
        }
        let to = self.write_knob(params, kind, value);
        if let Some(context) = &self.context {
            context.param_setter().end_set_parameter(param);
        }
        self.record(Step::Turn {
            knob: kind,
            from,
            to,
        });
        self.save_preferences();
    }
}

impl Process for DistUi {
    fn process(&mut self, ctx: &mut Context, _dt: f32) {
        #[cfg(feature = "standalone")]
        if let Some(error) = crate::standalone::control::take_error() {
            self.message = error;
            self.applied = Settings::default();
            self.panel = None;
        }
        if self.settings_page {
            // Either settings page owns the whole frame, the chord box with it.
            // An ask heard while the operator is choosing a device, or picking a
            // model off a menu, would walk the controls behind the page and
            // arrive as news when it closed, so it is emptied out and dropped.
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
        // heard on its event stream, or by a click on the arrows beside the cog.
        // It runs here, above everything the frame reads, so the picture drawn
        // below is the picture after the walk. Requests are handled in event order.
        let ask = self.chords.take();
        let replayed = ask.is_some();
        if let Some(direction) = ask {
            self.apply_history(&params, direction);
        }
        let (w, h) = ctx.size();
        let fit = (w / 860.0).min(h / 440.0).clamp(0.45, 1.5);
        let radius = 43.0 * fit;
        let x = |i: usize| (i as f32 - 1.0) * 190.0 * fit;
        let y = 5.0 * fit;
        let cog_at = [w / 2.0 - 30.0 * fit, h / 2.0 - 30.0 * fit];
        let variant_at = [80.0 * fit, h / 2.0 - 85.0 * fit];
        let variant_half = [60.0 * fit, 15.0 * fit];
        // The two arrows, so that a step back does not depend on knowing a chord
        // or on reaching a keyboard: the shared pair, drawn out of the same icon
        // font as the cog beside it. They stand on the cog's line, to its left,
        // and not over the top-right corner above it, because that corner is the
        // cog's and the cog is not going anywhere: its plate answers a pointer
        // twenty of fit to either side of its own centre, and the pair would have
        // to stand somewhere inside that to be at the corner. Beside the cog there
        // is room — the pair's click box ends four pixels short of that target,
        // its floor clears the knobs and the row of pills below, and the title,
        // centred on the panel's axis, runs out long before the undo's box begins.
        // `the_arrows_stand_beside_the_cog_the_panel_has` says all of that in
        // numbers, at the smallest window there is, the one it opens at, and one
        // past the ceiling `fit` clamps at. The pair is fixed rather than scaled,
        // so the two stay a twenty-four pixel target wherever the panel is drawn.
        let arrows = Pair {
            at: [cog_at[0] - 20.0 * fit - 42.0, cog_at[1]],
            pitch: 26.0,
            size: 20.0,
            touch: 12.0,
            ink: Ink {
                // Where the chrome of this panel is drawn, so the arrows sit
                // with the cog and the captions rather than under the plates
                // behind them.
                z: 0.5,
                ..Default::default()
            },
        };
        let menu_was_open = self.variant_open;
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
        let mut hover = None;
        if let Some(at) = mouse
            && !menu_was_open
        {
            for (i, kind) in Knob::ALL.iter().enumerate() {
                if knob::contains([x(i), y], radius, at) {
                    hover = Some(Hover::Knob(*kind));
                }
            }
            if (at[0] - cog_at[0]).abs() < 20.0 * fit && (at[1] - cog_at[1]).abs() < 20.0 * fit {
                hover = Some(Hover::Cog);
            }
        }
        if !menu_was_open
            && mouse.is_some_and(|at| {
                (at[0] - variant_at[0]).abs() <= variant_half[0]
                    && (at[1] - variant_at[1]).abs() <= variant_half[1]
            })
        {
            hover = Some(Hover::Variant);
        }
        if !menu_was_open
            && mouse.is_some_and(|at| {
                (at[0] + 260.0 * fit).abs() <= 65.0 * fit
                    && (at[1] - variant_at[1]).abs() <= 15.0 * fit
            })
        {
            hover = Some(Hover::Oversampling);
        }
        // An arrow takes the pointer first: a press that meant the undo should
        // not have to be aimed past the control under the cursor, and the pair
        // stands clear of every other hit box on this panel — see
        // `the_arrows_stand_beside_the_cog_the_panel_has` — so the same press
        // arms nothing else. The model selector owns the pointer while its menu
        // is open, so the pair keeps quiet until the menu has closed.
        if pressed
            && !menu_was_open
            && let Some([mx, my]) = mouse
            && let Some(direction) = arrows.press(&self.history, [mx, my])
        {
            // Asked for, not done: the walk runs at the top of the next frame,
            // through the same door the chord uses.
            self.chords.note(direction);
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
            // from where the hand grabbed — and the frame that walks the knob
            // back to that number arrives with two different values, folds, and
            // leaves a void tip for the stack to take out. Spelled from the
            // grab instead, that last frame would be void on arrival, be
            // dropped before it could fold, and leave behind a step for a drag
            // that had changed nothing.
            let from = self.knob_value(&params, kind);
            let to = self.write_knob(&params, kind, range.unnormalize(t));
            self.record(Step::Turn {
                knob: kind,
                from,
                to,
            });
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
                self.cycle_oversampling(&params);
            }
            if clicked == Some(Hover::Variant) {
                self.variant_open = true;
            }
            if clicked == Some(Hover::Cog) {
                self.settings_page = true;
                self.variant_open = false;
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
            let param = kind.param(&params);
            let range = param.range();
            let from = self.knob_value(&params, kind);
            let t =
                (range.normalize(from) + wheel / if fine { 400.0 } else { 100.0 }).clamp(0.0, 1.0);
            if let Some(context) = &self.context {
                context.param_setter().begin_set_parameter(param);
            }
            let to = self.write_knob(&params, kind, range.unnormalize(t));
            if let Some(context) = &self.context {
                context.param_setter().end_set_parameter(param);
            }
            // A run of notches on one knob is one act, so each notch is written
            // down as a frame of it and the stack folds the frames; `from` is
            // the value this notch found, and a run that came back to it folds
            // into nothing.
            self.record(Step::Turn {
                knob: kind,
                from,
                to,
            });
            self.save_preferences();
        }
        self.was_down = down;
        self.text(
            ctx,
            0.0,
            h / 2.0 - 44.0 * fit,
            "NICE DIST".into(),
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
        {
            ctx.text(
                cog_at[0],
                cog_at[1],
                &self.icon_font,
                "\u{f6aa}",
                20.0 * fit,
                TEXT_WEIGHT,
                TEXT,
                0.5,
            );
        }
        self.text(
            ctx,
            -70.0 * fit,
            variant_at[1],
            "MODEL".into(),
            12.0 * fit,
            MUTED,
        );
        ctx.rectangle(
            variant_at[0],
            variant_at[1],
            variant_half[0],
            variant_half[1],
            knob::PANEL,
            0.48,
        );
        self.text(
            ctx,
            variant_at[0],
            variant_at[1],
            format!("{} ▾", self.variant(&params).label()),
            14.0 * fit,
            if hover == Some(Hover::Variant) || self.variant_open {
                knob::AMBER
            } else {
                TEXT
            },
        );
        ctx.rectangle(
            -260.0 * fit,
            variant_at[1],
            65.0 * fit,
            15.0 * fit,
            knob::PANEL,
            0.48,
        );
        self.text(
            ctx,
            -260.0 * fit,
            variant_at[1],
            format!("OS {} ↻", self.oversampling(&params).label()),
            13.0 * fit,
            TEXT,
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
                kind.label(self.variant(&params)),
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
        if hover == Some(Hover::Variant) && !self.variant_open {
            let model = self.variant(&params);
            nice_common::tooltip::draw(
                ctx,
                &self.font,
                &format!(
                    "{}: inspired by {}. Independent; no affiliation.",
                    model.label(),
                    model.inspiration()
                ),
                fit,
            );
        }
        // Shared selector draws over the panel and owns all pointer/wheel input
        // while open.
        if self.variant_open {
            let items: Vec<_> = Variant::ALL
                .iter()
                .map(|mode| (mode.label().to_owned(), mode.index().to_string()))
                .collect();
            let response = draw_dropdown(
                ctx,
                &self.font,
                [w, h],
                fit,
                Placement::Row(variant_at, variant_half),
                0.9,
                pressed,
                &items,
                Variant::ALL
                    .iter()
                    .position(|v| *v == self.variant(&params))
                    .unwrap_or(0),
                "",
                "Model",
                false,
                &mut self.variant_scroll,
                &mut self.variant_dragging,
            );
            if let Some(index) = response.picked {
                self.set_variant(&params, Variant::ALL[index]);
                self.variant_open = false;
            } else if (pressed && !response.consumed) || ctx.key_down(frost::KeyCode::Escape) {
                self.variant_open = false;
            }
        }
        // The two arrows, last of everything so that neither a plate nor an open
        // menu comes over them: what the keyboard does with a chord, this panel
        // also offers to the pointer, so that a player who pushed the drive too
        // far has a thing to point at. While the model menu is up the selector
        // has the pointer, so the pair is drawn unlit — a thing that would only
        // answer nothing is a message, not a button.
        arrows.draw(
            ctx,
            &self.icon_font,
            &self.history,
            if self.variant_open { None } else { mouse },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    /// A knob turn, spelled shortly, because these tests name a great many of them.
    fn turn(knob: Knob, from: f32, to: f32) -> Step {
        Step::Turn { knob, from, to }
    }

    /// A click on the model pill, spelled shortly too.
    fn model(from: i32, to: i32) -> Step {
        Step::Model { from, to }
    }

    /// A click on the oversampling pill.
    fn quality(from: i32, to: i32) -> Step {
        Step::Quality { from, to }
    }

    #[test]
    fn undo_cancels_the_active_drag_until_the_pointer_is_released() {
        use super::*;
        let plugin = crate::DistPlugin::default();
        let mut ui = DistUi::new(plugin.shared.clone(), std::sync::Arc::from([]));
        ui.drag = Some(Drag::Knob(Knob::ALL[0]));
        ui.history.record(Step::Turn {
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
    fn one_drag_across_a_knob_is_one_step_back() {
        // The frames of one drag on the drive. The panel wrote the parameter on
        // every one of them, because that is what a continuous control means:
        // the value moved three times and the operator turned one knob once.
        let mut history = History::default();
        history.record(turn(Knob::Drive, 0.5, 0.62));
        history.record(turn(Knob::Drive, 0.62, 0.71));
        history.record(turn(Knob::Drive, 0.71, 0.88));
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(turn(Knob::Drive, 0.5, 0.88)),
            "one step back, to where the drag picked the knob up"
        );
        assert_eq!(
            walk(&mut history, Direction::Redo),
            Some(turn(Knob::Drive, 0.5, 0.88)),
            "and one step on puts it down where the drag left it"
        );

        // A slip: the pointer went down on the tone knob, wobbled, and came up
        // on the value it found. The panel cannot know that at the time, so it
        // writes the write; the stack is what knows it was nothing.
        history.record(turn(Knob::Tone, 0.4, 0.4));
        assert!(
            history.can_undo(),
            "and a slip does not eat the step before it"
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(turn(Knob::Drive, 0.5, 0.88)),
            "so Ctrl-Z still takes back the drag, not the wobble"
        );
    }

    #[test]
    fn a_run_of_writes_folds_onto_its_own_knob_and_a_click_stands_alone() {
        let mut history = History::default();
        // Three notches of the wheel on the level knob: one act.
        history.record(turn(Knob::Output, 0.5, 0.51));
        history.record(turn(Knob::Output, 0.51, 0.52));
        history.record(turn(Knob::Output, 0.52, 0.53));
        // A drag on the tone knob in between: a different control, so a
        // different act even though the numbers are the same shape.
        history.record(turn(Knob::Tone, 0.2, 0.25));
        // And back to the level. The run folded at the tip has ended, so this is
        // the operator's second act on that knob and takes back on its own.
        history.record(turn(Knob::Output, 0.53, 0.6));
        // Two clicks on the model pill, which has positions and no travel.
        history.record(model(0, 1));
        history.record(model(1, 2));

        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(model(1, 2)),
            "the second click first, and not folded into the first"
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(model(0, 1)),
            "the first click on its own as well"
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(turn(Knob::Output, 0.53, 0.6))
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(turn(Knob::Tone, 0.2, 0.25))
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(turn(Knob::Output, 0.5, 0.53)),
            "all three notches together, from the first of them"
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            None,
            "and no further back than that"
        );

        // A knob pushed up and pulled back down again: the frames were real, and
        // there is nothing there for Ctrl-Z to take back.
        let mut home = History::default();
        home.record(turn(Knob::Drive, 0.3, 0.7));
        home.record(turn(Knob::Drive, 0.7, 0.3));
        assert!(
            !home.can_undo(),
            "a knob walked out and back to itself leaves no step behind"
        );
    }

    #[test]
    fn every_click_on_a_pill_is_an_act_of_its_own() {
        let mut history = History::default();
        history.record(quality(3, 2));
        history.record(quality(2, 1));
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(quality(2, 1)),
            "the second notch back first, because a pill has no travel to fold"
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(quality(3, 2)),
            "and the first one is still a step of its own"
        );
    }

    #[test]
    fn a_step_names_the_control_and_where_it_left_it() {
        assert_eq!(turn(Knob::Drive, 0.5, 0.62).label(), "DRIVE 62%");
        assert_eq!(turn(Knob::Tone, 0.62, 0.0).label(), "TONE 0%");
        assert_eq!(turn(Knob::Output, 0.0, 1.0).label(), "LEVEL 100%");
        assert_eq!(model(0, 5).label(), "MODEL Nice Clone");
        assert_eq!(quality(3, 2).label(), "OS 4×");
        // A position the pill does not have — from a settings file, say — is
        // still a step, and still names the control it belongs to. Which model it
        // names is the one a pointer would land on, because a position past the
        // end of the table is clamped before it is ever spoken.
        assert_eq!(model(0, 9).label(), "MODEL BS808");

        // The number the stack folds on is a knob's place in the row, and no
        // number at all for a click: not a borrowed number, not a number of its
        // own, because a step that folds with nothing has no act-group to name —
        // and a shared one would let a notch on a knob fold onto a pill, where
        // the fold matches nothing and still swallows the newer record.
        assert_eq!(
            turn(Knob::Drive, 0.0, 1.0).gesture().map(|(_, c, _)| c),
            Some(0)
        );
        assert_eq!(
            turn(Knob::Output, 0.0, 1.0).gesture().map(|(_, c, _)| c),
            Some(2)
        );
        assert_eq!(model(0, 1).gesture(), None);
        assert_eq!(quality(0, 1).gesture(), None);
    }

    /// The pair as the panel places it, so the test argues about the same numbers
    /// the drawing does.
    fn arrows(w: f32, h: f32, fit: f32) -> Pair {
        let cog = [w / 2.0 - 30.0 * fit, h / 2.0 - 30.0 * fit];
        Pair {
            at: [cog[0] - 20.0 * fit - 42.0, cog[1]],
            pitch: 26.0,
            size: 20.0,
            touch: 12.0,
            ink: Ink::default(),
        }
    }

    #[test]
    fn the_arrows_stand_beside_the_cog_the_panel_has() {
        // Two glyphs the size of the cog's own mark, on a panel that scales and
        // a pair that does not: the place has to hold at every size the window
        // can be resized to. Those are the three here — the smallest window
        // there is, the one it opens at, and one far past the ceiling `fit`
        // clamps at.
        let sizes = [
            (crate::MIN_SIZE.width, crate::MIN_SIZE.height),
            (crate::DEFAULT_SIZE.width, crate::DEFAULT_SIZE.height),
            (1_600.0f32, 1_000.0f32),
        ];
        for (w, h) in sizes {
            let fit = (w / 860.0).min(h / 440.0).clamp(0.45, 1.5);
            let cog = [w / 2.0 - 30.0 * fit, h / 2.0 - 30.0 * fit];
            let arrows = arrows(w, h, fit);
            // Inside the window, with its click box and not just its ink: a
            // target hanging off an edge is a target the pointer leaves.
            assert!(
                arrows.redo()[0] + arrows.touch < w / 2.0,
                "the redo's box leaves the window at {w} x {h}: it ends at {}",
                arrows.redo()[0] + arrows.touch
            );
            assert!(
                arrows.at[1] + arrows.touch < h / 2.0,
                "the box hangs over the top edge at {w} x {h}: it tops out at {}",
                arrows.at[1] + arrows.touch
            );
            // Short of the cog's target, which is the press the pair must not
            // steal: the cog's plate answers within twenty of fit of its own
            // centre on this same line, and the pair's box stops four short.
            assert!(
                arrows.redo()[0] + arrows.touch <= cog[0] - 20.0 * fit - 3.9,
                "the pair's box reaches the cog's target at {w} x {h}: it ends at \
                 {}, the target begins at {}",
                arrows.redo()[0] + arrows.touch,
                cog[0] - 20.0 * fit
            );
            // Above the knobs' grab boxes, which are a knob's radius and the
            // four pixels of forgiveness a round target is given.
            let knob_top = 5.0 * fit + 43.0 * fit + 4.0;
            assert!(
                arrows.at[1] - arrows.touch > knob_top,
                "the pair reaches down into the knobs at {w} x {h}: its floor is {}, \
                 the tallest knob ends at {}",
                arrows.at[1] - arrows.touch,
                knob_top
            );
            // And above the row the model pill and the oversampling pill share,
            // which is the last clickable thing between here and the title.
            let pill_row_top = h / 2.0 - 85.0 * fit + 15.0 * fit;
            assert!(
                arrows.at[1] - arrows.touch > pill_row_top,
                "the pair stands on the pill row at {w} x {h}: its floor is {}, the \
                 row ends at {}",
                arrows.at[1] - arrows.touch,
                pill_row_top
            );
            // And clear of the title, the only other thing on this part of the
            // panel. It is centred on the panel's axis, so its right end is half
            // its width from the middle; it is measured with the metric the
            // family's geometry tests state — seven pixels to a glyph of twelve —
            // scaled to the size the title prints at.
            let glyph = 7.0 * (25.0 / 12.0) * fit;
            let title_end = "NICE DIST".len() as f32 * glyph / 2.0;
            assert!(
                arrows.at[0] - arrows.touch > title_end + 16.0 * fit,
                "the pair stands on the title at {w} x {h}: the title ends at \
                 {title_end}, the undo's box begins at {}",
                arrows.at[0] - arrows.touch
            );
        }
    }
}
