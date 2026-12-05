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
use crate::dsp;
use crate::{GateParams, GateSharedState};
use frost::{Color, Context, Process, Scene, SceneNode, Shape};
use nice_common::chord::ReplayPointer;
use nice_common::meter::PeakMeter;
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
/// gets.
const TEXT_WEIGHT: f32 = 700.0;

/// The design canvas behind the face: `process` scales everything by
/// `fit = min(w / DESIGN_W, h / DESIGN_H)`, and the window is locked to
/// this ratio, so the face below is the face you get at every size.
pub const DESIGN_W: f32 = 640.0;
pub const DESIGN_H: f32 = 458.0;
/// The smallest legal window is `480` wide; icons scale from that floor up,
/// the same law nice-tuner's corner chrome runs on.
const FIT_MIN: f32 = 480.0 / DESIGN_W;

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

// The CRT: a box whose top rail is full scale and whose bottom rail is the
// floor, so the whole face speaks decibels. The ladder is exactly
// `FLOOR_DB` tall; every rule, label and click converts through `y_of_db`.
const CRT_CX: f32 = -40.0;
const CRT_HALF: f32 = 236.0;
const CRT_TOP: f32 = 136.0;
const CRT_BOTTOM: f32 = -92.0;
/// Decibel grid rules: five of them, every twenty-four, each labelled —
/// coarse enough to read at a glance, fine enough to place a door by.
const RULE_STEP_DB: f32 = 24.0;
/// Trace columns: a max-hold per column, one per design pixel, newest on
/// the right where the next sample lands.
const TRACE_COLUMNS: usize = 480;

// The door's state, spelled out in the column right of the CRT: the word,
// the level the follower reads, and the gain the door is applying.
const STAT_CX: f32 = 258.0;

// The release lever: one rail under the CRT, one editable readout at its
// right hand end. Double-click either and the number goes home.
const LEVER_Y: f32 = -134.0;
const LEVER_CX: f32 = -40.0;
const LEVER_HALF: f32 = 196.0;
const VALUE_CX: f32 = 240.0;
const VALUE_HALF: f32 = 60.0;

// The meters: one row at the foot, IN and OUT reading inward from the
// borders — the layout every nice panel's rails already live on.
const METER_Y: f32 = -192.0;
const IN_LABEL_X: f32 = -276.0;
const IN_RAIL_CX: f32 = -138.0;
const OUT_RAIL_CX: f32 = 138.0;
const OUT_LABEL_X: f32 = 276.0;
const RAIL_HALF: f32 = 106.0;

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

/// The CRT's ladder: decibels full scale to design-space y. The top rail
/// is 0 dB and the bottom is the floor; a click answers the inverse, so
/// the eye, the line and the pointer are one arithmetic.
fn y_of_db(db: f32) -> f32 {
    let t = (db - dsp::FLOOR_DB) / (0.0 - dsp::FLOOR_DB);
    CRT_BOTTOM + t.clamp(0.0, 1.0) * (CRT_TOP - CRT_BOTTOM)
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
    input_meter: PeakMeter,
    output_meter: PeakMeter,
    was_down: bool,
    replay_pointer: ReplayPointer,
    drag: Option<Drag>,
    /// The second-click memory: which control, and when it was first
    /// tapped. Reset on every press that does not pair, so three taps are
    /// a tap plus a double, never two doubles.
    last_click: Option<(Hover, Instant)>,
    /// The editable release, in its typing state.
    release_input: frost::TextInput,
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
            input_meter: PeakMeter::new(nice_common::timing::now_ms()),
            output_meter: PeakMeter::new(nice_common::timing::now_ms()),
            was_down: false,
            replay_pointer: ReplayPointer::default(),
            drag: None,
            last_click: None,
            release_input: frost::TextInput::default(),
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
        self.params = Some(params);
    }

    /// Receives the host's write door on top of the parameters. Writes go
    /// through it wherever it exists; where it does not, the shared cells
    /// are the truth and carry the writes instead.
    pub fn set_gui_context(&mut self, context: GuiContext) {
        self.context = Some(context);
    }

    fn text(&self, ctx: &mut Context, x: f32, y: f32, text: String, size: f32, color: Color) {
        ctx.text(x, y, &self.font, text, size, TEXT_WEIGHT, color, 0.5);
    }

    /// A glyph line with a weight of the caller's choosing — immediate-mode
    /// draw call, as in frost's own canvas.
    #[allow(clippy::too_many_arguments)] // immediate-mode draw call, as in frost
    fn text_still(
        &self,
        ctx: &mut Context,
        x: f32,
        y: f32,
        text: String,
        size: f32,
        weight: f32,
        color: Color,
    ) {
        ctx.text(x, y, &self.font, text, size, weight, color, 0.5);
    }

    fn text_width(&self, ctx: &Context, text: &str, size: f32) -> f32 {
        ctx.text_width(&self.font, text, size, TEXT_WEIGHT)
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

    /// The panel remembers every move the moment the hand lets go, and it
    /// remembers all of them together: the file is small, and two numbers
    /// written in one gesture must not split across two files.
    fn save_preferences(&mut self) {
        #[cfg(feature = "standalone")]
        if crate::STANDALONE_MODE.load(Ordering::Relaxed) {
            let shared = &self.shared;
            let mut settings = Settings::load().0;
            settings.threshold_db = Some(shared.threshold_db.load());
            settings.release_ms = Some(shared.release_ms.load());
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

    /// The trace the CRT draws: one point per column, the column's loudest
    /// frame on the ladder's scale, newest column at the right. A column
    /// that heard nothing sits on the floor — the ladder is the floor's
    /// own, so silence and the bottom of the world are the same line,
    /// exactly as they are on the door.
    fn trace_points(&self) -> Vec<[f32; 2]> {
        let left = CRT_CX - CRT_HALF;
        let step = 2.0 * CRT_HALF / TRACE_COLUMNS as f32;
        let frames_per_column = crate::WAVE_FRAMES as f32 / TRACE_COLUMNS as f32;
        let mut points = Vec::with_capacity(TRACE_COLUMNS);
        for c in 0..TRACE_COLUMNS {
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
            points.push([left + (c as f32 + 0.5) * step, y_of_db(db)]);
        }
        points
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
            return;
        }
        let (w, h) = ctx.size();
        let fit = (w / DESIGN_W).min(h / DESIGN_H).max(0.25);
        let Some(params) = self.params.clone() else {
            self.text(ctx, 0.0, 0.0, "NICE GATE".into(), 24.0, MUTED);
            return;
        };
        let standalone = crate::STANDALONE_MODE.load(Ordering::Relaxed);

        // Geometry first: every row's position comes from the window, and
        // both the drawing and the hit tests below read these numbers, so
        // what you can click is exactly what you can see.
        let s = (fit / FIT_MIN).max(1.0);
        let y_name = h / 2.0 - 24.0 * s;
        let cog_x = w / 2.0 - 26.0 * fit;
        let cog_grab = 20.0 * s;
        let crt = |x: f32, y: f32| [x * fit, y * fit];
        let [crt_lx, crt_ty] = crt(CRT_CX - CRT_HALF, CRT_TOP);
        let [crt_rx, crt_by] = crt(CRT_CX + CRT_HALF, CRT_BOTTOM);
        let crt_cy = (crt_ty + crt_by) / 2.0;
        let crt_half_w = (crt_rx - crt_lx) / 2.0;
        let crt_half_h = (crt_ty - crt_by) / 2.0;
        let lever_y = LEVER_Y * fit;
        let lever_l = (LEVER_CX - LEVER_HALF) * fit;
        let lever_r = (LEVER_CX + LEVER_HALF) * fit;
        let value_at = [VALUE_CX * fit, lever_y];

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
        let mut hover = None;
        let mut press_at: Option<(f32, f32)> = None;
        if let Some([mx, my]) = mouse {
            if standalone && point_in(mouse, cog_x, y_name, cog_grab, cog_grab) {
                hover = Some(Hover::Cog);
            } else if point_in(
                mouse,
                value_at[0],
                value_at[1],
                VALUE_HALF * fit,
                14.0 * fit,
            ) {
                hover = Some(Hover::Value);
            } else if my > lever_y - 16.0 * fit
                && my < lever_y + 16.0 * fit
                && mx > lever_l - 12.0 * fit
                && mx < lever_r + 12.0 * fit
            {
                hover = Some(Hover::Lever);
            } else if mx > crt_lx && mx < crt_rx && my > crt_by && my < crt_ty {
                hover = Some(Hover::Crt);
            }
            if pressed {
                press_at = Some((mx, my));
            }
        }

        if let Some((mx, my)) = press_at {
            let target = hover;
            let double = target.is_some_and(|hit| self.double_click(hit, Instant::now()));
            match (target, double) {
                // Two taps on the glass: the door goes to the number the
                // panel calls normal, wherever the second tap landed —
                // the forget button is the whole point of the gesture.
                (Some(Hover::Crt), true) => {
                    self.set_threshold(&params, dsp::DOUBLE_CLICK_THRESHOLD_DB);
                    self.save_preferences();
                }
                (Some(Hover::Crt), false) => {
                    if let Some(context) = &self.context {
                        controls::begin(Some(context), &params.threshold_db);
                    }
                    self.drag = Some(Drag::Crt);
                    self.write_threshold(&params, db_of_y(my));
                }
                (Some(Hover::Lever), true) => {
                    self.set_release(&params, dsp::RELEASE_DEFAULT_MS);
                    self.save_preferences();
                }
                (Some(Hover::Lever), false) => {
                    if let Some(context) = &self.context {
                        controls::begin(Some(context), &params.release_ms);
                    }
                    self.drag = Some(Drag::Lever);
                    self.write_release(&params, release_of_x(mx));
                }
                // The readout: a first tap adopts the current number and
                // takes the keyboard; the paired tap is handled above.
                (Some(Hover::Value), false) => {
                    self.release_input
                        .adopt(format!("{:.1}", self.release_value(&params)));
                    self.release_input.set_focus(true);
                }
                (Some(Hover::Value), true) => {
                    self.set_release(&params, dsp::RELEASE_DEFAULT_MS);
                    self.release_input.set_focus(false);
                    self.save_preferences();
                }
                #[cfg(feature = "standalone")]
                (Some(Hover::Cog), false) => {
                    self.panel = None;
                    self.settings_page = true;
                }
                _ => {
                    // A press on nothing at all: the field loses focus, the
                    // way it does everywhere a form lives.
                    if self.release_input.focused() && target != Some(Hover::Value) {
                        self.release_input.set_focus(false);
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
                    let value = db_of_y(my);
                    if value != self.threshold_value(&params) {
                        self.write_threshold(&params, value);
                    }
                }
                Some(Drag::Lever) => {
                    let value = release_of_x(mx);
                    if value != self.release_value(&params) {
                        self.write_release(&params, value);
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
            self.save_preferences();
        }

        // Wheel: one notch is one decibel on the door and one millisecond
        // on the lever — the two fine adjustments the pointer makes
        // without either leaving its place.
        let wheel = ctx.mouse_wheel();
        if wheel != 0.0 {
            match hover {
                Some(Hover::Crt) => {
                    let here = self.threshold_value(&params);
                    self.set_threshold(&params, here + wheel);
                    self.save_preferences();
                }
                Some(Hover::Lever) => {
                    let here = self.release_value(&params);
                    self.set_release(&params, here + wheel);
                    self.save_preferences();
                }
                _ => {}
            }
        }

        // The typed release: the field owns the keyboard while it holds
        // the focus; Enter or a click away commits, Escape declines.
        if self.release_input.focused() {
            if ctx.key_down(frost::KeyCode::Escape) {
                self.release_input.set_focus(false);
            } else if self.release_input.process_keys(ctx, dt) {
                let text = self.release_input.buffer().trim().to_string();
                let number = text.trim_end_matches("ms").trim();
                if let Ok(value) = number.parse::<f32>()
                    && value.is_finite()
                {
                    self.set_release(&params, value);
                    self.save_preferences();
                }
                self.release_input.set_focus(false);
            }
        }

        // ---- draw --------------------------------------------------------
        // The name, top left, ellipsised to the room the corner chrome
        // leaves — the tuner's law, without the tuner's crowded corner.
        let border = -w / 2.0 + 16.0 * fit;
        let chrome_left = if standalone {
            cog_x - 34.0 * fit
        } else {
            w / 2.0 - 16.0 * fit
        };
        let name_size = 22.0 * fit;
        let name_room = (chrome_left - border).max(40.0 * fit);
        let name = nice_common::presets::ellipsize(
            &mut |text: &str, size: f32| ctx.text_width(&self.font, text, size, TEXT_WEIGHT),
            "Nice Gate",
            name_size,
            name_room,
        );
        ctx.text(
            border + name_room / 2.0,
            y_name,
            &self.font,
            name,
            name_size,
            TEXT_WEIGHT,
            FG,
            0.5,
        );
        // And the cog, top right, where the app owns its audio: a plugin's
        // devices belong to its host, so hosted there is no door behind
        // the door to open.
        if standalone {
            let hot = hover == Some(Hover::Cog);
            ctx.text(
                cog_x,
                y_name,
                &self.icon_font,
                nice_common::fonts::ICON_SETTINGS,
                nice_common::fonts::TOOLBAR_ICON_SIZE * s,
                400.0,
                if hot { AMBER } else { nice_common::style::LIVE },
                0.41,
            );
        }

        // The CRT plate: a sunken well the grid rules float in.
        ctx.rectangle(CRT_CX * fit, crt_cy, crt_half_w, crt_half_h, PLOT, 0.04);
        let dragging_door = self.drag == Some(Drag::Crt);
        for rule in 0..=4 {
            let db = -RULE_STEP_DB * rule as f32;
            let y = y_of_db(db) * fit;
            let ends = rule == 0 || rule == 4;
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
            let label = if ends {
                format!("{db:.0}\u{2009}dB")
            } else {
                format!("{db:.0}")
            };
            self.text_still(
                ctx,
                crt_lx + 22.0 * fit,
                y - 9.0 * fit,
                label,
                11.0 * fit,
                400.0,
                if dragging_door { FG } else { MUTED },
            );
        }

        // The trace: the rectified input on the ladder, three stepped
        // passes in the door's own colour.
        let points: Vec<[f32; 2]> = self
            .trace_points()
            .into_iter()
            .map(|[x, y]| [x * fit, y * fit])
            .collect();
        let mut trace = SceneNode::default();
        for (width, level) in CRT_PHOSPHOR {
            for chunk in polyline_chunks(&points) {
                trace.children.push(Box::new(SceneNode {
                    shape: Some(Shape::Polyline {
                        points: chunk.to_vec(),
                        width: width * fit,
                        color: Color { a: level, ..ink },
                    }),
                    order: 0.2,
                    ..Default::default()
                }));
            }
        }
        ctx.draw_scene(&Scene::new(trace));

        // The door itself: one rule across the glass, the threshold the
        // pointer has been dragging, with its number riding at the rail.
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
        self.text_still(
            ctx,
            crt_rx - 34.0 * fit,
            door_y + 10.0 * fit,
            format!("{threshold:.1}\u{2009}dB"),
            13.0 * fit,
            600.0,
            if door_hot { FG } else { ink },
        );

        // The state column: the word, the level the follower reads, and
        // the gain the door applies — all three from the audio thread's
        // own published numbers, not this frame's opinion.
        let word = if gain >= 0.999 {
            "OPEN"
        } else if gain <= 0.001 {
            "SHUT"
        } else {
            "FALLING"
        };
        self.text_still(
            ctx,
            STAT_CX * fit,
            (CRT_TOP - 10.0) * fit,
            "GATE".into(),
            12.0 * fit,
            400.0,
            MUTED,
        );
        self.text(ctx, STAT_CX * fit, 92.0 * fit, word.into(), 24.0 * fit, ink);
        let gain_db = if gain <= 0.0 {
            dsp::FLOOR_DB
        } else {
            (20.0f32 * gain.log10()).max(dsp::FLOOR_DB)
        };
        for (label, value, y) in [
            ("LEVEL", format!("{level:.1}\u{2009}dB"), 44.0),
            ("GAIN", format!("{gain_db:.1}\u{2009}dB"), -28.0),
        ] {
            self.text_still(
                ctx,
                STAT_CX * fit,
                (y + 22.0) * fit,
                label.into(),
                12.0 * fit,
                400.0,
                MUTED,
            );
            self.text_still(ctx, STAT_CX * fit, y * fit, value, 17.0 * fit, 600.0, FG);
        }

        // The lever: a rail under the glass, a filled road to its cap, and
        // the number at its hand.
        self.text_still(
            ctx,
            -276.0 * fit,
            lever_y,
            "RELEASE".into(),
            12.0 * fit,
            400.0,
            MUTED,
        );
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
        if focused {
            let buffer = self.release_input.buffer().to_string();
            let shown: String = buffer.chars().take(8).collect();
            self.text_still(
                ctx,
                value_at[0],
                value_at[1],
                shown.clone(),
                15.0 * fit,
                600.0,
                FG,
            );
            if self.release_input.blink_on() {
                // FiraCode is monospaced at six-tenths em: the caret's
                // column is arithmetic, not measurement.
                let caret = self
                    .release_input
                    .cursor_column()
                    .min(shown.chars().count());
                let advance = 0.6 * 15.0 * fit;
                let x0 = value_at[0] - self.text_width(ctx, &shown, 15.0 * fit) / 2.0;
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
            self.text_still(
                ctx,
                value_at[0],
                value_at[1],
                format!("{release:.1}\u{2009}ms"),
                15.0 * fit,
                600.0,
                if value_hot { FG } else { MUTED },
            );
        }

        // The meters at the foot: IN and OUT reading inward from the
        // borders, on the shared rails every nice panel runs.
        self.text_still(
            ctx,
            IN_LABEL_X * fit,
            METER_Y * fit,
            "IN".into(),
            13.0 * fit,
            400.0,
            MUTED,
        );
        self.text_still(
            ctx,
            OUT_LABEL_X * fit,
            METER_Y * fit,
            "OUT".into(),
            13.0 * fit,
            400.0,
            MUTED,
        );
        self.input_meter.draw_at(
            ctx,
            &self.font,
            [IN_RAIL_CX * fit, METER_Y * fit],
            RAIL_HALF * fit,
            fit,
            GREEN,
            26.0,
        );
        self.output_meter.draw_at(
            ctx,
            &self.font,
            [OUT_RAIL_CX * fit, METER_Y * fit],
            RAIL_HALF * fit,
            fit,
            AMBER,
            26.0,
        );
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
    fn the_lever_holds_zero_to_a_hundred_in_order() {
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
        let ui = GateUi::new(shared, nice_plugin::font());
        let points = ui.trace_points();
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
}
