//! nice-plug and baseview adaptation shared by hosted and standalone views.
use baseview::{HandlerError, WindowContext, WindowSettings};
use frost::{Process, Scene};
use nice_common::WindowGeom;
use nice_common::chord::Chords;
use nice_plug::context::gui::GuiContext;
use nice_plug::editor::dpi::{LogicalSize, NativeSize};
use nice_plug::editor::{HostMethods, ParentWindowHandle, ResizeHint, SpawnedEditor};
use std::{error::Error, sync::Arc};

/// Plugin-owned window preferences, kept separate from DSP/parameter state.
/// Standalone persistence hooks default to no-ops for hosted instances.
pub trait WindowState: Send + Sync + 'static {
    fn logical_size(&self) -> LogicalSize<f32>;
    fn scale_factor(&self) -> f64;
    /// Optional live sizing policy for editors with compact/expanded views.
    fn resize_hint(&self) -> Option<ResizeHint> {
        None
    }
    fn minimum_size(&self) -> Option<LogicalSize<f32>> {
        None
    }
    /// Consumed on the GUI thread; Baseview negotiates hosted resizes.
    fn take_resize_request(&self) -> Option<LogicalSize<f32>> {
        None
    }
    /// Native containing-window state, observed on the GUI thread.
    fn maximized_changed(&self, _maximized: bool) {}
    fn resized(&self, size: baseview::WindowSize);
    fn set_open(&self, open: bool);
    fn standalone(&self) -> bool {
        false
    }
    fn allow_placement(&self) -> bool {
        false
    }
    fn prepare(&self, _parented: bool) {}
    /// The window this panel draws inside, handed over once when the window
    /// spawns — a weak handle to the panel's own window, which a hosted panel
    /// is told about the moment baseview has it.
    ///
    /// A panel owns no window: hosted, it is a child of somebody else's, and
    /// the only window it could ever lend onward — to a card editor a rack
    /// hosts inside its own panel, say — is this one. The handle is weak in
    /// baseview's sense: it is safe to hold, and it starts answering
    /// [`HandleError::Unavailable`](raw_window_handle::HandleError) the moment
    /// the window is gone, which is how a taker learns the window it borrowed
    /// has been taken back. Anything that uses it should ask again when it
    /// needs it and let go when the asking fails.
    fn adopted(&self, _window: baseview::PlatformHandle) {}
    fn position(&self) -> Option<(i32, i32)> {
        None
    }
    fn pending_position(&self) -> Option<(i32, i32)> {
        None
    }
    fn set_position(&self, _position: (i32, i32)) {}
    fn save_geometry(&self, _geometry: WindowGeom) -> Result<(), String> {
        Ok(())
    }
    /// The name a standalone app hangs on its window title: the platform
    /// shows `{title} - {suffix}` and settles back to the bare `{title}`
    /// The tail this panel would like on its window's caption: the platform, or
    /// a host that asks, shows `{title} - {suffix}` and settles back to the bare
    /// `{title}` when this is `None`.
    ///
    /// Asked of every window, owned or hosted. A window this process owns is
    /// renamed from it directly; a hosted panel offers the same words to the
    /// host, which is a Nice one or does not know the arrangement (see
    /// [`WindowState::host_took_title`], and `nice_common::frame`).
    fn title_suffix(&self) -> Option<String> {
        None
    }
    /// Whether the host put the offered caption on the window above the editor.
    /// True only where a host of this family is reading the offers — so a panel
    /// hosted by anyone else keeps saying its news inside its own drawing, as it
    /// always did.
    fn host_took_title(&self, _taken: bool) {}
}
#[derive(Clone, Copy)]
pub struct WindowConfig {
    pub title: &'static str,
    pub min_size: LogicalSize<f32>,
    pub resize_hint: ResizeHint,
}
/// Builds a panel for one live window.
///
/// The second argument is that window's own box for undo requests: the chord is
/// heard on the event stream, where a frame cannot miss it, and a step can move
/// audio, so the panel runs it at the top of its next frame instead. It belongs
/// to the window rather than to the panel, which is why the window hands it over
/// here rather than the panel making one: two instances of the same plugin in one
/// process must not undo each other's work.
pub(crate) type Factory<U> =
    Arc<dyn Fn(Option<GuiContext>, Arc<Chords>) -> (Scene, U) + Send + Sync>;

pub struct Editor<U: Process + 'static> {
    state: Arc<dyn WindowState>,
    config: WindowConfig,
    factory: Factory<U>,
}
impl<U: Process + 'static> Editor<U> {
    pub fn new(
        state: Arc<dyn WindowState>,
        config: WindowConfig,
        factory: impl Fn(Option<GuiContext>, Arc<Chords>) -> (Scene, U) + Send + Sync + 'static,
    ) -> Self {
        Self {
            state,
            config,
            factory: Arc::new(factory),
        }
    }
    pub fn spawn_window(
        &self,
        parent: Option<ParentWindowHandle>,
        wait_for_parent: bool,
        fallback_scale_factor: Option<f64>,
        host: Option<HostMethods>,
        gui_context: Option<GuiContext>,
    ) -> Result<SpawnedEditor<EditorHandle>, Box<dyn Error>> {
        #[cfg(target_os = "macos")]
        macos_metal_view::require_editor_support()?;
        self.state.prepare(parent.is_some());
        // The host is a re-implementation of baseview's `HostCallbacks` /
        // `HostMainThreadCaller` to keep `baseview` out of nice-plug-core.
        // Adapt it to baseview's traits (same adapter as nice-nam).
        let host = {
            struct HostCallbackAdapter {
                host: Box<dyn nice_plug::editor::HostCallbacks>,
            }
            impl baseview::host::HostCallbacks for HostCallbackAdapter {
                fn request_resize(
                    &mut self,
                    new_size: baseview::WindowSize,
                ) -> Result<(), HandlerError> {
                    self.host
                        .request_resize(new_size.physical.into(), new_size.scale_factor)
                        .map_err(HandlerError::from_boxed)
                }

                fn destroyed(&mut self) {
                    self.host.destroyed();
                }
            }
            struct HostMainThreadCallerAdapter {
                host: Box<dyn nice_plug::editor::HostMainThreadCaller>,
            }
            impl baseview::host::HostMainThreadCaller for HostMainThreadCallerAdapter {
                fn call_main_thread(&mut self) {
                    self.host.call_main_thread();
                }
            }
            host.map(|host| {
                baseview::host::Host::new()
                    .with_callbacks(HostCallbackAdapter {
                        host: host.callbacks,
                    })
                    .with_main_thread(HostMainThreadCallerAdapter {
                        host: host.main_thread_caller,
                    })
            })
        };

        let state = Arc::clone(&self.state);
        let factory = Arc::clone(&self.factory);
        let config = self.config;
        let standalone = state.standalone() && parent.is_none();
        #[cfg(target_os = "macos")]
        let platform = Arc::new(std::sync::OnceLock::new());
        #[cfg(target_os = "macos")]
        let platform_for_handler = Arc::clone(&platform);
        let window = baseview::Window::create_with_host(
            WindowSettings::new()
                .with_title(config.title)
                .with_size(state.logical_size())
                .with_min_size::<LogicalSize<f32>>(Some(config.min_size))
                .with_resizable(config.resize_hint.can_resize)
                .with_parent(parent.as_ref())
                .with_wait_for_parent(wait_for_parent)
                .with_fallback_scale_factor(fallback_scale_factor),
            move |window: WindowContext| {
                #[cfg(target_os = "macos")]
                let _ = platform_for_handler.set(window.platform_handle());
                crate::window::PluginWindow::new(
                    window,
                    state,
                    factory,
                    config,
                    gui_context,
                    standalone,
                )
            },
            host,
        )?;
        let waker = window.waker();
        self.state.set_open(true);
        Ok(SpawnedEditor {
            handle: EditorHandle {
                state: self.state.clone(),
                waker,
                hint: config.resize_hint,
                #[cfg(target_os = "macos")]
                platform,
            },
            window,
        })
    }
}
impl<U: Process + 'static> nice_plug::editor::Editor for Editor<U> {
    type Handle = EditorHandle;
    fn spawn(
        &self,
        parent: Option<ParentWindowHandle>,
        wait_for_parent: bool,
        fallback_scale_factor: Option<f64>,
        gui_context: GuiContext,
        host: Option<HostMethods>,
    ) -> Result<SpawnedEditor<EditorHandle>, Box<dyn Error>> {
        self.spawn_window(
            parent,
            wait_for_parent,
            fallback_scale_factor,
            host,
            Some(gui_context),
        )
    }
    fn size(&self) -> NativeSize<u32> {
        NativeSize::from_size(self.state.logical_size().into(), self.state.scale_factor())
    }
    fn resize_hint(&self) -> ResizeHint {
        self.state.resize_hint().unwrap_or(self.config.resize_hint)
    }
}
pub struct EditorHandle {
    state: Arc<dyn WindowState>,
    waker: baseview::WindowWaker,
    hint: ResizeHint,
    #[cfg(target_os = "macos")]
    platform: Arc<std::sync::OnceLock<baseview::PlatformHandle>>,
}
impl nice_plug::editor::EditorHandle for EditorHandle {
    type Window = baseview::Window;
    type Error = baseview::Error;

    fn run_until_closed(window: Self::Window) -> Result<(), Self::Error> {
        window.run_until_closed()
    }

    fn set_parent(
        &self,
        parent: ParentWindowHandle,
        window: &Self::Window,
    ) -> Result<(), Self::Error> {
        window.set_parent(&parent)
    }

    fn show(&self, window: &Self::Window) -> Result<(), Self::Error> {
        let res = window.show();

        // A host can show an editor without changing any parameters.
        self.waker.request_redraw();

        res
    }

    fn hide(&self, window: &Self::Window) -> Result<(), Self::Error> {
        window.hide()
    }

    fn host_main_thread_callback(&self, window: &Self::Window) {
        window.host_main_thread_callback();
    }

    fn set_size(
        &self,
        new_size: NativeSize<u32>,
        window: &Self::Window,
    ) -> Result<(), Self::Error> {
        window.resize(new_size)
    }

    fn set_fallback_scale_factor(
        &self,
        scale_factor: f64,
        window: &Self::Window,
    ) -> Result<(), Self::Error> {
        window.suggest_fallback_scale_factor(scale_factor)
    }

    /// Return the closest supported size.
    fn adjust_size(
        &self,
        new_size: NativeSize<u32>,
        window: &Self::Window,
    ) -> Option<NativeSize<u32>> {
        #[cfg(target_os = "macos")]
        let screen = self
            .platform
            .get()
            .and_then(|platform| macos_metal_view::window_layout(platform).ok().flatten())
            .map(|layout| (layout.maximum_content_size, layout.maximized));
        #[cfg(not(target_os = "macos"))]
        let screen: Option<([f64; 2], bool)> = None;
        if let Some((_, maximized)) = screen {
            self.state.maximized_changed(maximized);
        }
        let current_size = window.size();
        let hint = self.state.resize_hint().unwrap_or(self.hint);
        let current =
            NativeSize::from_logical_or_physical(current_size.logical, current_size.physical);
        Some(crate::sizing::negotiate_size(
            hint,
            new_size,
            current,
            current_size.scale_factor,
            screen.map(|(bounds, _)| bounds),
        ))
    }

    fn state_changed(&self) {
        self.waker.request_redraw();
    }

    fn param_value_changed(&self, _id: &str, _normalized_value: f32) {
        self.waker.request_redraw();
    }

    fn param_modulation_changed(&self, _id: &str, _modulation_offset: f32) {
        self.waker.request_redraw();
    }
}

impl Drop for EditorHandle {
    fn drop(&mut self) {
        self.state.set_open(false);
    }
}
