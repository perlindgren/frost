//! A quiet expose ticker that keeps Baseview's X11 draw loop alive under
//! XWayland.
//!
//! Baseview 0.4.2 draws only when the X Present extension tells it a frame
//! milestone (MSC) has advanced: after each frame it asks to be notified
//! when MSC reaches *its last value plus two*, and MSC is the compositor's
//! frame counter. On a real X server MSC is the display's vertical blank,
//! which advances on its own, and the loop is self-sustaining. Under
//! XWayland — what every Linux user of this plugin actually gets — MSC is
//! instead driven by Wayland frame callbacks, which fire when the
//! compositor repaints XWayland, which happens when someone in the X
//! server draws. The app's own swap is exactly one such draw, so each
//! frame advances MSC by one while the pending request waits for two: the
//! chain stalls one milestone short, the compositor quiets down, and no
//! further notification ever arrives. A mouse moved across the window
//! injects just the missing extra milestone, which is precisely why idle
//! meters animate only while the pointer moves.
//!
//! So we inject what the pointer was injecting: one `XClearArea` with
//! `exposures = True` over the window's top-left pixel, every frame
//! interval, through a private connection. Measured against the Present
//! event stream, the Expose event itself is what restarts the chain —
//! invisible damage that does *not* generate one (a self-copy, or a clear
//! with exposures off) never moves MSC at all — while the 1×1 expose
//! request takes the pixel no worse than it was and drives exactly one
//! redraw → Present → milestone. The chain does not sustain itself on one
//! milestone, so the tick keeps coming every frame interval rather than
//! firing once.
//!
//! Healthy systems pay nothing. Without the Present extension Baseview
//! already uses its own fallback timer and this thread never starts; on a
//! real X server (no `$WAYLAND_DISPLAY`) MSC is the display's vertical
//! blank and the loop is self-sustaining, so this thread exits there too;
//! and while the window is unmapped — minimized or hidden — no ticks are
//! sent at all. The ticker only runs where the stall actually happens:
//! XWayland, Present present, window on screen.
//!
//! # Safety
//!
//! As in [`crate::xdnd`]: all Xlib calls here run on the one thread this
//! module spawns, on a connection no other thread touches. The process-
//! wide Xlib error handler is replaced with a sink that records the
//! incident, so a window dying between ticks ends this thread instead of
//! aborting the process; whatever handler was installed before behaved
//! identically (both swallow), so no other connection is affected.
#![allow(unsafe_code)]

use std::ffi::{CString, c_int, c_ulong};
use std::ptr;
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use x11_dl::xlib::{self, Display, XErrorEvent, XWindowAttributes, Xlib};

/// Set by [`note_x_error`] and read once a second by [`run`], which takes
/// the flag down around a sync point: an error that surfaces there came
/// from this thread's own request, i.e. the window we shadow is gone.
static ERROR_SEEN: AtomicBool = AtomicBool::new(false);

/// Baseview's own fallback frame interval, so the redraw pace this thread
/// unlocks matches what Baseview would have picked for itself.
const FRAME_INTERVAL: Duration = Duration::from_millis(15);

/// How often [`run`] checks that its window still exists and is on screen.
const ALIVE_CHECK: Duration = Duration::from_secs(1);

fn xlib() -> Option<&'static Xlib> {
    static X11: OnceLock<Option<Xlib>> = OnceLock::new();
    X11.get_or_init(|| Xlib::open().ok()).as_ref()
}

/// Owns the ticker thread; stopping it is dropping it.
pub(crate) struct Ticker {
    stop: Arc<AtomicBool>,
    joiner: Option<JoinHandle<()>>,
}

impl Drop for Ticker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(joiner) = self.joiner.take() {
            // The loop sleeps at most one frame interval between checks.
            let _ = joiner.join();
        }
    }
}

/// Start ticking exposes against `window` (the baseview child's X11 id).
/// Errors simply mean "no ticker": every failure here describes a world
/// where Baseview's own redraw path works, needs no help, or has no X
/// server to help at all.
pub(crate) fn spawn(window: u64) -> Result<Ticker, String> {
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    let joiner = thread::Builder::new()
        .name("nice-damage".to_string())
        .spawn(move || run(window as c_ulong, thread_stop))
        .map_err(|error| error.to_string())?;
    Ok(Ticker {
        stop,
        joiner: Some(joiner),
    })
}

fn run(window: c_ulong, stop: Arc<AtomicBool>) {
    // On a real X server MSC is the display's vertical blank and advances
    // on its own; the stall this thread cures only exists under XWayland,
    // which is what sets `$WAYLAND_DISPLAY` for its clients. Outside it,
    // stay out of the way entirely.
    if std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return;
    }
    let Some(x) = xlib() else { return };
    // SAFETY: documented Xlib initialization; the return value is ignored
    // on purpose, baseview initialized the library long before us.
    unsafe { (x.XInitThreads)() };
    // SAFETY: installing a process-global handler is Xlib's documented way
    // to survive a window dying between ticks; see the module docs.
    unsafe { (x.XSetErrorHandler)(Some(note_x_error)) };

    // SAFETY: a NULL display name is Xlib's "use $DISPLAY".
    let display = unsafe { (x.XOpenDisplay)(ptr::null()) };
    if display.is_null() {
        return;
    }

    // No Present extension means Baseview already took its fallback timer
    // path; there is nothing here to keep alive.
    let present = CString::new("Present").expect("no NUL in extension name");
    let (mut opcode, mut event_base, mut error_base) = (0, 0, 0);
    // SAFETY: live connection and three live out-params; the name is a
    // stack CString whose bytes outlive the call.
    let have_present = unsafe {
        (x.XQueryExtension)(
            display,
            present.as_ptr(),
            &mut opcode,
            &mut event_base,
            &mut error_base,
        )
    };
    let _ = (&opcode, &event_base, &error_base);
    if have_present == 0 {
        // SAFETY: `display` is this thread's live connection.
        unsafe { (x.XCloseDisplay)(display) };
        return;
    }

    // One attributes fetch to confirm the window is alive and to seed the
    // on-screen state the loop gates ticks on (a minimized window gets
    // none; the 1 s check below refreshes it).
    let mut viewable = match window_state(x, display, window) {
        Some(viewable) => viewable,
        None => {
            // SAFETY: `display` is this thread's live connection.
            unsafe { (x.XCloseDisplay)(display) };
            return;
        }
    };

    let mut checked = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        if viewable {
            // A 1×1 clear *with* exposures at the corner: the Expose event
            // it delivers to Baseview is what makes it redraw, and that
            // redraw is the milestone the waiting Present request needs.
            // SAFETY: live connection and a window id; if the window has
            // died the error is swallowed and the next alive-check ends
            // us.
            unsafe { (x.XClearArea)(display, window, 0, 0, 1, 1, xlib::True) };
            // SAFETY: live connection.
            unsafe { (x.XFlush)(display) };
        }
        std::thread::sleep(FRAME_INTERVAL);

        if checked.elapsed() >= ALIVE_CHECK {
            checked = Instant::now();
            match window_state(x, display, window) {
                Some(now_viewable) => viewable = now_viewable,
                None => break,
            }
        }
    }

    // SAFETY: the loop has ended, so no request follows; the connection
    // was created and used by this thread only.
    unsafe { (x.XCloseDisplay)(display) };
}

/// `Some(true)`/`Some(false)` for alive-and-viewable plus liveness, `None`
/// once the window is gone: an error surfacing at the sync point came
/// from this thread's own request, i.e. the window we shadow is dead.
fn window_state(x: &Xlib, display: *mut Display, window: c_ulong) -> Option<bool> {
    let mut attrs: XWindowAttributes = unsafe { std::mem::zeroed() };
    ERROR_SEEN.store(false, Ordering::Relaxed);
    // SAFETY: live connection and a live out-param. A destroyed window
    // answers BadWindow through the sink; `attrs.map_state` answers
    // whether the window is currently on screen.
    unsafe { (x.XGetWindowAttributes)(display, window, std::ptr::addr_of_mut!(attrs)) };
    // SAFETY: live connection; sync so the error (if any) lands in the
    // sink before we read it.
    unsafe { (x.XSync)(display, xlib::False) };
    if ERROR_SEEN.load(Ordering::Relaxed) {
        return None;
    }
    Some(attrs.map_state == xlib::IsViewable)
}

/// Xlib error sink — records that *an* error happened; see [`run`] for how
/// the flag is taken down around this thread's own sync points.
unsafe extern "C" fn note_x_error(_display: *mut Display, _error: *mut XErrorEvent) -> c_int {
    ERROR_SEEN.store(true, Ordering::Relaxed);
    // Xlib guarantees the handler is called from the thread that read the
    // reply, so the flag cannot be set by another connection between our
    // clear and our sync... unless that other connection also lives in
    // this process (the XDND thread). Its errors only arrive while a drag
    // races its own teardown — a moment this window's life is ending too —
    // and the cost of a false alarm is a ticker that quits early, never a
    // crash.
    0
}
