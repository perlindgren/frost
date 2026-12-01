//! Modal dialogs: one question, asked of the whole window.
//!
//! [`confirm`] is the family's only modal so far — the question a panel
//! cannot ask a control: *are you sure?* A dim veil covers the window, the
//! question sits at its centre, and the two answers such a question has —
//! **yes** and **no** — wait under the player's pointer. Escape answers no,
//! because a question the player never meant to ask deserves the answer
//! that changes nothing.
//!
//! The modal owns no state between frames. Whoever is asking holds the
//! question open — draws [`confirm`] every frame until it answers — and
//! keeps the panel's own pointer suppressed for as long as the question
//! stands, the same courtesy the panel already extends to open dropdowns.

use crate::knob::{GREEN, MUTED, PANEL, TEXT};
use frost::{Color, Context, KeyCode};
use std::sync::Arc;

/// The answer a modal has received.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    Yes,
    No,
}

/// The words on the two buttons — the family speaks lowercase.
pub const YES: &str = "yes";
pub const NO: &str = "no";

/// Draw `question` at the centre of the window and report this frame's
/// answer: `Some` on the frame the player clicks a button or presses
/// Escape, `None` while the question stands. `pressed` is the frame's
/// left-press edge; the veil takes every click, which is why the modal is
/// drawn last, over everything, at a `z` above the panel's ordinary face.
pub fn confirm(
    ctx: &mut Context,
    font: &Arc<[u8]>,
    window: [f32; 2],
    fit: f32,
    z: f32,
    question: &str,
    pressed: bool,
) -> Option<Answer> {
    const SIZE: f32 = 14.0;
    let size = SIZE * fit;
    let question_w = ctx.text_width(font, question, size, 700.0);
    let half = [
        ((question_w + 32.0 * fit) / 2.0).max(110.0 * fit),
        46.0 * fit,
    ];
    // The veil says the panel cannot be touched; the box says where the
    // answer lives. Centred in the window, because that is where a question
    // deserves to be met.
    ctx.rectangle(
        0.0,
        0.0,
        window[0] / 2.0,
        window[1] / 2.0,
        Color {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.5,
        },
        z,
    );
    ctx.rectangle(0.0, 0.0, half[0], half[1], PANEL, z + 0.01);
    ctx.text(
        0.0,
        half[1] - 22.0 * fit,
        font,
        question.to_owned(),
        size,
        700.0,
        TEXT,
        z + 0.02,
    );
    // Two buttons, yes on the left and no on the right, each a box that
    // brightens under the pointer before it is trusted with an answer.
    let button_half = [28.0 * fit, 12.0 * fit];
    let at = [
        [-half[0] / 2.0, -half[1] + 22.0 * fit],
        [half[0] / 2.0, -half[1] + 22.0 * fit],
    ];
    let mouse = ctx.mouse_position();
    let mut answer = None;
    for (index, word) in [YES, NO].into_iter().enumerate() {
        let at = at[index];
        let hot = mouse.is_some_and(|mouse| {
            (mouse[0] - at[0]).abs() <= button_half[0] && (mouse[1] - at[1]).abs() <= button_half[1]
        });
        let face = if hot {
            Color {
                r: PANEL.r * 1.6,
                g: PANEL.g * 1.6,
                b: PANEL.b * 1.6,
                a: 1.0,
            }
        } else {
            Color {
                r: PANEL.r * 0.7,
                g: PANEL.g * 0.7,
                b: PANEL.b * 0.7,
                a: 1.0,
            }
        };
        ctx.rectangle(
            at[0],
            at[1],
            button_half[0],
            button_half[1],
            face,
            z + 0.015,
        );
        let ink = match (index, hot) {
            (0, false) => GREEN,
            (1, false) => MUTED,
            _ => TEXT,
        };
        ctx.text(
            at[0],
            at[1],
            font,
            word.to_owned(),
            12.0 * fit,
            700.0,
            ink,
            z + 0.02,
        );
        if pressed && hot {
            answer = Some(if index == 0 { Answer::Yes } else { Answer::No });
        }
    }
    if answer.is_none() && ctx.key_down(KeyCode::Escape) {
        answer = Some(Answer::No);
    }
    answer
}
