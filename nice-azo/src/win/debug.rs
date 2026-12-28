//! The reader for the debug-monitor half of the driver's trace.
//!
//! [`crate::win::trace`] writes with `OutputDebugStringW`, and that goes nowhere at all unless some
//! process has registered itself as a debug monitor by making four named objects: the file mappings
//! `DBWIN_BUFFER2` (UTF-16 text) and `DBWIN_BUFFER` (ANSI), the semaphore `DBWIN_REQUEST` and the
//! event `DBWIN_READY`. DebugView makes them; so does this. The reason to carry a reader of our own
//! is that the sentences on that route are ours — every refusal this driver makes and every buffer
//! pair it cuts goes out through it — and a user told "OBS cannot open this device" has otherwise no
//! way to show what the driver actually said.
//!
//! The protocol is a token passed from writer to monitor, and the type of the object carrying it is
//! the whole design:
//!
//! ```text
//!   writer (kernel32, on behalf of OutputDebugString)     monitor (this file)
//!   --------------------------------------------------    ------------------------------
//!   WaitForSingleObject(DBWIN_REQUEST)   take the token   created with initial count 1
//!   write pid + text into both buffers
//!   SetEvent(DBWIN_READY)                announce         WaitForSingleObject(DBWIN_READY)
//!   return — still holding the token                      read the buffer that has text
//!                                                         ReleaseSemaphore(DBWIN_REQUEST)
//! ```
//!
//! The writer does not wait for an acknowledgement, so it does not block on *this* line: it blocks
//! on the token, which the previous line is still holding until the monitor reads it. The hazard
//! that leaves is real and worth knowing before `trace` is left running somewhere — a monitor that
//! registers the names and then stops reading does not merely miss lines, it parks the second
//! writer of every pair in the session inside `OutputDebugString`. That is the reason this reader
//! never stops to do anything between a wait and a release, and the reason the driver traces at
//! `createBuffers`, `start` and refusals and never inside a callback: a stall on the audio thread
//! would be heard.
//!
//! Two things this file got wrong once, both of which look like a session that does not log rather
//! than like a monitor built wrong, and both of which `tests/debug.rs` is shaped to catch:
//!
//! * `DBWIN_REQUEST` is a *semaphore*, and made as an event it starts unsignalled — every writer's
//!   first wait then fails inside its own timeout, `OutputDebugString` concludes there is no monitor,
//!   and the line is dropped. All four names still exist and still appear in a handle listing.
//! * the namespace matters as much as the type. See [`Listener::open`].
//!
//! And a third thing, which this file does not get wrong and still has to say: on the machine this
//! was measured on (10.0.26300, one session, every writer at medium IL) the route carried nothing for
//! any monitor, including this one. Four shapes were tried, and `tests/debug.rs` passed all the while
//! because it *is* the writer half of the protocol rather than a claim about kernel32:
//!
//! | monitor | namespace | writer | line arrived |
//! |---|---|---|---|
//! | this binary, elevated | global | PowerShell in the same session | no |
//! | this binary, elevated | global | a fresh process, filter off | no |
//! | this binary, medium IL | session | a long-lived process | no |
//! | this binary, medium IL | session | a fresh process whose first act is the write | no |
//!
//! Elevation turns out to hurt as well as fail: a medium-IL process could open a High-IL monitor's
//! `Global\DBWIN_READY` and `Global\DBWIN_BUFFER2` but was refused on `Global\DBWIN_REQUEST`
//! (`ERROR_ACCESS_DENIED`), so an un-elevated writer cannot take the token from an elevated monitor at
//! all. Whether that is this build, this machine's security policy, or something about how these
//! objects were created is not established by the table — what is established is that a driver whose
//! only trace is `OutputDebugString` cannot be debugged on this machine, which is why
//! [`crate::win::trace`] also writes to [`crate::log`] and why `nice-azo-ctl log` reads that back.
//! Treat this route as a bonus that works on some machines, and the file as the one that is there.

#![allow(unsafe_code, reason = "four named objects another process writes into")]

use std::time::Duration;
use windows::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
use windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, PAGE_READWRITE,
    UnmapViewOfFile,
};
use windows::Win32::System::Threading::{
    CreateEventW, CreateSemaphoreW, ReleaseSemaphore, WaitForSingleObject,
};
use windows::core::PCWSTR;

/// Bytes each buffer is made with. `OutputDebugString` truncates its own line to the buffer it was
/// given, so this reader never needs to know a length and never runs past one.
const BUFFER_BYTES: usize = 4096;
/// The process id that occupies the first word of a buffer, which is how a monitor tells which of
/// the session's programs is talking.
const HEADER_BYTES: usize = 4;

/// One line off the route, with the pid that wrote it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub pid: u32,
    pub text: String,
}

/// A debug monitor: the four named objects, their two views, and a `next` that waits.
pub struct Listener {
    namespace: &'static str,
    wide: HANDLE,
    ansi: HANDLE,
    /// The token every writer must hold to write, and must be given back before it returns.
    request: HANDLE,
    /// Signalled by a writer to say the buffers now hold a line.
    ready: HANDLE,
    wide_view: *mut u8,
    ansi_view: *mut u8,
}

impl Listener {
    /// Makes the four objects and maps both buffers, in the widest namespace this process is allowed
    /// to create them in; [`Listener::namespace`] says which one that was.
    ///
    /// Global first, because on the build this was measured on nothing else is listening material.
    /// A `OutputDebugStringW` call from a plain process created none of the four names in its own
    /// session's namespace, and a monitor that had made all four by hand saw no signal from a
    /// same-session writer — so a session-local registration is at best a fallback. The global
    /// attempt normally fails for an unprivileged process, because a section in `Global\` needs
    /// `SeCreateGlobalPrivilege`: that is the reason DebugView's "Capture Global Win32" asks for an
    /// elevated prompt, and it is why `nice-azo-ctl trace` says out loud which namespace it got,
    /// rather than letting an empty window be read as a driver that says nothing.
    ///
    /// Registering twice is otherwise normal — DebugView and this can both be running, and a named
    /// object that exists hands back the one that exists — so there is no "already listening" case
    /// to report, and nothing to clean up after a crash: these objects live only while a handle does.
    pub fn open() -> Result<Self, String> {
        let mut refused = Vec::new();
        for prefix in ["Global\\", ""] {
            match register(prefix) {
                Ok(listener) => return Ok(listener),
                Err(e) => refused.push(format!("{}: {e}", where_about(prefix))),
            }
        }
        Err(refused.join(", and "))
    }

    /// `global` or `session`: whose writers this can see. The choice is made by what this process is
    /// allowed to create, not by anything the caller asked for, which is why it is a question to ask
    /// after `open` rather than an option to pass to it.
    pub fn namespace(&self) -> &'static str {
        self.namespace
    }

    /// The next line, waiting up to `wait` for one. `None` means nobody wrote anything in that
    /// time, which is the ordinary answer for a session with no driver being loaded in it.
    ///
    /// Whatever it finds, the token goes back before it returns: holding it past a read is what
    /// parks a writer forever.
    pub fn next(&self, wait: Duration) -> Option<Line> {
        let ms = u32::try_from(wait.as_millis()).unwrap_or(u32::MAX);
        if unsafe {
            // SAFETY: `ready` is the event this type made and has not closed.
            WaitForSingleObject(self.ready, ms)
        } != WAIT_OBJECT_0
        {
            return None;
        }
        let line = self.read();
        unsafe {
            // SAFETY: `request` is this type's semaphore, made with a maximum count of one and
            // taken by exactly one writer since it was last released, so releasing one is the
            // documented state and never exceeds that maximum.
            let _ = ReleaseSemaphore(self.request, 1, None);
        }
        line
    }

    /// Both buffers, wide first: a UTF-16 writer leaves the ANSI one alone and the other way round,
    /// so the buffer with text in it is the one that was written. Each line is cleared as it is
    /// read, which is safe to do because the writer that put it there holds the token and cannot
    /// take it again until `next` has returned.
    fn read(&self) -> Option<Line> {
        let (wide, ansi) = (
            self.take(self.wide_view, true),
            self.take(self.ansi_view, false),
        );
        wide.or(ansi)
    }

    fn take(&self, view: *mut u8, wide: bool) -> Option<Line> {
        let bytes = unsafe {
            // SAFETY: the view was mapped `BUFFER_BYTES` long and outlives this borrow.
            std::slice::from_raw_parts(view, BUFFER_BYTES)
        };
        let pid = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        let body = &bytes[HEADER_BYTES..];
        let text = if wide {
            let units: Vec<u16> = body
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                .collect();
            let end = units
                .iter()
                .position(|unit| *unit == 0)
                .unwrap_or(units.len());
            String::from_utf16_lossy(&units[..end])
        } else {
            let end = body
                .iter()
                .position(|byte| *byte == 0)
                .unwrap_or(body.len());
            String::from_utf8_lossy(&body[..end]).into_owned()
        };
        if text.trim().is_empty() {
            return None;
        }
        unsafe {
            // SAFETY: two bytes — one for the ANSI buffer — inside a `BUFFER_BYTES` view, and no
            // writer is in it because it is waiting for the token this function's caller holds.
            if wide {
                std::ptr::write_unaligned(view.add(HEADER_BYTES) as *mut u16, 0);
            } else {
                std::ptr::write_unaligned(view.add(HEADER_BYTES), 0);
            }
        }
        Some(Line {
            pid,
            text: text.trim_end_matches(['\r', '\n']).to_string(),
        })
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        unsafe {
            // SAFETY: each view came from `MapViewOfFile` on the handle beside it, in that order,
            // and this runs once per listener.
            let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                Value: self.wide_view.cast(),
            });
            let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                Value: self.ansi_view.cast(),
            });
            for handle in [self.wide, self.ansi, self.request, self.ready] {
                let _ = CloseHandle(handle);
            }
        }
    }
}

/// Makes one namespace's monitor: every handle before either view, in one list, because the error
/// paths below have to put back everything made above them and one place that does it is easier to
/// trust than six.
fn register(prefix: &str) -> Result<Listener, String> {
    let mut made: Vec<HANDLE> = Vec::with_capacity(4);
    let refuse = |what: String, made: &mut Vec<HANDLE>| -> String {
        release(made);
        what
    };
    for name in ["DBWIN_BUFFER2", "DBWIN_BUFFER"] {
        match mapping(&format!("{prefix}{name}")) {
            Ok(handle) => made.push(handle),
            Err(e) => return Err(refuse(format!("{name} was refused: {e}"), &mut made)),
        }
    }
    // The order here is the order the names matter in: a semaphore holding the token, and an event
    // nobody has signalled.
    match semaphore(&format!("{prefix}DBWIN_REQUEST")) {
        Ok(handle) => made.push(handle),
        Err(e) => return Err(refuse(format!("DBWIN_REQUEST was refused: {e}"), &mut made)),
    }
    match event(&format!("{prefix}DBWIN_READY")) {
        Ok(handle) => made.push(handle),
        Err(e) => return Err(refuse(format!("DBWIN_READY was refused: {e}"), &mut made)),
    }
    let [wide, ansi, request, ready] = [made[0], made[1], made[2], made[3]];
    let mut views: Vec<*mut u8> = Vec::with_capacity(2);
    for (label, handle) in [("wide", wide), ("ansi", ansi)] {
        match view(handle) {
            Ok(pointer) => views.push(pointer),
            Err(e) => {
                for pointer in views {
                    unsafe {
                        // SAFETY: each of these came from `MapViewOfFile` on a handle in `made`,
                        // which is closed just below.
                        let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                            Value: pointer.cast(),
                        });
                    }
                }
                return Err(refuse(
                    format!("the {label} buffer of the debug route would not map: {e}"),
                    &mut made,
                ));
            }
        }
    }
    let [wide_view, ansi_view] = [views[0], views[1]];
    Ok(Listener {
        namespace: where_about(prefix),
        wide,
        ansi,
        request,
        ready,
        wide_view,
        ansi_view,
    })
}

/// What to call a namespace in a sentence, given the prefix its names carry.
const fn where_about(prefix: &str) -> &'static str {
    if prefix.is_empty() {
        "session"
    } else {
        "global"
    }
}

/// Closes and forgets the handles built so far, which is everything a half-made listener owns: the
/// kernel drops the objects themselves when the last handle to them in the session goes.
fn release(made: &mut Vec<HANDLE>) {
    unsafe {
        // SAFETY: these are handles this module made and maps nothing against any more.
        for handle in made.drain(..) {
            let _ = CloseHandle(handle);
        }
    }
}

/// The UTF-16 name `CreateFileMappingW` and friends take, NUL-terminated and alive for the call.
/// Built rather than written with `w!` because the name is assembled from a prefix.
fn wide(name: &str) -> Vec<u16> {
    name.encode_utf16().chain(std::iter::once(0)).collect()
}

fn mapping(name: &str) -> windows::core::Result<HANDLE> {
    let named = wide(name);
    unsafe {
        // SAFETY: `named` outlives the call, and a page-file-backed mapping
        // (`INVALID_HANDLE_VALUE`) with a size and a name is the documented way to share anonymous
        // memory. Read-write because the *writer* writes and this reader clears the line it read.
        CreateFileMappingW(
            INVALID_HANDLE_VALUE,
            None,
            PAGE_READWRITE,
            0,
            BUFFER_BYTES as u32,
            PCWSTR(named.as_ptr()),
        )
    }
}

/// The token every writer takes before it writes. Initial count one: the first writer to arrive must
/// find it available, and the maximum is one because one line at a time is what two 4 KB buffers can
/// carry.
fn semaphore(name: &str) -> windows::core::Result<HANDLE> {
    let named = wide(name);
    unsafe {
        // SAFETY: `named` outlives the call; the counts are described above; no security
        // descriptor, and the name is in the namespace `nice-azo-ctl trace` chose, which is where
        // `OutputDebugString` looks.
        CreateSemaphoreW(None, 1, 1, PCWSTR(named.as_ptr()))
    }
}

fn event(name: &str) -> windows::core::Result<HANDLE> {
    let named = wide(name);
    unsafe {
        // SAFETY: `named` outlives the call. An auto-reset event with no initial state and no
        // security descriptor, named in the namespace this monitor registered in, which is where
        // `OutputDebugString` makes its announcement.
        CreateEventW(None, false, false, PCWSTR(named.as_ptr()))
    }
}

fn view(handle: HANDLE) -> Result<*mut u8, String> {
    let mapped = unsafe {
        // SAFETY: a live handle made in this module, and the whole object.
        MapViewOfFile(handle, FILE_MAP_WRITE, 0, 0, BUFFER_BYTES)
    };
    if mapped.Value.is_null() {
        // The win32 error behind a null pointer, in words: this is the call that fails when the
        // object another monitor made is smaller than the one this one asked for.
        Err(format!("{}", std::io::Error::last_os_error()))
    } else {
        Ok(mapped.Value.cast())
    }
}
