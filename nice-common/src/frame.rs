//! The arrangements between a hosted editor and the frame its host built
//! above it, all of them in the shape they share: the editor marks its own
//! child window with a window property a host of this family knows to read,
//! and the host answers in that same mark or by acting on it. A third-party
//! window carries no mark and keeps whatever its toolkit and host do by
//! default; our editor in a foreign host leaves marks nobody reads, which
//! costs nothing.
//!
//! - *Pacing*: an owner [`claim_pacing`]s that it drives its own paint, and
//!   a host offering a forced-paint service [`paced_by_owner`]s before
//!   pumping, so a self-pacing editor is never drawn twice per frame.
//! - *Caption*: an editor [`offer_title`]s the words it wants worn above the
//!   editor — a child window has no caption of its own — and a host
//!   [`take_title`]s them onto the frame it built, which is how
//!   [`title_taken`] can tell the panel to stop printing the news inside
//!   itself.
//! - *Keyboard*: mouse needs no arrangement, but keys go to the *focused*
//!   window and a click focuses the frame, so an editor [`claim_keys`]s its
//!   own window and a host [`hand_keys`] the focus over while it holds it,
//!   whereupon `WM_KEYDOWN` and `WM_CHAR` arrive at the editor's own window
//!   procedure — which is where a panel was listening all along.
//! - *Beat*: an editor hosted by a host that paints its windows off the
//!   display's own beat must not also run baseview's 15 ms redraw timer, or
//!   the two clocks fight and either can starve the other. Such a host
//!   [`host_paces`] the child window when it attaches it, and the panel
//!   reads [`host_paced`] at the end of its draw to decide whether to ask
//!   baseview for the next frame: the host's poke invalidates and paints
//!   the child itself, in the host's message loop, once per displayed
//!   frame. A host that stamps nothing (every third-party DAW) leaves the
//!   panel its timer, exactly as before the arrangement existed.
//! - *Park*: the beat can stand down for a while. An operator dragging a
//!   frame by its title bar moves a window whose content is not changing,
//!   and a forced `WM_PAINT` delivered inside the window manager's modal
//!   drag loop takes that thread from the drag — so a host [`park_paint`]s
//!   its editor's child for the length of a move, and [`unpark_paint`]s it
//!   when the client starts moving (a resize wants its paints) or the drag
//!   ends. A forced-paint service reads [`paint_parked`] and sleeps while
//!   the mark stands.
//! - *Pulse*: a host that paints its children inline, poke by poke, on its
//!   own display's beat [`note_poke`]s the child with the tick of each poke,
//!   and a forced-paint service reads [`last_poke_ms`] and stands down
//!   while the age stays small — one drummer per child, whichever loop is
//!   actually answering for it. A host whose loop goes quiet ages out of
//!   the threshold and the service returns, which is what the service is
//!   for.
//! - *Meter*: the same beat answers back. A poked panel times its own frame
//!   — the one frame whose cost a host cannot time honestly from outside,
//!   because a submit that waits on the GPU waits behind whoever submitted
//!   last — and [`report_paint`]s the microseconds to the child via
//!   [`last_paint`], which the host reads after its poke. Those microseconds
//!   are what the panel *drew*: the engine's CPU time from after its surface
//!   acquire to its command submission, the swap chain's waits excluded —
//!   those are the driver admitting a frame, the host's beat paying for the
//!   display rather than this panel drawing — and a frame skipped before it
//!   submitted reports zero rather than repeating its predecessor. A panel
//!   that predates the arrangement answers nothing, and the host measures
//!   its own dispatch instead: the older, rougher number.
//!
//! Windows keeps these agreements in window properties and thread input
//! queues; macOS keeps the caption half in associated objects on the
//! editor's own view, where a window has no text to carry it; everywhere
//! else every function answers the quiet way, which is the safe direction
//! for both halves. Both halves of every arrangement
//! live in this crate because both the host and every plugin already depend
//! on it — the same reason the undo stack does.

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

/// The window property by which a host says "I drive this window's paint".
///
/// The mirror of [`claim_pacing`], and read by the opposite half: there the
/// editor marks itself for hosts offering a forced-paint service; here the
/// host marks the child, and the *editor* reads the mark to decide whether
/// to keep baseview's own redraw timer alive. A window carrying no mark —
/// every third-party window, and every Nice panel in a DAW that knows
/// nothing of this — keeps the timer, which is the safe direction: worst
/// case a frame is asked for that a poke would have asked for too, and the
/// update regions coalesce into one paint.
#[cfg(windows)]
const BEAT: windows::core::PCWSTR = windows::core::w!("NiceHostPaced");

/// Mark `window` (an HWND as an integer) as one this host will paint, and
/// report whether the mark stuck. The host calls it when it attaches the
/// child — before the window has drawn once, so the panel's very first
/// frame knows whose beat it is on.
#[cfg(windows)]
#[allow(unsafe_code)] // SAFETY: stated at the call.
pub fn host_paces(window: isize) -> bool {
    use windows::Win32::{Foundation::HANDLE, UI::WindowsAndMessaging::SetPropW};
    // SAFETY: the property is a non-null sentinel on a window of this
    // process; the handle is never dereferenced — only its being non-null
    // is read back by [`host_paced`].
    unsafe {
        SetPropW(
            windows::Win32::Foundation::HWND(window as *mut _),
            BEAT,
            Some(HANDLE(std::ptr::without_provenance_mut(1))),
        )
    }
    .is_ok()
}

/// Whether [`host_paces`] marked `window`. A panel asks this at the end of
/// its draw: answered true it must not ask baseview for the next frame,
/// because the host's poke will deliver it; answered false (every foreign
/// host, every platform without the mark) it asks on, as it always did.
#[cfg(windows)]
#[allow(unsafe_code)] // SAFETY: stated at the call.
pub fn host_paced(window: isize) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::GetPropW;
    // SAFETY: reading a named property cannot fail to be safe; a window
    // without the mark answers with a null handle.
    unsafe { !GetPropW(windows::Win32::Foundation::HWND(window as *mut _), BEAT).is_invalid() }
}

#[cfg(not(windows))]
pub fn host_paces(_window: isize) -> bool {
    false
}

#[cfg(not(windows))]
pub fn host_paced(_window: isize) -> bool {
    false
}

/// The window property by which a host says "this window's paint is parked;
/// do not force a frame until I say otherwise". Where [`BEAT`] names whose
/// clock drives the paint, this one stops that clock for a while: a frame
/// whose operator is dragging it by the title bar is not a window whose
/// content is changing, and a forced `WM_PAINT` delivered while the window
/// manager runs its modal drag loop on the owner's thread takes the thread
/// from the drag — editors animating inside a dragged frame are what made
/// moving a card window sluggish. The host parks its editor's child when the
/// drag begins and unparks it the moment the client starts moving again (a
/// resize wants its paints) or the drag ends.
#[cfg(windows)]
const PARKED: windows::core::PCWSTR = windows::core::w!("NicePaintParked");

/// Mark `window` (an HWND as an integer) as one whose forced paints stand
/// down until [`unpark_paint`] says otherwise.
#[cfg(windows)]
#[allow(unsafe_code)] // SAFETY: stated at the call.
pub fn park_paint(window: isize) -> bool {
    use windows::Win32::{Foundation::HANDLE, UI::WindowsAndMessaging::SetPropW};
    // SAFETY: the property is a non-null sentinel on a window of this
    // process; the handle is never dereferenced — only its being non-null
    // is read back by [`paint_parked`].
    unsafe {
        SetPropW(
            windows::Win32::Foundation::HWND(window as *mut _),
            PARKED,
            Some(HANDLE(std::ptr::without_provenance_mut(1))),
        )
    }
    .is_ok()
}

/// Clear the mark [`park_paint`] set. Dropping a parked window without this
/// costs nothing it cannot live with — the property dies with the window —
/// but a seat that unparks on its way out is the one that never leaves an
/// editor standing silent.
#[cfg(windows)]
#[allow(unsafe_code)] // SAFETY: stated at the call.
pub fn unpark_paint(window: isize) -> bool {
    // SAFETY: removing a named property is safe whether or not it was set;
    // a window without the mark answers an error (the underlying call
    // returns null), which this reports as false.
    unsafe {
        windows::Win32::UI::WindowsAndMessaging::RemovePropW(
            windows::Win32::Foundation::HWND(window as *mut _),
            PARKED,
        )
        .is_ok()
    }
}

/// Whether [`park_paint`] marked `window` and [`unpark_paint`] has not
/// cleared it. A window nobody parked answers false, which is every
/// third-party editor and every platform without the arrangement: the pump
/// pumps, as it did before drags had a say.
#[cfg(windows)]
#[allow(unsafe_code)] // SAFETY: stated at the call.
pub fn paint_parked(window: isize) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::GetPropW;
    // SAFETY: reading a named property cannot fail to be safe; a window
    // without the mark answers with a null handle.
    unsafe { !GetPropW(windows::Win32::Foundation::HWND(window as *mut _), PARKED).is_invalid() }
}

#[cfg(not(windows))]
pub fn park_paint(_window: isize) -> bool {
    false
}

#[cfg(not(windows))]
pub fn unpark_paint(_window: isize) -> bool {
    false
}

#[cfg(not(windows))]
pub fn paint_parked(_window: isize) -> bool {
    false
}

/// The window property carrying when the host last ran this child's paint
/// itself, inline — the standalone's `poke`, which repaints every stamped
/// child on every frame of its own panel, the display's beat. A forced-paint
/// service reads [`last_poke_ms`] before forcing one of its own: a child
/// whose host poked it moments ago has a drummer already, and forcing a
/// second paint per displayed frame is how a nested rack came to read
/// **117.1 fps on a 60 Hz display** (`Late@110.52` beside it) while the
/// outer rack read 60 — the outer one carries the claim, the pump stands
/// down for it, and only the poked children were drawn twice per beat. The
/// mark is a timestamp, not a claim: a host whose loop has gone quiet —
/// someone is dragging a window, the panel behind the pokes has closed —
/// ages out of the service's threshold and the helper takes the child back,
/// which is exactly what the helper was built for. The tick is the poking
/// process's own monotonic millisecond clock — the helper a poke answers
/// for is a thread of the same process, started beside the editor it
/// watches, and no tick across a process boundary is ever compared.
#[cfg(windows)]
const POKED: windows::core::PCWSTR = windows::core::w!("NiceHostPoked");

/// Milliseconds since this process first stamped a poke — the clock both
/// halves of the pulse read, a `u64` that fits a window property's handle.
#[cfg(windows)]
fn poke_tick() -> u64 {
    use std::sync::OnceLock;
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_millis() as u64
}

/// Say that `window` (an HWND as an integer) was poked — painted inline by
/// its host — at this instant, worn as [`poke_tick`] so the helper thread
/// can weigh the age.
#[cfg(windows)]
#[allow(unsafe_code)] // SAFETY: stated at the call.
pub fn note_poke(window: isize) -> bool {
    use windows::Win32::{Foundation::HANDLE, UI::WindowsAndMessaging::SetPropW};
    // SAFETY: the handle wraps a tick count, never a pointer — `last_poke_ms`
    // reads the integer back and dereferences nothing. `+ 1` keeps even the
    // first millisecond of a process's pokes a non-null handle.
    unsafe {
        SetPropW(
            windows::Win32::Foundation::HWND(window as *mut _),
            POKED,
            Some(HANDLE(std::ptr::without_provenance_mut(
                poke_tick().saturating_add(1) as usize,
            ))),
        )
    }
    .is_ok()
}

/// Milliseconds since [`note_poke`] last marked `window`, or `None` when no
/// host has ever poked it — a foreign window, a DAW's child no one paints
/// inline, a platform without the arrangement. Those answer `None` and keep
/// whatever forced paints their host offers, as they did before the
/// arrangement existed.
#[cfg(windows)]
#[allow(unsafe_code)] // SAFETY: stated at the call.
pub fn last_poke_ms(window: isize) -> Option<u64> {
    use windows::Win32::UI::WindowsAndMessaging::GetPropW;
    // SAFETY: reading a named property cannot fail to be safe; a window
    // without a stamp answers with a null handle, and the tick inside a
    // stamped one is never dereferenced.
    let handle = unsafe { GetPropW(windows::Win32::Foundation::HWND(window as *mut _), POKED) };
    (handle.0 as usize)
        .checked_sub(1)
        .map(|tick| poke_tick().saturating_sub(tick as u64))
}

#[cfg(not(windows))]
pub fn note_poke(_window: isize) -> bool {
    false
}

#[cfg(not(windows))]
pub fn last_poke_ms(_window: isize) -> Option<u64> {
    None
}

/// The window property carrying the cost of the panel's last painted frame,
/// in microseconds, from the panel that painted it to the host that asked.
/// Companion to [`BEAT`], and the answer the mark earns: a host cannot time
/// a hosted paint honestly from outside, because the poke's wall clock also
/// swallows the wake-up of the panel's thread and, worse, whatever wait the
/// panel's submit pays behind other devices' queued GPU work — a cost that
/// then follows the panel's *position in the plan*, not its own drawing.
/// Only the painting thread knows where its own drawing begins and ends —
/// and it is the drawing that is reported, from after the surface acquire
/// to the command submission, so the driver's waits bracketing that span
/// stay with the host's beat meter, which is what already pays for them.
#[cfg(windows)]
const PAINT: windows::core::PCWSTR = windows::core::w!("NicePaintUs");

/// Report from the panel's side: `window` (its child HWND as an integer)
/// just painted a frame whose drawing cost `microseconds` of its thread —
/// the engine's span from after the surface acquire to the command
/// submission, the swap chain's waits excluded, and zero for a frame
/// skipped before it submitted. The value is worn as `microseconds + 1` — a
/// zero-cost frame is possible at these resolutions, and a null property
/// handle means *no report at all*, the answer a panel predating this
/// arrangement gives.
#[cfg(windows)]
#[allow(unsafe_code)] // SAFETY: stated at the call.
pub fn report_paint(window: isize, microseconds: u64) -> bool {
    use windows::Win32::{Foundation::HANDLE, UI::WindowsAndMessaging::SetPropW};
    // SAFETY: the handle wraps an integer, never a pointer — [`last_paint`]
    // reads the integer back and dereferences nothing. `+ 1` keeps even a
    // zero-cost report a non-null handle.
    unsafe {
        SetPropW(
            windows::Win32::Foundation::HWND(window as *mut _),
            PAINT,
            Some(HANDLE(std::ptr::without_provenance_mut(
                microseconds.saturating_add(1) as usize,
            ))),
        )
    }
    .is_ok()
}

/// What [`report_paint`] last said about `window`'s most recent frame, or
/// `None` when no panel has reported one — a foreign window, or a plugin
/// built before the arrangement. A host reads this right after a poke:
/// the paint ran synchronously inside it, on the panel's thread, so a
/// report of a fresh frame is certain for a reporting panel and the value
/// is exactly that frame's cost.
#[cfg(windows)]
#[allow(unsafe_code)] // SAFETY: stated at the call.
pub fn last_paint(window: isize) -> Option<u64> {
    use windows::Win32::UI::WindowsAndMessaging::GetPropW;
    // SAFETY: reading a named property cannot fail to be safe; a window
    // without a report answers with a null handle, and the integer inside
    // a reported handle is never dereferenced.
    let handle = unsafe { GetPropW(windows::Win32::Foundation::HWND(window as *mut _), PAINT) };
    (handle.0 as usize).checked_sub(1).map(|us| us as u64)
}

#[cfg(not(windows))]
pub fn report_paint(_window: isize, _microseconds: u64) -> bool {
    false
}

#[cfg(not(windows))]
pub fn last_paint(_window: isize) -> Option<u64> {
    None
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
    // the mark answers with a null handle, which is not a value this module ever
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
    // SAFETY: the property holds one of this module's own small sentinels, which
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
    // SAFETY: as for the offer — a sentinel of this module's own.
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

/// macOS keeps the same conversation on the editor's own view rather than a
/// window — a hosted editor there is a child `NSView`, with no window text to
/// write — so `window` is an `NSView` pointer on this platform, and the marks
/// are associated objects ([`macos_metal_view`]’s doors). The conversation is
/// the same in both shapes, because both halves still run on the thread that
/// owns the view: an editor's draw, and a rack's event loop.
#[cfg(target_os = "macos")]
pub fn offer_title(window: isize, caption: &str) -> bool {
    macos_metal_view::offer_title(window as *mut core::ffi::c_void, caption)
}

/// See [`offer_title`] for what `window` names on this platform.
#[cfg(target_os = "macos")]
pub fn take_title(window: isize) -> Option<String> {
    macos_metal_view::take_title(window as *mut core::ffi::c_void)
}

/// See [`offer_title`] for what `window` names on this platform.
#[cfg(target_os = "macos")]
pub fn title_taken(window: isize) -> bool {
    macos_metal_view::title_taken(window as *mut core::ffi::c_void)
}

/// Where an offer is planted, for a trace: the class chain from the named
/// view up to the window that holds it. An empty string where there is no
/// view to walk — Windows names whole windows, which need no address.
#[cfg(target_os = "macos")]
#[must_use]
pub fn ancestry_debug(window: isize) -> String {
    macos_metal_view::ancestry_debug(window as *mut core::ffi::c_void)
}

/// See [`ancestry_debug`].
#[cfg(not(target_os = "macos"))]
#[must_use]
pub fn ancestry_debug(_window: isize) -> String {
    String::new()
}

/// No such arrangement on platforms without a door for it, which is the safe
/// direction for both halves: nothing is offered, so nothing is taken, so
/// every Nice panel keeps its own line of news.
#[cfg(not(any(windows, target_os = "macos")))]
pub fn offer_title(_window: isize, _caption: &str) -> bool {
    false
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn take_title(_window: isize) -> Option<String> {
    None
}

#[cfg(not(any(windows, target_os = "macos")))]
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
/// existed, which is the honest default for third-party hosts.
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

    #[test]
    fn a_window_this_process_never_made_is_not_host_paced() {
        // The beat half, same witness: an absent window carries no mark, so a
        // host cannot put one there, and a panel asking where its next frame
        // comes from gets the honest false — keep baseview's timer, ask for
        // the frame the way a foreign host leaves you to.
        assert!(!host_paced(1));
        assert!(!host_paces(1));
        // And the meter half answers the same way: no report, no number —
        // the host's own dispatch timing stands in, as it did before the
        // arrangement existed.
        assert_eq!(last_paint(1), None);
        // The pulse too: an absent window has never been poked, and no host
        // can start stamping one it does not own.
        assert_eq!(last_poke_ms(1), None);
        assert!(!note_poke(1));
    }

    #[cfg(windows)]
    #[test]
    fn the_last_frame_report_survives_the_round_trip() {
        // Properties are per-process, so a true round trip needs a window of
        // ours. A message-only window answers: it exists fully without a
        // desktop, which is the whole reason it was invented — and on the
        // static class user32 registers for every process, this witness
        // needs no class registration and no module handle of its own.
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, HWND_MESSAGE, RemovePropW, WINDOW_EX_STYLE,
            WINDOW_STYLE,
        };
        #[allow(unsafe_code)] // SAFETY: one window made here, destroyed there.
        unsafe {
            let window = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                windows::core::w!("Static"),
                windows::core::w!("Nice meter witness"),
                WINDOW_STYLE::default(),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
            .expect("a message-only window needs no desktop");
            let hwnd = window.0 as isize;
            // An ordinary cost, a zero cost — which must not read as *no
            // report* — and the answer back on a window that reports nothing.
            assert!(report_paint(hwnd, 4211));
            assert_eq!(last_paint(hwnd), Some(4211));
            assert!(report_paint(hwnd, 0));
            assert_eq!(
                last_paint(hwnd),
                Some(0),
                "a frame that cost nothing still reports having cost nothing"
            );
            assert!(RemovePropW(window, PAINT).is_ok());
            assert_eq!(
                last_paint(hwnd),
                None,
                "and an unmarked window answers nothing"
            );
            let _ = DestroyWindow(window);
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_poked_window_answers_how_fresh_the_poke_is() {
        // The pulse, round-tripped on a message-only window: a host that
        // stamps its pokes is readable by a forced-paint service that lives
        // on another thread — that is who stands down on the age — and a
        // window nobody poked answers `None`, which is how a DAW's child and
        // a third-party editor keep the full pump.
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, HWND_MESSAGE, RemovePropW, WINDOW_EX_STYLE,
            WINDOW_STYLE,
        };
        #[allow(unsafe_code)] // SAFETY: one window made here, destroyed there.
        unsafe {
            let window = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                windows::core::w!("Static"),
                windows::core::w!("Nice pulse witness"),
                WINDOW_STYLE::default(),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
            .expect("a message-only window needs no desktop");
            let hwnd = window.0 as isize;
            assert_eq!(last_poke_ms(hwnd), None, "nobody has poked here yet");
            assert!(note_poke(hwnd));
            let age = last_poke_ms(hwnd).expect("the poke is stamped");
            assert!(age < 5, "a poke stamped now reads now: {age} ms");
            assert!(RemovePropW(window, POKED).is_ok());
            assert_eq!(
                last_poke_ms(hwnd),
                None,
                "and an unstamped window answers nothing"
            );
            let _ = DestroyWindow(window);
        }
    }
}
