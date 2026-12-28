#![cfg(windows)]
#![allow(
    unsafe_code,
    reason = "the writer's half of the same named objects the reader listens to"
)]

//! The reader for the driver's trace route, tested against a writer that is not kernel32.
//!
//! [`Listener`] registers the four named objects `OutputDebugString` looks for and reads whichever
//! buffer was filled. Whether *kernel32* hands a line to a registered monitor is not something a
//! test can decide: it depends on the session the test runs in and on whether another monitor —
//! DebugView, an IDE with a native debug attach — is up and took the line first. What is this
//! crate's code, and therefore what runs here, is everything the protocol asks of a monitor: the
//! buffers are read in the right order, the pid comes from the first word, the UTF-16 buffer wins
//! when both have text, the ANSI buffer is what is left when only that one was written, and — the
//! one that used to be wrong — the `DBWIN_REQUEST` token is handed back, because a writer that does
//! not get it back never returns from `OutputDebugString`.
//!
//! The writer below is a transcription of that protocol rather than a convenience: claim the
//! semaphore, write, announce on the event, wait for the semaphore again. Its final assertion is
//! therefore about the *reader*, and it is the assertion that would have caught the first version
//! of this file, which registered `DBWIN_REQUEST` as an unsignalled event and so silenced every
//! writer in the session while looking like a working listener.

use niceazo::win::debug::Listener;
use std::time::Duration;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Memory::{
    FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, OpenFileMappingW, UnmapViewOfFile,
};
use windows::Win32::System::Threading::{
    EVENT_MODIFY_STATE, OpenEventW, OpenSemaphoreW, SEMAPHORE_ALL_ACCESS, SetEvent,
    WaitForSingleObject,
};
use windows::core::PCWSTR;

/// The buffer size the listener says it made, spelled out here rather than imported so that a
/// change to one side has to be a decision about both.
const BUFFER_BYTES: usize = 4096;
/// The process id that occupies the first word of a buffer.
const HEADER_BYTES: usize = 4;

fn wide(name: &str) -> Vec<u16> {
    name.encode_utf16().chain(std::iter::once(0)).collect()
}

/// One line, written the way `OutputDebugString` writes one, and returning only once the monitor
/// has given the token back — which is the part that blocks a host.
///
/// `prefix` is whatever namespace the listener ended up registering in, because a listener that
/// chose the global one is listening on `Global\DBWIN_*` and would hear nothing from these names.
fn write(prefix: &str, name: &str, bytes: &[u8]) {
    assert!(
        HEADER_BYTES + bytes.len() < BUFFER_BYTES,
        "a line of {} bytes does not fit the route",
        bytes.len()
    );
    let buffer = wide(&format!("{prefix}{name}"));
    let request = wide(&format!("{prefix}DBWIN_REQUEST"));
    let ready = wide(&format!("{prefix}DBWIN_READY"));
    let section: HANDLE = unsafe {
        // SAFETY: `buffer` is NUL-terminated UTF-16 alive for the call, and the object exists
        // because `Listener::open` made it before this ran.
        OpenFileMappingW(FILE_MAP_WRITE.0, false, PCWSTR(buffer.as_ptr()))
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
    unsafe {
        // SAFETY: both named objects exist because the listener made them, and this writer needs
        // to wait on and release the first and signal the second.
        let token = OpenSemaphoreW(SEMAPHORE_ALL_ACCESS, false, PCWSTR(request.as_ptr()))
            .expect("DBWIN_REQUEST is a semaphore this session's listener made");
        let announcement = OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(ready.as_ptr()))
            .expect("DBWIN_READY is an event this session's listener made");
        // Taking the token is what keeps two writers out of the same buffer, and a listener that
        // registered `DBWIN_REQUEST` as anything but a semaphore leaves this wait to time out.
        assert_eq!(
            WaitForSingleObject(token, 5_000),
            WAIT_OBJECT_0,
            "the token was not available, so {name} has no listener that hands it back"
        );
        // SAFETY: the view is `BUFFER_BYTES` long, the pid plus `bytes` were measured against that
        // above, and the token just taken is what makes this the only writer in the buffer.
        let at = view.Value.cast::<u8>();
        std::ptr::copy_nonoverlapping(std::process::id().to_le_bytes().as_ptr(), at, HEADER_BYTES);
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), at.add(HEADER_BYTES), bytes.len());
        SetEvent(announcement).expect("signalling DBWIN_READY");
        // And that is the whole of the writer's side: it leaves holding the token, which is what
        // makes the *next* writer in the session wait for this line to be read. The assertion above
        // is therefore about the reader, and it is the one that matters twice over: a second line
        // can only be written if the reader gave the token back after the first.
        let _ = CloseHandle(token);
        let _ = CloseHandle(announcement);
        // SAFETY: the view came from `MapViewOfFile` directly above and is unmapped exactly once,
        // before its handle is closed.
        let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: view.Value });
        let _ = CloseHandle(section);
    }
}

/// A UTF-16 line, which is what `OutputDebugStringW` leaves in `DBWIN_BUFFER2`.
fn write_wide(prefix: &str, text: &str) {
    let mut bytes: Vec<u8> = Vec::new();
    for unit in text.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    bytes.extend_from_slice(&0u16.to_le_bytes());
    write(prefix, "DBWIN_BUFFER2", &bytes);
}

/// An ANSI line, which is what `OutputDebugStringA` leaves in `DBWIN_BUFFER` and the only thing a
/// wide reader sees when a driver from somewhere else says something in this session.
fn write_ansi(prefix: &str, text: &str) {
    let mut bytes = text.as_bytes().to_vec();
    bytes.push(0);
    write(prefix, "DBWIN_BUFFER", &bytes);
}

/// The prefix to write to, given the namespace a listener reported: the two spellings of the same
/// four names, and nothing else is possible.
fn prefix_of(namespace: &str) -> &'static str {
    match namespace {
        "global" => "Global\\",
        _ => "",
    }
}

#[test]
fn a_line_off_the_route_arrives_with_the_pid_that_wrote_it_and_the_token_comes_back() {
    let listener = Listener::open().expect("a debug route could not be registered at all");
    let prefix = prefix_of(listener.namespace()).to_string();
    let asked = "Nice Azo was asked for 4 buffers at 64 frames: in0, in1, out0, out1";
    let cut = "Nice Azo cut 2 input channels at 64 frames, 48000 Hz";
    // A thread rather than a straight call because a writer that is obeying the protocol does not
    // return until the reader has read, and the reader is on this thread.
    let writer = std::thread::spawn(move || {
        write_wide(&prefix, asked);
        write_ansi(&prefix, cut);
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

    // Both writes returning is the proof that the token came back after each of them; joining is
    // how the test waits to see it.
    writer.join().expect("the writer thread");

    // A poll after the fact is silence rather than an echo. Another program in this session may
    // have something to say, and then the only honest assertion is that it was not this test's own
    // line arriving twice.
    if let Some(line) = listener.next(Duration::from_millis(400)) {
        assert!(
            line.text != asked && line.text != cut,
            "the same line reported twice: {}",
            line.text
        );
    }
}
