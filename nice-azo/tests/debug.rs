#![cfg(windows)]
#![allow(
    unsafe_code,
    reason = "the writer's half of the same named objects the reader listens to"
)]

//! The reader for the driver's trace route, tested against a writer that is not kernel32.
//!
//! [`Listener`] registers the four named objects `OutputDebugString` looks for and reads whichever
//! buffer was filled. Whether *kernel32* hands a line to a registered monitor is not something a
//! test can decide: it depends on the session the test runs in, and in a sandboxed one the names can
//! resolve for one process and not another — which is exactly how a test like this would become the
//! flaky kind. What is this crate's code, and therefore what runs here, is everything after the
//! signal arrives: the pid in the first word, the UTF-16 text behind it, the ANSI buffer when only
//! that one was written, and the fact that a line is reported once rather than on every poll after
//! it.
//!
//! One limit worth knowing before the line below ever goes red: the route belongs to the *session*,
//! so a monitor that is not this test — DebugView, an IDE with a native debug attach — can take the
//! line first and leave nothing here. That is what one shared route means, and the timeout says as
//! much rather than claiming the reader is broken.

use niceazo::win::debug::Listener;
use std::time::Duration;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Memory::{FILE_MAP_WRITE, MapViewOfFile, OpenFileMappingW};
use windows::Win32::System::Threading::{EVENT_MODIFY_STATE, OpenEventW, SetEvent};
use windows::core::PCWSTR;

/// The buffer size the listener says it made, spelled out here rather than imported so that a
/// change to one side has to be a decision about both.
const BUFFER_BYTES: usize = 4096;
/// The process id that occupies the first word of a buffer.
const HEADER_BYTES: usize = 4;

fn wide(name: &str) -> Vec<u16> {
    name.encode_utf16().chain(std::iter::once(0)).collect()
}

/// The half of the protocol `OutputDebugStringW` performs: a pid, the text after it, then the
/// request event. `DBWIN_READY` is not waited for — the writer here is a test with one line to
/// write, not a host that must not overrun the monitor — and both writes happen while the reader is
/// parked in `WaitForSingleObject`, so nothing is torn.
fn write(name: &str, bytes: &[u8]) {
    let named = wide(name);
    let request = wide("DBWIN_REQUEST");
    let section: HANDLE = unsafe {
        // SAFETY: `named` is NUL-terminated UTF-16 alive for the call, and the object exists
        // because `Listener::open` made it before this ran.
        OpenFileMappingW(FILE_MAP_WRITE.0, false, PCWSTR(named.as_ptr()))
    }
    .unwrap_or_else(|e| panic!("{name} is not open: {e}"));
    let view = unsafe {
        // SAFETY: a live handle for an object of `BUFFER_BYTES`, mapped whole.
        MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, BUFFER_BYTES)
    };
    assert!(
        !view.Value.is_null(),
        "{name} would not map: {}",
        std::io::Error::last_os_error()
    );
    assert!(
        HEADER_BYTES + bytes.len() < BUFFER_BYTES,
        "a line of {} bytes does not fit the route",
        bytes.len()
    );
    unsafe {
        // SAFETY: the view is `BUFFER_BYTES` long, the pid plus `bytes` were just measured against
        // that, and no one else is writing while this runs.
        let at = view.Value.cast::<u8>();
        std::ptr::copy_nonoverlapping(std::process::id().to_le_bytes().as_ptr(), at, HEADER_BYTES);
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), at.add(HEADER_BYTES), bytes.len());
        let request_event = OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(request.as_ptr()))
            .expect("DBWIN_REQUEST is an event this session's listener made");
        SetEvent(request_event).expect("signalling the request event");
        let _ = CloseHandle(request_event);
        let _ = CloseHandle(section);
    }
}

/// A UTF-16 line, which is what `OutputDebugStringW` leaves in `DBWIN_BUFFER2`.
fn write_wide(text: &str) {
    let mut bytes: Vec<u8> = Vec::new();
    for unit in text.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    bytes.extend_from_slice(&0u16.to_le_bytes());
    write("DBWIN_BUFFER2", &bytes);
}

/// An ANSI line, which is what `OutputDebugStringA` leaves in `DBWIN_BUFFER` and the only thing a
/// wide reader sees when a driver from somewhere else says something in this session.
fn write_ansi(text: &str) {
    let mut bytes = text.as_bytes().to_vec();
    bytes.push(0);
    write("DBWIN_BUFFER", &bytes);
}

#[test]
fn a_line_off_the_route_arrives_once_with_the_pid_that_wrote_it() {
    let listener = Listener::open().expect("this session's debug route could not be registered");
    let asked = "Nice Azo was asked for 4 buffers at 64 frames: in0, in1, out0, out1";
    let cut = "Nice Azo cut 2 input channels at 64 frames, 48000 Hz";
    let writer = std::thread::spawn(|| {
        std::thread::sleep(Duration::from_millis(150));
        write_wide(asked);
        std::thread::sleep(Duration::from_millis(150));
        write_ansi(cut);
    });

    let line = listener.next(Duration::from_secs(5)).expect(
        "nothing arrived, which means either the reader or the session's route is at fault",
    );
    assert_eq!(
        line.pid,
        std::process::id(),
        "the pid comes from the buffer"
    );
    assert_eq!(line.text, asked, "a wide line survives the trip");

    let line = listener
        .next(Duration::from_secs(5))
        .expect("the ansi line never came through");
    assert_eq!(
        line.text, cut,
        "an empty wide buffer is the signal to read the other one, not to report nothing"
    );

    // The word is cleared behind each line, so a poll after the fact is silence and not an echo.
    // Another program in this session may have something to say, and then the only honest assertion
    // is that it was not this test's own line arriving twice.
    if let Some(line) = listener.next(Duration::from_millis(400)) {
        assert!(
            line.text != asked && line.text != cut,
            "the same line reported twice: {}",
            line.text
        );
    }
    writer.join().expect("the writer thread");
}
