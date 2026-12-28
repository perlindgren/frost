//! The Windows half: the page every process maps, the clock that stands in for a
//! crystal, the trace route, the registration.
//!
//! Kept in one place so the question "how much of this crate is Windows" has one answer,
//! and so the portable modules above can be built and tested where no ASIO host exists.

#![allow(
    unsafe_code,
    reason = "the trace call is the one here; the submodules say their own"
)]

pub mod clock;
pub mod debug;
pub mod object;
pub mod register;
pub mod section;

use windows::Win32::System::Diagnostics::Debug::OutputDebugStringW;
use windows::core::PCWSTR;

/// One sentence, sent down both channels a driver has.
///
/// [`OutputDebugStringW`] costs nothing when nobody is listening and reaches WinDbg and DebugView
/// without a config file, which is why it is the first channel. It is not sufficient on its own:
/// on the build this was measured on (10.0.26300), a monitor that registered the four `DBWIN_*`
/// names caught nothing in either namespace, so a host that refuses to open the device leaves no
/// trace at all — see [`crate::win::debug`] for the measurements. So every line also goes to
/// [`crate::log`], a file whose path only the user may name.
///
/// Deliberately not used per block: a driver that logs in a callback is a driver that is
/// measuring its own jitter.
pub fn trace(message: &str) {
    let wide: Vec<u16> = message.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: `wide` is NUL-terminated UTF-16 and lives until the call returns.
    unsafe { OutputDebugStringW(PCWSTR(wide.as_ptr())) };
    crate::log::line(message);
}
