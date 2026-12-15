//! Prepare a plugin-owned macOS view for Metal without runtime-defined classes.
#![deny(unsafe_op_in_unsafe_fn, clippy::undocumented_unsafe_blocks)]

/// Check the OS requirement before Baseview 0.4 constructs its AppKit view.
/// Its view-bound display link requires macOS 14; fail before sending a selector
/// unavailable on older systems, including when loaded by an older DAW process.
#[cfg(target_os = "macos")]
pub fn require_editor_support() -> Result<(), String> {
    if objc2::available!(macos = 14.0) {
        Ok(())
    } else {
        Err("Nice plugin editors require macOS 14 or newer (Baseview 0.4)".into())
    }
}

/// Queue one foreground activation on the main run loop, independently of paint.
#[cfg(target_os = "macos")]
pub fn activate_standalone() {
    if objc2::MainThreadMarker::new().is_none() {
        return;
    }
    let activate = block2::RcBlock::new(|| {
        if let Some(main) = objc2::MainThreadMarker::new() {
            let app = objc2_app_kit::NSApplication::sharedApplication(main);
            let window = app.keyWindow().or_else(|| app.mainWindow()).or_else(|| {
                let windows = app.windows();
                (0..windows.count())
                    .map(|index| windows.objectAtIndex(index))
                    .find(|window| window.isVisible() && window.canBecomeKeyWindow())
            });
            if let Some(window) = &window
                && !window.isKeyWindow()
            {
                window.makeKeyAndOrderFront(None);
            }
            if !app.isActive() {
                if let Some(window) = &window {
                    // Finish ordering while inactive: ordinary key-window
                    // ordering can put the window behind the foreground app.
                    window.orderFrontRegardless();
                }
                app.activate();
            }
        }
    });
    // SAFETY: the block captures no data and AppKit calls are guarded by a
    // main-thread check. The run loop copies the block before this call returns.
    unsafe { objc2_foundation::NSRunLoop::mainRunLoop().performBlock(&activate) };
}

/// Install a system CAMetalLayer as the root layer of a plugin-owned view.
///
/// Call on the main thread before creating a wgpu surface and when resizing or
/// changing scale. The view must be the caller's rendering view: this replaces
/// its root drawing layer. Existing CAMetalLayers are reused. AppKit retains the
/// layer, and wgpu retains it separately when creating its surface.
///
/// Providing the layer up front makes wgpu/raw-window-metal reuse it instead of
/// registering an observer subclass with a process-global Objective-C name.
#[cfg(target_os = "macos")]
pub fn prepare(window: &impl raw_window_handle::HasWindowHandle, scale: f64) -> Result<(), String> {
    use objc2::MainThreadMarker;
    use objc2_app_kit::NSView;
    use objc2_quartz_core::CAMetalLayer;
    use raw_window_handle::RawWindowHandle;
    let _main = MainThreadMarker::new().ok_or("Metal view preparation requires the main thread")?;
    if !scale.is_finite() || scale <= 0.0 {
        return Err("Invalid Metal view scale".into());
    }
    let borrowed = window.window_handle().map_err(|e| e.to_string())?;
    let RawWindowHandle::AppKit(handle) = borrowed.as_raw() else {
        return Err("Expected an AppKit view".into());
    };
    // SAFETY: BorrowedWindowHandle guarantees ns_view is a live NSView for this
    // borrow. Access is on the main thread, no pointer/reference escapes, and
    // neither the caller nor its window is released during the native calls.
    let view = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
    if let Some(layer) = view.layer().and_then(|l| l.downcast::<CAMetalLayer>().ok()) {
        let bounds = view.bounds();
        if layer.frame() != bounds {
            layer.setFrame(bounds);
        }
        if layer.contentsScale() != scale {
            layer.setContentsScale(scale);
        }
    } else {
        view.setWantsLayer(true);
        let layer = CAMetalLayer::new();
        layer.setFrame(view.bounds());
        layer.setContentsScale(scale);
        view.setLayer(Some(&layer));
    }
    Ok(())
}

/// Screen work-area information in logical points for a live AppKit window.
#[cfg(target_os = "macos")]
#[derive(Clone, Copy, Debug)]
pub struct WindowLayout {
    /// Native zoom or full-screen state; do not resize this rectangle in response
    /// to its own resize notification.
    pub maximized: bool,
    /// AppKit is tracking a user resize of this window.
    pub live_resize: bool,
    /// Largest content size that fits the screen, excluding window decorations.
    pub maximum_content_size: [f64; 2],
}

/// Whether AppKit is tracking a border drag on the view's containing window.
#[cfg(target_os = "macos")]
pub fn in_live_resize(window: &impl raw_window_handle::HasWindowHandle) -> bool {
    use objc2::MainThreadMarker;
    use objc2_app_kit::NSView;
    use raw_window_handle::RawWindowHandle;
    let Some(_main) = MainThreadMarker::new() else {
        return false;
    };
    let Ok(borrowed) = window.window_handle() else {
        return false;
    };
    let RawWindowHandle::AppKit(handle) = borrowed.as_raw() else {
        return false;
    };
    // SAFETY: the live NSView is borrowed for this main-thread query.
    let view = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
    view.window().is_some_and(|window| window.inLiveResize())
}

/// Read the cumulative CPU microseconds reported to a host-owned editor view.
#[cfg(target_os = "macos")]
pub fn editor_work_total(window: &impl raw_window_handle::HasWindowHandle) -> Option<u64> {
    with_main_view(window, work_total).flatten()
}

/// Add work to the editor's parent view, shared across the host and plugin dylibs.
#[cfg(target_os = "macos")]
pub fn report_editor_work(window: &impl raw_window_handle::HasWindowHandle, micros: u64) {
    if micros == 0 {
        return;
    }
    with_main_view(window, |view| {
        // SAFETY: the editor is live and this synchronous query is on the main thread.
        if let Some(parent) = unsafe { view.superview() } {
            let total = work_total(&parent).unwrap_or(0).saturating_add(micros);
            let value = objc2_foundation::NSNumber::numberWithUnsignedLongLong(total);
            // SAFETY: the live view owns this association and retains the number.
            // Both reader and writer use the main thread.
            unsafe {
                objc2::ffi::objc_setAssociatedObject(
                    objc2::rc::Retained::as_ptr(&parent).cast_mut().cast(),
                    work_key(),
                    objc2::rc::Retained::as_ptr(&value).cast_mut().cast(),
                    objc2::ffi::OBJC_ASSOCIATION_RETAIN_NONATOMIC,
                );
            }
        }
    });
}

#[cfg(target_os = "macos")]
fn with_main_view<T>(
    window: &impl raw_window_handle::HasWindowHandle,
    read: impl FnOnce(&objc2_app_kit::NSView) -> T,
) -> Option<T> {
    use raw_window_handle::RawWindowHandle;
    let _main = objc2::MainThreadMarker::new()?;
    let borrowed = window.window_handle().ok()?;
    let RawWindowHandle::AppKit(handle) = borrowed.as_raw() else {
        return None;
    };
    // SAFETY: the live view is borrowed for this call and accessed on the main thread.
    Some(read(unsafe {
        handle.ns_view.cast::<objc2_app_kit::NSView>().as_ref()
    }))
}

#[cfg(target_os = "macos")]
fn work_key() -> *const std::ffi::c_void {
    // SAFETY: the selector is interned by the runtime. Its name has the same
    // stable address in the host and every plugin image in this process.
    unsafe { objc2::ffi::sel_getName(objc2::sel!(niceEditorCpuMicrosecondsV1)) }.cast()
}

#[cfg(target_os = "macos")]
fn work_total(view: &objc2_app_kit::NSView) -> Option<u64> {
    // SAFETY: this association is read on the main thread and retained before
    // use so the object cannot disappear. Absence is represented by null.
    let value = unsafe {
        let value =
            objc2::ffi::objc_getAssociatedObject(std::ptr::from_ref(view).cast(), work_key());
        objc2::rc::Retained::retain(value.cast_mut())
    }?;
    value
        .downcast::<objc2_foundation::NSNumber>()
        .ok()
        .map(|value| value.unsignedLongLongValue())
}

/// Read a view's containing window state on the main thread. No native handle
/// is retained and the containing window is never modified. This also allows
/// a hosted editor to observe whether its host-owned frame is maximized.
/// An unattached view has no window information yet.
#[cfg(target_os = "macos")]
pub fn window_layout(
    window: &impl raw_window_handle::HasWindowHandle,
) -> Result<Option<WindowLayout>, String> {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSView, NSWindowStyleMask};
    use raw_window_handle::RawWindowHandle;
    let _main = MainThreadMarker::new().ok_or("Window sizing requires the main thread")?;
    let borrowed = window.window_handle().map_err(|error| error.to_string())?;
    let RawWindowHandle::AppKit(handle) = borrowed.as_raw() else {
        return Err("Expected an AppKit view".into());
    };
    // SAFETY: the borrowed handle guarantees a live NSView for this borrow.
    // Access is on the main thread. The view and its window remain retained
    // throughout these synchronous, read-only queries; no reference escapes.
    let view = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
    let Some(window) = view.window() else {
        return Ok(None);
    };
    let Some(screen) = window.screen() else {
        return Ok(None);
    };
    let full_screen = window.styleMask().contains(NSWindowStyleMask::FullScreen);
    let frame = if full_screen {
        screen.frame()
    } else {
        screen.visibleFrame()
    };
    let content = window.contentRectForFrameRect(frame);
    Ok(Some(WindowLayout {
        maximized: full_screen || window.isZoomed(),
        live_resize: window.inLiveResize(),
        maximum_content_size: [content.size.width, content.size.height],
    }))
}

/// Configure interactive sizing on a window owned by the caller.
#[cfg(target_os = "macos")]
pub fn set_drag_aspect(
    window: &impl raw_window_handle::HasWindowHandle,
    lock: Option<(f64, [f64; 2])>,
) -> Result<(), String> {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSView, NSWindowStyleMask};
    use objc2_foundation::NSSize;
    use raw_window_handle::RawWindowHandle;
    let _main = MainThreadMarker::new().ok_or("Window sizing requires the main thread")?;
    let borrowed = window.window_handle().map_err(|error| error.to_string())?;
    let RawWindowHandle::AppKit(handle) = borrowed.as_raw() else {
        return Err("Expected an AppKit view".into());
    };
    // SAFETY: the borrowed handle keeps the NSView valid for the call, and
    // AppKit is accessed on the main thread without letting a reference escape.
    let view = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
    if let Some(window) = view.window() {
        if window.styleMask().contains(NSWindowStyleMask::FullScreen) || window.isZoomed() {
            return Ok(());
        }
        let current = window.contentAspectRatio();
        if let Some((ratio, [width, height])) = lock {
            let width = width.max(height * ratio);
            let minimum = NSSize::new(width, width / ratio);
            if window.contentMinSize() != minimum {
                window.setContentMinSize(minimum);
            }
            let aspect = NSSize::new(ratio, 1.0);
            if current != aspect {
                window.setContentAspectRatio(aspect);
            }
        } else if current.height > 0.0 {
            window.setContentAspectRatio(NSSize::new(0.0, 0.0));
            window.setContentMinSize(NSSize::new(0.0, 0.0));
        }
    }
    Ok(())
}

/// Keeps the native ratio in force for a Rack editor frame using winit.
#[cfg(target_os = "macos")]
pub struct HostedDragAspect {
    observers: [ResizeObserver; 2],
}

#[cfg(target_os = "macos")]
type ResizeObserver =
    objc2::rc::Retained<objc2::runtime::ProtocolObject<dyn objc2::runtime::NSObjectProtocol>>;

#[cfg(target_os = "macos")]
impl HostedDragAspect {
    pub fn install(
        window: &impl raw_window_handle::HasWindowHandle,
        ratio: f64,
        minimum: [f64; 2],
    ) -> Result<Self, String> {
        use objc2::MainThreadMarker;
        use objc2_app_kit::{
            NSView, NSWindow, NSWindowDidResizeNotification, NSWindowStyleMask,
            NSWindowWillStartLiveResizeNotification,
        };
        use objc2_foundation::{NSNotification, NSNotificationCenter, NSSize};
        use raw_window_handle::RawWindowHandle;
        use std::ptr::NonNull;

        let _main = MainThreadMarker::new().ok_or("Window sizing requires the main thread")?;
        let borrowed = window.window_handle().map_err(|error| error.to_string())?;
        let RawWindowHandle::AppKit(handle) = borrowed.as_raw() else {
            return Err("Expected an AppKit view".into());
        };
        // SAFETY: the live view is borrowed for this call and accessed on the main thread.
        let view = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
        let native_window = view.window().ok_or("Editor frame is not attached")?;
        set_drag_aspect(window, Some((ratio, minimum)))?;
        let aspect = NSSize::new(ratio, 1.0);
        let restore = block2::RcBlock::new(move |notification: NonNull<NSNotification>| {
            if MainThreadMarker::new().is_none() {
                return;
            }
            // SAFETY: Notification Center supplies a live notification for this callback.
            let notification = unsafe { notification.as_ref() };
            let Some(window) = notification
                .object()
                .and_then(|object| object.downcast::<NSWindow>().ok())
            else {
                return;
            };
            // SAFETY: this is a read-only AppKit notification-name constant.
            let starting =
                &*notification.name() == unsafe { NSWindowWillStartLiveResizeNotification };
            if !window.styleMask().contains(NSWindowStyleMask::FullScreen)
                && (starting || window.inLiveResize())
                && window.contentAspectRatio() != aspect
            {
                window.setContentAspectRatio(aspect);
            }
        });
        let center = NSNotificationCenter::defaultCenter();
        // Winit writes content resize increments at drag start, which can
        // clear the ratio. Restore it at drag start and check again on resize
        // so the ratio also wins if winit's callback ran after ours.
        // SAFETY: these are AppKit notification constants. The block captures
        // only numbers, and the sender filter scopes the callbacks to this window.
        let observers = unsafe {
            [
                NSWindowWillStartLiveResizeNotification,
                NSWindowDidResizeNotification,
            ]
            .map(|name| {
                center.addObserverForName_object_queue_usingBlock(
                    Some(name),
                    Some(&native_window),
                    None,
                    &restore,
                )
            })
        };
        Ok(Self { observers })
    }
}

#[cfg(target_os = "macos")]
impl Drop for HostedDragAspect {
    fn drop(&mut self) {
        let center = objc2_foundation::NSNotificationCenter::defaultCenter();
        for observer in &self.observers {
            // SAFETY: these tokens were registered with the default center above.
            unsafe { center.removeObserver((**observer).as_ref()) };
        }
    }
}

/// Rename the window that owns a plugin-owned view, so the standalone app's
/// title can carry the kept preset's name and current news.
///
/// Call on the main thread, where AppKit renames windows. `setTitle:` copies
/// its string argument, so nothing borrowed here outlives the call.
#[cfg(target_os = "macos")]
pub fn set_title(
    window: &impl raw_window_handle::HasWindowHandle,
    title: &str,
) -> Result<(), String> {
    use objc2::MainThreadMarker;
    use objc2_app_kit::NSView;
    use objc2_foundation::NSString;
    use raw_window_handle::RawWindowHandle;
    let _main = MainThreadMarker::new().ok_or("Window renaming requires the main thread")?;
    let borrowed = window.window_handle().map_err(|error| error.to_string())?;
    let RawWindowHandle::AppKit(handle) = borrowed.as_raw() else {
        return Err("Expected an AppKit view".into());
    };
    // SAFETY: the borrowed handle guarantees a live NSView for this borrow,
    // and the rename runs on the main thread. The view's window is borrowed
    // only for the synchronous `setTitle:`, which copies its argument; no
    // reference escapes.
    let view = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
    let Some(window) = view.window() else {
        return Err("The view has no window yet".into());
    };
    window.setTitle(&NSString::from_str(title));
    Ok(())
}

/// The key of the one slot a caption offer occupies on a view: an
/// object, never a bare integer, so a view that carries it carries the
/// offer — the mark `nice_common::frame` says a family editor's window
/// wears, as opposed to some toolkit naming its own windows.
///
/// The key must mean the same thing in every binary of one process: the
/// plugin's dylib and the host's executable each hold their own linked
/// copy of this crate, and two addresses of two private statics are two
/// keys whose halves would never find each other by. The `NSObject` class
/// object is one pointer every image of a process agrees on — the same
/// guarantee Windows' interned property-name strings give there.
#[cfg(target_os = "macos")]
fn title_mark_key() -> *const core::ffi::c_void {
    let class = objc2::class!(NSObject);
    std::ptr::from_ref(class).cast()
}

/// The caption the editor of this view has offered its host, or `None`
/// for a view that never offered one. `Some("")` is the host's answer —
/// the words were read and shown.
#[cfg(target_os = "macos")]
fn title_mark(view: *mut core::ffi::c_void) -> Option<String> {
    use objc2::rc::Retained;
    use objc2_foundation::NSString;
    if view.is_null() {
        return None;
    }
    // SAFETY: `objc_getAssociatedObject` answers null for a null key, a
    // view without the mark, and nothing else; the caller of every public
    // door here promises `view` is a live object, and the association
    // itself retains the marked string, so the borrow below is into a
    // live object for the duration of the read. This is the main thread
    // (checked by the callers), where nothing concurrently mutates marks.
    let mark = unsafe { objc2::ffi::objc_getAssociatedObject(view.cast(), title_mark_key()) };
    if mark.is_null() {
        return None;
    }
    // SAFETY: the mark is an `NSString` this module put there with a
    // retaining policy, and the read runs on the main thread; `retain`
    // balances with the `Retained` drop at the end of the read.
    let mark = unsafe { Retained::retain(mark.cast_mut().cast::<NSString>()) }?;
    Some(mark.to_string())
}

/// Store the mark. An empty caption is [`TAKEN`]'s shape, so an offer of
/// empty words is refused rather than mistaken for an answer.
#[cfg(target_os = "macos")]
fn set_title_mark(view: *mut core::ffi::c_void, caption: &str) -> bool {
    use objc2::rc::Retained;
    use objc2_foundation::NSString;
    if view.is_null() {
        return false;
    }
    let mark = NSString::from_str(caption);
    // SAFETY: as for the read — the caller promises a live view, the
    // thread is the main thread, the key is a leaked static, and the
    // retaining policy makes the association own its copy of the string
    // before this answer and the local one goes away.
    unsafe {
        objc2::ffi::objc_setAssociatedObject(
            view.cast(),
            title_mark_key(),
            Retained::as_ptr(&mark).cast_mut().cast(),
            objc2::ffi::OBJC_ASSOCIATION_RETAIN,
        )
    };
    true
}

/// Answer of a door asked off the main thread, where AppKit answers
/// nothing. Both halves of the caption arrangement live on AppKit's main
/// thread — a plugin's draw and a rack's event loop — so this is a
/// promise kept by callers rather than a conversation to hold.
#[cfg(target_os = "macos")]
fn on_main_thread() -> bool {
    objc2::MainThreadMarker::new().is_some()
}

/// The `NSView` a window handle names, as the integer
/// `nice_common::frame` answers to, so a caption offer can be marked on
/// the view itself. `None` for a handle that is not AppKit's, or names no
/// view; the pointer means a live view only while the window that borrows
/// it lives, and the doors above only act on the main thread.
#[cfg(target_os = "macos")]
pub fn view_handle(window: &impl raw_window_handle::HasWindowHandle) -> Option<isize> {
    use raw_window_handle::RawWindowHandle;
    let borrowed = window.window_handle().ok()?;
    let RawWindowHandle::AppKit(handle) = borrowed.as_raw() else {
        return None;
    };
    let raw = handle.ns_view.as_ptr() as isize;
    (raw != 0).then_some(raw)
}

/// `nice_common::frame::offer_title`’s door on macOS: leave the caption
/// as a mark on the editor's own view (`NSView` as a pointer), for a host
/// of this family to [`take_title`] onto the window it built above.
///
/// A hosted editor is a child `NSView` with no window text to write, so
/// the words ride an associated object — a thing only this module ever
/// stores, which keeps a third-party view's own naming out of the
/// arrangement, exactly as Windows' property mark does.
#[cfg(target_os = "macos")]
pub fn offer_title(view: *mut core::ffi::c_void, caption: &str) -> bool {
    if caption.is_empty() || !on_main_thread() {
        return false;
    }
    set_title_mark(view, caption)
}

/// `nice_common::frame::take_title`’s door on macOS: read the editor’s
/// offer from its view and mark it shown, answering `None` for a view
/// that offered nothing or whose offer was already taken.
#[cfg(target_os = "macos")]
pub fn take_title(view: *mut core::ffi::c_void) -> Option<String> {
    if !on_main_thread() {
        return None;
    }
    let caption = title_mark(view)?;
    // The empty string is TAKEN's shape, never a caption: an offer of
    // empty words is refused at the door above, so an empty mark here is
    // the host's own answer being read back — a taken offer, not a new
    // one. Wearing it would rename the frame to nothing.
    if caption.is_empty() {
        return None;
    }
    set_title_mark(view, "").then_some(caption)
}

/// `nice_common::frame::title_taken`’s door on macOS: whether the host
/// showed this view’s last offer.
#[cfg(target_os = "macos")]
pub fn title_taken(view: *mut core::ffi::c_void) -> bool {
    on_main_thread() && title_mark(view).is_some_and(|mark| mark.is_empty())
}
/// Whether this call is on the process's main thread — the one AppKit
/// answers to. The caption doors already refuse every other thread; this
/// lets a trace say which thread was refused.
#[cfg(target_os = "macos")]
#[must_use]
pub fn is_main_thread() -> bool {
    on_main_thread()
}
/// A short walk up from a view: its class chain to the window it sits in,
/// by name and address. `NICE_EDITOR_TRACE` asks where an offer was
/// planted, when a host never came to wear it.
#[cfg(target_os = "macos")]
#[must_use]
pub fn ancestry_debug(view: *mut core::ffi::c_void) -> String {
    use objc2::rc::Retained;
    use objc2_app_kit::NSView;
    if view.is_null() || !on_main_thread() {
        return "no view".to_owned();
    }
    // SAFETY: as every reader here, the caller names a live `NSView`.
    let mut current = unsafe { Retained::retain(view.cast::<NSView>()) };
    let mut hops = Vec::new();
    let mut window_title = None;
    while let Some(node) = current.take() {
        let name = node.class().name().to_string_lossy().into_owned();
        let at = Retained::as_ptr(&node);
        hops.push(format!("{name}@{at:p}"));
        if hops.len() >= 8 {
            break;
        }
        if let Some(window) = node.window() {
            window_title = Some(window.title().to_string());
            break;
        }
        // SAFETY: the superview of a live view on the main thread is live
        // for the duration, and nothing here mutates the hierarchy.
        current = unsafe { node.superview() };
    }
    let tail = match window_title {
        Some(title) => format!(" -> window {title:?}"),
        None => " -> no window".to_owned(),
    };
    format!("{}{tail}", hops.join(" -> "))
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::{offer_title, take_title, title_taken};

    // The harness runs every test on its own thread, and none of those is
    // the main thread AppKit demands — so what a unit test can honestly
    // witness is the doors' quiet answer. The conversation itself, which
    // needs a live `NSView` and the main thread, belongs to `metal-view-check`.
    #[test]
    fn every_door_answers_quiet_off_the_main_thread() {
        assert_eq!(take_title(core::ptr::null_mut()), None);
        assert!(!offer_title(core::ptr::null_mut(), "Nice Echo - live"));
        assert!(!title_taken(core::ptr::null_mut()));
        // A thread gate answers before any pointer is looked at, so even
        // a word-shaped lie goes nowhere from a harness thread.
        assert!(!offer_title(std::ptr::without_provenance_mut(1), ""));
    }
}
