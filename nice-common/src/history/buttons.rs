//! The two arrows beside the cog, drawn and answered in one place.
//!
//! A chord is not available to everyone, and not every panel sits under hands
//! that know it, so every panel in this family that can undo also *shows* the
//! undo: the two Fluent arrows beside its settings cog, dim while that half of
//! the stack is empty. The rack had that as thirty lines inside its background
//! draw; the plugin panels would each have needed their own copy of the same
//! thirty, and the interesting halves — that an empty direction is not hot, that
//! a click only *asks* — are exactly the parts a copy gets wrong.
//!
//! So: [`Pair`] carries where the two glyphs stand and how they are inked, and
//! the two verbs are [`Pair::draw`] and [`Pair::press`]. They take the
//! [`History`] itself rather than two booleans, so a button cannot disagree with
//! the stack it stands beside.
//!
//! Neither one runs anything. A step can move audio, so the panel takes what
//! [`Pair::press`] answered and runs it at the top of its next frame, through the
//! same door the chord uses — the same reason [`crate::chord::Chords`] exists.
use crate::fonts::{ICON_REDO, ICON_UNDO};
use crate::history::{Command, Direction, History};
use frost::{Color, Context};
use std::sync::Arc;

// One helper survives here for the single art value below; the two colours the
// census found copied across seven crates are roles now.
const fn rgb(r: u8, g: u8, b: u8) -> Color {
    Color {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a: 1.0,
    }
}

/// How the two arrows are inked at rest, when the pointer is on one, and when
/// there is nothing left that way.
pub struct Ink {
    /// Nothing to take back that way: a state, not an invitation to ask.
    pub empty: Color,
    /// Something to take back, at rest.
    pub live: Color,
    /// The pointer is over it, and it will answer.
    pub hot: Color,
    pub weight: f32,
    pub z: f32,
}

impl Default for Ink {
    /// The rack's inking, which is what the arrows looked like before the panels
    /// could have them too: the house green for a live arrow under the pointer,
    /// a violet-grey at rest, and a shade under the panel when there is nothing
    /// that way.
    fn default() -> Self {
        Self {
            // One shade under every role it could be confused with, and
            // staying home: an empty arrow reads as *absent*, not as *idle*.
            empty: rgb(88, 84, 102),
            live: crate::style::LIVE,
            hot: crate::style::GREEN,
            weight: 400.0,
            z: 0.2,
        }
    }
}

/// Where the pair stands, how big it is, and how it is inked.
///
/// `at` is the *undo* arrow, the left-hand one; the redo stands `pitch` further
/// along. A panel with its cog at the right edge places the pair by counting back
/// from the cog, which is what the rack does and what makes the three read as one
/// group of window tools.
pub struct Pair {
    pub at: [f32; 2],
    pub pitch: f32,
    pub size: f32,
    /// Half the width and height of the box a click is accepted over. It is
    /// deliberately wider than the glyph: a target this small, on a panel that a
    /// player reaches for with one hand, must not need to be hit exactly.
    pub touch: f32,
    pub ink: Ink,
}

impl Pair {
    /// Standard rack-sized toolbar icons, with room for their pointer targets.
    pub fn toolbar(at: [f32; 2], ink: Ink) -> Self {
        Self {
            at,
            pitch: crate::fonts::TOOLBAR_ICON_PITCH,
            size: crate::fonts::TOOLBAR_ICON_SIZE,
            touch: crate::fonts::TOOLBAR_ICON_TOUCH,
            ink,
        }
    }

    /// The redo arrow, beside the undo one.
    pub fn redo(&self) -> [f32; 2] {
        [self.at[0] + self.pitch, self.at[1]]
    }

    /// Paint both arrows, each in the colour that says what it will do: dim when
    /// that half of the stack is empty, bright under the pointer when it is not.
    ///
    /// A direction with nothing in it is never bright, so the pointer never lights
    /// up a control that would only answer "nothing to undo" — a button that can
    /// only say no is a message, not a button.
    pub fn draw<C: Command>(
        &self,
        ctx: &mut Context,
        icons: &Arc<[u8]>,
        history: &History<C>,
        mouse: Option<[f32; 2]>,
    ) {
        for (at, glyph, live) in [
            (self.at, ICON_UNDO, history.can_undo()),
            (self.redo(), ICON_REDO, history.can_redo()),
        ] {
            let hot = live && self.covers(at, mouse);
            let color = if !live {
                self.ink.empty
            } else if hot {
                self.ink.hot
            } else {
                self.ink.live
            };
            ctx.text(
                at[0],
                at[1],
                icons,
                glyph,
                self.size,
                self.ink.weight,
                color,
                self.ink.z,
            );
        }
    }

    /// Which way the pointer asked to walk, when it clicked on one of the two.
    ///
    /// `None` for a click beside them, and `None` for a click on the dim one: the
    /// empty direction does not answer, and says nothing either — a panel with an
    /// empty stack and a status line of its own has its own way of telling the
    /// operator there was nothing to take back.
    pub fn press<C: Command>(&self, history: &History<C>, mouse: [f32; 2]) -> Option<Direction> {
        if history.can_undo() && self.covers(self.at, Some(mouse)) {
            return Some(Direction::Undo);
        }
        if history.can_redo() && self.covers(self.redo(), Some(mouse)) {
            return Some(Direction::Redo);
        }
        None
    }

    /// Whether the pointer is standing on the box around `at`.
    ///
    /// This is the pair's own bookkeeping, and deliberately not a public question:
    /// a panel that wants to know what its pointer is *on* has the geometry of its
    /// own controls, and answering for the arrows alone would let a panel suppose a
    /// claim about the whole window from one pair of glyphs.
    fn covers(&self, at: [f32; 2], mouse: Option<[f32; 2]>) -> bool {
        mouse.is_some_and(|p| {
            (p[0] - at[0]).abs() <= self.touch && (p[1] - at[1]).abs() <= self.touch
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{Ink, Pair};
    use crate::history::{Command, Direction, History};

    /// The smallest thing a stack will hold: one value folded onto the next.
    struct Move {
        from: f32,
        to: f32,
    }

    impl Command for Move {
        fn label(&self) -> String {
            format!("{:.0} dB", self.to)
        }
        fn gesture(&self) -> Option<(u8, u64, u64)> {
            None
        }
        fn fold(&mut self, later: &Self) {
            self.to = later.to;
        }
        fn is_void(&self) -> bool {
            self.from == self.to
        }
    }

    fn pair() -> Pair {
        Pair {
            at: [-84.0, 0.0],
            pitch: 42.0,
            size: 28.0,
            touch: 18.0,
            ink: Ink::default(),
        }
    }

    #[test]
    fn the_redo_stands_beside_the_undo() {
        let p = pair();
        assert_eq!(p.redo(), [-42.0, 0.0], "undo first, then redo");
    }

    #[test]
    fn a_click_walks_the_way_the_arrow_pointed() {
        let p = pair();
        let mut history = History::new(4);
        assert_eq!(
            p.press(&history, [-84.0, 0.0]),
            None,
            "an empty stack answers nothing"
        );
        history.record(Move {
            from: 0.0,
            to: -3.0,
        });
        assert_eq!(p.press(&history, [-84.0, 0.0]), Some(Direction::Undo));
        assert_eq!(p.press(&history, [-42.0, 0.0]), None, "nothing to redo yet");

        // Take it back the way every caller does: read the tip, run it, and tell
        // the stack once the world has moved.
        history.commit(Direction::Undo);
        assert_eq!(
            p.press(&history, [-42.0, 0.0]),
            Some(Direction::Redo),
            "and the right-hand arrow puts it back"
        );
    }

    #[test]
    fn a_click_between_the_arrows_asks_for_nothing() {
        let p = pair();
        let mut history = History::new(4);
        history.record(Move { from: 0.0, to: 1.0 });
        history.record(Move { from: 1.0, to: 2.0 });
        // Half-way between the two, well outside either box.
        assert_eq!(p.press(&history, [-63.0, 0.0]), None);
        // And a click on the panel somewhere else is nobody's business.
        assert_eq!(p.press(&history, [400.0, 300.0]), None);
    }

    #[test]
    fn the_box_is_wider_than_the_glyph() {
        let p = pair();
        let mut history = History::new(4);
        history.record(Move { from: 0.0, to: 1.0 });
        assert_eq!(
            p.press(&history, [-84.0 + 17.0, 0.0]),
            Some(Direction::Undo)
        );
        assert_eq!(p.press(&history, [-84.0 + 19.0, 0.0]), None);
    }

    #[test]
    fn the_box_is_a_square_around_either_glyph() {
        let p = pair();
        assert!(p.covers(p.at, Some([-84.0, 0.0])), "on the undo");
        assert!(p.covers(p.redo(), Some([-42.0, 0.0])), "and on the redo");
        assert!(
            !p.covers(p.at, Some([-63.0, 0.0])),
            "and neither between them"
        );
        assert!(!p.covers(p.at, Some([-84.0, 20.0])), "nor a line above");
        assert!(
            !p.covers(p.at, None),
            "a panel drawn without a pointer over it has no box at all"
        );
    }
}
