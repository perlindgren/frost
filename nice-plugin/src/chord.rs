//! Reading the undo chord off a host's event stream.
//!
//! The chord's rules — which press counts, which one does not, and which way it
//! walks — live in [`nice_common::chord`], because the rack hears the very same
//! chord off winit's events and the two are not allowed to drift apart. What
//! lives here is the part only a plugin panel has: baseview's keyboard event, and
//! the two ways a host says what is held.
//!
//! The mapping down to [`ChordKey`] is all the translation is, with one genuine
//! exception. On Windows a press reaches baseview twice, `WM_KEYDOWN` and the
//! `WM_CHAR` it generates, and a character event can arrive with
//! `Code::Unidentified` — no scan code at all. Then the character the event
//! carries is the only thing left to recognise the key by, which is what the
//! `Unidentified` arm below is for. It is baseview's problem and not the rack's,
//! so it belongs in this file rather than in the shared rules.
use baseview::{Event, WindowEvent};
use keyboard_types::{Code, Key, KeyState, KeyboardEvent, Modifiers, NamedKey};
use nice_common::chord::{Chord, ChordKey, Mods};
use nice_common::history::Direction;
use std::cell::Cell;

/// What this event asked of the undo history, updating what the reader knows of
/// the keys held.
///
/// The event goes back to the caller untouched and un-consumed: `Z` still types,
/// `Escape` still closes the settings page, and a host that wants the chord for
/// itself is free to look at the same event.
pub fn read(chord: &Cell<Chord>, event: &Event) -> Option<Direction> {
    match event {
        Event::Keyboard(key) => {
            let mut reader = chord.take();
            let direction = reader.key(
                classify(key),
                key.state == KeyState::Down,
                key.repeat,
                modifiers(key),
            );
            chord.set(reader);
            direction
        }
        // A window that goes away does not say which keys it was holding, and a
        // Control left over from before the alt-tab would turn the next lone `Z`
        // into an undo.
        Event::Window(WindowEvent::Unfocused) => {
            chord.set(Chord::default());
            None
        }
        _ => None,
    }
}

/// Which of the chord's three keys this event speaks of.
fn classify(key: &KeyboardEvent) -> ChordKey {
    match key.code {
        Code::KeyZ => ChordKey::Z,
        // The command key arms the chord as control does: on macOS that is where
        // the operator's thumb already is, and what every other application says.
        Code::ControlLeft | Code::ControlRight | Code::MetaLeft | Code::MetaRight => {
            ChordKey::Control
        }
        Code::ShiftLeft | Code::ShiftRight => ChordKey::Shift,
        Code::Unidentified => match &key.key {
            Key::Character(text) if text.eq_ignore_ascii_case("z") => ChordKey::Z,
            Key::Named(NamedKey::Control | NamedKey::Meta) => ChordKey::Control,
            Key::Named(NamedKey::Shift) => ChordKey::Shift,
            _ => ChordKey::Other,
        },
        _ => ChordKey::Other,
    }
}

/// What baseview's copy of the platform's key state says, beside the presses the
/// reader is tracking itself. Either source of truth is enough, because hosts
/// differ: baseview fills `modifiers` from the platform, while a host that
/// forwards raw key events may leave the bitmask empty and let the Control
/// presses speak for themselves.
fn modifiers(key: &KeyboardEvent) -> Mods {
    Mods {
        control: key.modifiers.contains(Modifiers::CONTROL)
            || key.modifiers.contains(Modifiers::META),
        shift: key.modifiers.contains(Modifiers::SHIFT),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keyboard_types::Location;

    /// An event as baseview's own readers produce it: a scan code, the character
    /// that code types on the current layout, the platform's modifier state, and
    /// the platform's own idea of whether this is a repeat.
    fn key(code: Code, down: bool, modifiers: Modifiers, repeat: bool) -> Event {
        Event::Keyboard(KeyboardEvent {
            state: if down { KeyState::Down } else { KeyState::Up },
            key: Key::Named(NamedKey::Unidentified),
            code,
            location: Location::Standard,
            modifiers,
            repeat,
            is_composing: false,
        })
    }

    fn pressed(code: Code) -> Event {
        key(code, true, Modifiers::empty(), false)
    }

    #[test]
    fn control_z_undoes_and_shift_turns_it_round() {
        let chord = Cell::new(Chord::default());
        read(&chord, &pressed(Code::ControlLeft));
        assert_eq!(
            read(&chord, &pressed(Code::KeyZ)),
            Some(Direction::Undo),
            "Ctrl-Z takes the last thing back"
        );
        read(&chord, &key(Code::KeyZ, false, Modifiers::CONTROL, false));
        read(&chord, &pressed(Code::ShiftLeft));
        assert_eq!(
            read(&chord, &pressed(Code::KeyZ)),
            Some(Direction::Redo),
            "Ctrl-Shift-Z puts it back"
        );
    }

    #[test]
    fn one_press_of_one_key_undoes_once() {
        // WM_KEYDOWN and the WM_CHAR it generated, both Down, neither marked as
        // a repeat: the case the shared rules exist for.
        let chord = Cell::new(Chord::default());
        let control = Modifiers::CONTROL;
        read(&chord, &key(Code::ControlLeft, true, control, false));
        assert_eq!(
            read(&chord, &key(Code::KeyZ, true, control, false)),
            Some(Direction::Undo)
        );
        assert_eq!(
            read(&chord, &key(Code::KeyZ, true, control, false)),
            None,
            "the character event is the same press, not a second one"
        );
    }

    #[test]
    fn a_char_event_with_no_scan_code_is_still_the_chord() {
        let chord = Cell::new(Chord::default());
        read(&chord, &pressed(Code::ControlLeft));
        let character = Event::Keyboard(KeyboardEvent {
            state: KeyState::Down,
            key: Key::Character("z".into()),
            code: Code::Unidentified,
            location: Location::Standard,
            modifiers: Modifiers::CONTROL,
            repeat: false,
            is_composing: false,
        });
        assert_eq!(read(&chord, &character), Some(Direction::Undo));
    }

    #[test]
    fn a_host_that_only_sets_the_bitmask_is_understood() {
        let chord = Cell::new(Chord::default());
        assert_eq!(
            read(&chord, &key(Code::KeyZ, true, Modifiers::CONTROL, false)),
            Some(Direction::Undo)
        );
    }

    #[test]
    fn the_command_key_answers_for_control() {
        let chord = Cell::new(Chord::default());
        read(&chord, &pressed(Code::MetaLeft));
        assert_eq!(
            read(&chord, &pressed(Code::KeyZ)),
            Some(Direction::Undo),
            "on macOS Cmd-Z is the undo everyone expects"
        );
    }

    #[test]
    fn z_alone_and_shift_z_are_nobody_else_business() {
        let chord = Cell::new(Chord::default());
        assert_eq!(read(&chord, &pressed(Code::KeyZ)), None, "a lone Z types");
        read(&chord, &pressed(Code::ShiftLeft));
        assert_eq!(
            read(&chord, &pressed(Code::KeyZ)),
            None,
            "Shift-Z without a control key belongs to somebody else"
        );
    }

    #[test]
    fn losing_the_window_forgets_what_was_held() {
        let chord = Cell::new(Chord::default());
        read(&chord, &pressed(Code::ControlLeft));
        read(&chord, &Event::Window(WindowEvent::Unfocused));
        assert_eq!(
            read(&chord, &pressed(Code::KeyZ)),
            None,
            "a lone Z after the alt-tab is a letter, not an undo"
        );
    }

    #[test]
    fn every_other_key_passes_through_unread() {
        let chord = Cell::new(Chord::default());
        let control = Modifiers::CONTROL;
        for code in [Code::Escape, Code::KeyA, Code::Space, Code::Tab] {
            assert_eq!(read(&chord, &key(code, true, control, false)), None);
        }
        read(&chord, &pressed(Code::ControlLeft));
        assert_eq!(
            read(&chord, &pressed(Code::KeyZ)),
            Some(Direction::Undo),
            "and the chord still works afterwards"
        );
    }
}
