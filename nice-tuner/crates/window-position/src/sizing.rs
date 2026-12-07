//! Aspect-ratio lock for interactive resizes on Windows.
//!
//! A window dragged by its border is sized by `DefWindowProc`'s modal sizing
//! loop, which re-asserts a rect derived from the mouse-down position on
//! every mouse message. Answering `WM_SIZE` with a corrected `SetWindowPos`
//! therefore fights the loop: it never adopts the correction as its base,
//! and the window rubber-bands. `WM_SIZING` is the designed hook — the loop
//! asks the window to edit the rect it is about to apply. This module answers
//! that question, so the drag itself stays on the editor's aspect ratio and
//! `WM_SIZE` arrives already corrected.
use super::sizing_drag_rect;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::collections::HashMap;
use std::io;
use std::sync::{LazyLock, Mutex};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{RDW_INVALIDATE, RDW_NOERASE, RDW_UPDATENOW, RedrawWindow};
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetClientRect, GetWindowRect, WM_SIZING};

const SUBCLASS_ID: usize = 0x6e_69_73_5a; // "niSz", unique per window

#[derive(Clone, Copy)]
struct Lock {
    ratio: f64,
    minimum: [f64; 2],
}

/// One lock per HWND. Keys are dead once the window is destroyed; `unlock`
/// removes the entry, and a reused HWND simply re-attaches on its next
/// `lock_ratio` call because the subclass dies with the window.
static LOCKS: LazyLock<Mutex<HashMap<HWND, Lock>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn hwnd_of(window: &impl HasWindowHandle) -> io::Result<HWND> {
    let handle = window
        .window_handle()
        .map_err(|error| io::Error::other(error.to_string()))?;
    match handle.as_raw() {
        RawWindowHandle::Win32(handle) => Ok(handle.hwnd.get()),
        _ => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Expected a Win32 window",
        )),
    }
}

/// Live non-client border of the window, in physical pixels: the difference
/// between the window rect and the client size, in the same space
/// `WM_SIZING` proposes rects. Measured per event; it is constant for a
/// given window style and DPI.
fn frame_of(hwnd: HWND) -> Option<[i32; 2]> {
    let mut window = RECT {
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
    // SAFETY: both RECTs are initialized and aligned for the synchronous
    // calls; hwnd is valid because a subclass procedure only runs while its
    // window exists. No pointer is retained.
    let read =
        unsafe { GetWindowRect(hwnd, &mut window) != 0 && GetClientRect(hwnd, &mut client) != 0 };
    if !read {
        return None;
    }
    Some([
        window.right - window.left - client.right,
        window.bottom - window.top - client.bottom,
    ])
}

/// Client minima are logical pixels, which is what an editor specifies;
/// `WM_SIZING` rects are physical. Scale with the window's own DPI.
fn minimum_physical(hwnd: HWND, minimum: [f64; 2]) -> [f64; 2] {
    // SAFETY: a scalar query on a live window. Zero means "no window" and
    // falls back to the primary monitor rather than failing the clamp.
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    let scale = f64::from(if dpi == 0 { 96 } else { dpi }) / 96.0;
    [minimum[0] * scale, minimum[1] * scale]
}

/// Lock interactive drags of this window to a client-area aspect ratio
/// (`width / height`), never below `minimum` logical client pixels. Safe to
/// call from every size event: it only updates state after the first call,
/// so a window can follow its layout (compact versus expanded, maximized)
/// without re-attaching. The lock lasts until `unlock` or window death.
pub fn lock_ratio(window: &impl HasWindowHandle, ratio: f64, minimum: [f64; 2]) -> io::Result<()> {
    if !ratio.is_finite()
        || ratio <= 0.0
        || minimum.iter().any(|size| !size.is_finite() || *size < 0.0)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Expected a finite positive ratio and non-negative minimum",
        ));
    }
    let hwnd = hwnd_of(window)?;
    let mut locks = LOCKS
        .lock()
        .map_err(|_| io::Error::other("Window sizing locks were poisoned"))?;
    let fresh = !locks.contains_key(&hwnd);
    locks.insert(hwnd, Lock { ratio, minimum });
    drop(locks);
    if fresh {
        // SAFETY: the subclass procedure is a static function matching the
        // SUBCLASSPROC ABI, identified together with SUBCLASS_ID for later
        // removal, and holds no captured state: it reads only the parameter
        // list and the LOCKS table. On failure no lock is kept, so callers
        // see the plain window.
        if unsafe { SetWindowSubclass(hwnd, Some(subclass_proc), SUBCLASS_ID, 0) } == 0 {
            if let Ok(mut locks) = LOCKS.lock() {
                locks.remove(&hwnd);
            }
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Remove any aspect lock and the window subclass. Call on the window's UI
/// thread before the window is destroyed; removing a lock that was never
/// installed, or is already gone with a dead window, is not an error.
pub fn unlock(window: &impl HasWindowHandle) -> io::Result<()> {
    let hwnd = hwnd_of(window)?;
    if let Ok(mut locks) = LOCKS.lock() {
        locks.remove(&hwnd);
    }
    // SAFETY: SUBCLASS_ID and `subclass_proc` identify exactly the subclass
    // this module installs; passing the same pair for a window that never
    // had one is documented as harmless. No pointer is passed at all.
    unsafe { RemoveWindowSubclass(hwnd, Some(subclass_proc), SUBCLASS_ID) };
    Ok(())
}

/// Paint the window's client area now, without waiting for the message
/// queue to empty. Windows's modal sizing loop keeps mouse messages queued
/// for the whole drag, which starves both `WM_PAINT` and any redraw timer —
/// a window being resized otherwise repaints only when the pointer pauses,
/// so its content trails the border. Callers use this from their resize
/// notification to draw the new size immediately.
pub fn redraw_now(window: &impl HasWindowHandle) -> io::Result<()> {
    let hwnd = hwnd_of(window)?;
    // SAFETY: a null rectangle means the whole client area and HRGN is a
    // by-value integer passed as zero; the flags invalidate and then deliver
    // the paint synchronously, and RDW_NOERASE skips an erase pass whose
    // only effect here would be added flicker. No Rust pointer is passed or
    // retained; the call runs on the caller's UI thread.
    if unsafe {
        RedrawWindow(
            hwnd,
            std::ptr::null(),
            0,
            RDW_INVALIDATE | RDW_UPDATENOW | RDW_NOERASE,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Runs on the window's UI thread inside its message pump, chained ahead of
/// baseview's own window procedure by `SetWindowSubclass`.
unsafe extern "system" fn subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _subclass_id: usize,
    _reference: usize,
) -> LRESULT {
    if msg == WM_SIZING {
        // SAFETY: for WM_SIZING the system passes a writable RECT for this
        // message only; reading and writing through it is the documented way
        // to edit the proposed rectangle, and it is not retained past this
        // call. A null or malformed lparam simply yields None here.
        let proposed = unsafe { (lparam as *mut RECT).as_mut() };
        let lock = LOCKS
            .lock()
            .ok()
            .and_then(|locks| locks.get(&hwnd).copied());
        if let Some(lock) = lock
            && let Some(proposed) = proposed
            && let Some(frame) = frame_of(hwnd)
        {
            // The window's DPI scales the logical minimum; the ratio is
            // physical too, so it passes through unchanged.
            let minimum = minimum_physical(hwnd, lock.minimum);
            let rect = [proposed.left, proposed.top, proposed.right, proposed.bottom];
            if let Some(next) = sizing_drag_rect(wparam as u32, rect, frame, lock.ratio, minimum) {
                *proposed = RECT {
                    left: next[0],
                    top: next[1],
                    right: next[2],
                    bottom: next[3],
                };
                return 1; // TRUE: the rect was changed, per WM_SIZING.
            }
        }
    }
    // SAFETY: default subclassing continuation with the original parameters;
    // no Rust pointer is involved.
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}
