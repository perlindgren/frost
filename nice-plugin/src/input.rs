//! Input translation is separate from GPU resources so the complete event
//! contract can be exercised without opening a window.
use baseview::{DropData, DropEffect, Event as B, EventStatus, MouseEvent as M, WindowEvent as W};
use frost::{KeyCode, MouseButton};
use keyboard_types::KeyState;
use std::path::{Path, PathBuf};

trait Sink {
    fn key(&mut self, key: KeyCode, down: bool);
    fn text(&mut self, ch: char);
    fn modifiers(&mut self, shift: bool, ctrl: bool, alt: bool, meta: bool);
    fn cursor(&mut self, x: f64, y: f64);
    fn button(&mut self, button: MouseButton, down: bool);
    fn scroll(&mut self, x: f64, y: f64);
    fn leave(&mut self);
    fn focus(&mut self, focused: bool);
    /// The shell is dragging `path` over the panel, or `None` says the drag has
    /// left — [`frost::Process::file_hovered`], which is what a guest calls what
    /// a windowed app gets from its own window events.
    fn hover(&mut self, path: Option<PathBuf>);
    /// A file landed on the panel — [`frost::Process::file_dropped`].
    fn drop_file(&mut self, path: PathBuf);
    /// Whether the panel would take this file if it landed. A platform asks this
    /// *before* it lets go of the drag, so it is the one chance anyone gets to
    /// turn a drag away. [`frost::Process::file_wanted`]. See [`wanted`].
    fn takes_file(&self, path: &Path) -> bool;
}
impl<U: frost::Process> Sink for frost::embedded::Embedded<U> {
    fn key(&mut self, key: KeyCode, down: bool) {
        self.set_key(key, down);
    }
    fn text(&mut self, ch: char) {
        self.add_text(ch);
    }
    fn modifiers(&mut self, s: bool, c: bool, a: bool, m: bool) {
        self.set_modifiers(s, c, a, m);
    }
    fn cursor(&mut self, x: f64, y: f64) {
        self.set_cursor(x, y);
    }
    fn button(&mut self, b: MouseButton, down: bool) {
        self.set_mouse_button(b, down);
    }
    fn scroll(&mut self, x: f64, y: f64) {
        self.scroll(x, y);
    }
    fn leave(&mut self) {
        self.cursor_left();
    }
    fn focus(&mut self, value: bool) {
        self.set_focused(value);
    }
    fn hover(&mut self, path: Option<PathBuf>) {
        self.file_hovered(path);
    }
    fn drop_file(&mut self, path: PathBuf) {
        self.file_dropped(path);
    }
    fn takes_file(&self, path: &Path) -> bool {
        self.file_wanted(path)
    }
}
pub(crate) fn forward<U: frost::Process>(
    sink: &mut frost::embedded::Embedded<U>,
    event: B,
    scale: f64,
) -> EventStatus {
    dispatch(sink, event, scale)
}
/// Translates one baseview event into the calls the panel's host window would
/// have made for it, and answers the one question the host window can ask back:
/// whether a file drag is wanted here. See [`wanted`].
fn dispatch(sink: &mut impl Sink, event: B, scale: f64) -> EventStatus {
    // The verdict is taken first: the drag's payload is moved into the calls
    // below, and the answer is made of that payload. `takes` is that verdict read
    // back as a fact about the drag, which the drag arms below ask before telling
    // the panel anything.
    let status = wanted(sink, &event);
    let takes = matches!(status, EventStatus::AcceptDrop(_));
    // A refused drop is the one failure a panel suffers silently — the shell
    // just draws its no-drop cursor and nobody in the process ever hears —
    // so when the editor trace is on, every drag decision is said out loud
    // with its verdict. `NICE_EDITOR_TRACE=1` names the cause of a refusing
    // panel: events that never arrive (not the panel's doing), events that
    // arrive with an empty payload (the bridge's), or a `false` verdict from
    // the panel's own `file_wanted` (the panel's).
    if crate::window::trace_on()
        && matches!(
            event,
            B::Mouse(
                M::DragEntered { .. } | M::DragMoved { .. } | M::DragDropped { .. } | M::DragLeft
            )
        )
    {
        eprintln!("[editor] drag {event:?} -> takes {takes}");
    }
    match event {
        B::Keyboard(ke) => {
            let down = ke.state == KeyState::Down;
            if let Some(code) = map_key(&ke.key) {
                sink.key(code, down);
            }
            if down && let keyboard_types::Key::Character(s) = &ke.key {
                for ch in s.chars() {
                    sink.text(ch);
                }
            }
            use keyboard_types::Modifiers as K;
            sink.modifiers(
                ke.modifiers.contains(K::SHIFT),
                ke.modifiers.contains(K::CONTROL),
                ke.modifiers.contains(K::ALT),
                ke.modifiers.contains(K::META),
            );
        }
        B::Mouse(mouse) => match mouse {
            M::CursorMoved { position, .. } => sink.cursor(position.x / scale, position.y / scale),
            M::ButtonPressed { button, .. } => {
                if let Some(b) = map_mouse(button) {
                    sink.button(b, true);
                }
            }
            M::ButtonReleased { button, .. } => {
                if let Some(b) = map_mouse(button) {
                    sink.button(b, false);
                }
            }
            M::WheelScrolled { delta, .. } => {
                let y = match delta {
                    baseview::ScrollDelta::Lines { y, .. } => y as f64,
                    baseview::ScrollDelta::Pixels { y, .. } => y as f64 / 120.0,
                };
                sink.scroll(0.0, y);
            }
            M::CursorLeft => sink.leave(),
            // A drag carries its files in the event, its place in the position,
            // and its verdict in what this function returns. The position is
            // reported as a cursor move because that is what it is: a guest has
            // no window to ask where the pointer is, so the drag's own
            // coordinates are the only ones anyone will ever get, and a rack
            // that seats a card under the pointer needs them.
            //
            // All three arms ride on `takes`, the verdict this call is returning,
            // so that the panel hears about a drag exactly when the platform is
            // told to expect one. A declined drag is therefore silent here: no
            // preview painted for a file the panel has already said it cannot
            // open, and no phantom cursor moved by a drag that was turned away.
            M::DragEntered { position, data, .. } | M::DragMoved { position, data, .. }
                if takes =>
            {
                sink.cursor(position.x / scale, position.y / scale);
                sink.hover(files(&data).first().cloned());
            }
            // Leaving is the one drag event that is not gated, because it carries
            // no payload to judge: there is nothing left to ask the panel about,
            // so there is no verdict to ride on. Clearing a preview that was never
            // painted costs nothing, while swallowing the one event that says a
            // drag is over leaves a drop target lit until the next drag replaces
            // it.
            M::DragLeft => sink.hover(None),
            M::DragDropped { data, position, .. } if takes => {
                sink.cursor(position.x / scale, position.y / scale);
                // One file at a time, the way the standalone path hands them
                // over: a shell drop of three `.clap` files is three cards, not
                // one decision with three names in it.
                for path in files(&data) {
                    sink.drop_file(path.clone());
                }
            }
            _ => {}
        },
        B::Window(W::Focused) => sink.focus(true),
        B::Window(W::Unfocused) => sink.focus(false),
        _ => {}
    }
    status
}
/// The answer to give the platform for this event.
///
/// This one value is the difference between a file drag landing and a file drag
/// never happening. baseview registers an OLE drop target on the panel's child
/// window, parses the `CF_HDROP` a shell drag carries, and then asks this
/// handler what to make of it: anything that is not `AcceptDrop` is answered to
/// the shell as "no", the pointer grows the forbidden circle, and the drop is
/// never delivered — which is what this crate's blanket `Captured` said to every
/// file drag on every panel in the family, for as long as baseview has been
/// registering a target to answer with.
///
/// So the yes has to be earned, and the only party who can earn it is the panel:
/// a promise here is what the shell shows the operator, and a panel that takes a
/// file it cannot use leaves them holding a card that never arrives. Hence the
/// question to [`Sink::file_wanted`], and a decline when the drag carries no
/// file at all — the shell can offer text or a shell object, and nothing in this
/// family can use either.
fn wanted(sink: &impl Sink, event: &B) -> EventStatus {
    let data = match event {
        B::Mouse(M::DragEntered { data, .. })
        | B::Mouse(M::DragMoved { data, .. })
        | B::Mouse(M::DragDropped { data, .. }) => data,
        // Everything else, a drag leaving included: nothing is being asked, and
        // the yes of the arms above must not be read into a goodbye.
        _ => return EventStatus::Captured,
    };
    // One wanted file is enough to take the drag: a drag of two models and a
    // text file is a drag this panel can do something about, and the landing
    // says which of its files it could not use.
    if !files(data).iter().any(|path| sink.takes_file(path)) {
        return EventStatus::Captured;
    }
    // `Copy`, never `Move`: taking a file out of the operator's folder is not
    // something a plugin may do to their disk, whatever the shell offered.
    EventStatus::AcceptDrop(DropEffect::Copy)
}
/// The drag's payload as files, empty when it carries none.
fn files(data: &DropData) -> &[PathBuf] {
    match data {
        DropData::Files(paths) => paths,
        // `DropData` is `#[non_exhaustive]`: baseview may learn to carry other
        // kinds of payload, and an unknown one is not a file.
        _ => &[],
    }
}
pub fn map_key(key: &keyboard_types::Key) -> Option<frost::KeyCode> {
    use keyboard_types::{Key, NamedKey};
    match key {
        Key::Character(s) => match s.as_str() {
            "a" | "A" => Some(frost::KeyCode::KeyA),
            "b" | "B" => Some(frost::KeyCode::KeyB),
            "c" | "C" => Some(frost::KeyCode::KeyC),
            "d" | "D" => Some(frost::KeyCode::KeyD),
            "e" | "E" => Some(frost::KeyCode::KeyE),
            "f" | "F" => Some(frost::KeyCode::KeyF),
            "g" | "G" => Some(frost::KeyCode::KeyG),
            "h" | "H" => Some(frost::KeyCode::KeyH),
            "i" | "I" => Some(frost::KeyCode::KeyI),
            "j" | "J" => Some(frost::KeyCode::KeyJ),
            "k" | "K" => Some(frost::KeyCode::KeyK),
            "l" | "L" => Some(frost::KeyCode::KeyL),
            "m" | "M" => Some(frost::KeyCode::KeyM),
            "n" | "N" => Some(frost::KeyCode::KeyN),
            "o" | "O" => Some(frost::KeyCode::KeyO),
            "p" | "P" => Some(frost::KeyCode::KeyP),
            "q" | "Q" => Some(frost::KeyCode::KeyQ),
            "r" | "R" => Some(frost::KeyCode::KeyR),
            "s" | "S" => Some(frost::KeyCode::KeyS),
            "t" | "T" => Some(frost::KeyCode::KeyT),
            "u" | "U" => Some(frost::KeyCode::KeyU),
            "v" | "V" => Some(frost::KeyCode::KeyV),
            "w" | "W" => Some(frost::KeyCode::KeyW),
            "x" | "X" => Some(frost::KeyCode::KeyX),
            "y" | "Y" => Some(frost::KeyCode::KeyY),
            "z" | "Z" => Some(frost::KeyCode::KeyZ),
            "0" => Some(frost::KeyCode::Digit0),
            "1" => Some(frost::KeyCode::Digit1),
            "2" => Some(frost::KeyCode::Digit2),
            "3" => Some(frost::KeyCode::Digit3),
            "4" => Some(frost::KeyCode::Digit4),
            "5" => Some(frost::KeyCode::Digit5),
            "6" => Some(frost::KeyCode::Digit6),
            "7" => Some(frost::KeyCode::Digit7),
            "8" => Some(frost::KeyCode::Digit8),
            "9" => Some(frost::KeyCode::Digit9),
            " " => Some(frost::KeyCode::Space),
            _ => None,
        },
        Key::Named(named) => Some(match named {
            NamedKey::Escape => frost::KeyCode::Escape,
            NamedKey::Enter => frost::KeyCode::Enter,
            NamedKey::Tab => frost::KeyCode::Tab,
            NamedKey::Backspace => frost::KeyCode::Backspace,
            NamedKey::Delete => frost::KeyCode::Delete,
            NamedKey::ArrowLeft => frost::KeyCode::ArrowLeft,
            NamedKey::ArrowRight => frost::KeyCode::ArrowRight,
            NamedKey::ArrowUp => frost::KeyCode::ArrowUp,
            NamedKey::ArrowDown => frost::KeyCode::ArrowDown,
            // The function keys are level state just like Escape — no
            // character, no chord, just a key that is down or up. A
            // plugin's own switch rides on one (the tuner's F2), and an
            // editor must not be limited to the keys this host happened
            // to need first.
            NamedKey::F1 => frost::KeyCode::F1,
            NamedKey::F2 => frost::KeyCode::F2,
            NamedKey::F3 => frost::KeyCode::F3,
            NamedKey::F4 => frost::KeyCode::F4,
            NamedKey::F5 => frost::KeyCode::F5,
            NamedKey::F6 => frost::KeyCode::F6,
            NamedKey::F7 => frost::KeyCode::F7,
            NamedKey::F8 => frost::KeyCode::F8,
            NamedKey::F9 => frost::KeyCode::F9,
            NamedKey::F10 => frost::KeyCode::F10,
            NamedKey::F11 => frost::KeyCode::F11,
            NamedKey::F12 => frost::KeyCode::F12,
            _ => return None,
        }),
    }
}

pub fn map_mouse(button: baseview::MouseButton) -> Option<frost::MouseButton> {
    Some(match button {
        baseview::MouseButton::Left => frost::MouseButton::Left,
        baseview::MouseButton::Right => frost::MouseButton::Right,
        baseview::MouseButton::Middle => frost::MouseButton::Middle,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use keyboard_types::{Key, KeyboardEvent, Modifiers, NamedKey};
    #[derive(Default)]
    struct Input {
        keys: Vec<(KeyCode, bool)>,
        text: String,
        mods: [bool; 4],
        cursor: [f64; 2],
        buttons: Vec<(MouseButton, bool)>,
        scroll: [f64; 2],
        focused: bool,
        left: bool,
        hovered: Vec<Option<PathBuf>>,
        dropped: Vec<PathBuf>,
        /// What this pretend panel can load, by extension. See [`rack`].
        takes: Vec<&'static str>,
    }
    impl Sink for Input {
        fn key(&mut self, k: KeyCode, d: bool) {
            self.keys.push((k, d));
        }
        fn text(&mut self, c: char) {
            self.text.push(c);
        }
        fn modifiers(&mut self, s: bool, c: bool, a: bool, m: bool) {
            self.mods = [s, c, a, m];
        }
        fn cursor(&mut self, x: f64, y: f64) {
            self.cursor = [x, y];
        }
        fn button(&mut self, b: MouseButton, d: bool) {
            self.buttons.push((b, d));
        }
        fn scroll(&mut self, x: f64, y: f64) {
            self.scroll = [x, y];
        }
        fn leave(&mut self) {
            self.left = true;
        }
        fn focus(&mut self, f: bool) {
            self.focused = f;
        }
        fn hover(&mut self, path: Option<PathBuf>) {
            self.hovered.push(path);
        }
        fn drop_file(&mut self, path: PathBuf) {
            self.dropped.push(path);
        }
        fn takes_file(&self, path: &Path) -> bool {
            self.takes
                .iter()
                .any(|ext| path.extension().is_some_and(|e| e == *ext))
        }
    }
    #[test]
    fn escape_enter_navigation_and_delete_forward_both_edges() {
        for (named, expected) in [
            (NamedKey::Escape, KeyCode::Escape),
            (NamedKey::Enter, KeyCode::Enter),
            (NamedKey::Tab, KeyCode::Tab),
            (NamedKey::Backspace, KeyCode::Backspace),
            (NamedKey::Delete, KeyCode::Delete),
            (NamedKey::ArrowLeft, KeyCode::ArrowLeft),
            (NamedKey::ArrowRight, KeyCode::ArrowRight),
            (NamedKey::ArrowUp, KeyCode::ArrowUp),
            (NamedKey::ArrowDown, KeyCode::ArrowDown),
        ] {
            let mut sink = Input::default();
            for state in [KeyState::Down, KeyState::Up] {
                dispatch(
                    &mut sink,
                    B::Keyboard(KeyboardEvent {
                        key: Key::Named(named),
                        state,
                        ..Default::default()
                    }),
                    1.0,
                );
            }
            assert_eq!(sink.keys, vec![(expected, true), (expected, false)]);
            assert!(sink.text.is_empty());
        }
    }
    #[test]
    fn the_function_keys_ride_the_named_path_both_edges() {
        // The tuner's mode switch rides F2; every function key travels the
        // same level-state road Escape already travelled, and none of them
        // types a character.
        for (named, expected) in [
            (NamedKey::F1, KeyCode::F1),
            (NamedKey::F2, KeyCode::F2),
            (NamedKey::F5, KeyCode::F5),
            (NamedKey::F10, KeyCode::F10),
            (NamedKey::F12, KeyCode::F12),
        ] {
            let mut sink = Input::default();
            for state in [KeyState::Down, KeyState::Up] {
                dispatch(
                    &mut sink,
                    B::Keyboard(KeyboardEvent {
                        key: Key::Named(named),
                        state,
                        ..Default::default()
                    }),
                    1.0,
                );
            }
            assert_eq!(sink.keys, vec![(expected, true), (expected, false)]);
            assert!(sink.text.is_empty());
        }
    }
    #[test]
    fn typing_records_keys_and_characters_separately_and_only_types_on_press() {
        let mut sink = Input::default();
        for state in [KeyState::Down, KeyState::Up] {
            dispatch(
                &mut sink,
                B::Keyboard(KeyboardEvent {
                    key: Key::Character("A".into()),
                    state,
                    modifiers: Modifiers::SHIFT | Modifiers::CONTROL,
                    ..Default::default()
                }),
                1.0,
            );
        }
        assert_eq!(
            sink.keys,
            vec![(KeyCode::KeyA, true), (KeyCode::KeyA, false)]
        );
        assert_eq!(sink.text, "A");
        assert_eq!(sink.mods, [true, true, false, false]);
    }
    #[test]
    fn mouse_scaling_scroll_and_focus_use_the_same_path_for_every_editor() {
        let mut sink = Input::default();
        dispatch(
            &mut sink,
            B::Mouse(M::CursorMoved {
                position: baseview::dpi::PhysicalPosition::new(120.0, 80.0),
                modifiers: Modifiers::empty(),
            }),
            2.0,
        );
        assert_eq!(sink.cursor, [60.0, 40.0]);
        dispatch(
            &mut sink,
            B::Mouse(M::WheelScrolled {
                delta: baseview::ScrollDelta::Pixels { x: 0.0, y: 240.0 },
                modifiers: Modifiers::empty(),
            }),
            2.0,
        );
        assert_eq!(sink.scroll, [0.0, 2.0]);
        dispatch(&mut sink, B::Window(W::Focused), 1.0);
        assert!(sink.focused);
        dispatch(&mut sink, B::Window(W::Unfocused), 1.0);
        assert!(!sink.focused);
        dispatch(&mut sink, B::Mouse(M::CursorLeft), 1.0);
        assert!(sink.left);
    }
    /// The panel every drag test below needs: one that can load a CLAP and
    /// nothing else, which is a rack. The older tests above keep
    /// [`Input::default`] — they never touch a file.
    fn rack() -> Input {
        Input {
            takes: vec!["clap"],
            ..Default::default()
        }
    }
    /// The payload a shell drag carries, from names.
    fn files(names: &[&str]) -> DropData {
        DropData::Files(names.iter().map(PathBuf::from).collect())
    }
    fn point(x: f64, y: f64) -> baseview::dpi::PhysicalPosition<f64> {
        baseview::dpi::PhysicalPosition::new(x, y)
    }
    /// A rack asked for its own bundle: accepted, previewed, and delivered with
    /// the pointer where the drag had it. The scale division is pinned at 2.0
    /// because a guest has no other source of coordinates — get that wrong and
    /// the card lands half-way to the cursor on every HiDPI display.
    #[test]
    fn a_file_drag_the_panel_can_load_is_accepted_and_its_files_arrive() {
        let mut sink = rack();
        let verdict = dispatch(
            &mut sink,
            B::Mouse(M::DragEntered {
                position: point(400.0, 180.0),
                modifiers: Modifiers::empty(),
                data: files(&["Nice Echo.clap"]),
            }),
            2.0,
        );
        assert_eq!(verdict, EventStatus::AcceptDrop(DropEffect::Copy));
        assert_eq!(sink.hovered, vec![Some(PathBuf::from("Nice Echo.clap"))]);
        assert_eq!(sink.cursor, [200.0, 90.0]);
        dispatch(
            &mut sink,
            B::Mouse(M::DragMoved {
                position: point(700.0, 300.0),
                modifiers: Modifiers::empty(),
                data: files(&["Nice Echo.clap"]),
            }),
            2.0,
        );
        assert_eq!(sink.cursor, [350.0, 150.0]);
        // Two files in one drag: two deliveries, in the order the shell had them.
        assert_eq!(
            dispatch(
                &mut sink,
                B::Mouse(M::DragDropped {
                    position: point(800.0, 400.0),
                    modifiers: Modifiers::empty(),
                    data: files(&["Nice Echo.clap", "Nice Gate.clap"]),
                }),
                2.0,
            ),
            EventStatus::AcceptDrop(DropEffect::Copy)
        );
        assert_eq!(
            sink.dropped,
            vec![
                PathBuf::from("Nice Echo.clap"),
                PathBuf::from("Nice Gate.clap")
            ]
        );
        assert_eq!(sink.cursor, [400.0, 200.0]);
        // Leaving clears the preview and is not itself an offer to accept.
        assert_eq!(
            dispatch(&mut sink, B::Mouse(M::DragLeft), 2.0),
            EventStatus::Captured
        );
        assert_eq!(
            sink.hovered.last().unwrap(),
            &None,
            "the preview has to be told to go away"
        );
    }
    /// The same drag, over a rack that cannot load it. Declining is not a detail:
    /// baseview asks before the shell commits, and a yes here is what the operator
    /// is shown as a promise. A panel that took such a drag would swallow a file
    /// the operator aimed at this window and never see again.
    #[test]
    fn a_file_drag_the_panel_cannot_load_is_declined_and_the_panel_hears_nothing() {
        let mut sink = rack();
        assert_eq!(
            dispatch(
                &mut sink,
                B::Mouse(M::DragEntered {
                    position: point(400.0, 180.0),
                    modifiers: Modifiers::empty(),
                    data: files(&["holiday.jpg"]),
                }),
                1.0,
            ),
            EventStatus::Captured
        );
        assert!(sink.hovered.is_empty(), "a declined drag paints no preview");
        assert_eq!(sink.cursor, [0.0, 0.0], "a declined drag moves no pointer");
        // A payload that is not files at all — the shell drags plenty of things
        // that are not files — is declined without the panel being consulted.
        assert_eq!(
            dispatch(
                &mut sink,
                B::Mouse(M::DragEntered {
                    position: point(0.0, 0.0),
                    modifiers: Modifiers::empty(),
                    data: DropData::None,
                }),
                1.0,
            ),
            EventStatus::Captured
        );
        assert!(sink.hovered.is_empty());
        assert!(sink.dropped.is_empty());
    }
    /// A drag of several files where the panel can use one of them is a drag it
    /// can use: the landing is what sorts the useful from the rest, and the rack
    /// says so when a file it cannot load arrives.
    #[test]
    fn one_usable_file_in_a_drag_is_enough_to_take_the_whole_drag() {
        let mut sink = rack();
        assert_eq!(
            dispatch(
                &mut sink,
                B::Mouse(M::DragEntered {
                    position: point(10.0, 10.0),
                    modifiers: Modifiers::empty(),
                    data: files(&["notes.txt", "Nice Wah.clap"]),
                }),
                1.0,
            ),
            EventStatus::AcceptDrop(DropEffect::Copy)
        );
    }
    /// Every event that is not a drag keeps the answer it always had: `Captured`,
    /// which for a keyboard event is the difference between the panel having the
    /// key and the host stealing it back for its own piano keys.
    #[test]
    fn every_other_event_is_still_captured_so_the_host_keeps_its_own_bindings() {
        let mut sink = rack();
        assert_eq!(
            dispatch(
                &mut sink,
                B::Keyboard(KeyboardEvent {
                    key: Key::Named(NamedKey::Escape),
                    state: KeyState::Down,
                    ..Default::default()
                }),
                1.0,
            ),
            EventStatus::Captured
        );
        assert_eq!(
            dispatch(
                &mut sink,
                B::Mouse(M::CursorMoved {
                    position: point(4.0, 6.0),
                    modifiers: Modifiers::empty(),
                }),
                1.0,
            ),
            EventStatus::Captured
        );
    }
}
