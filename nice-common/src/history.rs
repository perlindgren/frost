//! Undo and redo: one stack, walked by the rack and by every plugin panel.
//!
//! The stack itself knows nothing about what it reverses: it holds a row of
//! commands, runs them backwards when asked to undo and forwards when asked to
//! redo, and nothing else. What a command *is* belongs to whoever uses the
//! stack, which is why the stack is generic and the vocabulary sits beside it —
//! `RackStep` in `nice-rack/src/history.rs`, a step per plugin beside that
//! plugin's write path. An effect parameter is a different command
//! in a different vocabulary — a card, a parameter index, the two values — and
//! it can be added without touching a line of
//! [`History`](crate::history::History), because the stack
//! never learns what its commands mean.
//!
//! This is the one crate the rack and the whole plugin family already share, so
//! the folding rules below exist once. They are subtle enough to be worth it:
//! the difference between a history that behaves and one that appears to have
//! lost a keystroke is a handful of lines in
//! [`History::record`](crate::history::History::record), and every one
//! of them is tested here rather than in ten places.
//!
//! The links in these comments are spelled from the crate root on purpose:
//! `lib.rs` carries a doc comment on `pub mod history` as well, and rustdoc
//! resolves a module's own comments in that outer scope.
//!
//! Two rules carry most of the weight.
//!
//! A command is stored as *both* of its values, never as something that has to
//! be worked out again at replay time. The obvious alternative — record "the
//! operator moved a card", then at undo time ask the rack what used to be
//! there — needs the world to remember what it is about to erase, which is
//! exactly the thing the change itself throws away. Storing the pair makes the
//! undo independent of the state of the world when it arrives, which is what
//! lets it be applied one hundred edits later, or after a load.
//!
//! And a command is what the operator did, not what the mouse did. A gain drag
//! is one undo, not one per frame; a click is one; a drag that comes back to
//! where it started is none. [`Command::gesture`](crate::history::Command::gesture)
//! is how a command says which continuous act it belongs to,
//! [`Command::fold`](crate::history::Command::fold) is how the tip of the stack
//! absorbs a later frame of the same act, and
//! [`Command::is_void`](crate::history::Command::is_void) is how a folded
//! command that turned out to change nothing is taken back out. Without
//! the fold, three seconds of dragging a trim would need three hundred presses
//! of Ctrl-Z, which is not undo, and with the fold but without `is_void`, a slip
//! of the mouse that ends where it began would leave a step that Ctrl-Z appears
//! to have lost.
//!
//! The chord that asks for a step lives beside this module as
//! [`crate::chord`], and the two arrows that ask for it on screen as the
//! `buttons` submodule — which is only there where the `widgets` feature is on,
//! since drawing is all it does, and a link to it would dangle where it is off.
#[cfg(feature = "widgets")]
pub mod buttons;

/// How many steps one stack remembers. A step is two values and whatever the
/// vocabulary beside it carries — two numbers for a panel control, a card list
/// for a rack, never the plugin or the audio behind either — so sixty-four of
/// them is nothing to carry and more depth than anyone rewinds. The point of a
/// bound is not memory: it is that the stack cannot grow without limit across a
/// long set.
pub const DEPTH: usize = 64;

/// Which way a step is being run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Undo,
    Redo,
}

impl Direction {
    /// The word for a status line, so the line says which way the world just
    /// went rather than leaving it to be guessed.
    pub fn word(&self) -> &'static str {
        match self {
            Self::Undo => "Undo",
            Self::Redo => "Redo",
        }
    }
}

/// One reversible act, in the only terms the stack needs.
pub trait Command: Sized {
    /// What was done, as a short phrase in the forward direction — "bypass
    /// Tube Drive" — since that is the act an undo takes back and the act a
    /// redo puts back. It names the act, not the direction: the direction comes
    /// from [`Direction::word`].
    fn label(&self) -> String;
    /// Which continuous act this belongs to, as a tag and two words, or `None`
    /// for an act that is already whole. Two commands with the same gesture
    /// fold within one uninterrupted gesture. Call [`History::break_gesture`]
    /// at press/release boundaries; a drag may record a hundred frames while
    /// remaining a single step. `None` never matches anything, which is
    /// right for a click: two bypasses of two cards, or of the same card twice,
    /// are two acts, not one long one.
    fn gesture(&self) -> Option<(u8, u64, u64)>;
    /// Absorb a later command of the same gesture, keeping this command's
    /// starting value and taking the other's ending value. Callers only ever
    /// call this when the two gestures matched, so a variant that has no
    /// gesture has nothing to do.
    ///
    /// This is why the frames of one continuous act each name the value the
    /// control held before *that* write, and not the value the gesture started
    /// from: the fold keeps the first frame's start regardless, so a frame that
    /// spelled its `from` from the start of the gesture carries nothing new —
    /// except at the one moment it matters. The frame that walks the control
    /// back where it began is then equal in both values, and [`Self::is_void`]
    /// is asked before a fold is looked for, so that frame is dropped without
    /// reaching the tip, and the history keeps a step for a move the operator
    /// has already taken back.
    fn fold(&mut self, later: &Self);
    /// Whether this command leaves the world exactly as it found it, which is
    /// how a gesture that came back to where it started disappears from the
    /// history instead of becoming a step that does nothing.
    fn is_void(&self) -> bool {
        false
    }
}

type WheelGesture = ((u8, u64, u64), std::time::Instant);

/// The stack: what has been done, and what has been taken back.
pub struct History<C> {
    past: Vec<C>,
    future: Vec<C>,
    depth: usize,
    fold_next: bool,
    last_wheel: Option<WheelGesture>,
}

impl<C: Command> History<C> {
    /// A stack that remembers `depth` steps and has done nothing yet.
    pub fn new(depth: usize) -> Self {
        Self {
            past: Vec::new(),
            future: Vec::new(),
            depth: depth.max(1),
            fold_next: false,
            last_wheel: None,
        }
    }

    /// Say that the operator just did something.
    ///
    /// Anything that had been undone is dropped first: the history stops being
    /// a line at that moment, and nobody may pretend that a branch nobody took
    /// can still be redone. A command that changes nothing is dropped without
    /// touching anything else — a slip of the mouse is not allowed to eat the
    /// redo stack. And a frame of a gesture already at the tip is folded into
    /// it rather than added.
    pub fn record(&mut self, command: C) {
        if command.is_void() {
            return;
        }
        self.last_wheel = None;
        self.future.clear();
        let fold = std::mem::replace(&mut self.fold_next, true);
        if fold
            && let Some(tip) = self.past.last_mut()
            && let (Some(here), Some(thence)) = (tip.gesture(), command.gesture())
            && here == thence
        {
            tip.fold(&command);
            // A drag that wandered off and came back leaves a step whose two
            // values are equal. Taking the tip out is what makes Ctrl-Z mean
            // "the last thing that actually changed something".
            if tip.is_void() {
                self.past.pop();
                self.fold_next = false;
            }
            return;
        }
        self.past.push(command);
        if self.past.len() > self.depth {
            self.past.remove(0);
        }
    }

    /// End the current gesture. Call on pointer press/release, discrete edits,
    /// and whenever interaction is cancelled. Later writes must start a new step.
    pub fn break_gesture(&mut self) {
        self.fold_next = false;
        self.last_wheel = None;
    }

    /// Record a control edit using the same drag/wheel grouping policy in every
    /// panel. Discrete commands (`gesture() == None`) never fold together.
    pub fn record_control(&mut self, command: C, dragging: bool) {
        if dragging {
            self.record(command);
        } else {
            self.record_wheel(command, std::time::Instant::now());
        }
    }

    /// Group wheel notches only while they address the same control within
    /// 350 ms. Drags use `record` between explicit gesture boundaries instead.
    pub fn record_wheel(&mut self, command: C, now: std::time::Instant) {
        if command.is_void() {
            return;
        }
        let key = command.gesture();
        let continuing = self.last_wheel.is_some_and(|(previous, at)| {
            Some(previous) == key
                && now.saturating_duration_since(at) <= std::time::Duration::from_millis(350)
        });
        if !continuing {
            self.break_gesture();
        }
        self.record(command);
        self.last_wheel = key.map(|key| (key, now));
    }

    /// The step Ctrl-Z would take back, without taking it back.
    ///
    /// Reading and moving are kept apart on purpose. A host of a stack answers a
    /// structural step with yes or no — a roster that no longer fits the jacks
    /// is refused, and the audio engine may still be busy with the last edit —
    /// and a step that was refused must not have happened to the history
    /// either, or the second press of Ctrl-Z would quietly skip over the thing
    /// the operator is still trying to undo. So the caller reads the tip, tries
    /// it, and calls [`History::commit`] only once the world has moved.
    pub fn undo(&self) -> Option<&C> {
        self.past.last()
    }

    /// The step Ctrl-Shift-Z would put back, without putting it back.
    pub fn redo(&self) -> Option<&C> {
        self.future.last()
    }

    /// Move the tip across, now that the world has actually moved.
    pub fn commit(&mut self, direction: Direction) {
        self.break_gesture();
        match direction {
            Direction::Undo => {
                if let Some(command) = self.past.pop() {
                    self.future.push(command);
                }
            }
            Direction::Redo => {
                if let Some(command) = self.future.pop() {
                    self.past.push(command);
                }
            }
        }
    }

    pub fn can_undo(&self) -> bool {
        self.past.last().is_some()
    }

    pub fn can_redo(&self) -> bool {
        self.future.last().is_some()
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.past.len()
    }
}

impl<C: Command> Default for History<C> {
    fn default() -> Self {
        Self::new(DEPTH)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A command for the stack's own tests: a step from one number to another,
    /// tagged so a run of them on the same key can fold.
    struct Move {
        key: u64,
        from: u32,
        to: u32,
    }

    impl Command for Move {
        fn label(&self) -> String {
            format!("move {} to {}", self.key, self.to)
        }
        fn gesture(&self) -> Option<(u8, u64, u64)> {
            Some((0, self.key, 0))
        }
        fn fold(&mut self, later: &Self) {
            self.to = later.to;
        }
        fn is_void(&self) -> bool {
            self.from == self.to
        }
    }

    fn move_(key: u64, from: u32, to: u32) -> Move {
        Move { key, from, to }
    }

    /// The two halves of one press, done the way every caller does them: read
    /// the tip, run it, and tell the stack to move only once the world has.
    fn take(history: &mut History<Move>, direction: Direction) -> Option<Move> {
        let step = match direction {
            Direction::Undo => history.undo(),
            Direction::Redo => history.redo(),
        }?;
        let step = Move {
            key: step.key,
            from: step.from,
            to: step.to,
        };
        history.commit(direction);
        Some(step)
    }

    #[test]
    fn separate_drags_on_one_control_remain_separate() {
        let mut h = History::default();
        h.record(move_(1, 0, 2));
        h.record(move_(1, 2, 4));
        h.break_gesture(); // release, then another press
        h.record(move_(1, 4, 9));
        assert_eq!(h.undo().unwrap().from, 4);
        h.commit(Direction::Undo);
        assert_eq!(h.undo().unwrap().from, 0);
    }

    #[test]
    fn an_edit_after_undo_never_folds_into_an_older_gesture() {
        let mut h = History::default();
        h.record(move_(1, 0, 1));
        h.record(move_(2, 0, 5));
        h.commit(Direction::Undo);
        h.record(move_(1, 1, 7));
        assert_eq!(h.undo().unwrap().from, 1);
        assert!(!h.can_redo());
        h.commit(Direction::Undo);
        assert_eq!(h.undo().unwrap().from, 0);
    }

    #[test]
    fn returning_to_the_anchor_does_not_reopen_an_older_drag() {
        let mut h = History::default();
        h.record(move_(1, 0, 5));
        h.break_gesture();
        h.record(move_(1, 5, 7));
        h.record(move_(1, 7, 5)); // the second drag momentarily changes nothing
        h.record(move_(1, 5, 8)); // but the pointer is still held
        assert_eq!(h.undo().unwrap().from, 5);
        h.commit(Direction::Undo);
        assert_eq!(h.undo().unwrap().from, 0);
    }

    #[test]
    fn wheel_runs_expire_and_do_not_fold_into_drags_or_replay() {
        let mut h = History::default();
        let now = std::time::Instant::now();
        h.record_wheel(move_(1, 0, 1), now);
        h.record_wheel(move_(1, 1, 2), now + std::time::Duration::from_millis(100));
        assert_eq!(h.len(), 1);
        h.record_wheel(move_(1, 2, 3), now + std::time::Duration::from_secs(1));
        assert_eq!(h.len(), 2);
        h.break_gesture();
        h.record(move_(1, 3, 4)); // drag
        h.record_wheel(move_(1, 4, 5), now + std::time::Duration::from_secs(2));
        assert_eq!(h.len(), 4);
        h.commit(Direction::Undo);
        h.commit(Direction::Redo);
        h.record_wheel(move_(1, 5, 6), now + std::time::Duration::from_millis(2100));
        assert_eq!(h.len(), 5);
    }

    #[test]
    fn a_gesture_folds_into_one_step_that_reaches_the_final_value() {
        let mut history = History::new(DEPTH);
        history.record(move_(1, 0, 1));
        history.record(move_(1, 1, 7));
        history.record(move_(1, 7, 12));
        assert_eq!(history.len(), 1);
        let step = take(&mut history, Direction::Undo).expect("one step");
        assert_eq!((step.from, step.to), (0, 12));
        assert!(!history.can_undo(), "the whole drag is one undo");
        assert!(history.can_redo());
    }

    #[test]
    fn undo_walks_back_and_redo_walks_forward_in_order() {
        let mut history = History::new(DEPTH);
        history.record(move_(1, 0, 1));
        history.record(move_(2, 0, 5));
        assert_eq!(take(&mut history, Direction::Undo).expect("two").key, 2);
        assert_eq!(take(&mut history, Direction::Undo).expect("one").key, 1);
        assert!(
            take(&mut history, Direction::Undo).is_none(),
            "the past runs out quietly"
        );
        assert_eq!(take(&mut history, Direction::Redo).expect("one").key, 1);
        assert_eq!(take(&mut history, Direction::Redo).expect("two").key, 2);
        assert!(
            take(&mut history, Direction::Redo).is_none(),
            "and so does the future"
        );
    }

    #[test]
    fn doing_something_new_ends_the_redo() {
        let mut history = History::new(DEPTH);
        history.record(move_(1, 0, 1));
        history.record(move_(2, 0, 5));
        take(&mut history, Direction::Undo);
        history.record(move_(3, 0, 9));
        assert!(!history.can_redo(), "the road not taken is gone");
        assert_eq!(take(&mut history, Direction::Undo).expect("three").key, 3);
    }

    #[test]
    fn two_controls_are_two_gestures() {
        let mut history = History::new(DEPTH);
        history.record(move_(1, 0, 1));
        history.record(move_(2, 0, 1));
        assert_eq!(history.len(), 2, "one per control, not one long drag");
    }

    #[test]
    fn a_gesture_that_ends_where_it_began_leaves_nothing_behind() {
        let mut history = History::new(DEPTH);
        history.record(move_(9, 0, 1));
        // The operator nudges one value and puts it straight back.
        history.record(move_(1, 4, 9));
        history.record(move_(1, 9, 4));
        assert_eq!(history.len(), 1, "a round trip is not a step");
        let step = take(&mut history, Direction::Undo).expect("the earlier act");
        assert_eq!(step.key, 9, "Ctrl-Z lands on the last thing that changed");
        assert!(!history.can_undo());
    }

    #[test]
    fn a_slip_does_not_eat_the_redo() {
        let mut history = History::new(DEPTH);
        history.record(move_(1, 0, 1));
        history.record(move_(2, 0, 5));
        take(&mut history, Direction::Undo);
        // A drag that goes nowhere is not a new direction for the history.
        history.record(move_(3, 2, 2));
        assert!(history.can_redo(), "the undone step is still there");
        assert_eq!(take(&mut history, Direction::Redo).expect("two").key, 2);
    }

    #[test]
    fn a_refused_step_has_not_happened() {
        let mut history = History::new(DEPTH);
        history.record(move_(1, 0, 1));
        // Read the tip and never commit it: the world said no, and a step the
        // world refused must not have happened to the history either.
        assert_eq!(history.undo().expect("one").to, 1);
        assert!(history.can_undo(), "nothing moved, so it is still next");
        assert!(!history.can_redo(), "and nothing has been taken back");
        assert_eq!(
            take(&mut history, Direction::Undo).expect("one again").to,
            1
        );
    }

    #[test]
    fn the_stack_stops_at_its_depth() {
        let mut history = History::new(3);
        for key in 0..10 {
            history.record(Move {
                key,
                from: 0,
                to: 1,
            });
        }
        assert_eq!(history.len(), 3);
        assert_eq!(take(&mut history, Direction::Undo).expect("nine").key, 9);
        assert_eq!(take(&mut history, Direction::Undo).expect("eight").key, 8);
        assert_eq!(take(&mut history, Direction::Undo).expect("seven").key, 7);
        assert!(!history.can_undo(), "the oldest steps have gone");
    }

    #[test]
    fn a_new_stack_has_nothing_to_take_back() {
        // A stack is born with the panel it belongs to, which is the whole of
        // what makes it true: a plugin instance loaded from a session is a new
        // piece of work, and the steps that made the previous one cannot be
        // applied to this one. So there is nothing here to forget, and nothing
        // that can be taken back before the operator has done a single thing.
        let history = History::<Move>::default();
        assert!(!history.can_undo());
        assert!(!history.can_redo());
    }
}
