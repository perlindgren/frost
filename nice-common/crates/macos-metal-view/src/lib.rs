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
    view.setWantsLayer(true);
    let layer = view
        .layer()
        .and_then(|l| l.downcast::<CAMetalLayer>().ok())
        .unwrap_or_else(CAMetalLayer::new);
    layer.setFrame(view.bounds());
    layer.setContentsScale(scale);
    view.setLayer(Some(&layer));
    // Explicitly keep the retained local alive through setLayer's retain.
    drop(layer);
    Ok(())
}

/// Screen work-area information in logical points for a live AppKit window.
#[cfg(target_os = "macos")]
#[derive(Clone, Copy, Debug)]
pub struct WindowLayout {
    /// Native zoom or full-screen state; do not resize this rectangle in response
    /// to its own resize notification.
    pub maximized: bool,
    /// Largest content size that fits the screen, excluding window decorations.
    pub maximum_content_size: [f64; 2],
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
        maximum_content_size: [content.size.width, content.size.height],
    }))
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
