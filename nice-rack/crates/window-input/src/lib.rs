//! Native GUI queries, including cursor fallback and thread CPU accounting.
#![deny(unsafe_op_in_unsafe_fn)]
use raw_window_handle::HasWindowHandle;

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

/// Move one named child window to a named rectangle inside its parent.
///
/// [`fill_plugin_child_at`] answers "fill the frame", and moves every baseview
/// child it finds there; a panel laying a guest editor on a *part* of its own
/// window — a rack seating a card's window under its toolbar, say — has
/// already chosen the child, by naming it out of [`plugin_child`], and wants
/// the rectangle too. The coordinates are the parent's client pixels, the same
/// contract [`fill_plugin_child_at`] states: origins are corners of the
/// parent, never of the screen, and a child clipped to its parent shows a
/// wrong origin as a missing editor. The `IsWindow` guard is the one
/// [`repaint_now`] states: a handle from an earlier enumeration can be stale,
/// and a stale slot may by then belong to somebody else's window — moving it
/// would be this rack resizing a stranger.
#[cfg(windows)]
#[allow(unsafe_code)] // SAFETY: stated at the calls.
pub fn place_plugin_child(child: isize, x: i32, y: i32, width: u32, height: u32) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{IsWindow, MoveWindow};

    if width == 0 || height == 0 {
        return false;
    }
    // SAFETY: `IsWindow` answers for any integer at all, valid or not —
    // that is what it is for — and a window destroyed since the caller
    // last held this handle answers false, which is the point here.
    if unsafe { IsWindow(child) } == 0 {
        return false;
    }
    // SAFETY: a live handle by the guard above, on the caller's thread, and
    // the caller documented that the rectangle is in the parent's client
    // coordinates. No repaint flag, for the same reason as the fill: the
    // child's synchronous answer to `WM_SIZE` is the repaint.
    unsafe { MoveWindow(child, x, y, width as i32, height as i32, 0) != 0 }
}

/// Nothing to move where there is no child window.
#[cfg(not(windows))]
pub fn place_plugin_child(_child: isize, _x: i32, _y: i32, _width: u32, _height: u32) -> bool {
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

#[cfg(all(windows, test))]
mod placement_tests {
    use super::place_plugin_child;
    use std::ptr::null;
    use windows_sys::Win32::Foundation::{POINT, RECT};
    use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowRect,
        RegisterClassExW, UnregisterClassW, WNDCLASSEXW, WS_CHILD, WS_POPUP,
    };

    unsafe extern "system" fn quiet(
        window: isize,
        message: u32,
        wparam: usize,
        lparam: isize,
    ) -> isize {
        // SAFETY: the arguments are passed through exactly as the window
        // manager sent them to this window, and `DefWindowProcW` is the
        // resting place of every message this fixture does not answer.
        unsafe { DefWindowProcW(window, message, wparam, lparam) }
    }

    /// A parent window of this crate's own making, off every screen, with a
    /// class no toolkit claims: what the pane will be from the guest's side —
    /// a window somebody else may seat a child in — and the only window this
    /// test trusts. `hInstance` NULL throughout is the documented freedom of
    /// a process that has no module of its own to name.
    fn fixture() -> (isize, &'static [u16]) {
        const NAME: &[u16] = &[
            b'R' as u16,
            b'a' as u16,
            b'c' as u16,
            b'k' as u16,
            b'P' as u16,
            b'P' as u16,
            b'l' as u16,
            b'a' as u16,
            b'c' as u16,
            b'e' as u16,
            b'P' as u16,
            b'X' as u16,
            0,
        ];
        let class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(quiet),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: 0,
            hIcon: 0,
            hCursor: 0,
            hbrBackground: 0,
            lpszMenuName: null(),
            lpszClassName: NAME.as_ptr(),
            hIconSm: 0,
        };
        // SAFETY: the class struct is fully initialised above and reads for
        // the length of the call; the name is a live static.
        assert_ne!(
            unsafe { RegisterClassExW(&class) },
            0,
            "the class registers"
        );
        // SAFETY: a borderless popup far off screen; the name static lives;
        // a NULL instance and no parameters are the documented forms.
        let parent = unsafe {
            CreateWindowExW(
                0,
                NAME.as_ptr(),
                NAME.as_ptr(),
                WS_POPUP,
                -32000,
                -32000,
                800,
                600,
                0,
                0,
                0,
                null(),
            )
        };
        assert_ne!(parent, 0, "the fixture's window exists");
        (parent, NAME)
    }

    #[test]
    fn a_named_child_moves_to_the_named_rectangle() {
        let (parent, name) = fixture();
        // SAFETY: the live parent above, the same class name, a child style
        // that cannot escape its parent's client area.
        let child = unsafe {
            CreateWindowExW(
                0,
                name.as_ptr(),
                name.as_ptr(),
                WS_CHILD,
                0,
                0,
                10,
                10,
                parent,
                0,
                0,
                null(),
            )
        };
        assert_ne!(child, 0, "the guest has a window to move");
        // A rectangle with no width or height is not a placement, and taking
        // one is how a hidden panel would shrink a guest to nothing.
        assert!(!place_plugin_child(child, 0, 0, 0, 400));
        assert!(!place_plugin_child(child, 0, 0, 400, 0));
        assert!(place_plugin_child(child, 10, 20, 400, 300));
        // The child's corner is where the parent's client space says it is:
        // compare in screen coordinates, which is the only frame both windows
        // share and the frame a wrong origin (screen instead of client) would
        // slide out of.
        let mut corner = POINT { x: 10, y: 20 };
        let mut child_rect = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        // SAFETY: both handles are live fixtures of this thread; both structs
        // are writable locals the calls fill synchronously.
        unsafe {
            ClientToScreen(parent, &mut corner);
            GetWindowRect(child, &mut child_rect);
        }
        assert!(
            child_rect.left - corner.x <= 1
                && child_rect.left - corner.x >= -1
                && child_rect.top - corner.y <= 1
                && child_rect.top - corner.y >= -1,
            "the corner is the client's (10, 20), not a screen's somewhere"
        );
        assert_eq!(child_rect.right - child_rect.left, 400);
        assert_eq!(child_rect.bottom - child_rect.top, 300);
        // SAFETY: this thread's fixture windows and this process's class.
        unsafe {
            DestroyWindow(child);
        }
        assert!(
            !place_plugin_child(child, 0, 0, 10, 10),
            "a window that is gone answers no move"
        );
        unsafe {
            DestroyWindow(parent);
            UnregisterClassW(name.as_ptr(), 0);
        }
    }
}

mod thread_cpu;
pub use thread_cpu::current_thread_cpu_time;
