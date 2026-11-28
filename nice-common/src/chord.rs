//! Which key press asked for a step back, and the box the answer waits in.
//!
//! Undo and redo are reached by one chord in this family — `Z` while a control
//! key is held, `Shift` turning it round, the command key answering for control
//! on macOS — and two very different programs have to hear it. The rack sits on
//! winit and sees `winit::keyboard::KeyCode`; every plugin panel sits on baseview
//! and sees `keyboard_types::Code`, which is a *different* enum: winit 0.30
//! declares its own keyboard types rather than re-exporting keyboard-types, and
//! baseview 0.4.2 uses the latter directly. That is why this module asks neither
//! of them for their keys. Each side maps its own enum onto
//! [`ChordKey`](crate::chord::ChordKey) — five lines, all of it lookups — and
//! hands the press here, so the part with rules in it exists once: which press
//! counts, which one does not, and which of the two directions it asked for.
//!
//! Two rules earn their keep, and both came from watching the chord be wrong.
//!
//! The chord is read off *events*, never off `frost::Context::key_down`. frost
//! keeps the *level* of a key — put down on press, taken away on release — and a
//! frame only samples it, so a quick tap can have both its press and its release
//! fall between two frames. The frame that would have acted then asks what is
//! held and finds nothing: the keystroke is gone, and nothing was ever late or
//! busy about it. An event cannot be missed that way. The rack reads its chord off
//! winit's key events for the same reason.
//!
//! One press must be one step however many events arrive for it. On Windows a
//! single `Ctrl-Z` reaches baseview as *two* events — `WM_KEYDOWN` and the
//! `WM_CHAR` it generates, which baseview 0.4.2 also turns into a keyboard event
//! with `state == Down`, neither marked as a repeat — so a reader that trusted
//! every Down would undo twice for one press of one key. Holding the key adds the
//! system's own repeats on top. [`Chord::key`](crate::chord::Chord::key)
//! therefore fires on the rising edge and ignores a press the platform calls a
//! repeat.
//!
//! What the reading produces is not an action but a request, parked in a
//! [`Chords`](crate::chord::Chords) box. A step can move audio — the rack
//! rebuilds its graph, a plugin writes parameters to its audio thread — and only
//! a frame is allowed to interrupt that, so the panel takes the request out at
//! the top of its next frame. One box per live editor window: two instances of
//! the same plugin in one process must not undo each other's work.
//!
//! The links in these comments are spelled from the crate root on purpose.
//! `lib.rs` carries a doc comment on `pub mod chord` too, and rustdoc then
//! resolves this module's own comments in that outer scope, where a bare
//! `ChordKey` is not in scope and the link goes quiet-unresolved.

use crate::history::Direction;

/// Which of the three keys the chord is made of an event speaks of.
///
/// The whole of what a toolkit has to contribute. Anything else — `Escape`, a
/// digit, an arrow — is [`ChordKey::Other`] and passes through unread: the chord
/// takes nothing from anybody else's keys.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ChordKey {
    /// The key at the `Z` position.
    Z,
    /// Control, or the command key: either one arms the chord.
    Control,
    /// Either shift key, which turns the chord round.
    Shift,
    /// Some other key, which the chord has no use for.
    Other,
}

/// What the source said about the modifier keys at the moment of a press, beside
/// what [`Chord`] has been tracking itself from the modifier presses.
///
/// Hosts differ in what they offer. baseview fills the modifier state from the
/// platform, while a host that forwards raw key events may leave it empty and let
/// the Control presses speak for themselves — which is what the rack does, and it
/// passes [`Mods::NONE`] here. Either way the answer is the same: held if the
/// flags say so *or* the state says so.
#[derive(Clone, Copy, Default, Debug)]
pub struct Mods {
    /// A control or command key was down.
    pub control: bool,
    /// A shift key was down.
    pub shift: bool,
}

impl Mods {
    /// The source has nothing to say; rely on the tracked presses.
    pub const NONE: Self = Self {
        control: false,
        shift: false,
    };
}

/// The chord reader: one per live window, holding what the key events have said
/// about the three keys the chord is made of.
///
/// Three flags, and `Copy` so a window handler — which baseview only ever gives
/// its receiver immutably — can keep one in a `Cell`.
#[derive(Default, Clone, Copy)]
pub struct Chord {
    /// Whether the last thing said about the `Z` key was that it went down.
    ///
    /// This is the edge the chord fires on — see the module note about one press
    /// arriving as two events.
    z: bool,
    /// Whether the events say a control key is down.
    control: bool,
    shift: bool,
}

impl Chord {
    /// What this one key event asked for, if anything.
    ///
    /// Only a press counts, never a release and never one the window manager is
    /// repeating for a key the operator is still holding: a held `Ctrl-Z` is one
    /// step. A `Z` without a control key is a letter, and belongs to the text
    /// field or the host that asked for it.
    pub fn key(
        &mut self,
        key: ChordKey,
        down: bool,
        repeat: bool,
        modifiers: Mods,
    ) -> Option<Direction> {
        match key {
            // The modifier presses are remembered and nothing else: they arm the
            // chord, they are not the chord. Falling through here would make the
            // press of the Control key itself a step back.
            ChordKey::Control => {
                self.control = down;
                return None;
            }
            ChordKey::Shift => {
                self.shift = down;
                return None;
            }
            ChordKey::Other => return None,
            ChordKey::Z => {}
        }
        if !down {
            self.z = false;
            return None;
        }
        // The edge, then the state. Down while the key was already down is a
        // repeat, and so is a press the platform says it is repeating; either way
        // it is the same press seen again, and it undoes nothing.
        let pressed = !self.z && !repeat;
        self.z = true;
        let control = self.control || modifiers.control;
        let shift = self.shift || modifiers.shift;
        if !pressed || !control {
            return None;
        }
        Some(if shift {
            Direction::Redo
        } else {
            Direction::Undo
        })
    }

    /// The window lost focus, so it will not be told which keys came up.
    /// Forgetting them is what keeps a Control held before an alt-tab from
    /// turning the next lone `Z` into an undo.
    pub fn forget(&mut self) {
        *self = Self::default();
    }
}

/// The box between the event stream and the panel: the chord a window heard,
/// waiting for the next frame to run it.
///
/// `Relaxed` throughout, because both ends live on the window's own thread — a
/// host delivers events and drives the draw on one thread — and an atomics-only
/// box is what that needs rather than a lock: nothing may block a host's event
/// callback to wait for a panel that is not running.
#[derive(Default)]
pub struct Chords {
    pending: core::sync::atomic::AtomicU8,
}

impl Chords {
    pub fn new() -> Self {
        Self::default()
    }

    /// The window heard the chord. A second request before the panel has run the
    /// first replaces it: the operator is still working at the key, and the newest
    /// ask is the one they mean.
    pub fn note(&self, direction: Direction) {
        let code = match direction {
            Direction::Undo => 1,
            Direction::Redo => 2,
        };
        self.pending
            .store(code, core::sync::atomic::Ordering::Relaxed);
    }

    /// Take the request, leaving the box empty. A panel calls it once a frame,
    /// before it reads the pointer, so a frame spent undoing is not also a frame
    /// spent dragging something the undo has just taken back.
    pub fn take(&self) -> Option<Direction> {
        match self.pending.swap(0, core::sync::atomic::Ordering::Relaxed) {
            1 => Some(Direction::Undo),
            2 => Some(Direction::Redo),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Chord, ChordKey, Chords, Mods};
    use crate::history::Direction;

    /// A press of one of the chord's keys with nothing else held: the press this
    /// module is mostly about, minus whatever modifier state a platform adds.
    fn press(chord: &mut Chord, key: ChordKey) -> Option<Direction> {
        chord.key(key, true, false, Mods::NONE)
    }

    #[test]
    fn control_z_undoes_and_shift_turns_it_round() {
        let mut chord = Chord::default();
        press(&mut chord, ChordKey::Control);
        assert_eq!(
            press(&mut chord, ChordKey::Z),
            Some(Direction::Undo),
            "Ctrl-Z takes the last thing back"
        );
        chord.key(ChordKey::Z, false, false, Mods::NONE);
        press(&mut chord, ChordKey::Shift);
        assert_eq!(
            press(&mut chord, ChordKey::Z),
            Some(Direction::Redo),
            "Ctrl-Shift-Z puts it back"
        );
    }

    #[test]
    fn a_tap_between_two_frames_is_still_one_step() {
        // The whole reason the chord lives on the events: press and release both
        // land inside one frame's gap, so nothing ever asks frost what was held.
        let mut chord = Chord::default();
        press(&mut chord, ChordKey::Control);
        assert_eq!(press(&mut chord, ChordKey::Z), Some(Direction::Undo));
        chord.key(ChordKey::Z, false, false, Mods::NONE);
        chord.key(ChordKey::Control, false, false, Mods::NONE);
        assert_eq!(
            press(&mut chord, ChordKey::Z),
            None,
            "and letting go of Control disarms the chord"
        );
    }

    #[test]
    fn one_press_arriving_twice_undoes_once() {
        // Windows answers one Ctrl-Z with WM_KEYDOWN and then the WM_CHAR it
        // generated, both Down, neither marked as a repeat.
        let mut chord = Chord::default();
        let control = Mods {
            control: true,
            shift: false,
        };
        chord.key(ChordKey::Control, true, false, control);
        assert_eq!(
            chord.key(ChordKey::Z, true, false, control),
            Some(Direction::Undo)
        );
        assert_eq!(
            chord.key(ChordKey::Z, true, false, control),
            None,
            "the character event is the same press, not a second one"
        );
    }

    #[test]
    fn a_held_key_repeats_itself_and_undoes_once() {
        let mut chord = Chord::default();
        let control = Mods {
            control: true,
            shift: false,
        };
        chord.key(ChordKey::Control, true, false, control);
        assert_eq!(
            chord.key(ChordKey::Z, true, false, control),
            Some(Direction::Undo)
        );
        for _ in 0..3 {
            assert_eq!(
                chord.key(ChordKey::Z, true, true, control),
                None,
                "the window manager repeating a held key is not three steps"
            );
        }
    }

    #[test]
    fn z_alone_and_shift_z_are_nobody_else_business() {
        let mut chord = Chord::default();
        assert_eq!(press(&mut chord, ChordKey::Z), None, "a lone Z types");
        let shift = Mods {
            control: false,
            shift: true,
        };
        assert_eq!(chord.key(ChordKey::Z, true, false, shift), None);
        press(&mut chord, ChordKey::Shift);
        assert_eq!(
            press(&mut chord, ChordKey::Z),
            None,
            "Shift-Z without a control key belongs to somebody else"
        );
    }

    #[test]
    fn the_platform_modifier_state_is_enough_on_its_own() {
        // A host that never forwards the Control press, only the state it left
        // behind on the Z event.
        let mut chord = Chord::default();
        let control = Mods {
            control: true,
            shift: false,
        };
        assert_eq!(
            chord.key(ChordKey::Z, true, false, control),
            Some(Direction::Undo)
        );
    }

    #[test]
    fn focus_lost_forgets_what_was_held() {
        // A window that goes away does not say which keys it was holding.
        let mut chord = Chord::default();
        press(&mut chord, ChordKey::Control);
        press(&mut chord, ChordKey::Shift);
        chord.forget();
        assert_eq!(
            press(&mut chord, ChordKey::Z),
            None,
            "a lone Z after the alt-tab is a letter, not an undo"
        );
    }

    #[test]
    fn every_other_key_passes_through_unread() {
        let mut chord = Chord::default();
        let control = Mods {
            control: true,
            shift: false,
        };
        for _ in 0..4 {
            assert_eq!(chord.key(ChordKey::Other, true, false, control), None);
        }
        press(&mut chord, ChordKey::Control);
        assert_eq!(
            press(&mut chord, ChordKey::Z),
            Some(Direction::Undo),
            "and still works"
        );
    }

    #[test]
    fn the_box_holds_one_request_until_the_panel_runs_it() {
        let chords = Chords::new();
        assert_eq!(chords.take(), None, "nothing has been asked yet");
        chords.note(Direction::Undo);
        chords.note(Direction::Redo);
        assert_eq!(
            chords.take(),
            Some(Direction::Redo),
            "the newest ask is the one the operator means"
        );
        assert_eq!(chords.take(), None, "and it is only ever run once");
    }
}
