//! frost — a minimal winit + wgpu immediate-mode drawing library.
//!
//! Provide a [`Scene`] and a [`Process`]: a function called once per frame
//! with a [`Context`] and the delta time in seconds since the previous
//! frame. The scene is drawn every frame, *after* the process runs and the
//! scene's tree has been updated by a visit (every node's
//! [`Node::process`], children before their parent), so both can mutate it
//! in place to animate it. Draw with window-centered
//! pixel coordinates: the origin is the window center, y points up, so the
//! top-left corner is `(-width/2, height/2)`. The unit is the logical
//! pixel — the OS's window units: one panel pixel each at 100% scaling,
//! more per unit on a high-density display (see [`Canvas::scale_factor`]) —
//! so a layout sized in these units keeps its physical size on every
//! screen, while text and shapes rasterize at the panel's own resolution.
//!
//! ```no_run
//! let scene = frost::Scene::new(frost::SceneNode {
//!     shape: Some(frost::Shape::Background {
//!         color: frost::Color { r: 0.05, g: 0.06, b: 0.12, a: 1.0 },
//!     }),
//!     ..Default::default()
//! });
//! frost::run(
//!     scene,
//!     |ctx: &mut frost::Context, _dt: f32| {
//!         let (w, h) = ctx.size();
//!         ctx.line(
//!             -w / 2.0, h / 2.0, w / 2.0, -h / 2.0,
//!             frost::Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 },
//!             2.0,
//!             0.0,
//!         );
//!         ctx.circle(
//!             0.0, 0.0, h / 4.0,
//!             frost::Color { r: 0.9, g: 0.4, b: 0.2, a: 1.0 },
//!             1.0,
//!         );
//!     },
//! );
//! ```
//!
//! Draw order is set by each object's `z`: lower `z` is drawn first (further
//! back). Objects with the same `z` are drawn in call order, so the last one
//! drawn is on top.
//!
//! A [`Scene`] can additionally define rendering [`Layer`]s: hard draw
//! partitions, each with its own order, its own parallax speed, and its own
//! root node. Groups are painted by ascending layer order — higher order
//! closer to the camera, drawn later, on top — and the scene's root subtree
//! is the group at the implicit order `0.0`, declared before the explicit
//! layers. Within a group the local `z` ordering applies. A layer's
//! [`Layer::repeat`] tiles it in one or both axes with a period of at least
//! the window size, so it can be scrolled through infinitely — an object
//! crossing a tile boundary is split into wrapping slices, and any setup
//! that would draw the same object twice aborts with an error.
//!
//! A [`Scene`] can also designate a camera node ([`Scene::camera`]): the
//! scene is then drawn in that node's coordinate space, so the node stays at
//! the window origin while the rest of the scene moves around it — hang the
//! camera under a moving node and it follows. Each group renders from the
//! camera scaled by its speed: the base group at the full speed `1.0`, each
//! [`Layer`] at its [`Layer::speed`].
//!
//! Each object is clipped to its tight bounding box (the scissor test), so a
//! frame's cost scales with the objects' on-screen areas, not the window size.
//!
//! Beyond the immediate draws, a [`Scene`] is a tree of [`SceneNode`]s where
//! each node holds a [`Transform`], a `scale`, a `modulate`, and an `order`,
//! all relative to its parent, plus its own optional [`Shape`]; the scale
//! and transform apply to the node's shape and compose onto its children,
//! the modulate multiplies into the node's shape color and composes onto
//! its children's, and the order does the same for the subtree's draw
//! order. Every [`SceneNode`] is a [`Node`]: its [`Node::visit`] walks its
//! children before itself (post-order), so the whole tree updates with a
//! single [`Scene::visit`]. A [`Shape::Background`]
//! node fills the whole window with its color, ignoring its transform, and
//! is drawn at the very back.
//! The scene passed to [`run`] is drawn every frame; use
//! [`Canvas::draw_scene`] to draw additional scenes.
//!
//! A [`ParticleSystem`] is a plain collection of [`Particle`]s for
//! effects like smoke or sparks. It is pure simulation, independent of the
//! renderer: spawn particles in [`Process::process`] and advance them each
//! frame with [`ParticleSystem::update`] under a constant gravity. Draw
//! them by putting the system in the node's [`Shape::Particles`] shape —
//! the batch is then drawn in the node's local space, transformed,
//! scaled, and tinted by the node — or, for batches that live directly in
//! the window's user space, with the deprecated immediate
//! [`Canvas::particles`] draw; either way each particle fades by its
//! remaining lifetime.
//!
//! A [`Shape::Polyline`] connects a list of points with straight segments
//! of a fixed width and draws the whole chain in one draw call, whatever
//! its length — the batched alternative to a run of thin rectangles or a
//! chain of [`Canvas::line`] draws.
//!
//! Randomness comes from [`Rng`], a small seeded splitmix64 generator:
//! seed it from the clock for a different stream on each run, or fix the
//! seed for a reproducible one. It is pure integer arithmetic, so it runs
//! identically on every target, native or `wasm32`, and keeps the crate
//! free of a `rand` dependency.
//!
//! Key presses are logged, the currently held keys are reported by
//! [`Context::key_down`], the mouse cursor's position by
//! [`Context::mouse_position`], the held mouse buttons by
//! [`Context::mouse_button_down`], the mouse wheel's movement since the
//! previous frame by [`Context::mouse_wheel`], and the connected gamepads
//! by [`Context::gamepads`]; Escape closes the window.
//!
//! On native targets, [`Sound`]s decoded at load time play through an
//! [`Audio`]: one-shots mix in parallel, and one sound loops at a time.
//!
//! A [`Diagnostics`] overlay reports the window size and, for each
//! statistic enabled in its [`DiagnosticsFlags`], a left-aligned line in
//! the window's top-left corner: the smoothed frame rate, the current
//! frame time, the last frame's total processing time (the engine's own
//! probe of its per-frame CPU work), that time excluding the overlay's own
//! update cost (the overlay times itself and subtracts), and the last
//! frame's draw-call count (the engine's own probe of how many GPU draw
//! calls it issued) — with a scrolling ten-second strip chart beneath each
//! line: the frame rate and the frame time in one series each, and the
//! processing time and the draw-call count folded into one chart each —
//! the total, the app's share, and the overlay's own share. Hold one in
//! the demo state and call its [`Process::process`] each frame; its parts
//! can be toggled at runtime — Alt-0 the overlay as a whole, Alt-1..Alt-4
//! the charts, Alt-T the readout lines — with the layout reflowing around
//! whatever is hidden, and Alt+'+' / Alt+'-' grow and shrink the whole
//! overlay, font included.
//!
//! Presentation is vsync'd by default: frames are presented once per
//! vertical blank, at the display's refresh rate — the rate
//! [`Context::expected_fps`] reports. [`run_configured`] takes a [`Config`]
//! to turn vsync off for uncapped frame rates.

use std::collections::HashSet;
use std::error::Error;

use wgpu::Instance;
// Only the native `run_configured` requests the adapter and device inline;
// on the web that happens inside `WebFrost`, which imports its own.
#[cfg(not(target_arch = "wasm32"))]
use wgpu::{DeviceDescriptor, RequestAdapterOptions};
use winit::event_loop::EventLoop;

mod backend;
use backend::*;

/// frost as a guest: a scene and a [`Process`] drawn on a window, device,
/// and cadence somebody else owns. A host calls
/// [`embedded::Embedded::frame`] once per redraw and feeds its own OS
/// events through the input setters; [`run`] remains the ordinary way to
/// start an app of one's own, and is built on the same frame.
pub use backend::embed as embedded;

mod objects;
pub use objects::*;

pub use shaders::LIGHTING_WGSL;
#[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
pub use shaders::validate_wgsl;

mod canvas;
pub use canvas::Canvas;

/// The physical keyboard keys used by [`Context::key_down`], such as
/// `KeyCode::KeyW`. Physical keys identify the key's position on the
/// keyboard (its scancode), independent of the active layout, which is what
/// game controls like WASD want.
pub use winit::keyboard::KeyCode;

/// The mouse buttons used by [`Context::mouse_button_down`], such as
/// `MouseButton::Left`.
pub use winit::event::MouseButton;

/// The window the frames are drawn into, reachable through
/// [`Context::window`]: the engine's `winit` window, to parent native
/// dialogs to (such as `rfd`'s file picker, through its `set_parent`) so
/// they open on top of the window, and for any window state the platform
/// exposes.
pub use winit::window::Window;

/// A physical-pixel size, for apps that ask the window for an exact
/// buffer's worth of it (see [`Window::request_inner_size`]).
pub use winit::dpi::PhysicalSize;
/// The fullscreen state a window carries: [`Config::fullscreen`] requests
/// one at startup, and [`Window::set_fullscreen`] swaps one in and out at
/// runtime through [`Context::window`]. `Fullscreen::Borderless(None)` —
/// the game's usual choice — fills the monitor the window sits on; on
/// macOS that is the platform's native fullscreen Space.
pub use winit::window::Fullscreen;

/// The gamepad buttons and axes used to query the gamepads reported by
/// [`Context::gamepads`], such as `Axis::LeftStickY` and `Button::South`,
/// as gilrs names them.
pub use gilrs::{Axis, Button, Gamepad};

mod particles;
pub use particles::*;

mod shaders;

mod text;

mod tween;
pub use tween::*;

mod collision;
pub use collision::*;

mod physics;
pub use physics::*;

mod bake;
pub use bake::*;

mod shapes;
pub use shapes::*;

pub mod assets;
/// Text kept under a name until the next launch: a file beside the
/// launch folder on the desktop, the browser's `localStorage` on the
/// web — one request, two worlds, as in [`assets`].
pub mod store;
#[cfg(not(target_arch = "wasm32"))]
pub mod tell;
pub mod watch;
pub use assets::{Assets, Table};
#[cfg(not(target_arch = "wasm32"))]
pub use tell::{Announcement, Teller, Tiding};
pub use watch::Watch;
pub mod map;
/// The crate's own RON subset: a dependency-free parser, tree model and
/// lossless writer (comments and verbatim atoms ride through the tree),
/// consumed by the `ron_view` and `sprite_util` examples — and by
/// anything else that must read a `.ron` file back out unchanged. Kept
/// namespaced because its names (`Val`, `Item`, `Doc`, `parse`…) are a
/// format's vocabulary, not the engine's.
pub mod ron;
pub mod tileset;

mod diagnostics;
pub use diagnostics::{Diagnostics, DiagnosticsFlags};

mod ui;
pub use ui::{
    Align, Answer, Col, ColSize, InputKind, ItemKind, Menu, MenuEvent, MenuItem, TextInput,
    TreeEvent, TreeLine, TreeOut, TreeSpec, TreeState, TreeStyle, Ui, UiStyle,
};

mod rng;
pub use rng::*;

#[cfg(not(target_arch = "wasm32"))]
mod audio;

/// Scratch folders for anything that needs one on disk: claimed rather than
/// assumed. Public because an example is a separate crate from this one's
/// tests and can reach neither a `pub(crate)` helper nor a `#[cfg(test)]`
/// module — so `courtyard`'s telling test invented its own
/// `temp_dir()`-and-pid naming, the exact pattern the module exists to
/// retire, and failed on every run whose shell handed cargo a POSIX `TMP`.
pub mod scratch;
#[cfg(not(target_arch = "wasm32"))]
pub use audio::{Audio, AudioError, Sound};

/// The per-frame context handed to [`Process::process`].
///
/// Derefs to the frame's [`Canvas`] (immediate draws) and
/// [`scene`](Context::scene) gives mutable access to the [`Scene`] passed to
/// [`run`]: mutate it here to animate it, and it is drawn after the process
/// returns.
pub struct Context<'c> {
    canvas: &'c mut Canvas,
    scene: &'c mut Scene,
    keys: &'c HashSet<KeyCode>,
    /// The character each held key typed as it went down, under the user's
    /// keyboard layout, in the order the keys went down (see
    /// [`Context::char_down`]).
    typed: &'c [(KeyCode, char)],
    /// The engine's live stretch filter, mutable so a running app can flip
    /// it (see [`Context::set_blit_filter`]).
    blit_filter: &'c mut SpriteFilter,
    /// The engine's live vsync state, mutable so a running app can flip
    /// the presentation mode (see [`Context::set_vsync`]).
    vsync: &'c mut bool,
    /// The engine's live fixed render size, mutable so a running app can
    /// change the quality of the stretch pass (see
    /// [`Context::set_render_size`]).
    render_size: &'c mut Option<[u32; 2]>,
    /// The engine's live bloom strength, mutable so a running app can turn the
    /// glow up, down, or on (see [`Context::set_bloom`]).
    bloom: &'c mut f32,
    /// The engine's live tone-map headroom, mutable so a running app can change
    /// what it does with light above white (see [`Context::set_tone_map`]).
    tone_map: &'c mut f32,
    /// The window this frame is drawn into, or `None` before the window
    /// exists.
    window: Option<&'c Window>,
    expected_fps: Option<f32>,
    /// The cursor's position in user coordinates, or `None` when the cursor
    /// is outside the window (or has never moved into it).
    mouse: Option<[f32; 2]>,
    /// The mouse buttons currently held down.
    mouse_buttons: &'c HashSet<MouseButton>,
    /// The mouse wheel's vertical movement since the previous frame, in
    /// lines (see [`Context::mouse_wheel`]).
    mouse_wheel: f32,
    /// The gamepad controller, or `None` when gilrs could not open the
    /// platform's input devices at startup (then no gamepad state exists).
    gilrs: Option<&'c gilrs::Gilrs>,
    /// The CPU time in milliseconds the engine spent processing the last
    /// completed frame (see [`Context::frame_processing_ms`]).
    frame_processing_ms: f64,
    /// The GPU draw calls the engine issued for the last completed frame
    /// (see [`Context::frame_draw_calls`]).
    frame_draw_calls: u32,
    /// The GPU draw calls the last completed frame spent on the
    /// [`Diagnostics`] overlay's own nodes (see
    /// [`Context::frame_diagnostic_draw_calls`]).
    frame_diagnostic_draw_calls: u32,
    /// The engine's exit flag, raised by [`Context::exit`]: the frame
    /// completes as drawn, and the loop then closes.
    exit: &'c mut bool,
    /// The engine's key freeze, read live (see [`Context::set_keys_frozen`]).
    keys_frozen: &'c mut bool,
    /// A close request raised between the last frame and this one
    /// (see [`Context::close_requested`]).
    close_requested: bool,
}

impl Context<'_> {
    /// Mutable access to the scene owned by [`run`].
    pub fn scene(&mut self) -> &mut Scene {
        &mut *self.scene
    }

    /// Whether the physical `key` is currently held down.
    ///
    /// The state is updated as keyboard events arrive, so it reflects every
    /// press and release since the previous frame.
    pub fn key_down(&self, key: KeyCode) -> bool {
        !*self.keys_frozen && self.keys.contains(&key)
    }

    /// [`Context::key_down`], unread by the key freeze: the app's modal
    /// reads its own keys through here while every other key stands
    /// dead (see [`Context::set_keys_frozen`]).
    pub fn key_down_raw(&self, key: KeyCode) -> bool {
        self.keys.contains(&key)
    }

    /// Whether a key held down right now typed the character `ch` as it
    /// went down, under the user's current keyboard layout.
    ///
    /// This is the layout-following sibling of [`Context::key_down`]:
    /// physical codes name US-ANSI key positions, so the key that types
    /// `'+'` lives wherever the user's layout puts it — left of `= ¨ ´`
    /// on a Swedish keyboard, say, where the US layout has its `-` key —
    /// and `char_down('+')` finds that user's `+` key wherever it is. The
    /// character is the one the press produced, so a modifier involved in
    /// the press (a macOS Option, which rewrites characters) shows up in
    /// it. Multi-character presses match on their first character.
    pub fn char_down(&self, ch: char) -> bool {
        !*self.keys_frozen && self.typed.iter().any(|&(_, c)| c == ch)
    }

    /// [`Context::char_down`], unread by the key freeze (see
    /// [`Context::key_down_raw`]).
    pub fn char_down_raw(&self, ch: char) -> bool {
        self.typed.iter().any(|&(_, c)| c == ch)
    }

    /// Every character a held key typed as it went down, under the user's
    /// keyboard layout, in the order the keys went down — the same
    /// layout-following truth [`Context::char_down`] answers one character
    /// at a time with, read whole. A text field that takes whatever the
    /// keyboard gives it walks this instead of asking after a fixed
    /// alphabet, so a layout's own characters arrive as plain news. The
    /// character stays in the list as long as its key is held, so this is
    /// the level [`Context::char_down`] reports, not a key's one-time edge.
    /// The key freeze silences it like it silences [`Context::char_down`].
    pub fn chars_held(&self) -> impl Iterator<Item = char> + '_ {
        self.chars_held_raw().filter(|_| !*self.keys_frozen)
    }

    /// [`Context::chars_held`], unread by the key freeze (see
    /// [`Context::char_down_raw`]).
    pub fn chars_held_raw(&self) -> impl Iterator<Item = char> + '_ {
        self.typed.iter().map(|&(_, c)| c)
    }

    /// Asks the engine to close the application when this frame is
    /// drawn. The frame completes — whatever the process draws last is
    /// what the window shows last — and the loop then ends, the same
    /// as if the window's close button was pressed.
    pub fn exit(&mut self) {
        *self.exit = true;
    }

    /// Freezes the keyboard reads: while frozen, [`Context::key_down`]
    /// and [`Context::char_down`] answer false for every key, so the
    /// game's keyboard controls stand down while a modal dialog holds
    /// the keys. The freeze is read live, effective the moment it is
    /// set; the dialog itself hears the keys through
    /// [`Context::key_down_raw`] and [`Context::char_down_raw`]. Held
    /// keys are remembered, not dropped: unfreezing mid-press finds
    /// them still down, and a key released while frozen shows no edge
    /// at all.
    pub fn set_keys_frozen(&mut self, frozen: bool) {
        *self.keys_frozen = frozen;
    }

    /// Whether the keyboard reads are frozen now (see
    /// [`Context::set_keys_frozen`]).
    pub fn keys_frozen(&self) -> bool {
        *self.keys_frozen
    }

    /// Whether the window's close was requested since the previous
    /// frame: the window manager's close button lands here — once, in
    /// the next frame — for an app that set [`Config::close_exits`]
    /// false. The request is read-once like the wheel's delta: a frame
    /// that never asks discards it, and the window stands regardless
    /// until the app closes it, most honestly through
    /// [`Context::exit`]. With the default policy the close button
    /// ends the app directly and this never reports.
    pub fn close_requested(&self) -> bool {
        self.close_requested
    }

    /// The window this frame is drawn into, or `None` before the window
    /// exists (it is created before the first frame, so it is `Some` for
    /// every frame that is actually drawn).
    ///
    /// It is the engine's [`Window`]: parent native dialogs to it (for
    /// example with `rfd::FileDialog::set_parent`) so they open on top of
    /// the window, and use it for any window state the platform exposes.
    pub fn window(&self) -> Option<&Window> {
        self.window
    }

    /// The filter that stretches the fixed [`Config::render_size`] buffer
    /// over the window — the upscaling filter (see
    /// [`Config::blit_filter`]).
    pub fn blit_filter(&self) -> SpriteFilter {
        *self.blit_filter
    }

    /// Sets the stretch filter at runtime: the mid-session sibling of
    /// setting [`Config::blit_filter`] at startup, effective from this
    /// frame's stretch pass on. The live change rebuilds the blit sampler
    /// and its bind group once, on the first frame that stretches with the
    /// new setting. Without [`Config::render_size`] there is no stretch to
    /// filter — the setting records faithfully and shows its effect the
    /// moment a fixed buffer ever runs.
    pub fn set_blit_filter(&mut self, filter: SpriteFilter) {
        *self.blit_filter = filter;
    }

    /// Whether frames are presented in sync with the display's vertical
    /// blank ("vsync") — the live state behind [`Config::vsync`], which
    /// [`Self::set_vsync`] flips at runtime.
    pub fn vsync(&self) -> bool {
        *self.vsync
    }

    /// Turns vsync on or off mid-run: the mid-session sibling of setting
    /// [`Config::vsync`] at startup. The flag flips with the call — from
    /// here the app is uncapped (`false`) or pinned (`true`) — while the
    /// swap chain takes the frame's end to agree: this frame still
    /// presents at the old mode, and the next presents at the new one,
    /// which is when [`Self::expected_fps`] starts reporting the change.
    /// In the browser the page owns the presentation cadence — every
    /// frame rides the browser's tick either way — so there the flip
    /// changes what the app reports, not what the compositor does.
    pub fn set_vsync(&mut self, on: bool) {
        *self.vsync = on;
    }

    /// The fixed render size this frame is being drawn into — the live
    /// state behind [`Config::render_size`] (which [`Self::set_render_size`]
    /// changes at runtime). `None` means the frame renders at the window's
    /// own resolution.
    pub fn render_size(&self) -> Option<[u32; 2]> {
        *self.render_size
    }

    /// How much the frame's bright light bleeds into its neighbours: the live
    /// strength behind [`Config::bloom`], which [`Self::set_bloom`] changes at
    /// runtime. `0.0` is no glow.
    pub fn bloom(&self) -> f32 {
        *self.bloom
    }

    /// Turns the glow up, down, or on, mid-run: the mid-session sibling of
    /// setting [`Config::bloom`] at startup.
    ///
    /// The strength itself costs nothing: it is the preset's weights in a uniform
    /// the stretch pass rewrites every frame, so a change lands on the frame that
    /// asks for it. What does cost is asking for a glow *at all* on a run that
    /// started without one. If the frame buffer can hold a value past 1.0 — the
    /// same condition that gives it an emissive target — then the first frame to
    /// see a non-zero strength builds the chain, six textures and nine bind
    /// groups, and pays for that on its own frame; §11 of the benchmarking notes
    /// measures the hitch. Where the buffer clips at 1.0 there is nothing for a
    /// chain to read: the strength records faithfully, says so in the log once,
    /// and shows its effect the moment a float buffer ever runs.
    pub fn set_bloom(&mut self, strength: f32) {
        *self.bloom = strength;
    }

    /// How much of the display's range is reserved for light above white: the
    /// live value behind [`Config::tone_map`], which [`Self::set_tone_map`]
    /// changes at runtime. `0.0` clips.
    pub fn tone_map(&self) -> f32 {
        *self.tone_map
    }

    /// Reserves room above display white, or takes it away: the mid-session
    /// sibling of setting [`Config::tone_map`] at startup.
    ///
    /// This one has no cost and no delay — the headroom is a single float in a
    /// uniform the stretch pass rewrites every frame — which is what makes it
    /// sane to drive from the frame's own content: a shot with a sun in it and
    /// the menu that follows it can ask for different headrooms on consecutive
    /// frames, and each gets what it asked for.
    ///
    /// It is one number for the whole window, and there is deliberately no
    /// per-layer version of it: the fold happens once, over the composed frame,
    /// so an interface and the world behind it are folded together. Keeping them
    /// apart needs a subtree that renders into a buffer of its own, which the
    /// scene tree cannot express today.
    pub fn set_tone_map(&mut self, headroom: f32) {
        *self.tone_map = headroom;
    }

    /// Fixes the render size — or lifts the fix — mid-run: the runtime
    /// sibling of [`Config::render_size`], and the lever behind a
    /// "quality" setting. `Some([w, h])` renders every frame into a
    /// buffer of exactly those physical pixels and stretches it over the
    /// window through the blit filter ([`Self::set_blit_filter`]); `None`
    /// returns to rendering at the window's own resolution.
    ///
    /// The change lands the way a window resize lands, one frame late:
    /// this frame is already measured against the old size, and the next
    /// renders through the new one — its offscreen buffer is built on
    /// demand, the old one retires, and [`Canvas::size`] starts reporting
    /// the new user space. An app that lays itself out from `ctx.size()`
    /// each frame needs no notice of the switch; a window shaped unlike
    /// the buffer letterboxes, as it always does under a fixed size.
    pub fn set_render_size(&mut self, size: Option<[u32; 2]>) {
        *self.render_size = size;
    }

    /// The frame rate this app is expected to run at, in frames per second.
    ///
    /// `Some(fps)` when vsync is on (see [`Self::vsync`]) and winit reports
    /// the refresh rate of the monitor the window sits on: with vsync,
    /// frames are presented once per vertical blank, at exactly that rate.
    /// `None` when vsync is off (presentation is uncapped, so there is no
    /// expected rate) or the refresh rate is unknown — the latter happens
    /// on some displays and in the browser.
    pub fn expected_fps(&self) -> Option<f32> {
        self.expected_fps
    }

    /// The CPU time, in milliseconds, the engine spent processing the last
    /// completed frame.
    ///
    /// The backend probes its own frame pipeline: the measurement starts
    /// just after the frame's surface acquire — so it includes this frame's
    /// [`Process::process`] call, the scene update, the draw list, and the
    /// command encoding — and stops when the frame's command buffer is
    /// submitted to the queue. The surface acquire, the present handoff to
    /// the display, and the wait for the next frame are excluded, so the
    /// value measures the CPU work of a frame rather than its on-screen
    /// duration — that is the `dt` [`Process::process`] receives. Before
    /// the first frame completes it is `0.0`.
    ///
    /// Compare it with `1000.0 / fps`: as the two approach each other the
    /// app becomes CPU-bound, and the gap between them is the headroom the
    /// [`Diagnostics`] overlay's processing-time chart shows.
    pub fn frame_processing_ms(&self) -> f64 {
        self.frame_processing_ms
    }

    /// The GPU draw calls the engine issued for the last completed frame.
    ///
    /// The backend counts one draw call per `pass.draw` / `pass.draw_indexed`
    /// it actually submits into the frame's render pass — a shape, a line, a
    /// sprite, a glyph quad, a chart polyline, a particle batch, and so on.
    /// Draws the engine skips are not counted: a shape fully outside the
    /// window, a background (which became the clear color), a light (which
    /// became part of the light field), or a particle batch with no live
    /// particles. Before the first frame completes it is `0`.
    ///
    /// This is the per-frame draw-call load of the app. In this engine each
    /// draw call also costs CPU work (a fresh uniform buffer, bind group,
    /// and scissor/pipeline state per draw), so a rising count shows up in
    /// the [`Diagnostics`] overlay's processing-time chart as well.
    pub fn frame_draw_calls(&self) -> u32 {
        self.frame_draw_calls
    }

    /// The GPU draw calls the last completed frame spent on the
    /// [`Diagnostics`] overlay's own nodes: the subset of
    /// [`frame_draw_calls`](Self::frame_draw_calls) whose draws the overlay
    /// produced — the text lines, the graph panels, the reference lines,
    /// and the chart polylines, one per glyph quad in the text.
    ///
    /// The overlay tags the scene nodes it creates with the
    /// [`SceneNode::diagnostic`] engine-managed marker, the marker rides
    /// onto every draw the nodes produce (the glyphs included), and the
    /// backend counts a tagged draw wherever it
    /// would count the total: the same skips (off-screen, background,
    /// light, empty) apply, so the value is a true subset of the total.
    /// Before the first frame completes it is `0`, like the total.
    pub fn frame_diagnostic_draw_calls(&self) -> u32 {
        self.frame_diagnostic_draw_calls
    }

    /// The mouse cursor's position in user coordinates (origin at the
    /// window's center, y up), or `None` when the cursor is outside the
    /// window.
    ///
    /// The position is updated as cursor events arrive, so it reflects the
    /// cursor's latest position rather than its position at frame start.
    /// While the cursor is outside the window — after it has left, or
    /// before it has first moved in — the last known position is no longer
    /// reported, so keep one yourself if you want the pointer to stick.
    pub fn mouse_position(&self) -> Option<[f32; 2]> {
        self.mouse
    }

    /// Whether the `button` mouse button is currently held down.
    ///
    /// The state is updated as mouse input events arrive, so it reflects
    /// every press and release since the previous frame. When the cursor
    /// leaves the window or the window loses focus, the held state is
    /// dropped, so a button can never appear stuck down.
    pub fn mouse_button_down(&self, button: MouseButton) -> bool {
        self.mouse_buttons.contains(&button)
    }

    /// The mouse wheel's vertical movement since the previous frame, in
    /// lines: positive when the wheel moves up (away from the user),
    /// negative when it moves down.
    ///
    /// The delta sums every wheel event that arrived since the previous
    /// frame — several notches may accumulate in one frame — and is consumed
    /// per frame: a frame that never reads it discards the delta. `0.0`
    /// when the wheel did not move.
    pub fn mouse_wheel(&self) -> f32 {
        self.mouse_wheel
    }

    /// The gamepads currently connected, in the order they connected.
    ///
    /// Each gamepad reports the buttons it has pressed and the values its
    /// axes rest at, updated as gamepad input events arrive, so the state
    /// reflects every event since the previous frame. Empty when no
    /// gamepad is connected, or when the platform's input devices could
    /// not be opened at startup.
    pub fn gamepads(&self) -> impl Iterator<Item = gilrs::Gamepad<'_>> {
        // `Option::iter` yields the controller once when it is present
        // and not at all when it is not, so one concrete iterator type
        // covers both cases: the connected gamepads, or nothing. The
        // iterator's ids are dropped here; the pads themselves are all
        // the user needs.
        self.gilrs.iter().flat_map(|g| g.gamepads().map(|(_, g)| g))
    }
}

impl std::ops::Deref for Context<'_> {
    type Target = Canvas;

    fn deref(&self) -> &Canvas {
        self.canvas
    }
}

impl std::ops::DerefMut for Context<'_> {
    fn deref_mut(&mut self) -> &mut Canvas {
        self.canvas
    }
}

/// Called once per frame; mutate the scene and draw into the canvas.
///
/// `ctx` gives mutable access to the scene owned by [`run`] (via
/// [`Context::scene`]) and derefs to the frame's [`Canvas`] for the
/// immediate draw methods. `dt` is the time in seconds
/// since the previous frame (`0.0` on the first frame, clamped to at most
/// `1.0`s to absorb stalls). Use it to advance animation state such as a
/// [`Tween`].
pub trait Process {
    /// Whether native standalone frames continue while the OS reports the
    /// main window occluded. Defaults to true, preserving game simulation and
    /// rendering behavior. Returning false suspends `process()` and GPU draws
    /// while hidden; the loop requests a maintenance wake every 20 ms so
    /// `native_about_to_wait()` can still run. Embedded and web loops are unchanged.
    fn render_when_occluded(&self) -> bool {
        true
    }

    /// Native standalone event-loop access for auxiliary windows. Embedded and
    /// web backends do not call this hook; no second event loop should be run.
    fn native_about_to_wait(&mut self, _event_loop: &winit::event_loop::ActiveEventLoop) {}
    /// Return true when an event belongs to an auxiliary window and was handled.
    fn native_window_event(
        &mut self,
        _event_loop: &winit::event_loop::ActiveEventLoop,
        _id: winit::window::WindowId,
        _event: &winit::event::WindowEvent,
    ) -> bool {
        false
    }

    /// An OS file dropped onto a native standalone window.
    fn file_dropped(&mut self, _path: std::path::PathBuf) {}
    /// Native file drag entered the window, or was cancelled/completed.
    fn file_hovered(&mut self, _path: Option<std::path::PathBuf>) {}
    /// Whether this application would use `path` if a file drag landed on it,
    /// asked while the drag is still outside — the one moment a drag can still
    /// be turned away. Defaults to false: a file this application has never said
    /// it can open is not a file it should promise to take.
    ///
    /// Only a guest is asked. A native standalone window on Windows gets no
    /// asking at all: winit answers every file drag it parses with `DROPEFFECT_COPY`
    /// before the application hears of it, so `file_dropped` is where a windowed
    /// process discovers what landed. A guest panel sits in a window someone
    /// else owns, and that someone asks first, because the answer is what the
    /// shell paints: accept and the pointer promises a copy, decline and the
    /// operator sees immediately that this panel is not a destination. Getting
    /// that answer wrong is worse than not being asked — a yes here is a promise
    /// the file will be used, and a panel that swallows one leaves the operator
    /// hunting for a file that never arrives.
    fn file_wanted(&self, _path: &std::path::Path) -> bool {
        false
    }

    fn process(&mut self, ctx: &mut Context, dt: f32);
}

/// Any closure `FnMut(&mut Context, f32)` is a [`Process`].
impl<F> Process for F
where
    F: FnMut(&mut Context, f32),
{
    fn process(&mut self, ctx: &mut Context, dt: f32) {
        self(ctx, dt);
    }
}

/// Options for [`run_configured`].
#[derive(Clone, Copy, Debug)]
pub struct Config {
    /// Present frames in sync with the display's vertical blank ("vsync").
    ///
    /// When `true`, frames are presented once per vertical blank and the
    /// frame rate is capped at the display's refresh rate — the rate
    /// [`Context::expected_fps`] reports. When `false`, frames are
    /// presented as soon as they are rendered, uncapped.
    ///
    /// This is the startup request; a running app can flip it (see
    /// [`Context::set_vsync`]), and the [`Diagnostics`] overlay answers
    /// Alt-V with exactly that.
    pub vsync: bool,
    /// Desired maximum number of frames queued for presentation.
    ///
    /// Defaults to `2`, preserving wgpu's usual buffering and allowing more
    /// CPU/GPU overlap. Set `1` for a shallower queue: this can reduce input
    /// latency, at the cost of less buffering to absorb timing variation.
    /// The per-frame time budget is unchanged. Actual buffering and waits
    /// depend on the graphics backend, driver, and presentation mode.
    ///
    /// `0` is clamped to `1`. This setting applies to native windows owned by
    /// Frost; embedded surfaces keep their host's configuration. The browser
    /// controls presentation for WebAssembly builds.
    pub frame_latency: u32,
    /// Open the window already fullscreen.
    ///
    /// `true` asks for [`Fullscreen::Borderless(None)`] at creation: the
    /// window fills the display it lands on — on macOS the platform's
    /// native fullscreen Space. The size requests still shape the frames
    /// around the transition, and [`Config::render_size`] still fixes
    /// what is rendered into it. The state is not locked: an app can
    /// flip it mid-run through [`Window::set_fullscreen`] on
    /// [`Context::window`]. Ignored on the web, where the canvas has no
    /// window to fill.
    pub fullscreen: bool,
    /// The window's initial inner size in logical pixels, `[width, height]`.
    ///
    /// Logical pixels are OS pixels: they equal physical pixels at 100%
    /// display scaling, but a scale factor of 2 doubles the panel pixels
    /// behind them — see [`Config::window_size_px`] for the physical-pixel
    /// request. `None` keeps the platform default (winit's default window
    /// size, or the web canvas's 900x600 default). The user can resize the
    /// window afterwards; this only sets the size it opens at.
    ///
    /// An opening request is an ambition, not a promise: a size larger
    /// than the primary monitor is clamped down to fit it, aspect
    /// preserved, so the window opens whole and centered rather than
    /// hanging off the screen.
    pub window_size: Option<[u32; 2]>,
    /// The window's initial inner size in *physical* pixels,
    /// `[width, height]`.
    ///
    /// winit converts the request through the monitor's scale factor, so
    /// `Some([1920, 1080])` opens a 1920x1080 framebuffer on every
    /// display: a 1920x1080-point window at 1.0 scale, and a
    /// 960x540-point one on a Retina Mac — the same physical window
    /// everywhere. Ignored on the web, where the canvas lives in CSS pixels
    /// and [`Config::window_size`] already says what it means. Wins over
    /// `window_size` when both are set; if both are `None` the platform
    /// default stands.
    ///
    /// The request sizes the *window*, not the user space: coordinates stay
    /// logical pixels ([`Canvas::size`]), so a fixed physical window is not
    /// a fixed render target — an app that lays itself out from
    /// `ctx.size()` adapts either way. For a fixed render target — art
    /// authored at one exact pixel size, rendered identically on every
    /// display — see [`Config::render_size`].
    ///
    /// Like [`Config::window_size`], a request larger than the primary
    /// monitor is clamped down to fit it, aspect preserved.
    pub window_size_px: Option<[u32; 2]>,
    /// Whether the user can resize the window. Default `true`.
    ///
    /// `false` removes the resize affordance (and pins the size with hard
    /// min/max bounds for window managers that ignore the style hint).
    /// Ignored on the web, where the page owns the canvas's size.
    pub resizable: bool,
    /// A fixed render size in *physical* pixels, `[width, height]`.
    ///
    /// The frame is rendered into an offscreen buffer of exactly this size
    /// and stretched over the whole window by one sampling pass — the
    /// classic "fixed virtual resolution" of game engines, plain blit and
    /// nothing smart. The app's user space is then the buffer's pixels:
    /// [`Canvas::size`] reports `render_size` and [`Canvas::scale_factor`]
    /// reports `1.0`, so an app authored at these pixels renders at exactly
    /// the same physical size on every display, and window resizes (and
    /// display density changes) only stretch the picture — never reflow it.
    /// When the window's surface happens to be exactly this size the buffer
    /// and the stretch pass are both skipped and the frame renders straight
    /// to the screen, so a window pinned with [`Config::window_size_px`] to
    /// the same numbers costs nothing over rendering directly.
    ///
    /// Stretched pixels are resampled, not re-rendered: text baked into a
    /// smaller buffer comes up soft, which is why apps that draw readable UI
    /// either leave this `None` (the default: the logical user space rides
    /// the display's own resolution, sharp at any density) or set it to the
    /// window's exact physical size.
    ///
    /// A window whose shape differs from the render size is never squashed:
    /// the buffer is presented letterboxed — the largest centered rectangle
    /// of the render size's aspect, black bars around it, and the mouse
    /// mapped through that rectangle (cursor coordinates past its edges
    /// report outside the play area, like an off-window position). A
    /// resizable window additionally gets an engine-side aspect lock: a
    /// drag to a wrong shape is answered with a request for the corrected
    /// one, so the corner slides along the diagonal. Maximization, tiling
    /// and window managers that decline the request simply letterbox.
    pub render_size: Option<[u32; 2]>,
    /// The filter that resamples the fixed `render_size` buffer when the
    /// stretch pass scales it to the window — the upscaling filter.
    /// Default [`SpriteFilter::Linear`].
    ///
    /// This only matters with [`Config::render_size`] set and a window
    /// whose surface differs from the buffer: without a fixed buffer there
    /// is no stretch to filter, and when the surface matches the buffer
    /// exactly the pass is skipped and every pixel lands one-for-one,
    /// filter irrelevant.
    ///
    /// [`SpriteFilter::Linear`] (bilinear) blends each output pixel from
    /// its neighbouring texels, smoothing scaled edges — the right default
    /// for authored art, and the only sane choice at the fractional
    /// ratios letterboxing and odd window sizes produce.
    /// [`SpriteFilter::Nearest`] copies one texel per output pixel whole,
    /// the pixel-art look: at an integer scale factor (a 1920x1080 buffer
    /// on a 3840x2160 surface, say) every texel becomes an exact block of
    /// screen pixels and hard edges stay hard. At fractional ratios the
    /// same filter shows its other face — uneven texel sizes, shimmering
    /// crawl while resizing — which is precisely the trade pixel purists
    /// make on purpose.
    pub blit_filter: SpriteFilter,
    /// How much the frame's bright light bleeds into its neighbours: bloom.
    ///
    /// `0.0` (the default) leaves the frame exactly as the shaders wrote it.
    /// Above that, the frame's own emission is blurred at four widths and
    /// added back over it, so a lamp lights the pixels around it and a bright
    /// window stops being a picture of brightness and starts being one. The
    /// number is a multiplier on the effect, not on the light: 0.5 is a
    /// restrained glow, 1.0 is the whole effect at the balance its levels are
    /// weighted for, and past that the glow starts eating the frame.
    ///
    /// What it takes: a frame buffer that can hold radiance past 1.0, which the
    /// engine gives a frame wherever the adapter offers `Rgba16Float` — not a
    /// switch, and not an HDR output, just the intermediate the frame is drawn
    /// into before it is folded down to the window, and
    /// emission in the scene to bloom — a node's own
    /// [`SceneNode::emission`](crate::SceneNode::emission), or a sprite's. The
    /// halo may be a different color from the surface throwing it; that is
    /// [`SceneNode::glow`](crate::SceneNode::glow).
    /// Where the frame buffer clips at 1.0, asking for bloom changes nothing
    /// and says so once in the log.
    ///
    /// What it costs: twelve render passes — four levels, each a downsample and
    /// two blurs. Measured +0.21 ms at a 1920×1080 buffer and +0.5 ms at
    /// 4112×2572 on an M4 Max, plus the emissive target the chain reads; both
    /// figures are the three-level chain, and the level since then buys width
    /// for what a pass costs (§9, §11 and §12 of the benchmarking notes).
    /// Twenty-five to thirty draw calls' worth, which is why the default is off
    /// and why asking for no glow on a frame is free: at zero strength the chain
    /// declines to run rather than computing a picture no one reads.
    ///
    /// This is the initial strength; [`Context::set_bloom`](crate::Context::set_bloom)
    /// is the live version. A run that starts here with `0.0` can still ask for a
    /// glow later, and pays for the chain's six textures and nine bind groups on
    /// the frame that asks — about 0.1 ms, once, and the same whatever the window
    /// size (§11).
    pub bloom: f32,
    /// How much of the display's range is reserved for light *above* white:
    /// the tone map's headroom.
    ///
    /// A frame buffer can hold 4.0 of radiance and a display cannot show it,
    /// so without a tone map the choice is made for you at the surface, and it
    /// is clipping — a lamp at 4.0 and a lamp at 1.1 both arrive as white, and
    /// the halo bloom just laid around them flattens with them. Asking for
    /// `0.15` reserves fifteen percent of the display range for everything
    /// above white and folds that everything into it in order, so the two lamps
    /// stay two different brightnesses and each keeps the colour it was
    /// authored with. The cost is stated once, in the shader: display white
    /// itself lands about half a headroom lower, so an ordinary frame comes out
    /// very slightly dimmed by the room its brightest pixels were given. `0.0`,
    /// the default, clips exactly as it always did.
    ///
    /// What the number does, worked out for `0.15`: the knee lands at 0.85,
    /// display white comes back at 0.925, four times white at 0.993, and
    /// sixteen times white at 0.999 — the whole over-white range of a scene
    /// living inside the last few percent of what a display can show. That is
    /// the trade this knob is, and it is a decision rather than a setting: a
    /// bigger headroom separates bright lamps further at the price of dimming
    /// every bright pixel in the frame, and no value of it makes the room
    /// free.
    ///
    /// Where a frame is ever shown on a surface that carries values past 1.0 —
    /// which frost cannot ask a display for today, so this is a note for whoever
    /// adds it — this normally wants to stay `0.0`, because there the overshoot
    /// is not a problem to fold away; it is the point.
    /// This is the initial headroom; [`Context::set_tone_map`](crate::Context::set_tone_map)
    /// is the live version. Changing it costs nothing — one float in a uniform the
    /// stretch pass rewrites every frame — so the value that suits a shot with a
    /// sun in it and the value that suits the menu after it do not have to be the
    /// same number, and neither has to wait for a restart.
    pub tone_map: f32,
    /// Whether the Escape key, on its own, ends the application.
    ///
    /// True is the classic convenience: every app closes at a keypress.
    /// An app that gives Escape a place in its own controls — a modal
    /// of its own, a selection to let go — sets this false and owns the
    /// key, closing the app through [`Context::exit`] when it means to.
    pub escape_exits: bool,
    /// Whether the window's close button, on its own, ends the
    /// application.
    ///
    /// True is the classic promise: the close button closes. An app
    /// with work worth keeping sets this false: the close request
    /// arrives at the process instead (see [`Context::close_requested`])
    /// and the app decides — typically by asking through a modal and
    /// closing with [`Context::exit`] when the answer is yes. The
    /// window stands until the app acts.
    pub close_exits: bool,
}

impl Default for Config {
    /// Vsync on, two frames of swap-chain latency, windowed, a resizable
    /// window, bilinear upscaling, no bloom, and the platform's default size.
    fn default() -> Self {
        Self {
            vsync: true,
            frame_latency: 2,
            fullscreen: false,
            window_size: None,
            window_size_px: None,
            resizable: true,
            render_size: None,
            blit_filter: SpriteFilter::Linear,
            bloom: 0.0,
            tone_map: 0.0,
            escape_exits: true,
            close_exits: true,
        }
    }
}

/// The GPU this process draws on, as its driver names it — `"Apple M4 Max"`,
/// `"RADV RAPHAEL_MENDOCINO"`, `"NVIDIA GeForce RTX 4090"` — or `None` before
/// startup has asked for an adapter.
///
/// Recorded once, where the adapter is requested. It is worth an API because a
/// GPU's numbers belong to that GPU: the committed bench baseline says
/// `taps-9 16.0 fps`, which is true of a Radeon 610M, and the same row on an
/// M4 Max reads 212.9 — so a tool that judges one against the other reports a
/// twelve-fold speedup on a build that changed nothing. Anything that stores a
/// measurement has to store which chip produced it, and it cannot do that
/// unless the engine says. This is the GPU as the driver sees it, not the CPU,
/// not the OS, and not necessarily stable across a driver update — which is
/// why callers that name a file after it also keep the full name inside it.
pub fn adapter_name() -> Option<&'static str> {
    ADAPTER_NAME.get().map(String::as_str)
}

/// The name [`adapter_name`] reports, fixed on first use: the first adapter
/// this process asked for is the one it draws on, and a later probe on another
/// thread must not overwrite the answer with a different device's name.
pub(crate) fn record_adapter_name(name: &str) {
    let _ = ADAPTER_NAME.set(name.to_string());
}

/// See [`adapter_name`]. `OnceLock` rather than a field because the name
/// outlives every handle: a baseline written after the window has closed still
/// has to be able to say what it measured.
static ADAPTER_NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Select a preferred backend for instances created through [`gpu_instance`].
///
/// No process environment is changed. Independently loaded Nice plugins make
/// the same surface-independent query in their own copy of Frost, then use the
/// preference for their editor surface. This aligns our windows on typical
/// systems, but cannot dictate the backend of arbitrary third-party plugins.
/// `WGPU_BACKEND`, when supplied by the launcher, takes precedence.
#[cfg(not(target_arch = "wasm32"))]
pub fn pin_gpu_backend() -> Option<wgpu::Backend> {
    if std::env::var_os("WGPU_BACKEND").is_some() {
        return None;
    }
    *PREFERRED_GPU_BACKEND.get_or_init(|| {
        let instance = Instance::default();
        block_on(instance.request_adapter(&RequestAdapterOptions::default()))
            .ok()
            .map(|adapter| adapter.get_info().backend)
    })
}

#[cfg(not(target_arch = "wasm32"))]
static PREFERRED_GPU_BACKEND: std::sync::OnceLock<Option<wgpu::Backend>> =
    std::sync::OnceLock::new();

/// Create an instance using the launcher's environment or our explicit backend
/// preference. Unlike process-environment mutation, this is safe after threads
/// or foreign plugins have started. Call [`pin_gpu_backend`] first to select a
/// preference; applications that do not call it keep wgpu's normal selection.
#[cfg(not(target_arch = "wasm32"))]
pub fn gpu_instance() -> wgpu::Instance {
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle().with_env();
    if std::env::var_os("WGPU_BACKEND").is_none()
        && let Some(Some(backend)) = PREFERRED_GPU_BACKEND.get()
    {
        descriptor.backends = wgpu::Backends::from(*backend);
    }
    wgpu::Instance::new(descriptor)
}

/// Opens the window and runs the event loop, calling `process` once per
/// frame and drawing `scene` after each call.
///
/// The scene is drawn every frame, *after* `process` returns, so `process`
/// can mutate it (via [`Context::scene`]) to animate it. Pass
/// [`Scene::default`] for apps that only use the immediate draw methods.
///
/// The window closes on Escape or when the user requests it.
#[cfg(not(target_arch = "wasm32"))]
pub fn run<P: Process>(scene: Scene, process: P) -> Result<(), Box<dyn Error>> {
    run_configured(scene, process, Config::default())
}

/// Same as [`run`], but with the given [`Config`].
///
/// Use it to turn vsync off (for uncapped frame rates), to open the window
/// at a specific [`Config::window_size`], or to inspect the expected frame
/// rate via [`Context::expected_fps`].
#[cfg(not(target_arch = "wasm32"))]
pub fn run_configured<P: Process>(
    scene: Scene,
    process: P,
    config: Config,
) -> Result<(), Box<dyn Error>> {
    log::info!("frost starting up");

    let instance = gpu_instance();
    let adapter = block_on(instance.request_adapter(&RequestAdapterOptions::default()))
        .expect("no suitable GPU adapter found");
    log::info!("using adapter: {:?}", adapter.get_info().name);
    record_adapter_name(&adapter.get_info().name);

    let (device, queue) = block_on(adapter.request_device(&DeviceDescriptor::default()))
        .expect("failed to create GPU device");

    let event_loop = EventLoop::new()?;
    let mut app = Frost::new(
        instance,
        adapter,
        device,
        queue,
        config.vsync,
        config.frame_latency,
        config.window_size,
        config.window_size_px,
        config.fullscreen,
        config.resizable,
        config.render_size,
        config.blit_filter,
        config.bloom,
        config.tone_map,
        config.escape_exits,
        config.close_exits,
        scene,
        process,
    );
    event_loop.run_app(&mut app)?;

    log::info!("event loop finished");
    Ok(())
}

/// Same as [`run`], but for `wasm32`.
///
/// In the browser, `request_adapter` and `request_device` are JS promises:
/// the first poll of each returns `Pending`, and the browser only resolves
/// the promise once the main thread is free — so the main thread cannot
/// block on it (blocking is exactly what would starve the resolution).
/// Instead, the window is shown immediately and the event loop (which never
/// blocks on the web) polls the setup future on every iteration; the first
/// frame is drawn as soon as the adapter and device resolve.
#[cfg(target_arch = "wasm32")]
pub fn run<P: Process>(scene: Scene, process: P) -> Result<(), Box<dyn Error>> {
    run_configured(scene, process, Config::default())
}

/// Same as [`run`](self::run), but with the given [`Config`].
#[cfg(target_arch = "wasm32")]
pub fn run_configured<P: Process>(
    scene: Scene,
    process: P,
    config: Config,
) -> Result<(), Box<dyn Error>> {
    log::info!("frost starting up");

    let instance = Instance::default();
    let event_loop = EventLoop::new()?;
    let mut app = WebFrost::new(
        instance,
        scene,
        process,
        config.vsync,
        config.frame_latency,
        config.window_size,
        config.window_size_px,
        config.fullscreen,
        config.resizable,
        config.render_size,
        config.blit_filter,
        config.bloom,
        config.tone_map,
        config.escape_exits,
        config.close_exits,
    );
    event_loop.run_app(&mut app)?;

    log::info!("event loop finished");
    Ok(())
}
