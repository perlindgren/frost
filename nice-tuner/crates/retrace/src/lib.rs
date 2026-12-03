//! The display's retrace as a clock for painting, and a mark that says a
//! window's owner is already listening to it.
//!
//! Animating an editor needs a tempo. A fixed timer guesses the display's
//! rate — and guesses wrong in both directions: too slow on a 144 Hz panel,
//! too fast on a 60 Hz one, and out of phase with either. Windows answers the
//! question directly: [`IDXGIOutput::WaitForVBlank`] blocks until the monitor
//! composites again. A thread that paints once per returned beat paints at
//! exactly the display's rate, on the monitor the window is actually on, at
//! no cost while the display sleeps.
//!
//! This crate is for both halves of an embedded editor, and its second half
//! is why it exists at all. A plugin host that forces foreign windows to
//! paint (a rack poking `WM_PAINT` at plugin children whose messages the
//! host's own busy loop would otherwise starve) must not do so to a window
//! whose owner already paces itself: the forced paint lands on top of the
//! owner's clock and draws every frame twice. So an owner [`claim_pacing`]s
//! its window, and a host [`paced_by_owner`]s before pumping. Third-party
//! windows carry no mark and keep the host's full attention.
//!
//! On Windows the clock is DXGI's retrace wait. Where none can be had —
//! a remote session, the basic display driver, a headless machine — the wait
//! fails, and after enough failures a clock reports itself [`Beat::Dead`] so
//! its holder can fall back to a timer knowingly. On other platforms there
//! is no implementation here: macOS has its display link (see the sibling
//! `macos-frame-sync`), and callers treat a clock as absent.

/// The answer one wait on the display returned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Beat {
    /// A retrace happened; paint now and the work is composited next.
    Ticked,
    /// This beat was not had — the monitor went away, the wait failed. The
    /// holder should fall back to its timer for this beat and try again.
    Missed,
    /// Waiting failed so many times in a row that the display is not going
    /// to answer: give up on the clock rather than busy-loop on a wait that
    /// fails instantly (a remote session answers failure immediately).
    Dead,
}

/// A clock that blocks on the retrace of the monitor a given window is on.
///
/// The clock resolves the window's monitor on every wait, so an editor
/// dragged to a second, differently-timed display switches rate with it.
/// DXGI's objects are created and used on the holder's own thread — the
/// clock is built inside the thread that waits on it, so no COM pointer
/// ever crosses a thread boundary.
#[cfg(windows)]
pub struct Clock {
    /// Every output currently attached to the desktop, by the monitor
    /// DXGI says it drives. Enumerated once: displays come and go rarely,
    /// and one that went away yields a miss, which the fallback absorbs.
    outputs: Vec<(
        windows::Win32::Graphics::Gdi::HMONITOR,
        windows::Win32::Graphics::Dxgi::IDXGIOutput,
    )>,
    /// Consecutive failed waits; [`Beat::Dead`] is reached, and kept.
    misses: u32,
}

/// How many failed waits in a row before the clock gives up: enough to ride
/// out a modeset or a sleeping display waking, few enough that a display
/// which never answers (remote desktop) is recognized in under a second of
/// fallback beats.
#[cfg(windows)]
const DEAD_AFTER: u32 = 60;

#[cfg(windows)]
impl Clock {
    /// List the desktop's outputs. `None` when there is nothing to wait on:
    /// no DXGI, no adapter, or no output attached to the desktop.
    #[allow(unsafe_code)] // SAFETY: stated at each Win32 call.
    pub fn new() -> Option<Self> {
        use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
        // SAFETY: creating a factory from its own IID has no preconditions
        // beyond the loader finding dxgi.dll.
        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }.ok()?;
        let mut outputs = Vec::new();
        for adapter in 0.. {
            // SAFETY: enumeration takes an index; the first miss ends the
            // adapter's list, and DXGI_ERROR_NOT_FOUND is the documented end.
            let Ok(adapter) = (unsafe { factory.EnumAdapters1(adapter) }) else {
                break;
            };
            for index in 0.. {
                let Ok(output) = (unsafe { adapter.EnumOutputs(index) }) else {
                    break;
                };
                // SAFETY: the descriptor is a plain read of the output.
                let Ok(desc) = (unsafe { output.GetDesc() }) else {
                    continue;
                };
                if desc.AttachedToDesktop.as_bool() && !desc.Monitor.is_invalid() {
                    outputs.push((desc.Monitor, output));
                }
            }
        }
        (!outputs.is_empty()).then_some(Self { outputs, misses: 0 })
    }

    /// Block until the monitor showing `window` (an HWND as an integer)
    /// retraces.
    #[allow(unsafe_code)] // SAFETY: stated at the Win32 calls.
    pub fn wait(&mut self, window: isize) -> Beat {
        use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
        if self.misses >= DEAD_AFTER {
            return Beat::Dead;
        }
        // SAFETY: a stale HWND still names a monitor under TONEAREST; the
        // handle integer came from a live window's own bindings.
        let monitor = unsafe {
            MonitorFromWindow(
                windows::Win32::Foundation::HWND(window as *mut _),
                MONITOR_DEFAULTTONEAREST,
            )
        };
        let output = self
            .outputs
            .iter()
            .find(|(m, _)| *m == monitor)
            .map(|(_, output)| output);
        let Some(output) = output else {
            // The window sits on a monitor no attached output drives —
            // a display unplugged since enumeration. A miss, not a death:
            // plugging it back answers without rebuilding the clock.
            self.misses += 1;
            return if self.misses >= DEAD_AFTER {
                Beat::Dead
            } else {
                Beat::Missed
            };
        };
        // SAFETY: WaitForVBlank takes nothing and only blocks; the output
        // outlives the call, held by this clock.
        match unsafe { output.WaitForVBlank() } {
            Ok(()) => {
                self.misses = 0;
                Beat::Ticked
            }
            Err(_) => {
                self.misses += 1;
                if self.misses >= DEAD_AFTER {
                    Beat::Dead
                } else {
                    Beat::Missed
                }
            }
        }
    }
}

/// The clock's Windows body lives here; the stub below keeps every caller
/// compiling everywhere.
#[cfg(not(windows))]
pub struct Clock;

#[cfg(not(windows))]
impl Clock {
    pub fn new() -> Option<Self> {
        None
    }
    #[allow(unused_variables)]
    pub fn wait(&mut self, window: isize) -> Beat {
        Beat::Dead
    }
}

/// The window property an owner sets to say "I drive my own paint". Named
/// for the project that owns both the claimers (the plugin framework) and
/// the pumping host (the rack); a third-party window never has it.
#[cfg(windows)]
const PACING: windows::core::PCWSTR = windows::core::w!("NiceFramePacing");

/// Mark `window` (an HWND as an integer) as self-pacing, so hosts offering a
/// forced-paint service should withhold it. Returns whether the mark stuck;
/// a host that finds no mark pumps anyway, which is the safe direction.
#[cfg(windows)]
#[allow(unsafe_code)] // SAFETY: stated at the call.
pub fn claim_pacing(window: isize) -> bool {
    use windows::Win32::{Foundation::HANDLE, UI::WindowsAndMessaging::SetPropW};
    // SAFETY: the property is a non-null sentinel value on a window this
    // process owns; property names live in the window's own property list.
    // The handle is never dereferenced — only its being non-null is read.
    unsafe {
        SetPropW(
            windows::Win32::Foundation::HWND(window as *mut _),
            PACING,
            Some(HANDLE(std::ptr::without_provenance_mut(1))),
        )
    }
    .is_ok()
}

/// Whether [`claim_pacing`] marked `window`. Never true on platforms without
/// the mark, which is exactly what a host there wants: pump nothing, or
/// pump on its own judgement, as it did before clocks.
#[cfg(windows)]
#[allow(unsafe_code)] // SAFETY: stated at the call.
pub fn paced_by_owner(window: isize) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::GetPropW;
    // SAFETY: reading a named property cannot fail to be safe; a window
    // without the mark answers with a null handle.
    unsafe { !GetPropW(windows::Win32::Foundation::HWND(window as *mut _), PACING).is_invalid() }
}

#[cfg(not(windows))]
pub fn claim_pacing(_window: isize) -> bool {
    false
}

#[cfg(not(windows))]
pub fn paced_by_owner(_window: isize) -> bool {
    false
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    #[test]
    fn a_window_this_process_never_made_is_not_claimed() {
        // HWND 1 is not a window; an unmarked (or absent) one reads unclaimed
        // rather than crashing or claiming itself.
        assert!(!paced_by_owner(1));
    }
}
