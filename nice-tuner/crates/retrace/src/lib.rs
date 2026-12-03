//! The display's retrace as a clock for painting.
//!
//! Animating an editor needs a tempo. A fixed timer guesses the display's
//! rate â€” and guesses wrong in both directions: too slow on a 144 Hz panel,
//! too fast on a 60 Hz one, and out of phase with either. Windows answers the
//! question directly: [`IDXGIOutput::WaitForVBlank`] blocks until the monitor
//! composites again. A thread that paints once per returned beat paints at
//! exactly the display's rate, on the monitor the window is actually on, at
//! no cost while the display sleeps.
//!
//! The window-property arrangements that grew up beside the clock â€” the
//! pacing claim that keeps a host's forced paints off a self-paced editor,
//! the caption offer, and the keyboard hand â€” live in `nice-common`'s
//! `frame` module, the crate both halves of an embedded editor already
//! depend on; a clock needs no dependents to be worth sharing, but a
//! conversation between two crates belongs where both already meet.
//!
//! On Windows the clock is DXGI's retrace wait. Where none can be had â€”
//! a remote session, the basic display driver, a headless machine â€” the wait
//! fails, and after enough failures a clock reports itself [`Beat::Dead`] so
//! its holder can fall back to a timer knowingly. On other platforms there
//! is no implementation here: macOS has its display link (see the sibling
//! `macos-frame-sync`), and callers treat a clock as absent.

/// The answer one wait on the display returned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Beat {
    /// A retrace happened; paint now and the work is composited next.
    Ticked,
    /// This beat was not had â€” the monitor went away, the wait failed. The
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
/// DXGI's objects are created and used on the holder's own thread â€” the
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
            // The window sits on a monitor no attached output drives â€”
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
