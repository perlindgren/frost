//! One renderer/window lifecycle for the entire plugin family.
use crate::editor::{Factory, WindowConfig, WindowState};
use baseview::{EventStatus, HandlerError, WindowContext, WindowHandler};
use frost::embedded::{Embedded, EmbeddedConfig, FrameError};
use nice_common::WindowGeom;
use nice_common::chord::{Chord, Chords};
use nice_plug::context::gui::GuiContext;
use std::{
    cell::{Cell, RefCell},
    sync::Arc,
};

pub(crate) struct PluginWindow<U: frost::Process + 'static> {
    window: WindowContext,

    frame: FrameDriver<U>,
    state: Arc<dyn WindowState>,
    standalone: bool,

    /// What the event stream has said about the keys the undo chord is made of,
    /// and the box its answers land in for the panel to run next frame. Both
    /// belong to this window: `Chords` because a second instance of the same
    /// plugin must not undo the first one's work, and the reader because a window
    /// that goes away unfocused will not say which keys it was holding.
    chord: Cell<Chord>,
    chords: Arc<Chords>,

    /// Last geometry successfully written; size changes persist on every OS.
    geom_saved: Cell<Option<WindowGeom>>,
}

struct Engine<U: frost::Process + 'static> {
    /// The instance that the surface, adapter, and device were all made
    /// from. wgpu 30 scopes resource ids to their instance's registry, so
    /// a surface-lost repair MUST re-create the surface on this very
    /// instance — a fresh one would make every stored id cross registries.
    instance: wgpu::Instance,
    /// Owns the `wgpu::Surface` internally; resize handled by `Embedded`.
    /// A *lost* surface is detected via `Embedded::surface_lost()` and
    /// repaired with `replace_surface(fresh, format)`.
    embedded: Embedded<U>,
    format: wgpu::TextureFormat,
}

impl<U: frost::Process + 'static> PluginWindow<U> {
    pub fn new(
        window: WindowContext,
        state: Arc<dyn WindowState>,
        factory: Factory<U>,
        config: WindowConfig,
        gui_context: Option<GuiContext>,
        standalone: bool,
    ) -> Result<Self, HandlerError> {
        let chords = Arc::new(Chords::new());
        let frame = FrameDriver {
            window: window.clone(),
            engine: RefCell::new(None),
            factory,
            config,
            gui_context,
            chords: Arc::clone(&chords),
            frames: std::sync::atomic::AtomicU64::new(0),
        };
        let this = Self {
            window,
            frame,
            state,
            standalone,
            chord: Cell::new(Chord::default()),
            chords,
            geom_saved: Cell::new(None),
        };
        this.frame.spawn_engine()?;
        #[cfg(all(windows, feature = "unsafe"))]
        if this.standalone && this.state.allow_placement() {
            let _ = window_position::restore(
                &this.window.platform_handle(),
                this.state.pending_position(),
            );
        }
        this.state.resized(this.window.size());
        this.persist_geometry();
        Ok(this)
    }

    /// Poll placement where the platform wrapper exposes it. Size persistence
    /// runs directly in the resize path on all platforms.
    #[cfg(all(windows, feature = "unsafe"))]
    fn track_geometry(&self) {
        if !self.standalone {
            return;
        }
        if !self.state.allow_placement() {
            return;
        }
        if let Ok(position) = window_position::top_left(&self.window.platform_handle()) {
            self.state.set_position(position);
            self.persist_geometry();
        }
    }

    fn persist_geometry(&self) {
        if !self.standalone {
            return;
        }
        let size = self.state.logical_size();
        if size.width <= 0.0 || size.height <= 0.0 {
            return; // Minimization must not replace the last usable size.
        }
        let position = self.state.position();
        let geometry = WindowGeom {
            x: position.map(|point| point.0),
            y: position.map(|point| point.1),
            width: size.width,
            height: size.height,
        };
        if self.geom_saved.get() == Some(geometry) {
            return;
        }
        match self.state.save_geometry(geometry) {
            Ok(()) => self.geom_saved.set(Some(geometry)),
            Err(error) => eprintln!(
                "{}: could not save window geometry: {error}",
                self.frame.config.title
            ),
        }
    }
}

impl<U: frost::Process + 'static> WindowHandler for PluginWindow<U> {
    fn draw(&self) -> Result<(), HandlerError> {
        #[cfg(all(windows, feature = "unsafe"))]
        self.track_geometry();
        self.frame.tick()?;
        if let Some(size) = self.state.take_resize_request() {
            #[cfg(target_os = "macos")]
            let maximized = macos_metal_view::window_layout(&self.window.platform_handle())
                .ok()
                .flatten()
                .is_some_and(|layout| layout.maximized);
            #[cfg(not(target_os = "macos"))]
            let maximized = false;
            if !maximized && let Err(error) = self.window.resize(size) {
                // A host may refuse a resize; keep the current editor usable.
                eprintln!(
                    "{}: editor resize declined: {error}",
                    self.frame.config.title
                );
            }
        }
        // Use Baseview's coalesced redraw API on every target. On macOS its
        // own display link drives this draw callback; no second link is needed.
        self.window.request_redraw();
        Ok(())
    }

    fn on_event(&self, event: baseview::Event) -> EventStatus {
        // The undo chord first, and off the event rather than off what the panel
        // samples next frame: frost keeps the *level* of a key, and a quick tap
        // can have both its press and its release fall between two frames. The
        // event then goes on to the panel untouched — `Z` still types.
        if let Some(direction) = crate::chord::read(&self.chord, &event) {
            self.chords.note(direction);
        }
        if let Ok(mut guard) = self.frame.engine.try_borrow_mut()
            && let Some(engine) = guard.as_mut()
        {
            crate::input::forward(&mut engine.embedded, event, self.window.size().scale_factor);
        }
        self.window.request_redraw();
        EventStatus::Captured
    }

    fn resized(&self, new_size: baseview::WindowSize) -> Result<(), HandlerError> {
        // Hosts negotiate plugin sizes through ResizeHint. Standalone windows
        // have no host, so apply an opted-in aspect ratio here as well.
        #[cfg(target_os = "macos")]
        let screen = macos_metal_view::window_layout(&self.window.platform_handle())
            .ok()
            .flatten()
            .map(|layout| (layout.maximum_content_size, layout.maximized));
        #[cfg(not(target_os = "macos"))]
        let screen: Option<([f64; 2], bool)> = None;
        if let Some((_, maximized)) = screen {
            self.state.maximized_changed(maximized);
        }
        let hint = self
            .state
            .resize_hint()
            .unwrap_or(self.frame.config.resize_hint);
        let minimum = self
            .state
            .minimum_size()
            .unwrap_or(self.frame.config.min_size);
        if self.standalone && hint.preserve_aspect_ratio {
            let previous = self.state.logical_size();
            if let Some([width, height]) = crate::sizing::aspect_size(
                [new_size.logical.width, new_size.logical.height],
                [f64::from(previous.width), f64::from(previous.height)],
                [f64::from(minimum.width), f64::from(minimum.height)],
                hint.aspect_ratio_width as f64 / hint.aspect_ratio_height as f64,
                screen,
            ) {
                self.window
                    .resize(nice_plug::editor::dpi::LogicalSize::new(width, height))?;
                return Ok(());
            }
        }
        self.state.resized(new_size);
        self.persist_geometry();
        #[cfg(target_os = "macos")]
        macos_metal_view::prepare(&self.window.platform_handle(), new_size.scale_factor)
            .map_err(|error| HandlerError::from(std::io::Error::other(error)))?;

        let Ok(mut guard) = self.frame.engine.try_borrow_mut() else {
            return Ok(());
        };
        if let Some(engine) = guard.as_mut() {
            // Embedded debounces swap-chain rebuilds internally (settles 100ms
            // after the last size event; scale changes apply instantly).
            engine.embedded.resize(
                (new_size.physical.width, new_size.physical.height),
                new_size.scale_factor,
            );
        }
        Ok(())
    }
}

// Owned by the window thread. Baseview cancels its display/timer callbacks
// when the editor closes.
struct FrameDriver<U: frost::Process + 'static> {
    window: WindowContext,
    engine: RefCell<Option<Engine<U>>>,
    factory: Factory<U>,
    config: WindowConfig,
    gui_context: Option<nice_plug::context::gui::GuiContext>,
    /// Handed to the panel when the engine is built, and handed over again if the
    /// device is lost and the panel is rebuilt: the box belongs to the window, so
    /// a panel that comes back starts listening on the same one.
    chords: Arc<Chords>,
    /// Ticks answered, for `trace_frame`.
    frames: std::sync::atomic::AtomicU64,
}

/// Whether the editor heartbeat lines are wanted. Read once: the variable is set
/// before a plugin is loaded or an editor opened, so there is no moment in which
/// a running editor could change it, and a per-frame `getenv` is not free.
fn trace_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("NICE_EDITOR_TRACE").is_some())
}

/// One heartbeat every hundred frames, from inside the plugin.
///
/// The host's frame pump asks for one frame at a time and withholds the next
/// request until it can see that the last one was answered, so every fix to a
/// stuck editor ends up asking the same question: are ticks still arriving, and
/// how often? Nothing the host logs can answer that — the frame happens in the
/// plugin, on the host's thread, and the host only knows it posted a message.
/// A hundred frames is about a second and a half at the rate the pump aims for,
/// so a live editor is one line every so often and a silent one is the absence.
fn trace_frame(title: &str, frames: &std::sync::atomic::AtomicU64) {
    use std::sync::atomic::Ordering::Relaxed;
    if !trace_on() {
        return;
    }
    let nth = frames.fetch_add(1, Relaxed);
    if nth.is_multiple_of(100) {
        eprintln!("[editor] '{title}': frame {nth}");
    }
}

/// Which graphics API this editor ended up drawing on, and on which adapter.
///
/// A plugin picks its device per window, for a surface the host never sees,
/// while the host has already picked one for its own window. When the two
/// picks disagree the process holds two or three live device contexts and the
/// host's UI thread switches between them once per frame per window — which is
/// the difference between a frame costing a millisecond and a quarter of a
/// second, and it is invisible in every log we kept until this one.
/// `NICE_EDITOR_TRACE=1` prints the pick once per editor, so "moving the rack
/// is laggy with two editors open" is answerable from a log line instead of
/// from a debugger nobody has installed.
fn trace_backend(title: &str, adapter: &wgpu::Adapter) {
    if !trace_on() {
        return;
    }
    let info = adapter.get_info();
    eprintln!(
        "[editor] '{title}': drawing on {:?}, adapter {:?} ({:?})",
        info.backend, info.name, info.device_type
    );
}

impl<U: frost::Process + 'static> FrameDriver<U> {
    fn spawn_engine(&self) -> Result<(), HandlerError> {
        let size = self.window.size();
        let scale = size.scale_factor;

        #[cfg(target_os = "macos")]
        macos_metal_view::prepare(&self.window.platform_handle(), scale)
            .map_err(|error| HandlerError::from(std::io::Error::other(error)))?;
        frost::pin_gpu_backend();
        let instance = frost::gpu_instance();
        let surface = pollster::block_on(async {
            let surface = instance.create_surface(self.window.platform_handle())?;
            let adapter = instance
                .request_adapter(&wgpu::RequestAdapterOptions {
                    // Match the host's adapter preference. Backend selection is
                    // explicit in gpu_instance; no process environment is changed.
                    compatible_surface: Some(&surface),
                    ..Default::default()
                })
                .await
                .map_err(|e| HandlerError::from_boxed(format!("{e}").into()))?;
            let (device, queue) = adapter
                .request_device(&wgpu::DeviceDescriptor {
                    label: Some(self.config.title),
                    required_features: wgpu::Features::empty(),
                    required_limits: frost::embedded::device_limits(&adapter),
                    memory_hints: wgpu::MemoryHints::MemoryUsage,
                    ..Default::default()
                })
                .await
                .map_err(|e| HandlerError::from_boxed(e.to_string().into()))?;
            Ok::<_, HandlerError>((surface, adapter, device, queue))
        })?;
        let (surface, adapter, device, queue) = surface;
        trace_backend(self.config.title, &adapter);

        let mut surface_config = surface
            .get_default_config(
                &adapter,
                size.physical.width.max(1),
                size.physical.height.max(1),
            )
            .ok_or_else(|| HandlerError::from_boxed("no surface config".into()))?;
        // Plugins must never block the host main thread:
        surface_config.present_mode = wgpu::PresentMode::AutoNoVsync;
        surface.configure(&device, &surface_config);
        let format = surface_config.format;

        let (scene, ui) = (self.factory)(self.gui_context.clone(), Arc::clone(&self.chords));

        // The instance and the adapter move in: frost keeps both for capability
        // queries, and both must be the very ones this device and surface came
        // from — wgpu 30 scopes every id to its instance's registry.
        let embedded = Embedded::new(
            &instance,
            device.clone(),
            queue.clone(),
            adapter,
            surface,
            format,
            (size.physical.width, size.physical.height),
            scale,
            scene,
            ui,
            EmbeddedConfig::default(),
        );

        *self.engine.borrow_mut() = Some(Engine {
            instance,
            embedded,
            format,
        });
        Ok(())
    }

    fn tick(&self) -> Result<(), HandlerError> {
        trace_frame(self.config.title, &self.frames);
        let Ok(mut guard) = self.engine.try_borrow_mut() else {
            return Ok(());
        };
        match guard.as_mut() {
            Some(engine) => match engine.embedded.frame() {
                // frame() may return Ok while having drawn nothing: the
                // honest loss signal is surface_lost(). Repair in place with
                // a fresh surface — on the SAME instance as device/adapter
                // (see Engine::instance).
                Ok(()) => {
                    if engine.embedded.surface_lost() {
                        let fresh = engine
                            .instance
                            .create_surface(self.window.platform_handle())
                            .map_err(|e| HandlerError::from_boxed(e.to_string().into()))?;
                        engine.embedded.replace_surface(fresh, engine.format);
                    }
                    Ok(())
                }
                // SizeInvalid = zero-sized panel mid-collapse: nothing was
                // ever presented, so there is nothing "lost"; `resize`
                // resumes. Never surface it to baseview — a HandlerError
                // tears the window down.
                Err(FrameError::SizeInvalid) => Ok(()),
                // The device is gone: rebuild device+surface+scene wholesale;
                // the baseview window itself is still alive.
                Err(FrameError::DeviceLost) | Err(_) => {
                    drop(guard);
                    *self.engine.borrow_mut() = None;
                    self.spawn_engine()
                }
            },
            None => self.spawn_engine(),
        }
    }
}
