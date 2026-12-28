//! The trace channel this crate owns outright.
//!
//! [`crate::win::trace`] writes with `OutputDebugStringW`, which is the right channel for a driver
//! and, on the build this was measured on, an inert one: a monitor registering the four `DBWIN_*`
//! names caught nothing in either namespace — see `win::debug`, where that is written up with the
//! measurements. That leaves a driver whose most useful sentences — what a host named in
//! `createBuffers`, and which refusal came back — unreachable exactly when a host will not open the
//! device. So there is a second channel here, deliberately boring: one line appended to a file.
//!
//! Three rules keep it from becoming a liability:
//!
//! * **the user names the file, never this crate.** The path comes from `NICE_AZO_TRACE` and nothing
//!   happens at all when that variable is unset, so a DLL loaded into somebody else's process does
//!   not decide where that person's data goes. `setx NICE_AZO_TRACE <path>` and restart the host, and
//!   the host's driver instance writes there; unset it with `Set-ItemProperty`/`reg delete` or set it
//!   empty, and the channel closes.
//! * **nothing in the audio path calls it.** Every call site is `createBuffers`, `start`, the
//!   guarded panic, or a refusal — all of which happen a handful of times per stream. Opening a file
//!   per line is affordable there and unthinkable in a callback, and the absence of a callback call
//!   site is the invariant, not the speed of the write.
//! * **it is append, and it is allowed to fail quietly.** Two hosts writing to one path must not
//!   truncate each other, so the file is opened for append and each line goes out in one write. A
//!   path that will not open drops the line: there is nowhere to report the failure of a debug
//!   channel from inside a host that is already failing.

#![allow(
    unsafe_code,
    reason = "the one unsafe call is reading this machine's wall clock to stamp a line"
)]

use std::io::Write;

/// The environment variable whose value is the path to append to. Unset, or blank, means the
/// channel is off — which is the state a driver should be in by default.
pub const PATH_ENV: &str = "NICE_AZO_TRACE";

/// Appends one stamped line, if the user turned this channel on. See the module docs for why the
/// failure to write is not reported.
pub fn line(text: &str) {
    let Ok(path) = std::env::var(PATH_ENV) else {
        return;
    };
    if path.trim().is_empty() {
        return;
    }
    let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    else {
        return;
    };
    // One `writeln` rather than three writes: `append` opens with `FILE_APPEND_DATA`, which is what
    // keeps a second host's line from landing in the middle of this one's.
    let _ = writeln!(file, "{}  pid {:>6}  {text}", stamp(), std::process::id());
}

/// Local wall clock to the millisecond, because the thing this gets read against is a host's own
/// log, which is local. A bare epoch count would be exact and useless.
fn stamp() -> String {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::SYSTEMTIME;
        use windows::Win32::System::SystemInformation::GetLocalTime;
        // Safe in these bindings: no arguments, no buffers, the returned value is the only thing it
        // writes.
        let SYSTEMTIME {
            wYear,
            wMonth,
            wDay,
            wHour,
            wMinute,
            wSecond,
            wMilliseconds,
            ..
        } = unsafe {
            // SAFETY: a call with no arguments and no buffers; the returned value is the only thing
            // it writes.
            GetLocalTime()
        };
        format!(
            "{wYear:04}-{wMonth:02}-{wDay:02} {wHour:02}:{wMinute:02}:{wSecond:02}.{wMilliseconds:03}"
        )
    }
    #[cfg(not(windows))]
    {
        // The portable answer, which no executable target in this workspace uses: seconds since the
        // epoch, exact enough to order two lines and nothing more.
        let since = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        format!("t={} ms", since.as_millis())
    }
}
