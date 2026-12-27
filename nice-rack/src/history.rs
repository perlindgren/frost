//! Undo and redo, for the rack.
//!
//! The stack itself is [`nice_common::history`], shared with every plugin panel
//! so that the folding rules — a drag is one step, a slip that ends where it
//! began is none, a refused step has not happened — exist once. What lives here
//! is the rack's half: [`RackStep`], the five things an operator does to a rack
//! that are not the sound itself, and the labels the status line speaks.
//!
//! Every way the operator changes a rack ends here, which is what makes the
//! history trustworthy enough to be worth a keystroke: a step is recorded by the
//! same three lines that write the value to its owners, so nothing can change
//! without being written down, and nothing can be written down that did not
//! change.
//!
//! A roster step carries the whole card list on both sides. That is the coarse
//! answer, and it is the right one here. The rack's only door for a structural
//! change is "here is the new card list", which is also how the graph editor,
//! the picker and a dragged card all speak; recording the pair at that door
//! means a rearrange, a local fork and a removal are all one shape and none of
//! them needs a private grammar of inverse edits that could disagree with the
//! editor's own.
//!
//! Sixty-four steps of two card lists is a few hundred kilobytes — a card is a
//! name, a path and a few integers, and the plugin itself is never copied —
//! which is [`DEPTH`](nice_common::history::DEPTH), and more depth than anyone
//! rewinds. What the trims and switches record is the value, not the gesture, so
//! a re-applied step needs nothing that the rack might have forgotten.
//!
//! What a roster step does not carry is the plugin's own saved state: the rack
//! drops a card's bytes when the card leaves, so undoing a removal brings the
//! card back as a fresh instance of the same plugin with its default parameters.
//! Everything the rack itself holds for that card — its trims, its wire
//! switches, its bypass and pause — survives, because those maps keep their
//! entries.

use crate::gui::short;
use crate::runtime::Card;
pub(crate) use nice_common::history::{Command, Direction, History};

/// One thing the rack can undo.
///
/// Cloned, because the caller reads the tip of the stack, hands it to the rack,
/// and only then tells the stack to move; a card list is a handful of names,
/// paths and integers, and the plugin behind it is never copied.
#[derive(Clone)]
pub(crate) enum RackStep {
    /// The card list, before and after.
    Roster { before: Vec<Card>, after: Vec<Card> },
    /// One wire's gain. `side` is the rack's own convention, `is_output`: the
    /// output side is `true` and the input side `false`, so the same word means
    /// the same wire everywhere in the rack. The two jacks keep their half of
    /// the pair — the wire leaving the input jack is on that jack's output
    /// side, the wire arriving at the master is on the master's input side —
    /// but they are named for themselves in the label, where the side would
    /// only add a word nobody reads.
    Trim {
        name: String,
        id: u64,
        side: bool,
        from: f32,
        to: f32,
    },
    /// One wire's switch: whether it stands open.
    Circuit {
        name: String,
        id: u64,
        side: bool,
        from: bool,
        to: bool,
    },
    /// One meter's operation: whether it inverts its terminal. The sibling
    /// of the switch, held apart from it because they are different verbs a
    /// wire's two ends answer independently.
    Polarity {
        name: String,
        id: u64,
        side: bool,
        from: bool,
        to: bool,
    },
    /// One meter's reading mode: whether it runs hot, reading to the
    /// overshoot ceiling and holding its red only above it. The third
    /// operation a wire's two ends answer on their own, after the break and
    /// the phase.
    MeterMode {
        name: String,
        id: u64,
        side: bool,
        from: bool,
        to: bool,
    },
    /// Whether one card is crossed out and passing its dry signal through.
    Bypass {
        name: String,
        id: u64,
        from: bool,
        to: bool,
    },
    /// Whether one card is holding its output silent without letting go of the
    /// plugin.
    Pause {
        name: String,
        id: u64,
        from: bool,
        to: bool,
    },
}

/// Which of the two sides of a card a wire belongs to, in words.
fn side_word(side: bool) -> &'static str {
    if side { "output" } else { "input" }
}

/// Where a trim or a switch sits, named the way the operator sees it. The two
/// runs that hang on nothing instead of a card say so themselves.
fn wire_word(name: &str, side: bool) -> String {
    match (name, side) {
        ("Output", _) => "output wire".into(),
        ("Input", _) => "input wire".into(),
        (name, side) => format!("{name} {} wire", side_word(side)),
    }
}

/// The seat a card holds in the rack: which stage it stands on, which chain it
/// chains along, which columns its lane runs between, and which card it is.
/// Two card lists that agree on this, card for card, describe the same rack,
/// which is what makes it safe to call such a step empty.
type Seat = (u64, u64, Option<u64>, Option<(u64, u64)>);
/// Whether two sets of seats describe one rack. The order the card list is
/// stored in is not part of a rack — the rack is the seats, not the vector —
/// so the two lists are sorted before they are compared, and a step that only
/// shuffles the storage order is recognised as nothing. Sorting works because
/// the card's own id is part of the seat: no two seats of one rack are equal,
/// so an order is enough to line the two lists up.
fn same_seats(mut before: Vec<Seat>, mut after: Vec<Seat>) -> bool {
    before.sort();
    after.sort();
    before == after
}
fn seats(cards: &[Card]) -> Vec<Seat> {
    cards.iter().map(seat).collect()
}
fn same_rack(before: &[Card], after: &[Card]) -> bool {
    same_seats(seats(before), seats(after))
}
fn seat(card: &Card) -> Seat {
    (card.id.0, card.stage, card.branch, card.span)
}

impl Command for RackStep {
    fn label(&self) -> String {
        match self {
            Self::Roster { before, after } => roster_label(before, after),
            Self::Trim { name, side, to, .. } => format!(
                "trim {} to {:+.1} dB",
                wire_word(name, *side),
                f64::from(*to)
            ),
            Self::Circuit { name, side, to, .. } => format!(
                "{} {}",
                if *to { "open" } else { "close" },
                wire_word(name, *side)
            ),
            Self::Polarity { name, side, to, .. } => format!(
                "{} {}",
                if *to { "invert" } else { "uninvert" },
                wire_word(name, *side)
            ),
            Self::MeterMode { name, side, to, .. } => format!(
                "run {} {}",
                wire_word(name, *side),
                if *to { "hot" } else { "plain" }
            ),
            Self::Bypass { name, to, .. } => {
                format!("{} {}", if *to { "bypass" } else { "unbypass" }, name)
            }
            Self::Pause { name, to, .. } => {
                format!("{} {}", if *to { "pause" } else { "resume" }, name)
            }
        }
    }

    fn gesture(&self) -> Option<(u8, u64, u64)> {
        match self {
            // A gain drag is one act along one wire. The tag keeps a trim and
            // a switch on the same wire from folding into each other, which
            // would be one step doing two things.
            Self::Trim { id, side, .. } => Some((0, *id, u64::from(*side))),
            // Everything else is already whole: a click, a drop, a load.
            _ => None,
        }
    }

    fn fold(&mut self, later: &Self) {
        if let (Self::Trim { to, .. }, Self::Trim { to: next, .. }) = (self, later) {
            *to = *next;
        }
    }

    fn is_void(&self) -> bool {
        match self {
            // Two lists that describe the same rack in the same seats are the
            // same rack, however the list happens to be stored: a step like
            // that is not something the operator did, and recording it would
            // put a keystroke on the stack that does nothing.
            Self::Roster { before, after } => same_rack(before, after),
            Self::Trim { from, to, .. } => from == to,
            Self::Circuit { from, to, .. }
            | Self::Polarity { from, to, .. }
            | Self::MeterMode { from, to, .. }
            | Self::Bypass { from, to, .. }
            | Self::Pause { from, to, .. } => from == to,
        }
    }
}

/// Name a roster change the way the operator would: by the card that arrived,
/// left, or moved, and only by the rack when more than one card is involved.
fn roster_label(before: &[Card], after: &[Card]) -> String {
    let gone = before
        .iter()
        .filter(|was| !after.iter().any(|now| now.id == was.id))
        .collect::<Vec<_>>();
    let added = after
        .iter()
        .filter(|now| !before.iter().any(|was| was.id == now.id))
        .collect::<Vec<_>>();
    match (added.len(), gone.len()) {
        (1, 0) => format!("add {}", short(&added[0].name, 20)),
        (0, 1) => format!("remove {}", short(&gone[0].name, 20)),
        _ if before.len() == after.len() => {
            // Nobody came or went, so a card moved. The first one whose seat
            // differs is the one to name, and the rest is the rack's business.
            // Where every seat is still where it was, the list itself moved,
            // which is still worth the word "move": a step that left every
            // seat alone never reaches a label at all, because `is_void`
            // throws it away before it is recorded.
            let moved = before
                .iter()
                .zip(after.iter())
                .find(|(was, now)| seat(was) != seat(now))
                .map(|(was, _)| was)
                .or_else(|| {
                    before.iter().find(|was| {
                        after.iter().position(|now| now.id == was.id)
                            != before.iter().position(|now| now.id == was.id)
                    })
                })
                .map(|card| short(&card.name, 20))
                .unwrap_or_else(|| "the rack".into());
            format!("move {moved}")
        }
        (added, 0) => format!("add {added} cards"),
        (0, gone) => format!("remove {gone} cards"),
        _ => "rearrange the rack".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routing::audio::MASTER_WIRE_KEY;

    /// A seat, spelled the way the rack spells it: which card, which stage,
    /// which chain along it, which columns its lane runs between.
    fn seat_of(id: u64, stage: u64, branch: Option<u64>, span: Option<(u64, u64)>) -> Seat {
        (id, stage, branch, span)
    }

    #[test]
    fn a_seat_is_the_rack_and_the_list_is_not() {
        let one = seat_of(1, 0, None, None);
        let two = seat_of(3, 0, None, Some((0, 2)));

        assert!(
            same_seats(vec![one, two], vec![two, one]),
            "the same cards in the same seats are one rack, however the list is ordered"
        );
        assert!(
            !same_seats(vec![one, two], vec![(two.0, 1, two.2, two.3), one]),
            "a card one stage along is a different rack"
        );
        assert!(
            !same_seats(vec![one], vec![one, two]),
            "a card that arrived is a different rack, whatever the order"
        );
    }

    #[test]
    fn a_step_names_what_was_done_in_the_forward_direction() {
        let trim = RackStep::Trim {
            name: "Tube Drive".into(),
            id: 7,
            side: true,
            from: 0.0,
            to: 6.5,
        };
        assert_eq!(trim.label(), "trim Tube Drive output wire to +6.5 dB");
        let bypass = RackStep::Bypass {
            name: "Tube Drive".into(),
            id: 7,
            from: false,
            to: true,
        };
        assert_eq!(bypass.label(), "bypass Tube Drive");
        assert_eq!(
            bypass.label(),
            "bypass Tube Drive",
            "the label names the act, and the direction is said elsewhere"
        );
    }

    #[test]
    fn the_two_runs_that_hang_on_no_card_name_themselves() {
        let out = RackStep::Trim {
            name: "Output".into(),
            id: MASTER_WIRE_KEY,
            side: false,
            from: 0.0,
            to: -3.0,
        };
        assert_eq!(out.label(), "trim output wire to -3.0 dB");
        let input = RackStep::Circuit {
            name: "Input".into(),
            id: 0,
            side: true,
            from: false,
            to: true,
        };
        assert_eq!(input.label(), "open input wire");
        // The meter's operation names itself the same way the switch does,
        // and un-inverting says so in as many words as inverting.
        let flipped = RackStep::Polarity {
            name: "Delay".into(),
            id: 1,
            side: true,
            from: false,
            to: true,
        };
        assert_eq!(flipped.label(), "invert Delay output wire");
        let calmed = RackStep::Polarity {
            name: "Output".into(),
            id: u64::MAX,
            side: false,
            from: true,
            to: false,
        };
        assert_eq!(calmed.label(), "uninvert output wire");
        // The reading mode says which way the meter was put, on a card and
        // on the rack's own jack, in the same words either way.
        let hot = RackStep::MeterMode {
            name: "Amp".into(),
            id: 4,
            side: true,
            from: false,
            to: true,
        };
        assert_eq!(hot.label(), "run Amp output wire hot");
        let plain = RackStep::MeterMode {
            name: "Output".into(),
            id: u64::MAX,
            side: false,
            from: true,
            to: false,
        };
        assert_eq!(plain.label(), "run output wire plain");
    }
}
