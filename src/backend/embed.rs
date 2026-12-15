//! The embeddable engine: frost as a guest in someone else's
//! application.
//!
//! The host — a plugin GUI, an editor, any app that already owns a
//! window, a wgpu device, and a way to be woken — hands frost a surface
//! and calls [`Embedded::frame`] once per redraw. Everything [`crate::run`]
//! does between waking and presenting happens there: the [`Process`] runs
//! with a delta time measured from the previous frame, the scene tree
//! visits, the draw list is rebuilt, and the surface presents. Everything
//! the event loop *owns* — window creation, OS events, the cadence of
//! waking — stays outside this module: the host translates its events into
//! the input setters below, at whatever rate it likes. A ~15 ms GUI timer
//! is the intended rhythm, and any other rhythm is legal: `dt` is
//! measured, never assumed.
//!
//! A guest differs from a windowed app in two rules, and both are about
//! whose thread this is. Nothing here blocks on the display: every
//! configure presents as soon as a frame is rendered. And nothing here
//! panics at a bad frame: a surface that will not configure, or will not
//! hand over a texture, skips the frame. [`Embedded::surface_lost`] asks for
//! replacement only after actual surface loss, not temporary occlusion or a
//! timeout. A failed call inside someone else's process is not frost's to end.
//!
//! ```
//! # fn example(
//! #     instance: &wgpu::Instance,
//! #     device: wgpu::Device,
//! #     queue: wgpu::Queue,
//! #     adapter: wgpu::Adapter,
//! #     surface: wgpu::Surface<'static>,
//! # ) -> Result<(), frost::embedded::FrameError> {
//! let scene = frost::Scene::new(frost::SceneNode {
//!     shape: Some(frost::Shape::Background {
//!         color: frost::Color { r: 0.1, g: 0.1, b: 0.14, a: 1.0 },
//!     }),
//!     ..Default::default()
//! });
//! let mut app = frost::embedded::Embedded::new(
//!     instance,
//!     device,
//!     queue,
//!     adapter,
//!     surface,
//!     wgpu::TextureFormat::Bgra8UnormSrgb,
//!     (800, 600),
//!     1.0,
//!     scene,
//!     MyProcess,
//!     frost::embedded::EmbeddedConfig::default(),
//! );
//! // Once per redraw, from wherever the host gets woken.
//! app.frame()
//! # }
//! # struct MyProcess;
//! # impl frost::Process for MyProcess {
//! #     fn process(&mut self, _ctx: &mut frost::Context, _dt: f32) {}
//! # }
//! ```

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use wgpu::{Adapter, Device, Instance, Queue, Surface, TextureFormat};

use crate::backend::app::Frost;
use crate::objects::{Scene, SpriteFilter};
use crate::{KeyCode, MouseButton, Process};

/// Startup settings for [`Embedded`]: the frame's rendering choices, all
/// of them live afterwards through the matching [`Context`] getters and
/// setters.
///
/// [`Context`]: crate::Context
#[derive(Clone, Copy, Debug)]
pub struct EmbeddedConfig {
    /// A fixed render size in physical pixels, or `None` to render at
    /// the surface's own resolution (see [`Context::render_size`]).
    /// The frame is rendered into a buffer of exactly this size and
    /// stretched over the surface; a surface of a different shape
    /// letterboxes — the largest centered rectangle of the buffer's
    /// aspect, bars included — and the mouse maps through that
    /// rectangle. Unlike a standalone window there is no aspect lock to
    /// fight the host's shape: the host asked for this rectangle, so the
    /// bars are the honest answer.
    ///
    /// [`Context::render_size`]: crate::Context::render_size
    pub render_size: Option<[u32; 2]>,
    /// The filter that resamples the fixed buffer when it is stretched
    /// (see [`Context::blit_filter`]); without [`Self::render_size`]
    /// there is no stretch to filter.
    ///
    /// [`Context::blit_filter`]: crate::Context::blit_filter
    pub blit_filter: SpriteFilter,
    /// The initial glow strength (see [`Context::set_bloom`]).
    ///
    /// [`Context::set_bloom`]: crate::Context::set_bloom
    pub bloom: f32,
    /// The initial tone-map headroom (see [`Context::set_tone_map`]).
    ///
    /// [`Context::set_tone_map`]: crate::Context::set_tone_map
    pub tone_map: f32,
    /// Hand the surface to a present desk: the swap chain — its
    /// configure, acquire and present, and every wait the display makes
    /// for them — lives on a frost thread of its own, and the host's
    /// thread paints the panel and posts the frame. The embedded path
    /// promises `AutoNoVsync` so a guest never blocks a host across a
    /// refresh; on drivers where the compositor extracts that promise
    /// from the present call itself — waiting inside `present` whatever
    /// the mode says — the desk is how the promise is actually kept. A
    /// host that drives its own beat and can afford the wait in its own
    /// ledger may leave this false; a third-party DAW never should.
    pub present_desk: bool,
}

impl Default for EmbeddedConfig {
    /// No fixed render size, bilinear upscaling, no bloom, no tone map,
    /// and the chain inline — the desk is opt-in until a host asks.
    fn default() -> Self {
        Self {
            render_size: None,
            blit_filter: SpriteFilter::Linear,
            bloom: 0.0,
            tone_map: 0.0,
            present_desk: false,
        }
    }
}

/// The reason [`Embedded::frame`] refused to render. Ordinary skipped
/// frames — a surface mid-resize, a texture the compositor would not
/// hand over — are not errors: the frame returns `Ok(())` having drawn
/// nothing, and [`Embedded::surface_lost`] says whether a fresh surface
/// is wanted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum FrameError {
    /// The GPU device is gone; no frame will render again until the
    /// host builds a new device (and hands frost a new `Embedded`).
    DeviceLost,
    /// The host last reported a zero-sized surface; there is nothing to
    /// draw into. A later [`Embedded::resize`] with a real size resumes
    /// rendering — the error stands for every frame called meanwhile,
    /// so a host that polls blindly notices without tracking anything.
    SizeInvalid,
}

/// The device limits a host should request so every frost pipeline fits.
///
/// frost's shape pipeline binds storage buffers visible to the fragment
/// stage; downlevel/WebGL2 limit profiles zero those out, and wgpu then
/// aborts with a validation panic the first time the engine builds a
/// bind group layout — inside *someone else's* host process. This is the
/// single source of truth for the request: the uplevel defaults frost
/// asks for its own device, with the resolution limits clamped to the
/// adapter so the request itself cannot fail on sizes.
pub fn device_limits(adapter: &wgpu::Adapter) -> wgpu::Limits {
    wgpu::Limits::defaults().using_resolution(adapter.limits())
}

/// The embeddable engine: the scene graph, the frame pipeline, and the
/// input state, driven one call per frame by the host.
///
/// All wgpu resources come from the caller — the instance, the device,
/// the queue, and the surface are the host's; frost only records,
/// submits, and presents through them. Nothing here creates or owns a
/// window, and nothing here blocks: the surface is configured
/// [`wgpu::PresentMode::AutoNoVsync`] forever, because a plugin must
/// never hold the host's main thread across a display refresh.
pub struct Embedded<P: Process> {
    frost: Frost<P>,
    device: Device,
    queue: Queue,
    /// The size and scale the host last reported, kept in the host's
    /// own units (physical pixels, raw scale): `Frost` derives a logical
    /// size from them, and `resize` compares and forwards the raw pair.
    physical: (u32, u32),
    scale_factor: f64,
    /// Raised by the device-lost callback installed in [`Self::new`]:
    /// the honest answer to "is this device dead", wgpu's own verdict
    /// rather than a guess from failed calls.
    device_lost: Arc<AtomicBool>,
}

impl<P: Process> Embedded<P> {
    /// Wraps a scene and process around the host's GPU and surface.
    ///
    /// `physical` is the surface's size in physical pixels and
    /// `scale_factor` the host window's scale (Retina: 2.0);
    /// `surface_format` is the format the host chose for the surface —
    /// frost configures the swap chain with it (upgraded to its sRGB
    /// twin where the hardware offers one, the choice frost has always
    /// made) and never with a surprise instead.
    ///
    /// Everything wgpu comes from the `instance` the host names, and the
    /// `adapter` must come from that same instance: wgpu ids are scoped
    /// to their instance's registry, so an adapter from anywhere else is
    /// a dangling number by the first capability question. The instance
    /// is asked, never allocated from — surface formats and texture
    /// features are all frost wants from it, and the host keeps it
    /// because the host is the one who rebuilds a lost surface.
    ///
    /// vsync is never used: every configure forces
    /// [`wgpu::PresentMode::AutoNoVsync`], which presents as soon as a
    /// frame is rendered and falls back gracefully where the uncapped
    /// modes are absent — a blocking `Fifo` present could stall the
    /// host's main thread for a refresh, and no guest in someone else's
    /// GUI has that right. The cadence belongs to the host's timer; the
    /// [`crate::Context::set_vsync`] flag still exists for apps that read
    /// it, but it moves no swap chain here.
    // Eleven parameters, but they are one GPU context's worth of state
    // and constructing it piecemeal is worse than one honest call.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        instance: &Instance,
        device: Device,
        queue: Queue,
        adapter: Adapter,
        surface: Surface<'static>,
        surface_format: TextureFormat,
        physical: (u32, u32),
        scale_factor: f64,
        scene: Scene,
        process: P,
        config: EmbeddedConfig,
    ) -> Self {
        // Fail fast, at construction, with an actionable message — rather
        // than later inside `Device::create_bind_group_layout` ("limit is 0,
        // count was 2"), which is where a host that requested downlevel /
        // WebGL2 limits would otherwise trip over the shape pipeline.
        let limits = device.limits();
        assert!(
            limits.max_storage_buffers_per_shader_stage >= 2,
            "frost's shape pipeline binds 2 storage buffers visible to the \
             fragment stage, but the host device was requested with \
             max_storage_buffers_per_shader_stage = {}. Request the device \
             with frost::embedded::device_limits(&adapter).",
            limits.max_storage_buffers_per_shader_stage
        );
        let device_lost = Arc::new(AtomicBool::new(false));
        {
            let flag = Arc::clone(&device_lost);
            device.set_device_lost_callback(move |reason, message| {
                log::error!("wgpu device lost ({reason:?}): {message}");
                flag.store(true, Ordering::Relaxed);
            });
        }
        // The windowed arguments are the ones a guest cannot have: no
        // requested window size, no fullscreen, no escape-quits-the-loop
        // (there is no loop, and no key of frost's should close the
        // host's window). `vsync: false` is not a preference here — a
        // guest's present mode is forced anyway — it is the honest value
        // for a frame whose next frame arrives whenever the host wakes. The
        // depth that follows it is inert for the same reason: a guest has no
        // window of its own, so `Frost::chain_latency` leaves the chain at
        // the surface's default — the two frames in flight the host's own
        // present mode expects.
        let mut frost = Frost::new(
            instance.clone(),
            adapter,
            device.clone(),
            queue.clone(),
            false,
            2,
            None,
            None,
            false,
            true,
            config.render_size,
            config.blit_filter,
            config.bloom,
            config.tone_map,
            false,
            false,
            scene,
            process,
        );
        if config.present_desk {
            // Say it before the attach: the surface goes to its desk as
            // it arrives, and from this frame no chain call this engine
            // makes happens on the host's thread again.
            frost.want_desk();
            // And the same law asked of the device itself. A desk
            // reconfigures its chain while the engine beside it keeps
            // submitting, and wgpu's answer to that collision is a
            // validation error raised through the device's uncaptured
            // sink — which by default panics, on whatever thread the
            // configure ran on. A panic is not something a guest may
            // hand a host, and certainly not on the thread whose only
            // duty is the chain: it would kill the presenter and leave
            // the panel frozen at its last frame. The desk's own
            // quiesce protocol keeps the collision rare; this keeps a
            // rare loss fatal to nothing. The error is said aloud, the
            // chain stays unconfigured, and the desk tries again on its
            // next pass.
            device.on_uncaptured_error(std::sync::Arc::new(move |error| {
                log::error!("frost: wgpu error on the desk's device: {error}");
            }));
        }
        frost.attach_surface(surface, surface_format, physical, scale_factor);
        Self {
            frost,
            device,
            queue,
            physical,
            scale_factor: scale_factor.max(0.01),
            device_lost,
        }
    }

    /// The surface changed shape: the host reports its new physical size
    /// and scale. Off macOS the layout and the swap chain both take the
    /// size at once — a DAW dragging a plugin panel sends the same storm
    /// of events a border drag does, and a chain that trails the panel
    /// shows the host's compositor scaling an old picture beside the new
    /// frames, which is the flicker; the rebuild itself costs ~6 ms and
    /// the driver demands it at `acquire` anyway (see the long comment on
    /// the windowed case, next to `RESIZE_SETTLE_MS`). Only the aspect
    /// correction waits for the host's pause, because it answers a size
    /// by moving the panel the host is holding. A scale-factor change
    /// applies at once: a density move is one event rather than a flight.
    /// On macOS everything lands the beat it arrives on, as Metal always
    /// has.
    pub fn resize(&mut self, physical: (u32, u32), scale_factor: f64) {
        let scale_changed = (scale_factor - self.scale_factor).abs() > f64::EPSILON;
        if physical != self.physical || scale_changed {
            // Native border drags can resize the view without delivering a
            // cursor event. Wait for fresh coordinates before hit-testing.
            self.frost.invalidate_cursor_position();
        }
        self.physical = physical;
        if scale_changed {
            self.scale_factor = scale_factor.max(0.01);
            self.frost.host_scale_factor(self.scale_factor as f32);
            // The scale path sizes from the stored logical size, which
            // still describes the *old* rectangle; take the new size the
            // ordinary way too so the two agree as soon as it settles.
            self.frost.host_resize(physical);
        } else {
            self.frost.host_resize(physical);
        }
    }

    /// Hands frost a fresh surface after the old one was lost — the
    /// compositor took it back (the host's [`Self::surface_lost`] says
    /// when), and the host has built another over the same window with
    /// the same device. The swap chain and the pipelines that were built
    /// against its format follow the new surface; the scene, the texture
    /// caches, and the uniform arena ride through untouched.
    pub fn replace_surface(&mut self, surface: Surface<'static>, surface_format: TextureFormat) {
        self.frost
            .attach_surface(surface, surface_format, self.physical, self.scale_factor);
    }

    /// Whether acquisition reported a lost native surface that the host should
    /// recreate and pass to [`Self::replace_surface`]. Occlusion and timeouts
    /// merely skip a frame and return false; outdated configurations are repaired
    /// in place. A hidden panel must not rebuild its pipelines on every tick.
    pub fn surface_lost(&self) -> bool {
        self.frost.surface_lost()
    }

    /// One frame: what a redraw does per tick — settle a pending resize,
    /// run the [`Process`] with the `dt` since the previous frame, visit
    /// the scene, rebuild the draw list, and present. Non-blocking: the
    /// call returns when the commands are submitted, never when they
    /// retire on the GPU.
    ///
    /// A frame with nothing to draw (no surface, a texture mid-flight) is
    /// a skip, not an error: `Ok(())` and no work, with
    /// [`Self::surface_lost`] as the reason. `Err` means the call is
    /// pointless until something outside changes:
    pub fn frame(&mut self) -> Result<(), FrameError> {
        if self.device_lost.load(Ordering::Relaxed) {
            return Err(FrameError::DeviceLost);
        }
        if self.physical.0 == 0 || self.physical.1 == 0 {
            return Err(FrameError::SizeInvalid);
        }
        self.frost.step();
        if self.device_lost.load(Ordering::Relaxed) {
            return Err(FrameError::DeviceLost);
        }
        Ok(())
    }

    /// What the frame that [`Self::frame`] just ran drew, in CPU
    /// milliseconds: from after the surface acquire to the command
    /// submission, with the swap chain's waits excluded — the acquire
    /// waited for a back buffer and the present handoff waits for the
    /// compositor, and both are the driver admitting a frame, which the
    /// host's own beat meter already charges. `0.0` when the frame
    /// skipped. A host reads this immediately after `frame` to say what
    /// the panel's paint cost; it is the number
    /// `nice_common::frame::report_paint` carries.
    pub fn last_frame_cpu_ms(&self) -> f64 {
        self.frost.frame_cpu_ms()
    }

    // ==================== input ====================
    //
    // The host translates its OS events into the calls below; each is the
    // event-loop arm it replaces, writing the same state the arm wrote.

    /// A physical key went down (`down == true`) or up. The character the
    /// press types is a separate call, [`Self::add_text`] — call it right
    /// after a press, with the character the host's event carries (its
    /// layout-translated logical key), or not at all for keys that type
    /// nothing.
    pub fn set_key(&mut self, code: KeyCode, down: bool) {
        self.frost.set_key(code, down);
    }

    /// Reports the modifier *state*, for hosts that track a bitmask
    /// rather than individual key events. frost has no modifier state of
    /// its own — a Shift is a key like any other — so this is shorthand
    /// for the four left-hand modifier codes, each moved only if its
    /// state changed. A host that forwards raw key events already has the
    /// true left/right codes; it should call [`Self::set_key`] and leave
    /// this alone. One source of truth, whichever the host has.
    pub fn set_modifiers(&mut self, shift: bool, ctrl: bool, alt: bool, logo: bool) {
        self.set_key(KeyCode::ShiftLeft, shift);
        self.set_key(KeyCode::ControlLeft, ctrl);
        self.set_key(KeyCode::AltLeft, alt);
        self.set_key(KeyCode::SuperLeft, logo);
    }

    /// The cursor moved to `(x, y)` in **logical** (CSS / point) pixels
    /// from the surface's upper-left corner, y down — the unit the host's
    /// own widgets count in, at the `scale_factor` reported to
    /// [`Self::new`] or [`Self::resize`]. frost multiplies by the scale
    /// internally: the frame's own cursor path stores physical pixels,
    /// and a host holding logical ones should not have to know that.
    /// Coordinates outside the surface are legal and mean what they say —
    /// over the next window over, still "inside" until the host says
    /// [`Self::cursor_left`].
    pub fn set_cursor(&mut self, x: f64, y: f64) {
        self.frost.set_cursor(x, y);
    }

    /// Hide the cursor position from hit testing until the host reports it
    /// again, while preserving held mouse buttons.
    pub fn invalidate_cursor_position(&mut self) {
        self.frost.invalidate_cursor_position();
    }

    /// The cursor left the surface: the position reads as absent
    /// ([`Context::mouse_position`] answers `None`) and held buttons are
    /// dropped, because a release outside the window may never arrive.
    ///
    /// [`Context::mouse_position`]: crate::Context::mouse_position
    pub fn cursor_left(&mut self) {
        self.frost.cursor_left();
    }

    /// A mouse button went down (`down == true`) or up.
    pub fn set_mouse_button(&mut self, button: MouseButton, down: bool) {
        self.frost.set_mouse_button(button, down);
    }

    /// The mouse wheel moved. `dy` is in lines — one unit per notch, the
    /// way the line-delta events speak; a host holding pixel deltas
    /// should divide by 120 first, the same conversion the frame path
    /// applies. `dx` is received and unused: frost has never tracked a
    /// horizontal wheel.
    pub fn scroll(&mut self, dx: f64, dy: f64) {
        let _ = dx;
        self.frost.scroll(dy as f32);
    }

    /// The character typed by the key of the most recent
    /// [`Self::set_key`] press that is still held — the layout-following
    /// half of key input (see [`Context::char_down`]), what lets the
    /// diagnostics overlay find Alt+'+' on a keyboard whose `+` is
    /// nowhere near the US position. A character with no live press
    /// passes: frost's state only ever asks "which held key typed this".
    ///
    /// [`Context::char_down`]: crate::Context::char_down
    pub fn add_text(&mut self, ch: char) {
        self.frost.note_key_char(ch);
    }

    /// The surface gained or lost keyboard focus. Losing it clears every
    /// held key and button — their releases may never arrive — exactly as
    /// the focus event does for a windowed app; regaining it remembers
    /// nothing.
    pub fn set_focused(&mut self, focused: bool) {
        self.frost.set_focused(focused);
    }

    /// The OS is dragging `path` over the surface, or `None` says that drag has
    /// left it — [`Process::file_hovered`], which is what a guest calls what a
    /// windowed app gets from its window events.
    ///
    /// This is the hook that makes a panel drop-able. The windowed path has a
    /// file drop handed to it by its own event loop; a guest has whoever owns
    /// its window, and on Windows that owner is baseview, which registers an
    /// OLE drop target on the child window and turns `CF_HDROP` into paths —
    /// then asks the host's handler whether the drag is wanted. Forwarding here
    /// is that answer, spoken to the panel.
    pub fn file_hovered(&mut self, path: Option<PathBuf>) {
        self.frost.note_file_hovered(path);
    }

    /// A file landed on the surface: [`Process::file_dropped`], same door. The
    /// hover is cleared before the landing is announced, so a panel that paints
    /// a drop target from the hover alone stops painting it the moment the file
    /// is taken; a host forwarding a drop does not have to know that.
    ///
    /// Feed [`Self::set_cursor`] with the drag's own position first when the
    /// event carries one. A guest has no window to ask where the pointer is —
    /// `Context::mouse_position` reads what the host last reported — so a drop
    /// whose position is never reported lands at whatever the last reported
    /// position was, which for a panel the mouse only just entered is the wrong
    /// end of the canvas.
    pub fn file_dropped(&mut self, path: PathBuf) {
        self.frost.note_file_dropped(path);
    }

    /// Whether the panel would use `path` if a drag landed it — the answer a
    /// host should give the platform when the platform asks, which on Windows it
    /// does before a drag is allowed to become a drop.
    ///
    /// Ask this instead of deciding for the panel. The panel's [`Process`] is the
    /// only thing that knows which files it can open, and the answer is shown to
    /// the operator as the drag's cursor: promising a copy the panel will not use
    /// is a worse outcome for them than declining the drag outright.
    ///
    /// [`Process`]: crate::Process
    pub fn file_wanted(&self, path: &Path) -> bool {
        self.frost.file_wanted(path)
    }

    // ==================== state ====================

    /// Mutable access to the scene the engine draws every frame — the
    /// same [`Scene`] the [`Process`] reaches through [`Context::scene`],
    /// reachable between frames too.
    ///
    /// [`Context::scene`]: crate::Context::scene
    pub fn scene(&mut self) -> &mut Scene {
        self.frost.scene()
    }

    /// The host's device, as handed to [`Self::new`].
    pub fn device(&self) -> &Device {
        &self.device
    }

    /// The host's queue, as handed to [`Self::new`].
    pub fn queue(&self) -> &Queue {
        &self.queue
    }

    /// Whether the [`Process`] asked to leave this frame or an earlier
    /// one (see [`Context::exit`]). frost drew its last frame and keeps
    /// drawing; the flag stands until [`Self::clear_exit`] — the host owns
    /// the window's lifetime and decides what an exit means.
    ///
    /// [`Context::exit`]: crate::Context::exit
    pub fn exit_requested(&self) -> bool {
        self.frost.exit_requested()
    }

    /// Answers an exit request by keeping the engine alive; the flag is
    /// free to be raised again by a stubborn process.
    pub fn clear_exit(&mut self) {
        self.frost.clear_exit();
    }
}

// ==================== the size pump ====================

pub use crate::backend::size_pump::Pump as SizePump;

/// Arm the size pump on a native window (a `HWND`, as an integer), so
/// that a border drag of that window draws each new size before the
/// compositor shows it — the fix for the stretched-frame lag a Windows
/// drag otherwise carries (see the [`crate::embedded`] tour's resize
/// notes; the mechanics are in `frost`'s size-pump module).
///
/// For a windowed frost app this is automatic; the call exists for the
/// guest whose window baseview (or any other owner) created — a
/// standalone plugin on Windows has a border, and its engine is an
/// `Embedded` the windowed path never sees. `pump` is called from inside
/// the window's own messages, on the window's UI thread, with the client
/// size the drag is about to apply: the contract is to resize, draw and
/// present at that size before returning. With [`Embedded`]: report the
/// size with [`Embedded::resize`], then run [`Embedded::frame`] — that
/// order presents the frame the rectangle is about to need.
///
/// A window with no border of its own — a plugin GUI inside a host's
/// panel — never runs a sizing loop, and is armed the same way: every
/// resize proposal it is sent comes from the host laying it out, at a
/// drag's rate, and gets the same drawn answer.
///
/// Returns false (and arms nothing) where there is no pump to install:
/// every platform but Windows, and handles that are not live windows.
/// Idempotent per handle: re-arming replaces the pump without stacking a
/// second one, and the window's destroy message unarms it, so a forgotten
/// [`detach_size_pump`] costs nothing after the window dies.
pub fn attach_size_pump(window: isize, pump: SizePump, context: *mut std::ffi::c_void) -> bool {
    crate::backend::size_pump::attach(Some(window), pump, context)
}

/// Disarm the pump on a window; disarming one never armed is nothing.
/// See [`attach_size_pump`] for why the handle is a bare integer and
/// [`SizePump`] for what gets called.
pub fn detach_size_pump(window: isize) {
    crate::backend::size_pump::detach(window);
}

/// Whether the system's sizing loop currently holds this window — its
/// border or title bar is being dragged right now. True only between
/// the loop's enter and exit messages, and only on Windows, where such
/// a loop exists; a window no pump has seen answers false. A host uses
/// this to tell a drag's proposals from an ordinary resize: the loop
/// never rests mid-drag, so a size event that finds it held is one step
/// of the drag, and re-asserting a correction over that step would
/// rubber-band the window the user is moving.
pub fn is_sizing(window: isize) -> bool {
    crate::backend::size_pump::is_sizing(window)
}
