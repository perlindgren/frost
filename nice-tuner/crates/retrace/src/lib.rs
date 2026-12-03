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
//! The same two halves need one more agreement, and it is the same shape. A
//! plugin would like the window above its editor to say what the panel is
//! showing — `Nice Echo - Drum Classic 1` — but neither CLAP nor VST3 offers a
//! plugin any way to ask a host for a caption, and the plugin's own window is
//! a child, which has no caption to wear. So the plugin [`offer_title`]s its
//! wanted caption on its own child window, whose text is never drawn, and a
//! host of the family [`take_title`]s it onto the frame it built and leaves the
//! mark *taken*, which is how the plugin learns to stop printing the words
//! inside the panel instead. A third-party window offers nothing, and a
//! third-party host never looks: both keep the arrangement they had.
//!
//! A third arrangement, of the same shape again, is the keyboard. Mouse needs
//! no arrangement: its messages go to the window under the cursor, and a hosted
//! editor's window is exactly the one the player points at. Keys are not pointed
//! at but focused, and a click leaves the focus on the frame the host built —
//! CLAP, baseview and neither half of an editor ever tells the window beneath.
//! So a Nice editor [`claim_keys`] its own window, and a host of the family
//! [`hand_keys`]s the focus to it while holding that focus itself, whereupon
//! `WM_KEYDOWN` and `WM_CHAR` arrive at the editor's own window procedure,
//! which is where a panel was listening all along.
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

/// The window property carrying a wanted caption from an editor to a host of
/// this family, and the answer back. Two values, because the conversation has
/// two turns: an editor leaves its window marked [`OFFERED`] with the caption as
/// the window's own text, and a host that puts those words on the window above
/// the editor rewrites the mark to [`TAKEN`].
///
/// A mark rather than plain window text is the whole point. Plenty of toolkits
/// name their own windows, and a host reading every child's text would rename a
/// rack frame after some vendor's internal panel name. Only a window carrying
/// this property is a Nice editor making an offer, and only the editor that made
/// the offer reads the answer.
#[cfg(windows)]
const TITLE: windows::core::PCWSTR = windows::core::w!("NiceFrameTitle");

/// An editor has put its wanted caption in the window's text, waiting.
#[cfg(windows)]
const OFFERED: usize = 1;

/// A host has read those words and shown them; the editor can stop saying them
/// inside the panel.
#[cfg(windows)]
const TAKEN: usize = 2;

/// Read [`TITLE`]'s value, or `None` for a window that carries no offer —
/// every third-party window, and every Nice window before it has one.
#[cfg(windows)]
#[allow(unsafe_code)] // SAFETY: stated at the call.
fn title_mark(window: isize) -> Option<usize> {
    use windows::Win32::{Foundation::HWND, UI::WindowsAndMessaging::GetPropW};
    // SAFETY: reading a named property cannot fail to be safe; a window without
    // the mark answers with a null handle, which is not a value this crate ever
    // stores.
    let handle = unsafe { GetPropW(HWND(window as *mut _), TITLE) };
    if handle.is_invalid() {
        None
    } else {
        Some(handle.0 as usize)
    }
}

/// Offer `caption` to whoever built the window above this one, and report
/// whether the mark stuck.
///
/// The words go in the window's own text, which a child window never draws, so a
/// host that does not know the arrangement loses nothing: the editor's panel
/// carries on printing the news itself, as it did before any of this. Call it on
/// the thread that owns the window — an editor's draw does — since writing
/// another thread's window text is a message sent rather than a store made.
///
/// Re-offer whenever the caption changes; a host polls for a changed offer.
#[cfg(windows)]
#[allow(unsafe_code)] // SAFETY: stated at the calls.
pub fn offer_title(window: isize, caption: &str) -> bool {
    use windows::Win32::{
        Foundation::{HANDLE, HWND},
        UI::WindowsAndMessaging::{SetPropW, SetWindowTextW},
    };
    use windows::core::PCWSTR;
    let wide: Vec<u16> = caption.encode_utf16().chain(std::iter::once(0)).collect();
    let hwnd = HWND(window as *mut _);
    // SAFETY: `hwnd` names a window this process owns, and `wide` is a
    // NUL-terminated UTF-16 buffer that outlives the call; SetWindowTextW copies
    // the string before it answers.
    if unsafe { SetWindowTextW(hwnd, PCWSTR(wide.as_ptr())) }.is_err() {
        return false;
    }
    // SAFETY: the property holds one of this crate's own small sentinels, which
    // is never dereferenced — only its value is read back.
    unsafe {
        SetPropW(
            hwnd,
            TITLE,
            Some(HANDLE(std::ptr::without_provenance_mut(OFFERED))),
        )
    }
    .is_ok()
}

/// Take the caption this editor offered, if one is waiting: the window's text,
/// and the mark moved to [`TAKEN`] so the editor stops repeating the words in the
/// panel. `None` means nothing was offered — leave the window's own name alone.
///
/// Reading a window's text sends to the thread that owns it, so a host asks from
/// its own thread rather than from a helper that could be held up behind the very
/// paint it is waiting on.
#[cfg(windows)]
#[allow(unsafe_code)] // SAFETY: stated at the calls.
pub fn take_title(window: isize) -> Option<String> {
    use windows::Win32::{
        Foundation::{HANDLE, HWND},
        UI::WindowsAndMessaging::{GetWindowTextLengthW, GetWindowTextW, SetPropW},
    };
    if title_mark(window) != Some(OFFERED) {
        return None;
    }
    let hwnd = HWND(window as *mut _);
    // SAFETY: the handle is this process's window; the length is a plain query,
    // and the buffer below is sized from it.
    let length = unsafe { GetWindowTextLengthW(hwnd) }.max(0) as usize;
    let mut wide = vec![0u16; length + 1];
    // SAFETY: `wide` is writable for its declared length, which includes the
    // terminator Win32 writes.
    let written = unsafe { GetWindowTextW(hwnd, &mut wide) }.clamp(0, length as i32) as usize;
    let caption = String::from_utf16_lossy(&wide[..written]);
    if caption.is_empty() {
        return None;
    }
    // SAFETY: as for the offer — a sentinel of this crate's own.
    unsafe {
        SetPropW(
            hwnd,
            TITLE,
            Some(HANDLE(std::ptr::without_provenance_mut(TAKEN))),
        )
    }
    .is_ok()
    .then_some(caption)
}

/// Whether a host has shown the caption this editor last offered. False until it
/// does, and false forever where no host knows the arrangement — which is the
/// answer an editor wants: keep saying it inside the panel.
#[cfg(windows)]
pub fn title_taken(window: isize) -> bool {
    title_mark(window) == Some(TAKEN)
}

/// No such arrangement off Windows, which is the safe direction for both halves:
/// nothing is offered, so nothing is taken, so every Nice panel keeps its own
/// line of news.
#[cfg(not(windows))]
pub fn offer_title(_window: isize, _caption: &str) -> bool {
    false
}

#[cfg(not(windows))]
pub fn take_title(_window: isize) -> Option<String> {
    None
}

#[cfg(not(windows))]
pub fn title_taken(_window: isize) -> bool {
    false
}

/// The window property by which an editor's window says it takes the keyboard.
///
/// Mouse needs no arrangement — its messages go to the window under the cursor,
/// and a hosted editor's window is the one the player points at. Keys are not
/// pointed at but focused, and when the player clicks it is the frame above the
/// editor that takes the focus, with nothing in CLAP, in baseview, or in either
/// half of an editor telling the window beneath. So a Nice editor [`claim_keys`]s
/// its own window, and a host of the family hands that focus over while it holds
/// it ([`hand_keys`]), whereupon the key messages arrive at the editor's own
/// window procedure — which is where a panel was listening all along. A window
/// carrying no mark keeps the host's keyboard exactly as before this arrangement
/// existed, which is every third-party editor in every host, and ours in
/// third-party hosts.
#[cfg(windows)]
const KEYS: windows::core::PCWSTR = windows::core::w!("NiceFrameKeys");

/// Mark `window` (an HWND as an integer) as the window that should hold the
/// keyboard while the window above it is the foreground. Returns whether the
/// mark stuck; a host that finds no mark hands nothing over, which is the safe
/// direction, and an editor whose window does not exist yet — every hosted
/// window, until its host gives it a parent — claims again later.
#[cfg(windows)]
#[allow(unsafe_code)] // SAFETY: stated at the call.
pub fn claim_keys(window: isize) -> bool {
    use windows::Win32::{Foundation::HANDLE, UI::WindowsAndMessaging::SetPropW};
    // SAFETY: the property is a non-null sentinel on a window this process
    // owns; the handle is never dereferenced — only its being non-null is read.
    unsafe {
        SetPropW(
            windows::Win32::Foundation::HWND(window as *mut _),
            KEYS,
            Some(HANDLE(std::ptr::without_provenance_mut(1))),
        )
    }
    .is_ok()
}

/// Whether [`claim_keys`] marked `window`. A host asks this before ever
/// reaching for the keyboard, and the answer for a third-party window — and
/// for an editor of ours in a host that never claims, whose window nothing
/// marked — is no, which is the old behaviour kept on purpose.
#[cfg(windows)]
#[allow(unsafe_code)] // SAFETY: stated at the call.
pub fn takes_keys(window: isize) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::GetPropW;
    // SAFETY: reading a named property cannot fail to be safe; a window
    // without the mark answers with a null handle.
    unsafe { !GetPropW(windows::Win32::Foundation::HWND(window as *mut _), KEYS).is_invalid() }
}

/// The thread owning `window`, or 0 for no window at all.
#[cfg(windows)]
#[allow(unsafe_code)] // SAFETY: stated at the call.
fn thread_of(window: isize) -> u32 {
    use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
    let mut process = 0u32;
    // SAFETY: the process id is a plain out-parameter this call fills before
    // answering; a stale or false HWND fills it with nothing and returns 0.
    unsafe {
        GetWindowThreadProcessId(
            windows::Win32::Foundation::HWND(window as *mut _),
            Some(&mut process),
        )
    }
}

/// Whether `window` is what the thread owning it currently has the keyboard
/// on, asked without joining any queues.
///
/// `GetFocus` cannot answer this: it names the focus of the *calling* thread's
/// input queue, and an editor's window lives on its owner's queue, not the
/// host's. `GetGUIThreadInfo` asks the owning thread what it holds instead —
/// so a host can tell whether a hand is needed without joining the two queues
/// merely to ask, and can verify a [`hand_keys`] by what the editor's own
/// thread now says rather than by a return value that cannot distinguish a
/// failure from "there was no focus before".
#[cfg(windows)]
#[allow(unsafe_code)] // SAFETY: stated at the call.
pub fn keys_held(window: isize) -> bool {
    use windows::Win32::{
        Foundation::HWND,
        UI::WindowsAndMessaging::{GUITHREADINFO, GetGUIThreadInfo},
    };
    let thread = thread_of(window);
    if thread == 0 {
        return false;
    }
    let mut info = GUITHREADINFO {
        cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: the structure is sized to itself before the call, as the API
    // demands, and the thread id came from a window that exists.
    unsafe { GetGUIThreadInfo(thread, &mut info) }.is_ok()
        && info.hwndFocus == HWND(window as *mut _)
}

/// Give the keyboard to `window`, whichever thread owns it.
///
/// `SetFocus` reaches only the calling thread's input queue, so the hand is a
/// join for the moment of the call — the same two-queue trick every dialog
/// that must focus a foreign control makes — undone at once, and then
/// verified the only way that means anything across queues: [`keys_held`].
/// A false answer therefore means the keys demonstrably did not land, which
/// is what a host wants to know before it tries again next round.
#[cfg(windows)]
#[allow(unsafe_code)] // SAFETY: stated at the calls.
pub fn hand_keys(window: isize) -> bool {
    use windows::Win32::{
        Foundation::HWND,
        System::Threading::{AttachThreadInput, GetCurrentThreadId},
        UI::Input::KeyboardAndMouse::SetFocus,
    };
    let hwnd = HWND(window as *mut _);
    let theirs = thread_of(window);
    if theirs == 0 {
        return false;
    }
    let ours = unsafe { GetCurrentThreadId() };
    if ours == theirs {
        // The window is on this thread's own queue: no join, just the focus.
        // SAFETY: a live HWND of this thread; the return value is read by
        // `keys_held`, which is the only honest witness here.
        unsafe {
            let _ = SetFocus(Some(hwnd));
        }
    } else {
        // SAFETY: joining and leaving the same pair of threads, with one
        // `SetFocus` between, is the documented cross-thread focus pattern; a
        // join that fails answers false and hands nothing, harmlessly.
        let joined = unsafe { AttachThreadInput(ours, theirs, true) }.as_bool();
        if joined {
            unsafe {
                let _ = SetFocus(Some(hwnd));
                let _ = AttachThreadInput(ours, theirs, false);
            }
        }
    }
    keys_held(window)
}

/// No such arrangement off Windows, in both safe directions: nothing claims
/// the keyboard, so nothing is handed it, and every window keeps whatever
/// focus platform and host make for it anyway.
#[cfg(not(windows))]
pub fn claim_keys(_window: isize) -> bool {
    false
}

#[cfg(not(windows))]
pub fn takes_keys(_window: isize) -> bool {
    false
}

#[cfg(not(windows))]
pub fn keys_held(_window: isize) -> bool {
    false
}

#[cfg(not(windows))]
pub fn hand_keys(_window: isize) -> bool {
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

    #[test]
    fn a_window_that_offered_nothing_has_nothing_to_take() {
        // The caption half, same witness: nothing was offered, so a host takes
        // nothing, the editor's news reads untaken, and an offer to a window
        // that does not exist fails instead of sticking a mark somewhere.
        assert_eq!(title_mark(1), None);
        assert_eq!(take_title(1), None);
        assert!(!title_taken(1));
        assert!(!offer_title(1, "Nice Echo - live"));
    }

    #[test]
    fn a_window_this_process_never_made_holds_no_keys() {
        // The keyboard half, same witness: an absent window is unmarked, holds
        // no focus anyone could read, cannot be handed one, and takes no claim
        // — every answer false, none of them a crash.
        assert!(!takes_keys(1));
        assert!(!keys_held(1));
        assert!(!hand_keys(1));
        assert!(!claim_keys(1));
    }
}
