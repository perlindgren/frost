//! Run explicitly after building this repository's own nice-tuner CLAP export.
//! Windows only, because this is the story of a child window.
//!
//! A card of a hosted rack gets a frame window of its own: a plain
//! window-manager window the rack made, with the plugin's editor seated in it
//! — a guest window inside a window this process made without a toolkit. Here
//! is that claim without a rack and without a DAW — a plain window this test
//! registers and creates, a real editor from this repository's own tuner
//! embedded into it through the same `open_editor` the rack's frames call, and
//! the plugin's own baseview window then found inside *this* window, among
//! this window's children. Then the editor closes, and the child comes down
//! with it.

#![cfg(windows)]
#![deny(unsafe_op_in_unsafe_fn)]

use raw_window_handle::{
    HandleError, HasWindowHandle, RawWindowHandle, Win32WindowHandle, WindowHandle,
};
use std::num::NonZeroIsize;

/// A bare HWND said as a window: what the rack's panel handle sounds like from
/// the host's side of `open_editor` — an integer from the window manager,
/// borrowed for as long as the window stands. No instance, no size: CLAP's
/// embed speaks the HWND alone, and the test states no more than it knows.
struct Stranger(isize);

impl HasWindowHandle for Stranger {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let hwnd = NonZeroIsize::new(self.0).ok_or(HandleError::Unavailable)?;
        // SAFETY: the handle is this thread's live fixture window for the
        // whole borrow, which is exactly what `borrow_raw` asks of a caller.
        Ok(unsafe {
            WindowHandle::borrow_raw(RawWindowHandle::Win32(Win32WindowHandle::new(hwnd)))
        })
    }
}

#[cfg(windows)]
mod win {
    use std::ptr::null;
    use windows_sys::Win32::System::Threading::Sleep;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
        FindWindowExW, GetClassNameW, MSG, PM_REMOVE, PeekMessageW, RegisterClassExW,
        TranslateMessage, WNDCLASSEXW, WS_CHILD, WS_POPUP,
    };

    pub const NAME: &[u16] = &[
        b'N' as u16,
        b'i' as u16,
        b'c' as u16,
        b'G' as u16,
        b'u' as u16,
        b'e' as u16,
        b's' as u16,
        b't' as u16,
        b'T' as u16,
        b'e' as u16,
        b's' as u16,
        b'P' as u16,
        b'a' as u16,
        b'r' as u16,
        b'e' as u16,
        b'X' as u16,
        0,
    ];

    unsafe extern "system" fn quiet(
        window: isize,
        message: u32,
        wparam: usize,
        lparam: isize,
    ) -> isize {
        // SAFETY: passed straight to the default procedure, which is what
        // every message this fixture does not answer is for.
        unsafe { DefWindowProcW(window, message, wparam, lparam) }
    }

    /// Register the fixture class and make the parent: a borderless popup far
    /// off every screen, of no toolkit's making. `hInstance` NULL is the
    /// documented freedom of a process with no module of its own to name.
    pub fn parent() -> isize {
        let class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(quiet),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: 0,
            hIcon: 0,
            hCursor: 0,
            hbrBackground: 0,
            lpszMenuName: null(),
            lpszClassName: NAME.as_ptr(),
            hIconSm: 0,
        };
        // SAFETY: the class struct is initialised and lives for the call;
        // the name is a live static.
        assert_ne!(
            unsafe { RegisterClassExW(&class) },
            0,
            "the class registers"
        );
        // SAFETY: a live class name, a documented NULL instance, no
        // parameters; the window is this thread's own.
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                NAME.as_ptr(),
                NAME.as_ptr(),
                WS_POPUP,
                -32000,
                -32000,
                900,
                640,
                0,
                0,
                0,
                null(),
            )
        };
        assert_ne!(hwnd, 0, "the fixture's window exists");
        hwnd
    }

    pub fn destroy(hwnd: isize) {
        // SAFETY: the fixture window and class of this thread and process.
        unsafe {
            DestroyWindow(hwnd);
        }
    }

    /// The plugin's own window inside `parent`, if it has one: the first
    /// child whose class is a baseview GUI — the same reading the frame pump
    /// makes when it decides what a frame may stretch over itself.
    pub fn baseview_child(parent: isize) -> Option<isize> {
        let mut child = 0isize;
        loop {
            // SAFETY: enumeration accepts a live or stale parent; a
            // destroyed window yields no child, and the buffer is sized.
            let next = unsafe { FindWindowExW(parent, child, null(), null()) };
            if next == 0 {
                return None;
            }
            child = next;
            let mut name = [0u16; 64];
            // SAFETY: the buffer is writable for its declared length.
            let len = unsafe { GetClassNameW(child, name.as_mut_ptr(), name.len() as i32) }
                .clamp(0, name.len() as i32) as usize;
            if name[..len].starts_with(&[
                b'B' as u16,
                b'a' as u16,
                b's' as u16,
                b'e' as u16,
                b'v' as u16,
                b'i' as u16,
                b'e' as u16,
                b'w' as u16,
            ]) {
                return Some(child);
            }
        }
    }

    /// Run the thread's queue for a while: the guest's window was created by
    /// this same thread inside the plugin, and notices like its own paint
    /// and the parent's arrival land as messages here.
    pub fn pump(ms: u32) {
        let until = std::time::Instant::now() + std::time::Duration::from_millis(ms as u64);
        while std::time::Instant::now() < until {
            // SAFETY: a zeroed message struct is exactly the shape
            // `PeekMessageW` fills before anyone reads it, and a handle of 0
            // means "this thread's windows".
            let got = unsafe {
                let mut msg: MSG = std::mem::zeroed();
                if PeekMessageW(&mut msg, 0, 0, 0, PM_REMOVE) != 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                    true
                } else {
                    false
                }
            };
            if !got {
                // SAFETY: a plain sleep of this thread; nothing shared.
                unsafe { Sleep(5) };
            }
        }
    }

    /// Whether a handle still names a window.
    pub fn lives(hwnd: isize) -> bool {
        // SAFETY: `IsWindow` answers for any integer, and that is what it is
        // for; a destroyed window answers zero, which is the point.
        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsWindow(hwnd) != 0 }
    }

    /// A second child of the fixture's own class, to stand beside the guest:
    /// the search must name the plugin's baseview window, not just any child
    /// of the parent.
    pub fn decoy(parent: isize) -> isize {
        // SAFETY: live parent, registered class, child style.
        unsafe {
            CreateWindowExW(
                0,
                NAME.as_ptr(),
                NAME.as_ptr(),
                WS_CHILD,
                0,
                0,
                10,
                10,
                parent,
                0,
                0,
                null(),
            )
        }
    }
}

#[test]
#[ignore = "requires NICE_RACK_TEST_CLAP pointing to a freshly built repository nice-tuner CLAP export (Windows)"]
fn a_real_plugin_editor_lives_in_a_window_this_test_did_not_own() {
    use nice_clap_host::{Binding, LiveSession};
    use nice_rack_engine::{Channels, Connection, NodeId, NodeKind, RackGraph};
    use std::collections::BTreeMap;
    use std::sync::Arc;

    let path = std::env::var_os("NICE_RACK_TEST_CLAP")
        .expect("Set NICE_RACK_TEST_CLAP to this repository's built nice-tuner export");
    // SAFETY: this opt-in, `#[ignore]`d test loads the file the person running
    // it pointed at, restricted to this repository's own exports.
    let entry = unsafe { nice_clap_host::Entry::load(std::path::Path::new(&path)).unwrap() };
    assert!(
        entry
            .descriptors()
            .unwrap()
            .iter()
            .any(|plugin| plugin.id == "com.nice-tuner.nice-tuner")
    );

    // One tuner, wired mono the way every tuner test wires it.
    let graph = RackGraph {
        nodes: [
            (NodeId(0), NodeKind::Input(Channels::Mono)),
            (
                NodeId(1),
                NodeKind::Plugin {
                    inputs: Channels::Mono,
                    outputs: Channels::Mono,
                },
            ),
            (NodeId(2), NodeKind::Output(Channels::Mono)),
        ]
        .into(),
        connections: [
            Connection {
                from: NodeId(0),
                to: NodeId(1),
            },
            Connection {
                from: NodeId(1),
                to: NodeId(2),
            },
        ]
        .into(),
        ..RackGraph::default()
    };
    let bindings: BTreeMap<_, _> = [(
        NodeId(1),
        Binding {
            class: "com.nice-tuner.nice-tuner".into(),
            entry: entry.clone(),
        },
    )]
    .into();
    let (mut session, _audio) =
        LiveSession::prepare(&graph, &bindings, 48000.0, 256, &BTreeMap::new()).unwrap();

    let parent = win::parent();
    // A window of the fixture's own beside where the guest will sit, to prove
    // the finding names *the plugin's* window and not just some child: the
    // fixture's own class does not read as a baseview GUI, so it must not
    // answer the search.
    let decoy = win::decoy(parent);
    assert_ne!(decoy, 0);
    assert_eq!(win::baseview_child(parent), None);

    assert!(
        session.editor_supported(NodeId(1)),
        "the tuner has an editor"
    );
    let (size, _resizable) = session
        .open_editor(NodeId(1), Arc::new(Stranger(parent)), None, 1.0)
        .expect("the tuner opens its editor in a stranger's window");
    assert!(size[0] > 0 && size[1] > 0, "the plugin reports a size");
    win::pump(500);

    let child = win::baseview_child(parent).expect("the guest's window sits inside the stranger's");
    assert!(win::lives(child));
    // The reveal pump the session runs every service pass takes the same
    // parent — the window the rack would lend — and must find the child it
    // is charged with showing.
    session.service().ok();
    win::pump(100);

    session.close_editor(NodeId(1));
    assert!(!session.has_editor(NodeId(1)), "the editor is down");
    win::pump(500);
    assert!(
        !win::lives(child),
        "the guest's window came down with its editor"
    );
    assert_eq!(win::baseview_child(parent), None);
    win::destroy(parent);
}
