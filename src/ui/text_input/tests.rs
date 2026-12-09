//! The field's door: what the keyboard may add, in each [`InputKind`].
//!
//! Each frame is built by hand — the keys held down and the character each
//! typed as it went down, which is exactly the state `App` assembles from
//! the OS's events. A real layout is the point of that state: the Swedish
//! `+` key reports the physical code of the US `-` key, and `å` has no US
//! position to report at all. A field that polled a fixed alphabet could
//! only ever name the keys it was written with.

use super::*;
use crate::objects::Scene;
use crate::{Canvas, Context, KeyCode, SpriteFilter};
use std::collections::HashSet;

/// One frame at the rate the repeat clocks are usually fed.
const DT: f32 = 1.0 / 60.0;

/// The keyboard of one frame: the held physical keys, and the character
/// each typed on its way down.
struct Keys {
    down: HashSet<KeyCode>,
    typed: Vec<(KeyCode, char)>,
}

impl Keys {
    fn new() -> Self {
        Self {
            down: HashSet::new(),
            typed: Vec::new(),
        }
    }

    /// Presses `code` and records the character it typed — the pair a
    /// window's key event carries, read under the user's layout. A press
    /// of a key already down is the OS's own auto-repeat: the entry moves
    /// to the end, as the newest press it is.
    fn press(&mut self, code: KeyCode, ch: char) {
        self.down.insert(code);
        self.typed.retain(|&(c, _)| c != code);
        self.typed.push((code, ch));
    }

    /// Holds a key that types nothing: a modifier.
    fn hold(&mut self, code: KeyCode) {
        self.down.insert(code);
    }

    /// Lets the key up. Its character leaves with it.
    fn release(&mut self, code: KeyCode) {
        self.down.remove(&code);
        self.typed.retain(|&(c, _)| c != code);
    }
}

/// Feeds `input` one frame of the keyboard `keys`; returns whether a key
/// committed the buffer.
fn frame(input: &mut TextInput, keys: &Keys, dt: f32) -> bool {
    let mut canvas = Canvas::new((100, 100), 1.0);
    let mut scene = Scene::default();
    let mut blit_filter = SpriteFilter::Linear;
    let mut vsync = true;
    let mouse_buttons = HashSet::new();
    let ctx = Context {
        frame_diagnostic_draw_calls: 0,
        canvas: &mut canvas,
        scene: &mut scene,
        keys: &keys.down,
        typed: &keys.typed,
        blit_filter: &mut blit_filter,
        vsync: &mut vsync,
        render_size: &mut None,
        bloom: &mut 0.0,
        tone_map: &mut 0.0,
        window: None,
        expected_fps: None,
        mouse: None,
        mouse_buttons: &mouse_buttons,
        mouse_wheel: 0.0,
        exit: &mut false,
        keys_frozen: &mut false,
        close_requested: false,
        gilrs: None,
        frame_processing_ms: 0.0,
        frame_draw_calls: 0,
    };
    input.process_keys(&ctx, dt)
}

/// Types one character: the press, a frame, the release, a frame.
fn type_char(input: &mut TextInput, keys: &mut Keys, code: KeyCode, ch: char) {
    keys.press(code, ch);
    frame(input, keys, DT);
    keys.release(code);
    frame(input, keys, DT);
}

/// A field left [`InputKind::Text`] — the default — takes the characters a
/// layout's keys typed, wherever that layout lives. `+` on a Swedish
/// keyboard sits on the physical US `-` key and `å` has no US position at
/// all, so a polled alphabet answered neither: the keys were held, and the
/// field never learned what they said.
#[test]
fn a_text_field_takes_what_the_users_layout_types() {
    let mut input = TextInput::new();
    assert_eq!(
        input.kind(),
        InputKind::Text,
        "the widest door is the default"
    );
    input.set_focus(true);
    let mut keys = Keys::new();
    type_char(&mut input, &mut keys, KeyCode::Minus, '+');
    type_char(&mut input, &mut keys, KeyCode::KeyV, 'å');
    type_char(&mut input, &mut keys, KeyCode::Digit5, '5');
    type_char(&mut input, &mut keys, KeyCode::Slash, '?');
    type_char(&mut input, &mut keys, KeyCode::Space, ' ');
    assert_eq!(input.buffer(), "+å5? ");
}

/// Two keys down inside one frame arrive in the order they went down: the
/// engine keeps its held characters in press order and the field inserts
/// them in that order.
#[test]
fn keys_held_in_one_frame_arrive_in_the_order_they_went_down() {
    let mut input = TextInput::new();
    input.set_focus(true);
    let mut keys = Keys::new();
    keys.press(KeyCode::Minus, '+');
    keys.press(KeyCode::Slash, '?');
    frame(&mut input, &keys, DT);
    assert_eq!(input.buffer(), "+?");
}

/// A held character is level state, like a held physical key, so the field
/// finds the edge itself: one character for the press, then the keyboard's
/// own repeat — never one per frame.
#[test]
fn a_key_held_through_frames_repeats_at_the_keyboards_rate() {
    let mut input = TextInput::new();
    input.set_focus(true);
    let mut keys = Keys::new();
    keys.press(KeyCode::KeyA, 'a');
    for _ in 0..60 {
        frame(&mut input, &keys, DT);
    }
    let held = input.buffer().chars().count();
    // One from the press, then `REPEAT`'s rate from `INITIAL_DELAY` on:
    // about eleven in a second at this rate, and nowhere near sixty.
    assert!(
        (9..=13).contains(&held),
        "a second of a held key wrote {held} characters"
    );
    assert!(input.buffer().chars().all(|c| c == 'a'));
    // Letting go ends it, and the next press is a fresh edge: one more.
    keys.release(KeyCode::KeyA);
    frame(&mut input, &keys, DT);
    type_char(&mut input, &mut keys, KeyCode::KeyA, 'a');
    assert_eq!(input.buffer().chars().count(), held + 1);
}

/// A chord is not typing: with Ctrl down, the character its key carries
/// stays out of the buffer.
#[test]
fn a_control_chord_is_not_typing() {
    let mut input = TextInput::new();
    input.set_focus(true);
    let mut keys = Keys::new();
    keys.hold(KeyCode::ControlLeft);
    keys.press(KeyCode::KeyA, 'a');
    frame(&mut input, &keys, DT);
    assert_eq!(input.buffer(), "");
}

/// A naming field keeps the punctuation a file name holds — including the
/// `+` and `-` a polled alphabet locked out — and declines what would turn
/// a name into a path. Its letters follow the layout: `å` is a letter.
///
/// The space between the `+` and the `å` is the name's own — two words is the
/// commonest preset name there is. Note what this harness cannot test: it
/// hands the field the characters directly, so a backend that never heard the
/// space bar would leave this test green. The windowed door that turns the
/// press into that character is pinned over it, in
/// `backend::app::a_press_types_its_character_and_the_space_bar_types_one_too`.
#[test]
fn a_name_field_keeps_what_a_file_name_holds() {
    let mut input = TextInput::default();
    input.set_kind(InputKind::Name);
    input.set_focus(true);
    let mut keys = Keys::new();
    for (code, ch) in [
        (KeyCode::KeyN, 'n'),
        (KeyCode::KeyI, 'i'),
        (KeyCode::Minus, '-'),
        (KeyCode::Equal, '+'),
        (KeyCode::Space, ' '),
        (KeyCode::KeyV, 'å'),
        (KeyCode::Digit1, '1'),
        (KeyCode::Period, '.'),
        // The refused ones: two path separators, a shell character, and a
        // wildcard — none of them a name's punctuation.
        (KeyCode::Slash, '/'),
        (KeyCode::Backslash, '\\'),
        (KeyCode::Semicolon, ';'),
        (KeyCode::Digit8, '*'),
    ] {
        type_char(&mut input, &mut keys, code, ch);
    }
    assert_eq!(input.buffer(), "ni-+ å1.");
}

/// A numeral: digits in both modes, and a sign or point only where the
/// field asks for a signed number. What the digits spell is the caller's
/// to judge — a parse that fails leaves the value as it was.
#[test]
fn a_number_field_leaves_a_numeral() {
    let mut keys = Keys::new();
    let mut plain = TextInput::default();
    plain.set_kind(InputKind::Number);
    plain.set_focus(true);
    for (code, ch) in [
        (KeyCode::Digit1, '1'),
        (KeyCode::Minus, '-'),
        (KeyCode::Period, '.'),
        (KeyCode::Digit5, '5'),
    ] {
        type_char(&mut plain, &mut keys, code, ch);
    }
    assert_eq!(plain.buffer(), "15");

    let mut signed = TextInput::default();
    signed.set_kind(InputKind::SignedNumber);
    signed.set_focus(true);
    for (code, ch) in [
        (KeyCode::Minus, '-'),
        (KeyCode::Digit1, '1'),
        (KeyCode::Period, '.'),
        (KeyCode::Digit5, '5'),
        (KeyCode::KeyE, 'e'),
    ] {
        type_char(&mut signed, &mut keys, code, ch);
    }
    assert_eq!(signed.buffer(), "-1.5");
}

/// A mode guards the keyboard, not the caller: [`TextInput::adopt`] still
/// loads whatever the app owns, and a field without the focus takes
/// nothing from either door.
#[test]
fn a_mode_guards_typing_and_the_caller_keeps_its_own_words() {
    let mut input = TextInput::default();
    input.set_kind(InputKind::Number);
    input.adopt("-2.5 dB".to_string());
    assert_eq!(input.buffer(), "-2.5 dB");
    input.set_focus(true);
    let mut keys = Keys::new();
    type_char(&mut input, &mut keys, KeyCode::Digit7, '7');
    assert_eq!(input.buffer(), "-2.5 dB7", "digits still come through");
    let mut quiet = TextInput::default();
    quiet.set_focus(false);
    type_char(&mut quiet, &mut keys, KeyCode::Digit7, '7');
    assert_eq!(quiet.buffer(), "", "an unfocused field takes nothing");
}
