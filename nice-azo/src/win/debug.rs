//! The reader for the one log route a driver has.
//!
//! [`crate::win::trace`] writes with `OutputDebugStringW`, and that goes nowhere at all unless some
//! process in the session has registered itself as the session's debug monitor by making three
//! named objects: the file mappings `DBWIN_BUFFER2` (UTF-16 text) and `DBWIN_BUFFER` (ANSI), and the
//! events `DBWIN_REQUEST` and `DBWIN_READY`. DebugView makes them; so does this. The reason to carry
//! a reader of our own is that the sentences on that route are ours — every refusal this driver
//! makes and every buffer pair it cuts goes out through it — and a user told "OBS cannot open this
//! device" has otherwise no way to show what the driver actually said.
//!
//! Two limits, stated before somebody looks for them:
//!
//! * it reads the whole session, not this device, because that is what the route is. `--grep` is
//!   the filter, and it defaults to this driver's own name.
//! * `OutputDebugString` blocks the writing thread until the monitor signals `DBWIN_READY`, so a
//!   slow monitor slows the host it is watching. That is why the driver traces at `createBuffers`,
//!   `start` and refusals and never inside a callback: the cost stays out of the audio path, where
//!   a stall would be heard.

#![allow(unsafe_code, reason = "four named objects another process writes into")]

use std::time::Duration;
use windows::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
use windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, PAGE_READWRITE,
    UnmapViewOfFile,
};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject};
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

/// The session's debug monitor: the four named objects, their two views, and a `next` that waits.
pub struct Listener {
    wide: HANDLE,
    ansi: HANDLE,
    request: HANDLE,
    ready: HANDLE,
    wide_view: *mut u8,
    ansi_view: *mut u8,
}

impl Listener {
    /// Makes the four objects and maps both buffers. Registering twice in one session is normal —
    /// DebugView and this can both be running, and a mapping or an event with a name that is taken
    /// hands back the object that already exists — so there is no "already listening" case to
    /// report, and none to clean up after a crash: the objects live only while a handle does.
    pub fn open() -> Result<Self, String> {
        // Every handle before either view, in one list, because the error paths below have to put
        // back everything made above them and one place that does it is easier to trust than six.
        let mut made: Vec<HANDLE> = Vec::with_capacity(4);
        let refuse = |name: &str, error: windows::core::Error, made: &mut Vec<HANDLE>| -> String {
            release(made);
            format!("{name} was refused: {error}")
        };
        for name in ["DBWIN_BUFFER2", "DBWIN_BUFFER"] {
            match mapping(name) {
                Ok(handle) => made.push(handle),
                Err(e) => return Err(refuse(name, e, &mut made)),
            }
        }
        for name in ["DBWIN_REQUEST", "DBWIN_READY"] {
            match event(name) {
                Ok(handle) => made.push(handle),
                Err(e) => return Err(refuse(name, e, &mut made)),
            }
        }
        let [wide, ansi, request, ready] = [made[0], made[1], made[2], made[3]];
        let mut views: Vec<*mut u8> = Vec::with_capacity(2);
        for (label, handle) in [("wide", wide), ("ansi", ansi)] {
            match view(handle) {
                Ok(pointer) => views.push(pointer),
                Err(e) => {
                    for pointer in views {
                        unsafe {
                            // SAFETY: each of these came from `MapViewOfFile` on a handle in
                            // `made`, which is closed just below.
                            let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                                Value: pointer.cast(),
                            });
                        }
                    }
                    release(&mut made);
                    return Err(format!(
                        "the {label} buffer of the debug route would not map: {e}"
                    ));
                }
            }
        }
        let [wide_view, ansi_view] = [views[0], views[1]];
        Ok(Self {
            wide,
            ansi,
            request,
            ready,
            wide_view,
            ansi_view,
        })
    }

    /// The next line, waiting up to `wait` for one. `None` means nobody wrote anything in that
    /// time, which is the ordinary answer for a session with no driver being loaded in it.
    pub fn next(&self, wait: Duration) -> Option<Line> {
        let ms = u32::try_from(wait.as_millis()).unwrap_or(u32::MAX);
        if unsafe {
            // SAFETY: `request` is the event this type made and has not closed.
            WaitForSingleObject(self.request, ms)
        } != WAIT_OBJECT_0
        {
            return None;
        }
        let line = self.read();
        unsafe {
            // SAFETY: `ready` is this type's event, and a writer is parked inside
            // `OutputDebugString` until this hands it back.
            let _ = SetEvent(self.ready);
        }
        line
    }

    /// Both buffers, wide first: a UTF-16 writer leaves the ANSI one alone and the other way round,
    /// so the buffer with text in it is the one that was written. Each word is cleared after it is
    /// read, which is what stops the *same* line being reported twice and is safe to do because the
    /// writer is held at `ready` for the whole of it.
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
            // writer is in it because it is waiting on `ready`.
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

/// Closes and forgets the handles built so far, which is everything a half-made listener owns: the
/// kernel drops the objects themselves when the last handle in the session goes.
fn release(made: &mut Vec<HANDLE>) {
    unsafe {
        // SAFETY: these are handles this module made and maps nothing against any more.
        for handle in made.drain(..) {
            let _ = CloseHandle(handle);
        }
    }
}

/// The UTF-16 name `CreateFileMappingW` and `CreateEventW` take, NUL-terminated and alive for the
/// call. Built rather than written with `w!` because the name comes from a list, not a literal.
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

fn event(name: &str) -> windows::core::Result<HANDLE> {
    let named = wide(name);
    unsafe {
        // SAFETY: `named` outlives the call. An auto-reset event with no initial state and no
        // security descriptor, named in the session namespace, which is where `OutputDebugString`
        // looks for the pair.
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
