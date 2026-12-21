//! Native GUI queries, including cursor fallback and thread CPU accounting.
#![deny(unsafe_op_in_unsafe_fn)]
use raw_window_handle::HasWindowHandle;

#[cfg(target_os = "macos")]
mod cocoa_frame;
#[cfg(target_os = "macos")]
pub use cocoa_frame::CocoaFrame;

/// Cursor in logical window points, centered with y up. Only valid on the
/// main thread while the supplied window lives. Other platforms use the normal
/// event position in the application and return None from this fallback.
///
/// `scale` is the window's own scale factor, physical pixels per logical
/// point, as the windowing layer reports it. X11 is the platform that needs
/// it: the protocol answers the pointer query in pixels and has no per-window
/// DPI, so the scale the window itself reports is the only number that lands
/// in the same coordinate space as the cursor events the application gets for
/// every other frame. macOS converts through the view and Windows divides by
/// the window's DPI, so both ignore it.
pub fn cursor(window: &impl HasWindowHandle, scale: f32) -> Option<[f32; 2]> {
    #[cfg(not(target_os = "linux"))]
    let _ = scale;

    #[cfg(target_os = "macos")]
    {
        use objc2::MainThreadMarker;
        use objc2_app_kit::{NSEvent, NSView};
        let _main = MainThreadMarker::new()?;
        let borrowed = window.window_handle().ok()?;
        let raw_window_handle::RawWindowHandle::AppKit(handle) = borrowed.as_raw() else {
            return None;
        };
        // SAFETY: the borrowed AppKit handle guarantees ns_view denotes the
        // live NSView for this window while borrowed is alive. We are on the
        // main thread, keep the borrow and window for every call, do not retain
        // or expose the pointer, and send no mutating messages.
        let view = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
        let native = view.window()?;
        let point = view.convertPoint_fromView(
            native.convertPointFromScreen(NSEvent::mouseLocation()),
            None,
        );
        let bounds = view.bounds();
        let x = point.x - bounds.origin.x;
        let y = point.y - bounds.origin.y;
        if x < 0.0 || y < 0.0 || x > bounds.size.width || y > bounds.size.height {
            return None;
        }
        Some([
            (x - bounds.size.width / 2.0) as f32,
            if view.isFlipped() {
                (bounds.size.height / 2.0 - y) as f32
            } else {
                (y - bounds.size.height / 2.0) as f32
            },
        ])
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{POINT, RECT};
        use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
        use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetClientRect, GetCursorPos};

        let borrowed = window.window_handle().ok()?;
        let raw_window_handle::RawWindowHandle::Win32(handle) = borrowed.as_raw() else {
            return None;
        };
        let hwnd = handle.hwnd.get();
        let mut point = POINT { x: 0, y: 0 };
        // SAFETY: hwnd comes from the borrowed handle of a live window and is
        // only used for these synchronous user32 calls on this thread. point is
        // an aligned, initialized local which the callee fills before returning;
        // no pointer is retained, stored, or sent to another thread.
        if unsafe { GetCursorPos(&mut point) } == 0 {
            return None;
        }
        // SAFETY: the same borrowed hwnd, and point stays a writable local which
        // the call rewrites in place from screen to client coordinates.
        if unsafe { ScreenToClient(hwnd, &mut point) } == 0 {
            return None;
        }
        let mut client = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        // SAFETY: the same borrowed hwnd, and client is an initialized local the
        // call fills synchronously.
        if unsafe { GetClientRect(hwnd, &mut client) } == 0 {
            return None;
        }
        // SAFETY: the same borrowed hwnd, passed by value to a query which only
        // reads the window's own DPI state.
        let dpi = unsafe { GetDpiForWindow(hwnd) };
        centered_in_client(
            point.x,
            point.y,
            client.right,
            client.bottom,
            dpi_to_scale(dpi),
        )
    }
    #[cfg(target_os = "linux")]
    {
        use x11rb::protocol::xproto::ConnectionExt as _;

        let borrowed = window.window_handle().ok()?;
        // X11 names a window by a 32-bit id. An Xlib handle carries it in a
        // `c_ulong` — 64-bit on a 64-bit platform — and an Xcb handle in a
        // `NonZeroU32`; both denote the same window on the same display, which
        // is the display the cached connection below has open. Anything else
        // has no X id to ask, and a Wayland window above all — there the
        // compositor confines the pointer to the drag icon, so the coordinates
        // arrive over the data device in `frost::backend::wayland_drop`.
        let win = match borrowed.as_raw() {
            raw_window_handle::RawWindowHandle::Xlib(handle) => {
                u32::try_from(handle.window).ok()?
            }
            raw_window_handle::RawWindowHandle::Xcb(handle) => handle.window.get(),
            _ => return None,
        };
        let connection = x11_connection()?;
        // `QueryPointer` reports the pointer relative to the window it is
        // asked about, which is exactly the origin `GetClientRect` gives on
        // Windows — but only while the pointer is on that window's screen.
        // Elsewhere it answers with root coordinates of the other screen and
        // zeroes the window-relative pair, so a second monitor would otherwise
        // read as the top-left corner rather than as no point at all.
        let pointer = connection.query_pointer(win).ok()?.reply().ok()?;
        if !pointer.same_screen {
            return None;
        }
        let client = connection.get_geometry(win).ok()?.reply().ok()?;
        centered_in_client(
            pointer.win_x as i32,
            pointer.win_y as i32,
            client.width as i32,
            client.height as i32,
            scale,
        )
    }
    #[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
    {
        let _ = window;
        None
    }
}

/// This thread's X connection, opened on first use and kept for its lifetime.
///
/// A query costs one socket round trip; opening a connection costs a socket,
/// an auth handshake and the setup reply, so caching is what keeps this
/// cheap enough to call once per frame while a drag is in flight. A refused
/// connection is remembered rather than retried: a display that is not there
/// does not start answering because we ask again every frame, and the caller
/// then falls back to exactly what it had before this arm existed.
#[cfg(target_os = "linux")]
fn x11_connection() -> Option<std::rc::Rc<x11rb::rust_connection::RustConnection>> {
    use std::cell::RefCell;
    use std::rc::Rc;
    use x11rb::rust_connection::RustConnection;

    // `None` until the first attempt, `Some(None)` once an attempt has failed.
    thread_local! {
        static CONNECTION: RefCell<Option<Option<Rc<RustConnection>>>> = const {
            RefCell::new(None)
        };
    }

    CONNECTION.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.is_none() {
            *slot = Some(
                RustConnection::connect(None)
                    .ok()
                    .map(|(conn, _)| Rc::new(conn)),
            );
        }
        slot.as_ref().and_then(|cached| cached.as_ref().cloned())
    })
}

/// Point in client-area pixels to logical points centered on the window, y up.
///
/// Both callers report a client-area origin of (0, 0) — `GetClientRect` always
/// does, X11 because `QueryPointer` answers relative to the window's own
/// top-left — so the pixel point and the size share one origin. A point outside
/// the client area yields None, which leaves a drop over the title bar, or over
/// another monitor, to the caller's own fallback.
#[cfg(any(windows, target_os = "linux"))]
fn centered_in_client(
    x_px: i32,
    y_px: i32,
    client_width: i32,
    client_height: i32,
    scale: f32,
) -> Option<[f32; 2]> {
    if client_width <= 0 || client_height <= 0 {
        return None;
    }
    // A scale of zero or below, or a NaN, would move the point somewhere the
    // pointer never was; no point is better than a wrong one.
    if !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    if x_px < 0 || y_px < 0 || x_px >= client_width || y_px >= client_height {
        return None;
    }
    let x = x_px as f32 / scale;
    let y = y_px as f32 / scale;
    Some([
        x - client_width as f32 / scale / 2.0,
        client_height as f32 / scale / 2.0 - y,
    ])
}

/// `GetDpiForWindow` returns the same scale winit reports, and 0 only once the
/// window is gone; 96 keeps the division honest rather than reporting a point.
#[cfg(windows)]
fn dpi_to_scale(dpi: u32) -> f32 {
    if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 }
}

#[cfg(all(test, any(windows, target_os = "linux")))]
mod tests {
    use super::centered_in_client;

    #[cfg(windows)]
    #[test]
    fn a_window_that_never_was_refuses_to_be_repainted() {
        // NULL is exactly the handle `InvalidateRect` *does* forgive, in its
        // documented "invalidate the entire screen" special case — so this
        // false answer witnesses the `IsWindow` guard rather than the Win32
        // call: without the guard, a stale child handle would book a
        // screen-wide damage against no panel at all. (The frame-module
        // witnesses' `1` is no witness here either: a live low-table system
        // window answers true to damage.)
        assert!(!super::repaint_now(0));
    }

    #[test]
    fn client_center_is_the_origin_at_one_hundred_percent() {
        assert_eq!(
            centered_in_client(400, 300, 800, 600, 1.0),
            Some([0.0, 0.0])
        );
    }

    #[test]
    fn top_left_stays_top_left_with_y_up() {
        assert_eq!(
            centered_in_client(0, 0, 800, 600, 1.0),
            Some([-400.0, 300.0])
        );
    }

    #[test]
    fn client_center_is_the_origin_at_one_hundred_fifty_percent() {
        assert_eq!(
            centered_in_client(600, 450, 1200, 900, 1.5),
            Some([0.0, 0.0])
        );
    }

    #[test]
    fn one_column_step_is_one_column_step_at_one_hundred_fifty_percent() {
        // 224 logical points, the rack's column step, is 336 pixels at 150%.
        assert_eq!(
            centered_in_client(600 + 336, 450, 1200, 900, 1.5),
            Some([224.0, 0.0])
        );
    }

    #[test]
    fn points_outside_the_client_area_are_none() {
        assert_eq!(centered_in_client(-1, 300, 800, 600, 1.0), None);
        assert_eq!(centered_in_client(400, -1, 800, 600, 1.0), None);
        assert_eq!(centered_in_client(800, 300, 800, 600, 1.0), None);
        assert_eq!(centered_in_client(400, 600, 800, 600, 1.0), None);
    }

    #[test]
    fn an_empty_client_area_is_none() {
        assert_eq!(centered_in_client(10, 10, 0, 600, 1.0), None);
        assert_eq!(centered_in_client(10, 10, 800, 0, 1.0), None);
    }

    #[test]
    fn a_scale_that_cannot_divide_is_none() {
        assert_eq!(centered_in_client(400, 300, 800, 600, 0.0), None);
        assert_eq!(centered_in_client(400, 300, 800, 600, -1.0), None);
        assert_eq!(centered_in_client(400, 300, 800, 600, f32::NAN), None);
    }

    #[cfg(windows)]
    #[test]
    fn a_window_without_dpi_reports_one_hundred_percent() {
        use super::dpi_to_scale;
        assert_eq!(dpi_to_scale(0), 1.0);
        assert_eq!(dpi_to_scale(144), 1.5);
    }
}

/// Stretch a plugin GUI that is a child of `parent` over that parent's client
/// area, and report whether one moved.
///
/// The rack's editor frames are windows with no content of their own: what
/// the user sees is the plugin's GUI window sitting on top of the frame, and
/// an uncovered patch of frame is an unpainted window, which renders black.
/// The frame learns its new size before the plugin does — the news travels
/// `frame → host → CLAP → plugin → child window`, arriving on the plugin's
/// own beat — so a drag that outgrows the child shows a black edge for as
/// long as that round trip takes, every step of the drag. Moving the child
/// to fill the frame the moment the frame's own resize message arrives takes
/// the round trip out of the picture: the child receives its `WM_SIZE`
/// synchronously, in this call, and a baseview window paints that message's
/// answer before it returns — so no frame of black ever reaches the screen.
///
/// Only children whose window class is a baseview GUI move: that is a window
/// a plugin of this process created, in the geometry the host is laying out.
/// A foreign toolkit sizes its own windows on the resize it is told about,
/// and a host moving its windows behind the toolkit's back is two owners of
/// one rectangle — which is how a plugin ends up drawing an editor into a
/// corner of the panel.
#[cfg(windows)]
pub fn fill_plugin_child(parent: &impl HasWindowHandle) -> bool {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::UI::WindowsAndMessaging::GetClientRect;

    let Some(frame) = window_hwnd(parent) else {
        return false;
    };
    let mut client = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    // SAFETY: hwnd comes from the borrowed handle of a live window; `client`
    // is an initialized local the call fills synchronously.
    if unsafe { GetClientRect(frame, &mut client) } == 0 || client.right <= 0 || client.bottom <= 0
    {
        return false;
    }
    fill_plugin_child_at(frame, client.right as u32, client.bottom as u32)
}

/// Nothing to stretch a child over where there is no child window to move.
#[cfg(not(windows))]
pub fn fill_plugin_child(_parent: &impl HasWindowHandle) -> bool {
    false
}

/// The Win32 window handle behind a window handle, as a bare integer;
/// `None` for anything that is not a Win32 window.
pub fn window_hwnd(window: &impl HasWindowHandle) -> Option<isize> {
    let Ok(borrowed) = window.window_handle() else {
        return None;
    };
    let raw_window_handle::RawWindowHandle::Win32(handle) = borrowed.as_raw() else {
        return None;
    };
    Some(handle.hwnd.get())
}

/// The plugin's own window inside `frame`: the first child whose window class
/// is a baseview GUI, which is a window a plugin of this process created.
///
/// The same test [`fill_plugin_child_at`] uses to decide what it may stretch,
/// and the same one the host's paint helper uses to decide what to poke — here
/// it answers "whose window is this?", which is what a host asks before
/// accepting anything from it, such as a caption (see
/// `nice_common::frame::take_title`).
#[cfg(windows)]
pub fn plugin_child(frame: &impl HasWindowHandle) -> Option<isize> {
    use std::ptr::null;
    use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowExW, GetClassNameW};

    let top = window_hwnd(frame)?;
    let mut child = 0isize;
    loop {
        // SAFETY: enumeration accepts a live or stale parent; a destroyed
        // window yields no child. The name buffer below is sized.
        let next = unsafe { FindWindowExW(top, child, null(), null()) };
        if next == 0 {
            return None;
        }
        child = next;
        let mut name = [0u16; 64];
        // SAFETY: the buffer is writable for its declared length.
        let len = unsafe { GetClassNameW(child, name.as_mut_ptr(), name.len() as i32) }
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
        ]) {
            return Some(child);
        }
    }
}

/// The plugin's own view inside `frame`: the first subview whose AppKit
/// class is one of baseview's. Baseview builds each of its views from a
/// private class named `BaseviewNSView_` and a unique tail — the same
/// fact this module's Windows arm reads through the window class name —
/// so a subview carrying it is a view a plugin of this process made, and
/// a view carrying anything else is the frame's own chrome or a
/// third-party editor, whose word on its own naming goes unanswered.
///
/// A hosted editor on macOS is not a child window but a child view: the
/// attach adds the plugin's view directly onto the frame's content view,
/// which is what the window handle names here, so one level of `subviews`
/// is the whole search.
#[cfg(target_os = "macos")]
pub fn plugin_child(frame: &impl HasWindowHandle) -> Option<isize> {
    use objc2::MainThreadMarker;
    use objc2::rc::Retained;
    use objc2_app_kit::NSView;
    let _main = MainThreadMarker::new()?;
    let borrowed = frame.window_handle().ok()?;
    let raw_window_handle::RawWindowHandle::AppKit(handle) = borrowed.as_raw() else {
        return None;
    };
    // SAFETY: as in `cursor` — the borrowed handle denotes a live NSView,
    // this is the main thread, and the borrow of every answer below ends
    // with the function; the pointer returned names a view the frame
    // itself keeps subview of, so it outlives the caller's glance.
    let parent = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
    let subviews = parent.subviews();
    (0..subviews.count()).find_map(|index| {
        let view = subviews.objectAtIndex(index);
        // Baseview's generated names are ASCII UUIDs, so the CStr always
        // reads; one that does not read belongs to no editor either way.
        let named = view
            .class()
            .name()
            .to_str()
            .is_ok_and(|name| name.starts_with("BaseviewNSView_"));
        named.then_some(Retained::as_ptr(&view).cast::<core::ffi::c_void>() as isize)
    })
}

/// No child window to name where there is no child window.
#[cfg(not(any(windows, target_os = "macos")))]
pub fn plugin_child(_frame: &impl HasWindowHandle) -> Option<isize> {
    None
}

/// [`fill_plugin_child`] at a named size instead of the parent's current
/// one.
///
/// The size is what a resize *proposes*, not yet what the parent has: a
/// size pump on the parent's `WM_WINDOWPOSCHANGING` calls this while the
/// client area is still the old rectangle, and every child moved here
/// answers with its `WM_SIZE` synchronously — so when the parent's
/// rectangle becomes real on screen, the child already fills it, drawn.
/// The same fill one message later, after the rectangle landed, is what
/// [`fill_plugin_child`] is for.
#[cfg(windows)]
pub fn fill_plugin_child_at(frame: isize, width: u32, height: u32) -> bool {
    move_baseview_children(frame, 0, 0, width, height)
}

/// The walking half of [`fill_plugin_child_at`]: every baseview child of
/// `frame` moved to the named rectangle.
#[cfg(windows)]
fn move_baseview_children(frame: isize, x: i32, y: i32, width: u32, height: u32) -> bool {
    use std::ptr::null;
    use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowExW, GetClassNameW, MoveWindow};

    if width == 0 || height == 0 {
        return false;
    }
    // The child's own class name is how the frame pump names it too: baseview
    // registers one class per window, every one of them `Baseview-…`.
    let mut moved = false;
    let mut child = 0isize;
    loop {
        // SAFETY: enumeration accepts a live or stale parent; a destroyed
        // window yields no child. The name buffer below is sized.
        let next = unsafe { FindWindowExW(frame, child, null(), null()) };
        if next == 0 {
            break;
        }
        child = next;
        let mut name = [0u16; 64];
        // SAFETY: the buffer is writable for its declared length.
        let len = unsafe { GetClassNameW(child, name.as_mut_ptr(), name.len() as i32) }
            .clamp(0, name.len() as i32) as usize;
        if !name[..len].starts_with(&[
            b'B' as u16,
            b'a' as u16,
            b's' as u16,
            b'e' as u16,
            b'v' as u16,
            b'i' as u16,
            b'e' as u16,
            b'w' as u16,
        ]) {
            continue;
        }
        // SAFETY: `child` is a live handle from this enumeration, same
        // thread. A child window's position is its parent's client
        // coordinates, so the fill is the origin and the size given —
        // screen coordinates here would slide the child down-right by the
        // frame's own place on the screen, and a child is clipped to its
        // parent: the editor would vanish and the bare frame show through.
        // No repaint flag: the child answers `WM_SIZE` synchronously, and
        // that answer is the repaint.
        if unsafe { MoveWindow(child, x, y, width as i32, height as i32, 0) } != 0 {
            moved = true;
        }
    }
    moved
}

/// Nothing to stretch a child over where there is no child window to move.
#[cfg(not(windows))]
pub fn fill_plugin_child_at(_frame: isize, _width: u32, _height: u32) -> bool {
    false
}

/// Damage `window` and paint it now, without waiting for the message queue
/// to get around to it.
///
/// `InvalidateRect` marks the whole client area dirty — the same damage a
/// click makes when it "resumes" a panel that stopped painting — and
/// `UpdateWindow` then runs the window procedure's `WM_PAINT` *directly*,
/// bypassing the queue-empty rule that ordinarily decides when a synthesized
/// `WM_PAINT` gets delivered. Both are calls on the caller's thread into a
/// window of the same thread — legal from the message loop that owns them,
/// and the caller must be exactly that, because the paint runs inline: the
/// panel's whole draw happens inside this call, on this thread, which is
/// precisely what makes its duration attributable. A dirty region that
/// already covers the window costs nothing extra: damages coalesce, and a
/// panel mid-chain just merges this damage into the paint it had coming.
/// False where the window could not be damaged at all — the honest answer
/// for a window that is gone, and for every platform without these calls.
/// The `IsWindow` guard is not ceremony: `InvalidateRect` forgives bad
/// handles in the worst possible way, taking `NULL` as a documented special
/// case meaning "invalidate the entire screen" and answering true on low
/// table slots that belong to someone else's windows — a stale child handle
/// would book a screen-sized damage and a panel's worth of time against no
/// panel at all.
#[cfg(windows)]
#[allow(unsafe_code)] // SAFETY: stated at the calls.
pub fn repaint_now(window: isize) -> bool {
    use windows_sys::Win32::Graphics::Gdi::{InvalidateRect, UpdateWindow};
    use windows_sys::Win32::UI::WindowsAndMessaging::IsWindow;
    // SAFETY: `IsWindow` answers for any integer at all, valid or not —
    // that is what it is for — and a window destroyed since the caller
    // last held this handle answers false, which is the point here.
    if unsafe { IsWindow(window) } == 0 {
        return false;
    }
    // SAFETY: a live handle by the guard above; a whole-client damage with
    // no rectangle is the documented form, and `UpdateWindow` on a clean
    // region sends nothing at all; the caller is documented to be the
    // thread that owns this window.
    let damaged = unsafe { InvalidateRect(window, std::ptr::null(), 0) } != 0;
    if damaged {
        unsafe { UpdateWindow(window) };
    }
    damaged
}

/// Nothing to paint inline where the host drives no such beat.
#[cfg(not(windows))]
pub fn repaint_now(_window: isize) -> bool {
    false
}

/// A top-level frame window, said as a window.
///
/// The CLAP embed door demands a [`HasWindowHandle`] to parent an editor
/// onto, and a bare `HWND` from [`open_frame`] says nothing: this says it
/// on its behalf. Like every handle this crate carries, a frame that has
/// come down answers honestly rather than dangerously — and the caller who
/// holds one across frames re-asks with [`frame_lives`] before relying on
/// it, because a window can come down between the asking and the use, and
/// no handle can promise otherwise.
#[derive(Clone, Copy, Debug)]
pub struct FrameWindow {
    pub hwnd: isize,
}

impl FrameWindow {
    pub fn new(hwnd: isize) -> Self {
        Self { hwnd }
    }
}

impl HasWindowHandle for FrameWindow {
    fn window_handle(
        &self,
    ) -> Result<raw_window_handle::WindowHandle<'_>, raw_window_handle::HandleError> {
        let hwnd = std::num::NonZeroIsize::new(self.hwnd)
            .ok_or(raw_window_handle::HandleError::Unavailable)?;
        // SAFETY: the handle denotes the live frame of `open_frame` while
        // that frame stands; this is the same trust every other door in
        // this crate states — an enumeration on the owning thread, checked
        // with `IsWindow` by whoever acts on it.
        Ok(unsafe {
            raw_window_handle::WindowHandle::borrow_raw(raw_window_handle::RawWindowHandle::Win32(
                raw_window_handle::Win32WindowHandle::new(hwnd),
            ))
        })
    }
}

/// The window that owns a window: the top-level ancestor of `window`, which
/// for a panel embedded in a host is the host's own window — the one a
/// frame this process makes should answer to, so it minimises when the host
/// minimises and does not outlive the panel that made it in the z-order.
/// `None` where the window is gone or has no ancestor to name.
#[cfg(windows)]
#[allow(unsafe_code)] // SAFETY: stated at the call.
pub fn root_window(window: &impl HasWindowHandle) -> Option<isize> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GA_ROOT, GetAncestor};
    let hwnd = window_hwnd(window)?;
    // SAFETY: `GetAncestor` answers for any integer, and a stale one answers
    // NULL, which reads back as `None` — no window, no owner.
    let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
    (root != 0).then_some(root)
}

/// Nothing to own a window where there is no window.
#[cfg(not(windows))]
pub fn root_window(_window: &impl HasWindowHandle) -> Option<isize> {
    None
}

/// The frame window's client area, in pixels: what an editor seated inside
/// it is asked to fill, and what a resize settles against.
#[cfg(windows)]
#[allow(unsafe_code)] // SAFETY: stated at the call.
pub fn frame_client(window: isize) -> Option<(u32, u32)> {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetClientRect, IsWindow};
    if unsafe { IsWindow(window) } == 0 {
        return None;
    }
    let mut client = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    // SAFETY: a live handle by the guard above, on the caller's thread; the
    // struct is a writable local the call fills synchronously.
    if unsafe { GetClientRect(window, &mut client) } == 0 {
        return None;
    }
    let (w, h) = (client.right.max(0) as u32, client.bottom.max(0) as u32);
    (w > 0 && h > 0).then_some((w, h))
}

/// No client area without a client.
#[cfg(not(windows))]
pub fn frame_client(_window: isize) -> Option<(u32, u32)> {
    None
}

/// The frame window's outer rectangle in screen pixels: `(x, y, width,
/// height)`, top-left origin. Where a host remembers where its windows sat.
#[cfg(windows)]
#[allow(unsafe_code)] // SAFETY: stated at the call.
pub fn frame_place(window: isize) -> Option<(i32, i32, u32, u32)> {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsWindow};
    if unsafe { IsWindow(window) } == 0 {
        return None;
    }
    let mut outer = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    // SAFETY: live handle by the guard; writable local filled synchronously.
    if unsafe { GetWindowRect(window, &mut outer) } == 0 {
        return None;
    }
    Some((
        outer.left,
        outer.top,
        (outer.right - outer.left).max(0) as u32,
        (outer.bottom - outer.top).max(0) as u32,
    ))
}

/// No place without a window.
#[cfg(not(windows))]
pub fn frame_place(_window: isize) -> Option<(i32, i32, u32, u32)> {
    None
}

/// Size a frame so its client area is exactly `client` pixels, wherever its
/// border puts the outer rectangle. A card's plugin answers sizes for its
/// editor's client, and the window the editor lives in must obey in those
/// units — sizing the outer rectangle instead loses a title bar's worth of
/// editor to the frame every time.
#[cfg(windows)]
#[allow(unsafe_code)] // SAFETY: stated at the calls.
pub fn fit_frame_client(window: isize, client: (u32, u32)) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos};
    let (Some(outer), Some(now)) = (frame_place(window), frame_client(window)) else {
        return false;
    };
    let border_w = (outer.2 as i64 - now.0 as i64).max(0) as u32;
    let border_h = (outer.3 as i64 - now.1 as i64).max(0) as u32;
    // SAFETY: a live handle (`frame_place` answered for it); moving the
    // outer rectangle by the border's worth, in place, no z- or focus
    // change — the documented shape of a client-size fit.
    unsafe {
        SetWindowPos(
            window,
            0,
            outer.0,
            outer.1,
            (client.0 + border_w) as i32,
            (client.1 + border_h) as i32,
            SWP_NOZORDER | SWP_NOACTIVATE,
        ) != 0
    }
}

/// Nothing to fit where no window stands.
#[cfg(not(windows))]
pub fn fit_frame_client(_window: isize, _client: (u32, u32)) -> bool {
    false
}

/// Rename a frame: its title is the card's name, and a card renamed at the
/// canvas should be renamed in the title bar too.
#[cfg(windows)]
#[allow(unsafe_code)] // SAFETY: stated at the call.
pub fn frame_says(window: isize, title: &str) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{IsWindow, SetWindowTextW};
    if unsafe { IsWindow(window) } == 0 {
        return false;
    }
    let wide: Vec<u16> = title
        .encode_utf16()
        .take(240)
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: a live handle; the buffer is owned here, NUL-terminated and
    // alive for the call, and the call copies the text without keeping it.
    unsafe { SetWindowTextW(window, wide.as_ptr()) != 0 }
}

/// No name to give.
#[cfg(not(windows))]
pub fn frame_says(_window: isize, _title: &str) -> bool {
    false
}

/// Whether the handle still names a window at all — the question every
/// holder of a cached frame must re-ask, because the operator can close a
/// window at any moment, from its own title bar.
#[cfg(windows)]
#[allow(unsafe_code)] // SAFETY: `IsWindow` answers for any integer; that is its use.
pub fn frame_lives(window: isize) -> bool {
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsWindow(window) != 0 }
}

/// A frame never stood where frames cannot stand.
#[cfg(not(windows))]
pub fn frame_lives(_window: isize) -> bool {
    false
}

/// Bring a frame the operator asked for back to the front of the pile.
#[cfg(windows)]
#[allow(unsafe_code)] // SAFETY: stated at the call.
pub fn raise_frame(window: isize) -> bool {
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::SetForegroundWindow(window) != 0 }
}

/// Nowhere to raise to.
#[cfg(not(windows))]
pub fn raise_frame(_window: isize) -> bool {
    false
}

/// Put a frame in front of the operator: a window that was never shown (a
/// frame made unseen so its plugin could answer about its shape first), or a
/// window the operator closed from its title bar and now wants back.
#[cfg(windows)]
#[allow(unsafe_code)] // SAFETY: stated at the call.
pub fn show_frame(window: isize) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{IsWindow, SW_SHOW, ShowWindow};
    if unsafe { IsWindow(window) } == 0 {
        return false;
    }
    // SAFETY: a live handle by the guard above; showing is the documented
    // answer for a window of this thread.
    unsafe { ShowWindow(window, SW_SHOW) != 0 }
}

/// Nothing to show.
#[cfg(not(windows))]
pub fn show_frame(_window: isize) -> bool {
    false
}

/// Whether a frame is being shown, as opposed to standing unseen: the frame
/// procedure hides a window the operator closed rather than destroying it, so
/// a closed frame reads here as the news the seating beat acts on — close the
/// editor through the plugin, then take the frame down.
#[cfg(windows)]
#[allow(unsafe_code)] // SAFETY: `IsWindowVisible` answers about any handle; a stale one is simply not visible.
pub fn frame_visible(window: isize) -> bool {
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible(window) != 0 }
}

/// An unseen frame where no frames are shown.
#[cfg(not(windows))]
pub fn frame_visible(_window: isize) -> bool {
    false
}

/// The frame's own window property: while it carries a value, the window
/// manager has this frame inside a modal drag loop — the operator holds its
/// title bar or a border — and the value says which kind of drag (1 grabbed
/// and undecided, 2 a move, 3 a size). Set by the frame procedure below and
/// read by [`frame_dragging`] and [`frame_moving`], it stays this crate's
/// own fact:
/// an arrangement with the editor seated inside belongs to `nice-common`,
/// and this says nothing about the child — only about what the manager is
/// doing to the frame, which only this crate's procedure gets to hear.
#[cfg(windows)]
const DRAG_PROPERTY: &[u16] = &[
    b'N' as u16,
    b'i' as u16,
    b'c' as u16,
    b'e' as u16,
    b'F' as u16,
    b'r' as u16,
    b'a' as u16,
    b'm' as u16,
    b'e' as u16,
    b'D' as u16,
    b'r' as u16,
    b'a' as u16,
    b'g' as u16,
    0,
];

/// The drag kinds [`DRAG_PROPERTY`] carries.
#[cfg(windows)]
const DRAG_UNDECIDED: usize = 1;
#[cfg(windows)]
const DRAG_MOVING: usize = 2;
#[cfg(windows)]
const DRAG_SIZING: usize = 3;

/// Whether the window manager holds this frame in a modal drag loop at this
/// moment: from the `WM_ENTERSIZEMOVE` that fires when the operator grabs
/// the title bar or a border to the `WM_EXITSIZEMOVE` that fires when they
/// let go. A beat that finds this true asks nothing of the plugin and writes
/// nothing to any document — the message loop running meanwhile belongs to
/// the drag, on the very thread that would be answering.
#[cfg(windows)]
#[allow(unsafe_code)] // SAFETY: stated at the call.
pub fn frame_dragging(window: isize) -> bool {
    // SAFETY: reading a named property cannot fail to be safe; a window
    // without the mark — no drag, stale handle, another's window — answers
    // a null handle.
    unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::GetPropW(window, DRAG_PROPERTY.as_ptr()) != 0
    }
}

/// Whether the drag holding this frame is a move of the whole frame: the
/// title-bar kind, whose client area never changes size while it runs. A
/// sizing drag answers false — its client follows the dragged border, and
/// the editor inside wants its paints all the way down — and so does no
/// drag at all.
#[cfg(windows)]
#[allow(unsafe_code)] // SAFETY: stated at the call.
pub fn frame_moving(window: isize) -> bool {
    // SAFETY: as for [`frame_dragging`]; comparing the handle's value is
    // reading the kind this crate stamped, nothing else.
    unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::GetPropW(window, DRAG_PROPERTY.as_ptr())
            == DRAG_MOVING as isize
    }
}

/// No drags where no frames stand.
#[cfg(not(windows))]
pub fn frame_dragging(_window: isize) -> bool {
    false
}

/// No moves where no frames stand.
#[cfg(not(windows))]
pub fn frame_moving(_window: isize) -> bool {
    false
}

/// Run this thread's message queue for a while: the frames this crate opens
/// live on the thread that made them, and a thread that wants its new
/// window to have painted before it answers for it has to pump the
/// messages that paint it. Tests wait on their own frames this way.
#[cfg(windows)]
#[allow(unsafe_code)] // SAFETY: stated at the calls.
pub fn pump_queue(ms: u32) {
    use windows_sys::Win32::System::Threading::Sleep;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
    };
    let until = std::time::Instant::now() + std::time::Duration::from_millis(ms as u64);
    while std::time::Instant::now() < until {
        // SAFETY: a zeroed `MSG` is the shape `PeekMessageW` fills before
        // anyone reads it; a handle of 0 is the documented "this thread's
        // windows"; translate-and-dispatch is the documented pair for a
        // message taken off the queue with `PM_REMOVE`.
        let busy = unsafe {
            let mut msg: MSG = std::mem::zeroed();
            if PeekMessageW(&mut msg, 0, 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
                true
            } else {
                false
            }
        };
        if !busy {
            // SAFETY: a plain sleep of this thread.
            unsafe { Sleep(5) };
        }
    }
}

/// No queue to run where this crate opens no windows.
#[cfg(not(windows))]
pub fn pump_queue(_ms: u32) {}

#[cfg(windows)]
#[allow(unsafe_code)] // SAFETY: stated at the calls.
unsafe extern "system" fn frame_proc(
    window: isize,
    message: u32,
    wparam: usize,
    lparam: isize,
) -> isize {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DefWindowProcW, RemovePropW, SW_HIDE, SetPropW, ShowWindow, WM_CLOSE, WM_DESTROY,
        WM_ENTERSIZEMOVE, WM_EXITSIZEMOVE, WM_MOVING, WM_SIZE, WM_SIZING,
    };
    match message {
        WM_SIZE => {
            // The new client size rides in `lparam`, and the editor seated
            // in this frame moves to it here, synchronously, before the
            // resize reaches the screen: the same black-edge argument
            // `fill_plugin_child` makes for a frame being dragged, which is
            // exactly what this is.
            let width = ((lparam as u32) & 0xffff).max(1);
            let height = (((lparam as u32) >> 16) & 0xffff).max(1);
            fill_plugin_child_at(window, width, height);
            0
        }
        WM_ENTERSIZEMOVE => {
            // The operator has the frame: from here to `WM_EXITSIZEMOVE`
            // the window manager runs a modal loop on this thread, and what
            // that thread does meanwhile is the drag. The mark says only
            // that a grab stands until the first message says its kind.
            // SAFETY: this message arrived for this live window, and the
            // property is this crate's own sentinel on its own frame.
            unsafe { SetPropW(window, DRAG_PROPERTY.as_ptr(), DRAG_UNDECIDED as isize) };
            unsafe { DefWindowProcW(window, message, wparam, lparam) }
        }
        WM_MOVING => {
            // A move: the whole frame travels, the client keeps its size.
            // SAFETY: as for the enter arm; the value is this crate's own
            // kind tag, read back only by `frame_moving`.
            unsafe { SetPropW(window, DRAG_PROPERTY.as_ptr(), DRAG_MOVING as isize) };
            unsafe { DefWindowProcW(window, message, wparam, lparam) }
        }
        WM_SIZING => {
            // A size: the client follows the border, and the editor inside
            // wants every paint it gets all the way to the release.
            // SAFETY: as for the enter arm.
            unsafe { SetPropW(window, DRAG_PROPERTY.as_ptr(), DRAG_SIZING as isize) };
            unsafe { DefWindowProcW(window, message, wparam, lparam) }
        }
        WM_EXITSIZEMOVE => {
            // The operator let go. The mark comes off before the answer, so
            // the next beat to ask finds the drag over and the frame's
            // rectangle — final now — worth asking the plugin about.
            // SAFETY: as for the enter arm; removing a property this crate
            // set on this crate's frame cannot touch anything else's.
            unsafe { RemovePropW(window, DRAG_PROPERTY.as_ptr()) };
            unsafe { DefWindowProcW(window, message, wparam, lparam) }
        }
        WM_CLOSE => {
            // The operator closed the window from its title bar. The frame
            // hides here and nowhere else comes down: whoever seats an editor
            // in this frame re-asks `frame_visible` on its own beat and
            // closes the seat there, through the plugin — and a frame
            // destroyed inside this message would take the editor's window
            // with it without the plugin ever being told, leaving it painting
            // into a dead child. The window never waits on that beat, and the
            // beat never waits on the window.
            // SAFETY: a live handle — this message arrived for this window,
            // on this thread — and hiding is the documented answer for it.
            unsafe { ShowWindow(window, SW_HIDE) };
            0
        }
        WM_DESTROY =>
        // Deliberately no `PostQuitMessage`: this thread belongs to the
        // host, and a frame closing must not ask it to stop.
        {
            0
        }
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}

/// A frame window the rack owns, standing where a hosted rack cannot: its
/// own top-level window, titled, moveable, resizable, closable, owned by
/// `owner` (which should name the host's own window) so it minimises with
/// the picture it belongs to and stays with it in the z-order.
///
/// This is the standalone's `winit` frame rebuilt in plain window-manager
/// terms, because a rack drawn inside a host has no winit loop of its own
/// to ask for one: the host pumps the thread these frames live on, and the
/// window procedure is this crate's — which fills the frame with the editor
/// seated in it (`fill_plugin_child`) and answers a close click by hiding,
/// leaving the seat itself to be closed on its owner's beat. `client` is the
/// client-area size in pixels the frame opens at; a `None` position is the
/// manager's to choose; `visible` false makes the frame unseen, for a caller
/// that has a shape to fit to before the frame should ever be looked at.
#[cfg(windows)]
#[allow(unsafe_code)] // SAFETY: stated at the calls.
pub fn open_frame(
    title: &str,
    position: Option<[i32; 2]>,
    client: (u32, u32),
    owner: isize,
    visible: bool,
) -> Option<isize> {
    use std::ptr::null;
    use windows_sys::Win32::Graphics::Gdi::UpdateWindow;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT, CreateWindowExW, IDC_ARROW, LoadCursorW,
        RegisterClassExW, SW_SHOW, ShowWindow, WNDCLASSEXW, WS_CLIPCHILDREN, WS_OVERLAPPEDWINDOW,
    };

    const CLASS: &[u16] = &[
        b'N' as u16,
        b'i' as u16,
        b'c' as u16,
        b'e' as u16,
        b'R' as u16,
        b'a' as u16,
        b'c' as u16,
        b'k' as u16,
        b'F' as u16,
        b'r' as u16,
        b'a' as u16,
        b'm' as u16,
        b'e' as u16,
        0,
    ];
    // One class per process, registered once: every frame of the rack's
    // shares it, and a second registration of the same name is not an
    // outcome this process should ever see.
    static CLASS_MADE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*CLASS_MADE.get_or_init(|| {
        let cursor = unsafe { LoadCursorW(0, IDC_ARROW) };
        let class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(frame_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: 0,
            hIcon: 0,
            hCursor: cursor,
            hbrBackground: 0,
            lpszMenuName: null(),
            lpszClassName: CLASS.as_ptr(),
            hIconSm: 0,
        };
        // SAFETY: the class struct is initialised and lives for the call;
        // the cursor came from the documented NULL-instance system arrow.
        unsafe { RegisterClassExW(&class) != 0 }
    }) {
        return None;
    }

    let wide: Vec<u16> = title
        .encode_utf16()
        .take(240)
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: the class is registered above; the wide strings are owned and
    // NUL-terminated for the call; the owner is the caller's documented
    // ancestor handle or 0; a NULL instance and no parameters are the
    // documented forms.
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            CLASS.as_ptr(),
            wide.as_ptr(),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            position.map_or(CW_USEDEFAULT, |p| p[0]),
            position.map_or(CW_USEDEFAULT, |p| p[1]),
            client.0 as i32,
            client.1 as i32,
            owner,
            0,
            0,
            null(),
        )
    };
    if hwnd == 0 {
        return None;
    }
    // The size asked was the client's; the border took its share off —
    // fit it back before the window is ever seen.
    fit_frame_client(hwnd, client);
    if visible {
        // SAFETY: the live frame made above, same thread.
        unsafe {
            ShowWindow(hwnd, SW_SHOW);
            UpdateWindow(hwnd);
        }
    }
    Some(hwnd)
}

/// No frame can stand where this crate opens no windows.
#[cfg(not(windows))]
pub fn open_frame(
    _title: &str,
    _position: Option<[i32; 2]>,
    _client: (u32, u32),
    _owner: isize,
    _visible: bool,
) -> Option<isize> {
    None
}

/// Take a frame down. Any editor still seated in it dies with it on
/// Windows — a child cannot outlive its parent — which is why the seat is
/// closed through the plugin first, by whoever holds the seat, and this is
/// the last door, not the first.
#[cfg(windows)]
#[allow(unsafe_code)] // SAFETY: stated at the call.
pub fn close_frame(window: isize) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{DestroyWindow, IsWindow};
    // SAFETY: `IsWindow` answers for any integer; destroying only a window
    // that still stands, on the thread that made it.
    if unsafe { IsWindow(window) != 0 } {
        unsafe { DestroyWindow(window) };
    }
}

/// Nothing to take down.
#[cfg(not(windows))]
pub fn close_frame(_window: isize) {}

/// Relay a file that landed on our frame down to the plugin standing in it.
///
/// On native X11 the panel receives a drop by itself: the drag source walks
/// down from the pointer and hands the drag to the deepest window registered
/// as a drop target, which is the plugin's child window — baseview registers
/// it, and nobody between the shell and the panel has ever had to speak for
/// it. XWayland never makes that walk. Its drag-and-drop emulation only knows
/// the top-level windows it shows the Wayland session as surfaces, so it
/// hands the drag to *our frame* — and the child underneath, however
/// diligently it set `XdndAware`, hears nothing, which is a hosted editor
/// silently refusing every file an operator drops on it. By the time the rack
/// can act, the drop is already a window event on the frame; the one door
/// left into the panel is the one the desktop uses, so the rack replays the
/// drop: it becomes a one-shot XDND *source* on its own connection and walks
/// the child through exactly the messages the file manager would have
/// delivered. Nothing asks the plugin to know or agree to anything — this is
/// the protocol, not an arrangement — so a third-party plugin whose GUI is a
/// baseview child is served by it in our frames the same as our own rack.
///
/// `true` says a child was found to speak to and the exchange is under way;
/// the exchange itself runs on a thread of its own, because it is a handful
/// of server round trips and the rack's beat — this function's caller — must
/// never wait on the compositor's answers. Whether the panel accepted is
/// known only after the caller has moved on, and the panel is the one with
/// words for refusing anyway.
#[cfg(target_os = "linux")]
pub fn deliver_file_drop(frame: &impl HasWindowHandle, path: &std::path::Path) -> bool {
    let borrowed = frame.window_handle().ok();
    let Some(xid) = borrowed.as_ref().and_then(|b| match b.as_raw() {
        raw_window_handle::RawWindowHandle::Xlib(handle) => u32::try_from(handle.window).ok(),
        raw_window_handle::RawWindowHandle::Xcb(handle) => Some(handle.window.get()),
        _ => None,
    }) else {
        return false;
    };
    deliver_file_drop_to_x11_frame(xid, path)
}

/// The same relay for a frame named by its X11 id, for the callers that hold
/// an id rather than a window: the X11 editor loop, which builds its frames
/// with raw Xlib, and the live test that watches one.
#[cfg(target_os = "linux")]
pub fn deliver_file_drop_to_x11_frame(frame: u32, path: &std::path::Path) -> bool {
    use x11rb::protocol::xproto::ConnectionExt as _;
    // The panel's window is the child the plugin built under our frame when
    // it attached, and today the only one. A frame without it has no editor
    // yet, and a drop relayed to nobody is the refusal the caller would
    // have got before this door existed.
    let Some(connection) = x11_connection() else {
        return false;
    };
    let Some(child) = connection
        .query_tree(frame)
        .ok()
        .and_then(|cookie| cookie.reply().ok())
        .and_then(|tree| tree.children.first().copied())
    else {
        return false;
    };
    let path = path.to_owned();
    std::thread::spawn(move || {
        relay_file_drop(child, &path);
    });
    true
}

/// No frame to relay through where the rack builds no X11 frames.
#[cfg(not(target_os = "linux"))]
pub fn deliver_file_drop(_frame: &impl HasWindowHandle, _path: &std::path::Path) -> bool {
    false
}

/// Walk one child window through an XDND drop and hand it `path`.
///
/// The sequence is the desktop's, spoken literally: `XdndEnter` with the one
/// type offered, `XdndPosition` so the panel learns where the pointer
/// actually stands (a rack seats a card under it), `XdndDrop` carrying the
/// server timestamp the panel will ask the server to convert the selection
/// at, the panel's `SelectionRequest` answered with the file as a
/// `file://` URI, and the panel's `XdndFinished` read back as the last word.
/// A source window of one pixel, mapped never, is all the stage this needs;
/// every wait has a deadline, because a panel that never answers is a panel
/// that has died, and a dead panel must not take this thread with it.
#[cfg(target_os = "linux")]
fn relay_file_drop(target: u32, path: &std::path::Path) {
    let outcome = relay_file_drop_inner(target, path);
    // The panel was told to stop or was never started; either way the
    // exchange is over and only its outcome is worth saying, and only under
    // the editor trace — a refused relay is loud enough through the rack's
    // own words about the file.
    if std::env::var_os("NICE_EDITOR_TRACE").is_some() {
        eprintln!("[drop] relay to {target:#x}: {}", outcome.result());
    }
}

/// How far a relay got, in the two words anyone needs from it.
#[cfg(target_os = "linux")]
enum Relay {
    Landed,
    Refused,
}

#[cfg(target_os = "linux")]
impl Relay {
    fn result(&self) -> &'static str {
        match self {
            Relay::Landed => "landed",
            Relay::Refused => "refused",
        }
    }
}

#[cfg(target_os = "linux")]
fn relay_file_drop_inner(target: u32, path: &std::path::Path) -> Relay {
    use std::time::{Duration, Instant};
    use x11rb::connection::Connection;
    use x11rb::protocol::Event;
    use x11rb::protocol::xproto::{
        self, AtomEnum, ChangeWindowAttributesAux, ClientMessageData, ClientMessageEvent,
        ConnectionExt as _, CreateWindowAux, EventMask, PropMode, SelectionNotifyEvent,
        WindowClass,
    };
    use x11rb::wrapper::ConnectionExt as _;

    // The version this relay speaks, in the byte the protocol reads it from.
    const VERSION: u32 = 5 << 24;
    // Patience with a compositor: twice what a beat gives the same server,
    // because this thread waits for no frame and a busy swap chain can hold
    // the round trips longer than the panel's own clock would.
    const PATIENCE: Duration = Duration::from_millis(2_000);

    let refused = Relay::Refused;
    let Ok((connection, screen)) = x11rb::connect(None) else {
        return refused;
    };
    let names = [
        "XdndEnter",
        "XdndPosition",
        "XdndStatus",
        "XdndLeave",
        "XdndDrop",
        "XdndFinished",
        "XdndActionCopy",
        "XdndSelection",
        "text/uri-list",
        "XdndTypeList",
    ];
    let intern = |name: &str| {
        connection
            .intern_atom(false, name.as_bytes())
            .ok()?
            .reply()
            .ok()
            .map(|reply| reply.atom)
    };
    let atoms: Vec<u32> = names.iter().filter_map(|name| intern(name)).collect();
    if atoms.len() != names.len() {
        return refused;
    }
    let [
        enter,
        position,
        status,
        leave,
        drop,
        finished,
        action_copy,
        selection,
        uri_list,
        type_list,
    ] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9].map(|index| atoms[index]);

    // The source window: never mapped, owned by nobody, alive for the
    // exchange alone, parented to the root so it answers to no window
    // manager. Nothing about an XDND exchange happens on the display it
    // draws to, and a one-pixel input-output window is the smallest stage
    // the protocol will accept.
    let Ok(source) = connection.generate_id() else {
        return refused;
    };
    // The source window is parented to the root, so it takes the root's own
    // depth and visual; nothing here needs the target's, only that the two
    // live on the same screen, which `same_screen` on the pointer query
    // settles before the exchange starts.
    let root = &connection.setup().roots[screen];
    let built = connection
        .create_window(
            root.root_depth,
            source,
            root.root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_OUTPUT,
            root.root_visual,
            &CreateWindowAux::new().override_redirect(1),
        )
        .is_ok_and(|cookie| cookie.check().is_ok());
    if !built {
        return refused;
    }
    // An XDND source must own the selection it will be asked to convert —
    // and if something else owns it, a drag is genuinely in flight somewhere
    // and this relay has no business crossing it.
    let owns = connection
        .set_selection_owner(source, selection, x11rb::CURRENT_TIME)
        .is_ok_and(|cookie| cookie.check().is_ok())
        && connection
            .get_selection_owner(selection)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .is_some_and(|reply| reply.owner == source);
    if !owns {
        let _ = connection.destroy_window(source);
        let _ = connection.flush();
        return refused;
    }
    // The types offered, both the way the spec carries a short list (inline
    // in `XdndEnter`) and the property every source also leaves for reading.
    let _ = connection.change_property32(
        PropMode::REPLACE,
        source,
        type_list,
        x11rb::protocol::xproto::AtomEnum::ATOM,
        &[uri_list],
    );
    // A timestamp the server itself vouches for. The protocol's staleness
    // checks compare the source's clock-words against server-stamped ones,
    // and `CURRENT_TIME` is stamped only where the server chooses to replace
    // it — so a source that speaks it says nothing anyone can agree on.
    // A property change on one's own window is the one message whose time
    // the server always fills in: change one, read its timestamp, and speak
    // that same moment for the rest of the exchange.
    let _ = connection.change_window_attributes(
        source,
        &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
    );
    let _ = connection
        .change_property8(
            PropMode::REPLACE,
            source,
            AtomEnum::CUT_BUFFE_R0,
            AtomEnum::CARDINAL,
            &[0u8],
        )
        .ok()
        .and_then(|cookie| cookie.check().ok());
    let _ = connection.flush();
    let now = {
        let deadline = Instant::now() + PATIENCE;
        let mut now = None;
        while now.is_none() && Instant::now() < deadline {
            match connection.poll_for_event() {
                Ok(Some(Event::PropertyNotify(notified))) if notified.window == source => {
                    now = Some(notified.time);
                }
                Ok(Some(_)) => {}
                Ok(None) => std::thread::sleep(Duration::from_millis(2)),
                Err(_) => break,
            }
        }
        now
    };
    let Some(now) = now else {
        let _ = connection.set_selection_owner(x11rb::NONE, selection, x11rb::CURRENT_TIME);
        let _ = connection.destroy_window(source);
        let _ = connection.flush();
        return refused;
    };
    let say = |kind: u32, data: [u32; 5]| {
        connection
            .send_event(
                false,
                target,
                EventMask::NO_EVENT,
                ClientMessageEvent::new(32, target, kind, ClientMessageData::from(data)),
            )
            .is_ok_and(|cookie| cookie.check().is_ok())
    };
    // The panel answers with three kinds of message, and they can interleave
    // in the order the panel's own state machine puts them rather than the
    // order a source might wish: the conversion request (baseview asks for
    // the data at the first position event, not at the drop), the drop's
    // refusal (a panel that rejected the drag outright), and the final
    // `XdndFinished`. So one pump serves the whole exchange: it answers the
    // request whenever it appears, and ends at whichever verdict arrives —
    // an answer to a step already passed is a message nobody asked about
    // any more, and simply goes unread.
    let data = file_uri(path);
    let serve = |request: &xproto::SelectionRequestEvent| {
        let filled = connection
            .change_property8(
                PropMode::REPLACE,
                request.requestor,
                request.property,
                request.target,
                &data,
            )
            .ok()
            .and_then(|cookie| cookie.check().ok())
            .is_some();
        filled
            && connection
                .send_event(
                    false,
                    request.requestor,
                    EventMask::NO_EVENT,
                    SelectionNotifyEvent {
                        response_type: xproto::SELECTION_NOTIFY_EVENT,
                        sequence: 0,
                        // The panel stamps the request's own timestamp on
                        // what it asked for, and discards a reply that
                        // answers a different moment — so the reply carries
                        // the moment the request was stamped with.
                        time: request.time,
                        requestor: request.requestor,
                        selection: request.selection,
                        target: request.target,
                        property: request.property,
                    },
                )
                .is_ok_and(|cookie| cookie.check().is_ok())
    };
    let pump = || -> bool {
        let deadline = Instant::now() + PATIENCE;
        loop {
            // Polling reads what the socket has already delivered; flushing
            // first is what lets the messages sent a moment ago reach the
            // server at all, so the answers being waited for have a chance
            // to exist. The flush is what XSync does without the round trip.
            let _ = connection.flush();
            match connection.poll_for_event() {
                Ok(Some(Event::SelectionRequest(request)))
                    if request.selection == selection && request.property != x11rb::NONE =>
                {
                    if !serve(&request) {
                        return false;
                    }
                }
                Ok(Some(Event::ClientMessage(message))) if message.format == 32 => {
                    let words = message.data.as_data32();
                    if message.type_ == finished {
                        return words[1] & 1 == 1;
                    }
                    if message.type_ == status && words[1] & 1 == 0 {
                        // The panel's own "no", and the only kind of no it
                        // sends before the end: nothing further is coming.
                        return false;
                    }
                }
                Ok(Some(_)) => {}
                Ok(None) => {
                    if Instant::now() >= deadline {
                        return false;
                    }
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(_) => return false,
            }
        }
    };
    let gave_up = || {
        let _ = say(leave, [source, VERSION, 0, 0, 0]);
        let _ = connection.set_selection_owner(x11rb::NONE, selection, x11rb::CURRENT_TIME);
        let _ = connection.destroy_window(source);
        let _ = connection.flush();
    };
    // Where the pointer stands — in root coordinates, which is what the
    // panel's translation expects — because a drop whose position never
    // arrived would seat the card at wherever the pointer was last reported,
    // which for a panel the drag only just reached is the wrong end of the
    // canvas. A pointer that is not on this screen (nobody moved it, or it
    // stayed with another window) still gets a place: a point just inside
    // the panel's corner, which is where a relayed drop with no cursor
    // belongs, and the same root space the panel translates from.
    let (x, y) = match connection
        .query_pointer(target)
        .ok()
        .and_then(|cookie| cookie.reply().ok())
        .filter(|reply| reply.same_screen)
    {
        Some(pointer) => (pointer.root_x, pointer.root_y),
        None => {
            let root = connection.setup().roots[screen].root;
            connection
                .translate_coordinates(target, root, 40, 40)
                .ok()
                .and_then(|cookie| cookie.reply().ok())
                .map_or((40, 40), |where_is| (where_is.dst_x, where_is.dst_y))
        }
    };
    let x = u32::from(x.cast_unsigned());
    let y = u32::from(y.cast_unsigned());
    // Offer the drag, place it, and let go — all three before reading an
    // answer, in the order the panel's state machine needs them to arrive:
    // the position is what makes the panel ask for the data, and the drop —
    // stamped with the same CURRENT_TIME the position carried, the version
    // five way — says this one is not a hover.
    if !say(enter, [source, VERSION, uri_list, 0, 0])
        || !say(position, [source, VERSION, (x << 16) | y, now, action_copy])
        || !say(drop, [source, VERSION, now, 0, 0])
    {
        gave_up();
        return refused;
    }
    // The panel's last word is `XdndFinished` — sent only after it has
    // parsed the data, and, for a panel of ours, after its `file_wanted`
    // has been asked and its canvas told — so this is the drop landing, not
    // this thread guessing it will.
    let landed = pump();
    let _ = connection.set_selection_owner(x11rb::NONE, selection, x11rb::CURRENT_TIME);
    let _ = connection.destroy_window(source);
    let _ = connection.flush();
    if !landed {
        let _ = say(leave, [source, VERSION, 0, 0, 0]);
        return refused;
    }
    Relay::Landed
}

/// `path` as the one line of `file://` URIs XDND carries, percent-encoded
/// because the protocol splits its list on whitespace and a file named
/// "Nice Rack.clap" would otherwise arrive as two files that exist nowhere.
/// baseview percent-decodes before it splits, so the escapes survive to the
/// path they stand for.
#[cfg(target_os = "linux")]
fn file_uri(path: &std::path::Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt as _;
    let mut uri = b"file://".to_vec();
    for byte in path.as_os_str().as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'.' | b'_' | b'~' | b'-' => {
                uri.push(*byte);
            }
            other => uri.extend_from_slice(format!("%{other:02X}").as_bytes()),
        }
    }
    uri.extend_from_slice(b"\r\n");
    uri
}

mod thread_cpu;
pub use thread_cpu::current_thread_cpu_time;
