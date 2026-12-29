//! Main-thread controls. Native parenting is where we hand a plugin a window of
//! ours; the Win32 calls at the end of this file are the two places we then ask
//! Windows about the child inside it — once to be sure it got shown, once to
//! request a paint when the host loop starves low-priority paint delivery.
use super::*;
use clack_extensions::gui::AspectRatioStrategy;
use clack_host::events::{Pckn, event_types::ParamValueEvent};
use raw_window_handle::HasWindowHandle;
// The raw handle is named only by the two Win32 helpers at the end of this file,
// so it is imported under the same `cfg` they are written in. Named alongside
// `HasWindowHandle` instead, it would be an unused import on every platform but
// this one, which is a warning, and the gate turns warnings into errors on the
// platforms whose `cfg` arm this file also has to compile.
#[cfg(target_os = "windows")]
use raw_window_handle::RawWindowHandle;

pub(in crate::graph) struct Editor {
    // Holds the native parent alive until after PluginGui::destroy.
    _parent: Arc<dyn HasWindowHandle>,
    reveal_until: Option<std::time::Instant>,
    frame_pump: Option<EditorFramePump>,
}
impl Drop for Editor {
    fn drop(&mut self) {
        self.stop_frame_pump();
    }
}
impl Editor {
    pub(in crate::graph) fn stop_frame_pump(&mut self) {
        self.frame_pump.take();
    }
    pub(in crate::graph) fn service(&mut self) {
        if let Some(deadline) = self.reveal_until
            && (std::time::Instant::now() >= deadline
                || ensure_editor_child_shown(self._parent.as_ref()))
        {
            self.reveal_until = None;
        }
    }
}
#[derive(Clone, Debug)]
pub struct Parameter {
    pub id: u32,
    pub name: String,
    pub module: String,
    pub min: f64,
    pub max: f64,
    pub value: f64,
    pub text: String,
    pub stepped: bool,
    pub readonly: bool,
}
pub(in crate::graph) struct ParameterMetadata {
    id: ClapId,
    name: String,
    module: String,
    min: f64,
    max: f64,
    flags: ParamInfoFlags,
    formatted: Option<(f64, String)>,
}
impl Owner {
    fn refresh_parameters(&mut self) {
        if self.signals.0.params_changed.swap(false, Ordering::AcqRel) {
            self.parameters = None;
        }
        if self.parameters.is_some() {
            return;
        }
        let handle = self.instance.plugin_handle();
        let mut scratch = ParamInfoBuffer::new();
        self.parameters = Some(handle.get_extension::<PluginParams>().map_or_else(
            Vec::new,
            |params| {
                (0..params.count(&handle).min(16384))
                    .filter_map(|index| {
                        let info = params.get_info(&handle, index, &mut scratch)?;
                        Some(ParameterMetadata {
                            id: info.id,
                            name: String::from_utf8_lossy(info.name).into_owned(),
                            module: String::from_utf8_lossy(info.module).into_owned(),
                            min: info.min_value,
                            max: info.max_value,
                            flags: info.flags,
                            formatted: None,
                        })
                    })
                    .collect()
            },
        ));
    }
}
#[derive(Debug)]
pub enum EditorEvent {
    Resize(u32, u32),
    Show,
    Hide,
    Closed,
}
impl HostGuiImpl for Callbacks {
    fn resize_hints_changed(&self) {}
    fn request_resize(&self, size: GuiSize) -> Result<(), HostError> {
        if size.width == 0 || size.height == 0 || size.width > 16384 || size.height > 16384 {
            return Err(HostError::Message("Invalid editor size"));
        }
        self.0
            .gui_resize
            .store(size.pack_to_u64(), Ordering::Release);
        Ok(())
    }
    fn request_show(&self) -> Result<(), HostError> {
        self.0.gui_visibility.store(1, Ordering::Release);
        Ok(())
    }
    fn request_hide(&self) -> Result<(), HostError> {
        self.0.gui_visibility.store(2, Ordering::Release);
        Ok(())
    }
    fn closed(&self, _: bool) {
        self.0.gui_visibility.store(3, Ordering::Release);
    }
}
impl HostParamsImplShared for Callbacks {
    fn request_flush(&self) {
        self.0.process.store(true, Ordering::Release);
    }
}
impl HostParamsImplMainThread for Callbacks {
    fn rescan(&self, flags: ParamRescanFlags) {
        if flags.intersects(ParamRescanFlags::VALUES | ParamRescanFlags::ALL) {
            self.0.changed.store(true, Ordering::Release);
        }
        self.0.params_changed.store(true, Ordering::Release);
    }
    fn clear(&self, _: ClapId, _: ParamClearFlags) {
        self.0.params_changed.store(true, Ordering::Release);
    }
}
impl LiveSession {
    pub fn editor_supported(&mut self, id: NodeId) -> bool {
        let Some(owner) = self.owners.get_mut(&id) else {
            return false;
        };
        let handle = owner.instance.plugin_handle();
        handle.get_extension::<PluginGui>().is_some_and(|gui| {
            gui.is_api_supported(
                &handle,
                GuiConfiguration {
                    api_type: platform_api(),
                    is_floating: false,
                },
            )
        })
    }
    /// Open a native embedded editor in a host-owned top-level window. The
    /// parent is retained internally until the editor has been destroyed.
    #[allow(unsafe_code)]
    pub fn open_editor<W: HasWindowHandle + 'static>(
        &mut self,
        id: NodeId,
        parent: Arc<W>,
        saved_size: Option<[u32; 2]>,
        scale_factor: f64,
    ) -> Result<([u32; 2], bool), String> {
        self.close_editor(id);
        let owner = self
            .owners
            .get_mut(&id)
            .ok_or("Plugin instance not found")?;
        let handle = owner.instance.plugin_handle();
        let gui = handle
            .get_extension::<PluginGui>()
            .ok_or("Plugin has no editor")?;
        let window = clack_extensions::gui::Window::from_window(parent.as_ref())
            .ok_or("Unsupported native window type")?;
        let config = GuiConfiguration {
            api_type: window.api_type(),
            is_floating: false,
        };
        if !gui.is_api_supported(&handle, config) {
            return Err("Plugin cannot embed its editor on this platform".into());
        }
        gui.create(&handle, config).map_err(|e| e.to_string())?;
        let result = (|| {
            if !cfg!(target_os = "macos") && scale_factor.is_finite() && scale_factor > 0.0 {
                let _ = gui.set_scale(&handle, scale_factor);
            }
            let resizable = gui.can_resize(&handle);
            if resizable
                && let Some([width, height]) =
                    saved_size.filter(|s| s.iter().all(|n| (1..=16384).contains(n)))
            {
                let size = gui
                    .adjust_size(&handle, GuiSize { width, height })
                    .ok_or("Plugin rejected saved size")?;
                gui.set_size(&handle, size).map_err(|e| e.to_string())?;
            }
            let size = gui
                .get_size(&handle)
                .ok_or("Plugin did not report editor size")?;
            if size.width == 0 || size.height == 0 || size.width > 16384 || size.height > 16384 {
                return Err("Invalid plugin editor size".into());
            }
            // SAFETY: parent stays alive locally through all error cleanup and
            // is retained by Owner on success. close/drop destroys the editor
            // before releasing it. All operations use the main-thread handle.
            unsafe { gui.set_parent(&handle, window) }.map_err(|e| e.to_string())?;
            gui.show(&handle).map_err(|e| e.to_string())?;
            Ok(([size.width, size.height], resizable))
        })();
        if result.is_err() {
            gui.destroy(&handle);
        } else {
            owner.editor = Some(Editor {
                frame_pump: start_editor_frame_pump(parent.as_ref()),
                _parent: parent,
                reveal_until: cfg!(target_os = "windows")
                    .then(|| std::time::Instant::now() + std::time::Duration::from_millis(500)),
            });
        }
        result
    }
    /// Whether the instance behind this node is showing an editor of ours.
    ///
    /// A rack window is built for one instance, and an instance is the only thing
    /// a CLAP editor can be attached to, so a window standing over a node that
    /// answers no here is a frame around an instance that has since been built
    /// again — the number it was opened for outlived the plugin it was opened on.
    /// It is the rack's to take down.
    pub fn has_editor(&self, id: NodeId) -> bool {
        self.owners
            .get(&id)
            .is_some_and(|owner| owner.editor.is_some())
    }
    pub fn close_editor(&mut self, id: NodeId) {
        if let Some(owner) = self.owners.get_mut(&id)
            && let Some(mut parent) = owner.editor.take()
        {
            parent.stop_frame_pump();
            let handle = owner.instance.plugin_handle();
            if let Some(gui) = handle.get_extension::<PluginGui>() {
                let _ = gui.hide(&handle);
                gui.destroy(&handle);
            }
            drop(parent);
        }
    }
    pub fn close_editors(&mut self) {
        let ids: Vec<_> = self.owners.keys().copied().collect();
        for id in ids {
            self.close_editor(id);
        }
    }
    pub fn resize_editor(&mut self, id: NodeId, size: [u32; 2]) -> Result<[u32; 2], String> {
        let owner = self
            .owners
            .get_mut(&id)
            .ok_or("Plugin instance not found")?;
        let handle = owner.instance.plugin_handle();
        let gui = handle
            .get_extension::<PluginGui>()
            .ok_or("Plugin has no editor")?;
        if !gui.can_resize(&handle) {
            return gui
                .get_size(&handle)
                .map(|size| [size.width, size.height])
                .ok_or("Plugin did not report editor size".into());
        }
        // `adjust_size` is the plugin's own answer to "what shape may this
        // be" — its aspect ratio, its size step — so it is asked whatever
        // the plugin currently claims, not skipped when the request matches
        // that claim. A host that laid a panel out at an uncorrected size
        // (a frame stretched to the cursor, a child window filled over the
        // frame before the negotiation ran) otherwise hears "already that
        // size" and never says otherwise, and the ratio it insists on goes
        // missing exactly for the host that asked most recently.
        let size = gui
            .adjust_size(
                &handle,
                GuiSize {
                    width: size[0],
                    height: size[1],
                },
            )
            .ok_or("Plugin rejected editor size")?;
        if gui
            .get_size(&handle)
            .is_some_and(|current| [current.width, current.height] == [size.width, size.height])
        {
            return Ok([size.width, size.height]);
        }
        gui.set_size(&handle, size).map_err(|e| e.to_string())?;
        Ok([size.width, size.height])
    }
    /// What this plugin insists about its editor's shape: an aspect ratio
    /// it clings to and a minimum size it refuses to go below, for a host
    /// that wants to clamp its own resize loop.
    ///
    /// Read the CLAP ratio hint first. As a fallback, probe `adjust_size`
    /// with one wide and one tall proposal. Always probe with a tiny size
    /// to discover the minimum. A plugin that clings to a ratio answers
    /// the first two with its own sizes, and those two answers agree on
    /// one shape; the wide probe comes back short. A plugin that takes any
    /// size answers with the probes themselves, and a plugin that only
    /// steps its size quantizes each probe in its own dimension — neither
    /// makes the two broken probes agree. The tiny probe comes back at the
    /// plugin's floor if it has one. `adjust_size` changes nothing in the
    /// plugin, so the probes are invisible.
    ///
    /// `None` means the plugin has no resizable editor to ask about.
    /// Otherwise `ratio` is its shape if it has one and `minimum` is its
    /// floor if it reported one, both in the same units `adjust_size`
    /// speaks.
    pub fn editor_shape(&mut self, id: NodeId) -> Option<EditorShape> {
        let owner = self.owners.get_mut(&id)?;
        let handle = owner.instance.plugin_handle();
        let gui = handle.get_extension::<PluginGui>()?;
        if !gui.can_resize(&handle) {
            return None;
        }
        let hinted = gui
            .get_resize_hints(&handle)
            .and_then(|hints| match hints.strategy {
                AspectRatioStrategy::Preserve { width, height } => Some([width, height]),
                AspectRatioStrategy::Disregard => None,
            });
        let hinted_ratio = hinted.map(|[width, height]| f64::from(width) / f64::from(height));
        let ratio = hinted_ratio.or_else(|| {
            let wide = gui.adjust_size(
                &handle,
                GuiSize {
                    width: 1000,
                    height: 611,
                },
            )?;
            let tall = gui.adjust_size(
                &handle,
                GuiSize {
                    width: 611,
                    height: 1000,
                },
            )?;
            common_ratio(
                [wide.width, wide.height],
                [tall.width, tall.height],
                [[1000, 611], [611, 1000]],
            )
        });
        let minimum = gui
            .adjust_size(
                &handle,
                GuiSize {
                    width: 1,
                    height: 1,
                },
            )
            .and_then(|tiny| reported_minimum([tiny.width, tiny.height], [1, 1]));
        Some(EditorShape {
            ratio,
            aspect: hinted,
            minimum,
        })
    }
    pub fn editor_events(&self) -> Vec<(NodeId, EditorEvent)> {
        let mut events = Vec::new();
        for (&id, owner) in &self.owners {
            let packed = owner.signals.0.gui_resize.swap(0, Ordering::AcqRel);
            if packed != 0 {
                let size = GuiSize::unpack_from_u64(packed);
                events.push((id, EditorEvent::Resize(size.width, size.height)));
            }
            let visibility = owner.signals.0.gui_visibility.swap(0, Ordering::AcqRel);
            if let Some(event) = match visibility {
                1 => Some(EditorEvent::Show),
                2 => Some(EditorEvent::Hide),
                3 => Some(EditorEvent::Closed),
                _ => None,
            } {
                events.push((id, event));
            }
        }
        events
    }
    pub fn parameters(&mut self, id: NodeId) -> Vec<Parameter> {
        let Some(owner) = self.owners.get_mut(&id) else {
            return Vec::new();
        };
        owner.refresh_parameters();
        let handle = owner.instance.plugin_handle();
        let Some(params) = handle.get_extension::<PluginParams>() else {
            return Vec::new();
        };
        let mut text = [0u8; 256];
        owner
            .parameters
            .as_mut()
            .unwrap()
            .iter_mut()
            .filter_map(|info| {
                if info.flags.contains(ParamInfoFlags::IS_HIDDEN) {
                    return None;
                }
                let value = params.get_value(&handle, info.id)?;
                if info.formatted.as_ref().is_none_or(|(old, _)| *old != value) {
                    let label = params
                        .value_to_text(&handle, info.id, value, &mut text)
                        .map(|s| String::from_utf8_lossy(s).into_owned())
                        .unwrap_or_else(|_| format!("{value:.3}"));
                    info.formatted = Some((value, label));
                }
                Some(Parameter {
                    id: info.id.get(),
                    name: info.name.clone(),
                    module: info.module.clone(),
                    min: info.min,
                    max: info.max,
                    value,
                    text: info.formatted.as_ref().unwrap().1.clone(),
                    stepped: info.flags.contains(ParamInfoFlags::IS_STEPPED),
                    readonly: info.flags.contains(ParamInfoFlags::IS_READONLY),
                })
            })
            .collect()
    }
    /// Ask one plugin one question by parameter name, and take the answer as a
    /// number — including of parameters it hides.
    ///
    /// [`LiveSession::parameters`] answers the view a person would be shown, and a
    /// hidden parameter is hidden from that view exactly as it is hidden from a
    /// person; but a hidden non-automatable parameter is what a plugin publishes
    /// *for a host that knows to ask*, which is the one conversation this query is.
    /// Names are the wire's own, and the first parameter bearing the name answers.
    ///
    /// The number is the wire's: a stepped parameter — a plugin's whole number —
    /// answers with its position along its own list, so a plugin publishing plain
    /// numbers starts its range at zero and the position answers plain, which is
    /// what Nice Rack's published widths and revision do. Every call reads the
    /// plugin itself, so a plugin publishing news is heard on the beat after it is
    /// published, without a rescan or a flush.
    pub fn parameter(&mut self, id: NodeId, name: &str) -> Option<f64> {
        let owner = self.owners.get_mut(&id)?;
        owner.refresh_parameters();
        let handle = owner.instance.plugin_handle();
        let params = handle.get_extension::<PluginParams>()?;
        let id = owner
            .parameters
            .as_ref()?
            .iter()
            .find(|info| info.name == name)
            .map(|info| info.id)?;
        params.get_value(&handle, id)
    }
    /// Epoch-ms timestamp of the most recent MIDI event observed at node `id`.
    /// Input jack reports incoming rack MIDI; plugin nodes report MIDI that
    /// passed through them — an arrival down a wire or an emission of their
    /// own — so a card a CC rides through lights like a card that speaks.
    pub fn node_midi_ms(&self, id: NodeId) -> u64 {
        self.owners.get(&id).map_or(0, |owner| {
            owner.signals.0.last_midi_ms.load(Ordering::Relaxed)
        })
    }
    /// Offer one MIDI Control Change to the rack's input jack through a
    /// lock-free ring. The plan routes it on the next block along the wires
    /// leaving the jack — the cards the routing connects, and only those.
    pub fn send_midi_cc(&mut self, channel: u8, cc: u8, value: u8) {
        let event = nice_rack_engine::audio::MidiMsg {
            sample_offset: 0,
            bytes: [0xB0 | (channel & 0x0F), cc & 0x7F, value & 0x7F],
        };
        let _ = self.rack_midi.push(event);
    }
    pub fn set_parameter(&mut self, id: NodeId, param: u32, value: f64) -> Result<(), String> {
        if !value.is_finite() {
            return Err("Invalid parameter value".into());
        }
        let owner = self
            .owners
            .get_mut(&id)
            .ok_or("Plugin instance not found")?;
        owner.refresh_parameters();
        let info = owner
            .parameters
            .as_ref()
            .unwrap()
            .iter()
            .find(|info| info.id.get() == param)
            .map(|info| (info.id, info.flags, info.min, info.max))
            .ok_or("Parameter not found")?;
        let handle = owner.instance.plugin_handle();
        let params = handle
            .get_extension::<PluginParams>()
            .ok_or("Plugin has no parameters")?;
        if info.1.contains(ParamInfoFlags::IS_READONLY) {
            return Err("Parameter is read only".into());
        }
        let mut value = value.clamp(info.2, info.3);
        if info.1.contains(ParamInfoFlags::IS_STEPPED) {
            value = value.round();
        }
        let event = ParamValueEvent::new(0, info.0, Pckn::match_all(), value);
        if owner.instance.is_active() {
            owner
                .changes
                .push(event)
                .map_err(|_| "Parameter queue is full".to_owned())?;
        } else {
            let mut handle = owner
                .instance
                .inactive_plugin_handle()
                .ok_or("Plugin is active")?;
            params.flush(
                &mut handle,
                &InputEvents::from_buffer(&event),
                &mut OutputEvents::from(&mut OutputChanges::new(&owner.signals.0.changed)),
            );
        }
        owner.signals.0.changed.store(true, Ordering::Release);
        Ok(())
    }
}
/// What a plugin insists about its editor's shape, as probed by
/// [`LiveSession::editor_shape`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EditorShape {
    /// `width / height` the plugin bends every proposal onto, if it does.
    pub ratio: Option<f64>,
    /// The exact `(width, height)` pair behind `ratio` when the plugin
    /// named one — CLAP's `Preserve` hint. The probe fallback knows only
    /// the quotient, so this stays `None` while `ratio` is not.
    pub aspect: Option<[u32; 2]>,
    /// The smallest size it answers with, if refusing the tiny probe told.
    pub minimum: Option<[u32; 2]>,
}

/// The floor a plugin refused to go below: an `adjust_size` answer larger
/// than the probe it was given is the plugin's own minimum, not the size
/// that was asked for.
fn reported_minimum(answer: [u32; 2], probe: [u32; 2]) -> Option<[u32; 2]> {
    (answer[0] > probe[0] || answer[1] > probe[1]).then_some(answer)
}

/// The ratio two `adjust_size` answers agree on, if they agree on one
/// rather than merely echoing the probes they were given. See
/// [`LiveSession::editor_shape`].
fn common_ratio(wide: [u32; 2], tall: [u32; 2], probes: [[u32; 2]; 2]) -> Option<f64> {
    if wide == probes[0] || tall == probes[1] || wide[1] == 0 || tall[1] == 0 {
        return None;
    }
    let a = f64::from(wide[0]) / f64::from(wide[1]);
    let b = f64::from(tall[0]) / f64::from(tall[1]);
    ((a - b).abs() <= 0.01 * a.max(b)).then_some(a)
}

#[cfg(test)]
mod ratio_tests {
    use super::{EditorShape, common_ratio, reported_minimum};

    const PROBES: [[u32; 2]; 2] = [[1000, 611], [611, 1000]];

    #[test]
    fn a_plugin_that_answers_both_probes_with_its_own_shape_has_that_ratio() {
        assert!(
            common_ratio([899, 383], [899, 383], PROBES)
                .is_some_and(|r| (r - 899.0 / 383.0).abs() < 1e-9)
        );
        assert!(common_ratio([1000, 426], [611, 260], PROBES).is_some());
    }

    #[test]
    fn a_plugin_that_takes_the_probes_back_has_no_ratio() {
        assert!(common_ratio([1000, 611], [611, 1000], PROBES).is_none());
    }

    #[test]
    fn a_plugin_that_only_steps_its_size_has_no_ratio() {
        assert!(common_ratio([1000, 610], [610, 1000], PROBES).is_none());
    }

    #[test]
    fn an_answer_larger_than_the_tiny_probe_is_the_plugins_floor() {
        assert_eq!(
            reported_minimum([480, 205], [1, 1]),
            Some([480, 205]),
            "a plugin that will not go below 480x205 answers the 1x1 probe with its floor"
        );
    }

    #[test]
    fn an_answer_at_the_tiny_probe_reported_no_floor() {
        assert_eq!(reported_minimum([1, 1], [1, 1]), None);
    }

    #[test]
    fn a_shape_can_have_a_floor_without_a_ratio() {
        let shape = EditorShape {
            ratio: None,
            aspect: None,
            minimum: Some([320, 180]),
        };
        assert_eq!(shape.minimum, Some([320, 180]));
        assert_eq!(shape.ratio, None);
    }
}

fn platform_api() -> GuiApiType<'static> {
    #[cfg(target_os = "macos")]
    {
        GuiApiType::COCOA
    }
    #[cfg(target_os = "windows")]
    {
        GuiApiType::WIN32
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        GuiApiType::X11
    }
}
/// Show the plugin's window if its own `show()` did not.
///
/// CLAP's `show` is a request, and a toolkit can answer it without doing
/// anything. baseview 0.3.3, which every `nice-*` editor embeds, creates a
/// parented child with the style `WS_CHILD` and nothing else
/// (`wrappers/win32/style.rs`), and reaches `ShowWindow` from one arm of
/// `WindowHandle::show()` only (`platform/win/window.rs`). That arm, and the one
/// in `set_parent()`, both start by taking an unsynchronised
/// `Cell<Option<WindowInitializer>>` which the plugin's own GUI thread takes too
/// — its `run_until_closed()` calls `show()` as its first act — and whichever
/// caller finds the cell already taken returns `Ok(())` having shown nothing. So
/// our `gui.show()` can succeed truthfully while the child stays hidden, and a
/// hidden child is not a window that merely has not painted yet: it receives no
/// paint, no input, and no amount of invalidating the parent will reveal it. What
/// is left on screen is our own editor window with nothing in it, and no error
/// anywhere to explain it.
///
/// Asking Windows is only what the CLAP request already authorised, and it fixes
/// any plugin whose toolkit answers the request as literally. `ShowWindowAsync`
/// and not `ShowWindow`: the child belongs to the plugin's GUI thread, and a post
/// cannot freeze the rack if that thread stops listening. The child may not exist
/// yet either — it is created on that other thread. Editor::service retries
/// once per UI tick for up to half a second; opening never sleeps waiting for
/// another GUI thread to create or show its child.
///
/// The cost of doing it by window rather than by plugin: a toolkit that kept a
/// helper window of its own hidden *directly inside* our editor window would get
/// it shown too. Nothing in the CLAP contract gives a plugin a hidden child in a
/// host window, and the alternative — trusting the one call that is documented to
/// have done it already — is what left the editor empty, so the visible-by-default
/// guarantee wins here.
#[allow(unsafe_code)]
fn ensure_editor_child_shown(parent: &dyn HasWindowHandle) -> bool {
    #[cfg(target_os = "windows")]
    {
        use std::ptr::null;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            FindWindowExW, GWL_STYLE, GetWindowLongPtrW, SW_SHOW, ShowWindowAsync, WS_VISIBLE,
        };
        let Ok(handle) = parent.window_handle() else {
            return true;
        };
        let RawWindowHandle::Win32(win32) = handle.as_raw() else {
            return true;
        };
        let mut child = unsafe { FindWindowExW(win32.hwnd.get(), 0, null(), null()) };
        let mut seen = false;
        let mut all_visible = true;
        while child != 0 {
            seen = true;
            if (unsafe { GetWindowLongPtrW(child, GWL_STYLE) } as u32) & WS_VISIBLE == 0 {
                all_visible = false;
                unsafe { ShowWindowAsync(child, SW_SHOW) };
            }
            child = unsafe { FindWindowExW(win32.hwnd.get(), child, null(), null()) };
        }
        seen && all_visible
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = parent;
        true
    }
}

/// Whether the editor pumps say what they found. `NICE_EDITOR_TRACE` set to
/// anything turns it on; a release build is otherwise `release_max_level_off`,
/// which is why every trace in this area is an `eprintln!` and not `log`.
#[cfg(target_os = "windows")]
fn trace_on() -> bool {
    use std::sync::OnceLock;
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("NICE_EDITOR_TRACE").is_some())
}

/// Cancels the helper before CLAP destroys the editor. Never join on the UI
/// thread: it can be the very thread a pending paint is waiting for.
struct EditorFramePump(Arc<AtomicBool>);
impl Drop for EditorFramePump {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

/// Keep Baseview children painting when the host's busy message loop starves
/// low-priority WM_PAINT generation. Only public Win32 painting operations are
/// used: no Baseview timer id or private WM_USER message is assumed.
///
/// Each helper invalidates once, then asks the owning UI thread to paint with a
/// bounded SendMessageTimeout. Success acknowledges the actual paint handler,
/// rather than an unrelated pass of the rack's idle hook. After a timeout it
/// leaves the invalidation outstanding and waits for it to be validated before
/// attempting another. There is no periodic recovery repost to a stuck window.
/// Hidden/minimized windows sleep, and cancellation precedes editor destruction.
///
/// The clock is the display: before each paint the helper waits for the
/// retrace of the monitor the editor is seen on, so an editor animates at
/// most one frame per composited frame, in phase with that monitor and at
/// its rate, whatever its refresh and whatever the plugin's own present did
/// — and a frame slower than a refresh costs its overrun once, not twice.
/// Where no retrace can be waited for — a remote or basic display, a
/// headless session, a wait that answers without ticking — the helper falls
/// back to a fixed-rate fifteen-millisecond beat: the next paint starts
/// fifteen milliseconds after the previous one started, so even the fallback
/// never adds a frame's overrun to its own wait.
///
/// An editor whose owner claims its own pacing (`nice_common::frame::claim_pacing`,
/// set by a plugin built on `nice-plugin` when it owns the window outright —
/// never a panel hosted in someone else's window, which leaves the painting to
/// its host) is left alone entirely: its owner posts a redraw per retrace, and
/// forcing `WM_PAINT` on top of that clock would draw every frame twice. So is
/// an editor whose host has parked its paint
/// (`nice_common::frame::park_paint`): while a drag loop holds the frame the
/// editor sits in, a forced paint is a repaint, present included, run inside
/// that loop on the owner's thread — the drag pays for it, and a frame that
/// is only being moved needed no paint in the first place. And so is an
/// editor whose host says it painted it moments ago
/// (`nice_common::frame::note_poke`, read back as `last_poke_ms`): the
/// standalone's poke is that editor's display beat, painted inline from the
/// panel's draw, and a forced paint beside it is the same frame twice — the
/// sum a nested rack once read as 117 fps. The stamp is an age, not a claim:
/// when the poking loop goes quiet — dragged window, closed panel — the age
/// passes the threshold and the helper returns to the child it was built for.
#[allow(unsafe_code)]
fn start_editor_frame_pump(parent: &dyn HasWindowHandle) -> Option<EditorFramePump> {
    #[cfg(target_os = "windows")]
    {
        use std::{ptr::null, thread::sleep, time::Duration};
        use windows_sys::Win32::{
            Graphics::Gdi::{GetUpdateRect, InvalidateRect},
            System::Threading::GetCurrentProcessId,
            UI::WindowsAndMessaging::{
                FindWindowExW, GetClassNameW, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
                SMTO_ABORTIFHUNG, SMTO_BLOCK, SMTO_ERRORONEXIT, SendMessageTimeoutW, WM_PAINT,
            },
        };
        let handle = parent.window_handle().ok()?;
        let RawWindowHandle::Win32(win32) = handle.as_raw() else {
            return None;
        };
        let top = win32.hwnd.get();
        // SAFETY: reading our process id has no preconditions.
        let ours = unsafe { GetCurrentProcessId() };
        let stopped = Arc::new(AtomicBool::new(false));
        let stop = stopped.clone();
        std::thread::Builder::new()
            .name("nice-clap-editor-paint".to_owned())
            .spawn(move || {
                let mut child_seen = None;
                let mut pending = false;
                // The display clock is built inside this thread and used by
                // no other: no COM object crosses a thread, and a machine
                // with nothing to wait on simply gets `None`.
                let mut clock = retrace::Clock::new();
                let mut self_paced = false;
                loop {
                    if stop.load(Ordering::Acquire) {
                        return;
                    }
                    let mut owner = 0;
                    // SAFETY: Win32 validates the opaque handle. No references
                    // or pointers into plugin memory are passed to these APIs.
                    if unsafe { GetWindowThreadProcessId(top, &mut owner) } == 0 || owner != ours {
                        return;
                    }
                    // SAFETY: child enumeration accepts a live or stale HWND;
                    // a destroyed parent yields no child. Buffers below are sized.
                    let mut child = unsafe { FindWindowExW(top, 0, null(), null()) };
                    let mut editor = 0;
                    while child != 0 {
                        let mut name = [0u16; 64];
                        // SAFETY: the buffer is writable for its declared length.
                        let len =
                            unsafe { GetClassNameW(child, name.as_mut_ptr(), name.len() as i32) }
                                .clamp(0, name.len() as i32) as usize;
                        if name[..len].starts_with(&[
                            b'B' as u16,
                            b'a' as u16,
                            b's' as u16,
                            b'e' as u16,
                            b'v' as u16,
                            b'i' as u16,
                            b'e' as u16,
                            b'w' as u16,
                            b'-' as u16,
                        ]) {
                            editor = child;
                            // An editor whose owner drives its own paint
                            // posts a redraw per retrace of its own; a
                            // forced WM_PAINT over that clock would draw
                            // every frame twice. Third-party editors carry
                            // no mark and keep the full pump.
                            self_paced = nice_common::frame::paced_by_owner(child);
                            break;
                        }
                        // SAFETY: as for the first enumeration call above.
                        child = unsafe { FindWindowExW(top, child, null(), null()) };
                    }
                    if editor == 0 {
                        if child_seen.is_some() {
                            return;
                        }
                        sleep(Duration::from_millis(50));
                        continue;
                    }
                    if child_seen.is_some_and(|old| old != editor) {
                        return; // never transfer an old editor's clock to another
                    }
                    child_seen = Some(editor);
                    // SAFETY: these queries validate handles and write only owner.
                    if unsafe { GetWindowThreadProcessId(editor, &mut owner) } == 0 || owner != ours
                    {
                        return;
                    }
                    // SAFETY: pure Win32 window-state queries.
                    if unsafe { IsWindowVisible(editor) } == 0 || unsafe { IsIconic(top) } != 0 {
                        sleep(Duration::from_millis(50));
                        continue;
                    }
                    // A timed-out handler may still be painting. Do not request
                    // again until that invalidation has been validated.
                    // SAFETY: null rect asks only whether an update region exists.
                    if pending && unsafe { GetUpdateRect(editor, std::ptr::null_mut(), 0) } != 0 {
                        sleep(Duration::from_millis(15));
                        continue;
                    }
                    if self_paced {
                        // Its owner listens to the display for this window;
                        // stand down and watch only for the editor going
                        // away, at the same rate as an unconfirmed child.
                        sleep(Duration::from_millis(50));
                        continue;
                    }
                    if nice_common::frame::paint_parked(editor) {
                        // Its host says the paint is parked — a title-bar
                        // drag has the frame, and the window manager is
                        // running its modal loop on the owner's thread. A
                        // forced `WM_PAINT` now would run the editor's whole
                        // repaint, present included, inside that loop and
                        // take the thread from the drag. Stand down at the
                        // same watching rate as a self-paced child; the host
                        // unparks the moment the client moves again or the
                        // drag ends.
                        sleep(Duration::from_millis(50));
                        continue;
                    }
                    if nice_common::frame::last_poke_ms(editor).is_some_and(|age| age < 100) {
                        // The editor's host painted it inline less than a
                        // hundred milliseconds ago — the standalone's poke,
                        // beating from the panel's own draw, on the display's
                        // beat. A forced `WM_PAINT` beside that paint is the
                        // same frame drawn twice per beat, which is what a
                        // nested rack's header called 117 fps over a 60 Hz
                        // display. The age is the whole test: while the
                        // host's loop answers for this window the helper
                        // watches, and when it goes quiet — a modal drag
                        // loop, a closed panel, a minimized owner — the age
                        // passes and the helper paints again, which is the
                        // only reason the helper exists.
                        sleep(Duration::from_millis(50));
                        continue;
                    }
                    if stop.load(Ordering::Acquire) {
                        return;
                    }
                    // The display sets the tempo where it can: this paint
                    // starts just after a retrace of the editor's monitor,
                    // so it is composited by the next one and the beat is
                    // that monitor's, at its refresh, not a guessed
                    // constant. A clock lost to `Dead` costs nothing beyond
                    // the fallback below.
                    let mut ticked = false;
                    match clock.as_mut().map(|clock| clock.wait(editor)) {
                        Some(retrace::Beat::Ticked) => ticked = true,
                        Some(retrace::Beat::Dead) => clock = None,
                        Some(retrace::Beat::Missed) | None => {}
                    }
                    // The frame begins its beat here, so the fallback wait
                    // below measures from the paint's start — never a fresh
                    // interval laid on top of however long this one took.
                    let begun = std::time::Instant::now();
                    // SAFETY: null rect invalidates the window's client area.
                    // WM_PAINT has no pointer parameters; timeout bounds this
                    // helper's wait even when foreign GUI code stops answering.
                    let painted = unsafe {
                        InvalidateRect(editor, null(), 0);
                        SendMessageTimeoutW(
                            editor,
                            WM_PAINT,
                            0,
                            0,
                            SMTO_ABORTIFHUNG | SMTO_BLOCK | SMTO_ERRORONEXIT,
                            100,
                            std::ptr::null_mut(),
                        )
                    } != 0;
                    pending = !painted;
                    if !painted && trace_on() {
                        eprintln!("[editor-paint] 0x{editor:x}: paint timed out or window closed");
                    }
                    // A beat from the display already separated this paint
                    // from the last. Only the fallback times itself: sleep
                    // the remainder of a fixed-rate beat, so a paint that
                    // spent more than the beat starts the next one at once
                    // and no frame pays its overrun twice.
                    if !ticked
                        && let Some(slack) = Duration::from_millis(15).checked_sub(begun.elapsed())
                    {
                        sleep(slack);
                    }
                }
            })
            .ok()?;
        Some(EditorFramePump(stopped))
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = parent;
        None
    }
}

#[cfg(test)]
mod parameter_change_tests {
    use super::*;
    #[test]
    fn editor_drop_cancels_the_paint_helper_before_releasing_the_parent() {
        struct Parent(Arc<AtomicBool>);
        impl HasWindowHandle for Parent {
            fn window_handle(
                &self,
            ) -> Result<raw_window_handle::WindowHandle<'_>, raw_window_handle::HandleError>
            {
                Err(raw_window_handle::HandleError::Unavailable)
            }
        }
        impl Drop for Parent {
            fn drop(&mut self) {
                assert!(
                    self.0.load(Ordering::Acquire),
                    "parent released before cancellation"
                );
            }
        }
        let stopped = Arc::new(AtomicBool::new(false));
        let editor = Editor {
            _parent: Arc::new(Parent(stopped.clone())),
            reveal_until: None,
            frame_pump: Some(EditorFramePump(stopped.clone())),
        };
        assert!(!stopped.load(Ordering::Acquire));
        drop(editor);
        assert!(stopped.load(Ordering::Acquire));
    }

    #[test]
    fn a_value_rescan_marks_state_dirty_and_invalidates_metadata() {
        let signals = Callbacks::default();
        signals.rescan(ParamRescanFlags::VALUES);
        assert!(signals.0.changed.load(Ordering::Acquire));
        assert!(signals.0.params_changed.load(Ordering::Acquire));
    }
    #[test]
    fn text_rescan_invalidates_formatting_without_claiming_a_state_change() {
        let signals = Callbacks::default();
        signals.rescan(ParamRescanFlags::TEXT);
        assert!(!signals.0.changed.load(Ordering::Acquire));
        assert!(signals.0.params_changed.load(Ordering::Acquire));
    }
}
