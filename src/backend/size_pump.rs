//! The size pump: draw the frame a resize is about to show, inside the
//! message that asks for it.
//!
//! Drag a window's border and Windows' `DefWindowProc` modal sizing loop
//! applies every proposed rectangle the moment the mouse moves. The
//! compositor shows the new rectangle at once, filled by scaling whatever
//! was last presented — so during a drag the window is a lie about its
//! own contents: a stretched old picture where new content should be,
//! until the application's next frame lands. This is the fill lag a
//! Windows drag has and a macOS drag does not: AppKit draws a resized
//! view before showing it, so its in-flight picture is the window
//! trailing the cursor by a frame of real content, never a stretched one.
//!
//! The pump inverts who waits. A window installs a subclass of its window
//! procedure that answers `WM_WINDOWPOSCHANGING` — the last message
//! before a rectangle becomes real — by calling the window's owner with
//! the client size the message is about to give the window. The owner
//! resizes its swap chain, draws, and presents — synchronously, before
//! the message returns. When the rectangle then appears on screen the
//! picture already matches it exactly, and the scaling the compositor
//! performs has nothing to show. If drawing at the proposed size takes
//! longer than the pointer takes to move again, the present's own pacing
//! throttles whatever is driving the resize and the window trails the
//! cursor by exactly that much — the macOS behaviour, arrived at from the
//! other side. This answers every resize, not only the border drag's: a
//! host driving a plugin panel proposes rectangles at the same rate, and
//! an embedded GUI is laid out by someone else's hands either way.
//!
//! The callback runs on the window's own UI thread, inside its window
//! procedure, while the system's sizing loop is running. Nothing of the
//! owner's is borrowed at that moment: an application handler is borrowed
//! only while a message dispatch is calling into it, and the sizing loop
//! is entered by `DefWindowProc` from a dispatch whose handler call has
//! already returned; the handler never pumps messages, so it never
//! invites a second dispatch inside itself. It is the same re-entrancy
//! that answers `WM_PAINT` with a draw, and the reason the engine serves
//! its idle hook from the frame path on Windows (see `Frost::service`):
//! the event loop emits nothing while a drag runs, so a pump that only
//! the event loop could drive would drive nothing.
//!
//! Outside Windows this module keeps its API and does nothing: no other
//! platform composites a new window rectangle before the application has
//! drawn into it, which is the whole reason it exists.
use std::ffi::c_void;

/// What the pump calls when the sizing loop is about to give the window a
/// new client rectangle.
///
/// `width` and `height` are the client area in physical pixels — what a
/// swap chain on that window must be configured at to fill it. The call
/// comes from inside `WM_WINDOWPOSCHANGING`, on the window's own UI
/// thread, before the rectangle exists on screen; the contract is to make
/// the frame that belongs to it, and present it, before returning. A
/// frame that misses costs exactly what it costs with no pump — one
/// stretched frame — and the next message asks again.
///
/// # Safety
///
/// `context` is handed back exactly as given to `attach`. It must stay
/// valid — and nothing reached through it borrowed — from attach until
/// the matching detach returns. The window's own destroy message
/// detaches.
pub type Pump = unsafe extern "system" fn(context: *mut c_void, width: u32, height: u32);

/// Arm the pump on a native window handle (`HWND` as an integer, so this
/// module answers on every platform), or say the handle is `None`.
///
/// Installing is idempotent per window handle: a second attach replaces
/// the first pump and installs no second subclass. The subclass removes
/// itself when the window is destroyed, so a forgotten detach costs a
/// table entry until then and nothing after.
pub(crate) fn attach(hwnd: Option<isize>, pump: Pump, context: *mut c_void) -> bool {
    platform::attach(hwnd, pump, context)
}

/// Disarm the pump on a handle it may or may not have been armed on;
/// a detach of an unarmed handle is nothing.
pub(crate) fn detach(hwnd: isize) {
    platform::detach(hwnd)
}

/// Whether the system's sizing loop currently holds this window — the
/// window is being dragged by its border or title bar right now. A
/// window the pump never saw answers false, as does every platform but
/// Windows, where no modal sizing loop steals the window's messages.
pub(crate) fn is_sizing(hwnd: isize) -> bool {
    platform::is_sizing(hwnd)
}

#[cfg(windows)]
mod platform {
    use std::collections::HashMap;
    use std::ffi::c_void;
    use std::sync::{LazyLock, Mutex};

    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GWL_STYLE, GetClientRect, GetWindowLongPtrW, GetWindowRect, WINDOWPOS, WM_ENTERSIZEMOVE,
        WM_EXITSIZEMOVE, WM_NCDESTROY, WM_WINDOWPOSCHANGED, WM_WINDOWPOSCHANGING, WS_CHILD,
    };

    use super::Pump;

    /// One table per process: every pumped window, by HWND. A window's
    /// messages run on its own UI thread, so the lock is held across
    /// nothing but a lookup and at most one short comparison; the pump
    /// callback itself is called after the lock is released, so a pump
    /// that attaches or detaches another window cannot nest the lock.
    static PUMPS: LazyLock<Mutex<HashMap<isize, Track>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));

    /// Every install of this module registers this one procedure under
    /// this one id; the table, not the subclass, is what tells two
    /// windows' pumps apart.
    const SUBCLASS_ID: usize = 0x66_72_6f_73; // "fros"

    struct Track {
        pump: Pump,
        /// The pump's context pointer, parked behind a wrapper the map
        /// can own; it is only ever dereferenced — that is, the pump is
        /// only ever called — on the window's own UI thread, inside that
        /// window's messages, which is the thread the pointer was made
        /// on. `Send` is for the map's type, not for the pointee's use.
        context: SendPtr,
        /// The sizing loop holds the window: every rectangle it proposes
        /// is one someone is dragging, and every drag deserves a drawn
        /// answer.
        sizing: bool,
        /// The window is a child — a plugin GUI laid out by its host —
        /// and has no sizing loop of its own to wait for: every
        /// `WM_WINDOWPOSCHANGING` it is sent comes from someone else
        /// moving it, at exactly a drag's rate, and is answered the same
        /// drawn way.
        child: bool,
        /// The client size last shown or drawn at — a proposal of this
        /// size is a frame the screen already has.
        shown: (i32, i32),
    }

    #[derive(Clone, Copy)]
    struct SendPtr(*mut c_void);
    // SAFETY: see `Track::context`. The pointer's pointee belongs to the
    // thread that registered it; the wrapper only lets the map own it.
    unsafe impl Send for SendPtr {}

    pub(crate) fn attach(hwnd: Option<isize>, pump: Pump, context: *mut c_void) -> bool {
        let Some(hwnd) = hwnd else { return false };
        // A child window — a plugin GUI inside someone else's panel —
        // has no sizing loop to arm it: its rectangles arrive as
        // `WM_WINDOWPOSCHANGING` sent by the host's own layout code, at
        // a drag's rate, and are answered the same drawn way.
        // SAFETY: a live hwnd; reading a style bit reads nothing else.
        let child = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) & (WS_CHILD as isize) != 0 };
        let first = {
            let Ok(mut pumps) = PUMPS.lock() else {
                return false;
            };
            pumps
                .insert(
                    hwnd,
                    Track {
                        pump,
                        context: SendPtr(context),
                        sizing: false,
                        child,
                        shown: (0, 0),
                    },
                )
                .is_none()
        };
        if !first {
            // Re-arming a handle already pumped (a recreated window over
            // a recycled HWND): the subclass is installed, and the table
            // entry above is the whole update.
            return true;
        }
        // SAFETY: `hwnd` names a window, which is the condition attach
        // states; the procedure answers that window's messages at most
        // until its destroy message removes it (see `sizing_proc`).
        if unsafe { SetWindowSubclass(hwnd, Some(sizing_proc), SUBCLASS_ID, 0) } == 0 {
            // A dead or foreign-unsatisfiable handle: leave no pump in
            // the table that no message would ever call.
            detach(hwnd);
            return false;
        }
        true
    }

    pub(crate) fn detach(hwnd: isize) {
        if let Ok(mut pumps) = PUMPS.lock() {
            pumps.remove(&hwnd);
        }
        // SAFETY: removing a subclass the install above added; a handle
        // that never installed one has nothing registered, the call
        // answers false, and nothing depends on the answer.
        unsafe { RemoveWindowSubclass(hwnd, Some(sizing_proc), SUBCLASS_ID) };
    }

    pub(crate) fn is_sizing(hwnd: isize) -> bool {
        PUMPS
            .lock()
            .ok()
            .and_then(|pumps| pumps.get(&hwnd).map(|track| track.sizing))
            .unwrap_or(false)
    }

    unsafe extern "system" fn sizing_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _subclass_id: usize,
        _reference: usize,
    ) -> LRESULT {
        if msg == WM_WINDOWPOSCHANGING {
            // Let the rest of the chain edit the proposal first — a host
            // may clamp this rectangle to rules of its own (a ratio lock
            // does) further down the subclass list — and give the loop
            // its answer: this message's return value belongs to the
            // chain, not to the pump.
            let answered = unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
            if lparam == 0 {
                return answered; // No proposal to read; nothing to draw for.
            }
            let draw = PUMPS.lock().ok().and_then(|mut pumps| {
                let track = pumps.get_mut(&hwnd)?;
                // A top-level answers the sizing loop's proposals; a
                // child answers every proposal, because its host's
                // layout calls are its version of the same thing.
                if !track.sizing && !track.child {
                    return None;
                }
                // SAFETY: for this message the system passes a live
                // `WINDOWPOS` for the duration of the call; reading the
                // size it carries now — after the chain, above — is
                // reading the rectangle about to be applied. Nothing
                // below writes through it.
                let pos = unsafe { &*(lparam as *const WINDOWPOS) };
                let proposed = client_of((pos.cx, pos.cy), frame_of(hwnd));
                if proposed == track.shown || proposed.0 <= 0 || proposed.1 <= 0 {
                    return None;
                }
                // Trust the contract, not the callback: the size counts
                // as shown when the pump returns, drew or not, so a
                // struggling renderer is asked again at the next move
                // rather than hammered at every message in between.
                track.shown = proposed;
                Some((track.pump, track.context.0, proposed))
            });
            if let Some((pump, context, (width, height))) = draw {
                // SAFETY: the callback's contract, stated at [`Pump`]:
                // the context is valid and unborrowed from attach to
                // detach, and this — the window's own thread, inside its
                // own message — is where the contract says to call it.
                unsafe { pump(context, width.max(1) as u32, height.max(1) as u32) };
            }
            return answered;
        }
        let answered = unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
        match msg {
            WM_ENTERSIZEMOVE | WM_WINDOWPOSCHANGED | WM_EXITSIZEMOVE | WM_NCDESTROY => {
                if let Ok(mut pumps) = PUMPS.lock() {
                    match msg {
                        WM_ENTERSIZEMOVE => {
                            if let Some(track) = pumps.get_mut(&hwnd) {
                                track.sizing = true;
                                track.shown = client_now(hwnd);
                            }
                        }
                        WM_WINDOWPOSCHANGED => {
                            // The rectangle that actually landed. Outside
                            // a drag this is how the pump learns of a
                            // maximize, a snap, a programmatic resize —
                            // so the next drag starts from a `shown` the
                            // screen agrees with.
                            if let Some(track) = pumps.get_mut(&hwnd) {
                                track.shown = client_now(hwnd);
                            }
                        }
                        WM_EXITSIZEMOVE => {
                            if let Some(track) = pumps.get_mut(&hwnd) {
                                track.sizing = false;
                            }
                        }
                        _ => {
                            pumps.remove(&hwnd);
                        }
                    }
                }
            }
            _ => {}
        }
        answered
    }

    /// The client area a proposed *window* rectangle leaves once the
    /// frame the window is wearing (borders, caption) comes off.
    fn client_of(proposed: (i32, i32), frame: (i32, i32)) -> (i32, i32) {
        (
            proposed.0.saturating_sub(frame.0).max(0),
            proposed.1.saturating_sub(frame.1).max(0),
        )
    }

    /// The non-client frame the window is wearing right now, in pixels:
    /// what to take off a proposed window rectangle to get its client
    /// area. Read per message, not cached: a drag that crosses onto a
    /// monitor of another density changes the very number mid-flight.
    fn frame_of(hwnd: HWND) -> (i32, i32) {
        let mut outer = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        let mut client = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        // SAFETY: two sized, initialised locals and a live hwnd; both
        // calls fill them synchronously and read nothing else.
        unsafe {
            GetWindowRect(hwnd, &mut outer);
            GetClientRect(hwnd, &mut client);
        }
        (
            (outer.right - outer.left - client.right).max(0),
            (outer.bottom - outer.top - client.bottom).max(0),
        )
    }

    fn client_now(hwnd: HWND) -> (i32, i32) {
        let mut client = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        // SAFETY: as in `frame_of`.
        unsafe { GetClientRect(hwnd, &mut client) };
        (client.right.max(0), client.bottom.max(0))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        unsafe extern "system" fn never(context: *mut c_void, _w: u32, _h: u32) {
            let _ = context;
        }

        #[test]
        fn the_frame_comes_off_both_axes_and_never_below_zero() {
            assert_eq!(client_of((1346, 891), (16, 39)), (1330, 852));
            assert_eq!(client_of((10, 5), (16, 39)), (0, 0));
        }

        #[test]
        fn a_zero_frame_proposal_is_the_client_whole() {
            // A borderless window (the child GUI a plugin draws into)
            // keeps every pixel the proposal names.
            assert_eq!(client_of((800, 600), (0, 0)), (800, 600));
        }

        #[test]
        fn a_handle_the_system_refuses_is_left_unpumped() {
            let hwnd = -7_isize; // no live window can carry this handle
            detach(hwnd);
            assert!(!attach(Some(hwnd), never, std::ptr::null_mut()));
            assert!(!PUMPS.lock().unwrap().contains_key(&hwnd));
        }

        #[test]
        fn a_handle_the_pump_never_saw_detaches_in_silence() {
            detach(-9_isize); // no panic, no entry, no error path
        }

        #[test]
        fn no_handle_is_never_armed() {
            assert!(!attach(None, never, std::ptr::null_mut()));
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use std::ffi::c_void;

    use super::Pump;

    pub(crate) fn attach(_hwnd: Option<isize>, _pump: Pump, _context: *mut c_void) -> bool {
        false
    }

    pub(crate) fn detach(_hwnd: isize) {}

    pub(crate) fn is_sizing(_hwnd: isize) -> bool {
        false
    }
}
