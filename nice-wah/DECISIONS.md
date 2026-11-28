# nice-wah design decisions

What this crate is, why each part is shaped the way it is, and what is an
assumption rather than a fact. The behavioural contract lives in
[README.md](README.md); this file is the reasoning behind it, in the order a
reader hits it.

The file was opened by the undo work, so what it records so far is that work's
reasoning. The filter, the follower and the three voices are argued for in the
README, including the fact that nobody published the numbers behind a voice; no
`A-n` assumption numbers are used here yet, because this crate has not taken any
of that kind since the file began.

## Undo, and where its two arrows stand

Ctrl-Z walks the knobs, and so does a click on either of the two arrows beside
the voice buttons. None of that machinery is this crate's code:
[`nice_common::history`](../nice-common/src/history.rs) holds the two stacks and
the folding rule, [`nice_common::chord`](../nice-common/src/chord.rs) turns the
window's keyboard events into "undo" or "redo", and
[`nice_common::history::buttons`](../nice-common/src/history/buttons.rs) draws
the arrows out of the stack itself, so a button cannot disagree with the thing it
stands beside. What lives here is the panel's vocabulary — `Step` in
[src/ui.rs](src/ui.rs) — and the doors every number goes through.

**The vocabulary, and what folds onto what.** Three kinds of act, and each names
itself: `Step::Knob { knob, from, to }` for one of the six knobs, `Step::Pedal`
for the treadle, `Step::Voice { voice, from, to }` for a voice button, whose
`from` and `to` are five numbers each. A step carries **both** values, never a
reference to what used to be there: a step is walked a hundred frames after it
was made, quite possibly after automation had already moved the same parameter,
and a step that had to ask what the knob said before would find that nothing
remembers. The folding key is the control, not the gesture: a knob is keyed
`(0, column, 0)` where the column is the place the panel meets that knob at,
spelled once in `Step::column`; `a_step_names_the_control_and_where_it_left_it`
holds those numbers against `Knob::ALL`, so a run of frames, or of wheel notches,
over one knob lands on one step and two knobs never land on one another's.

The treadle is keyed one past the last knob's number — `Step::PEDAL ==
Knob::ALL::len()` — rather than by a variant of `Knob`, because `Knob` is the type
that names a knob and a seventh variant would be a lie about the panel: there are
six knobs and a pedal bar, and the parameter list says so. It is a distinct
key all the same, which is the whole point: `a_treadle_never_folds_onto_the_knob_it_follows`
holds it. A voice button is keyed `None`, because a gesture with no next frame
has nothing to fold: five numbers moved at once, the operator's hand came off the
panel, and the next thing they do — however much it looks like the last — is a
different act.

**Where the record sits, and why the walk needs a flag.** Every number this
panel writes goes through one of three doors: `set_knob`, `set_position`,
`apply_voice` — each writes the value and then writes the step down. A drag comes
through none of them, because a door opens and closes the host's gesture and a
drag is one gesture stretched over a hundred frames — the press opens it and the
release closes it — so each frame writes through `write_param`, the door's inner
half, and records itself. A voice's five numbers have an inner half of their own,
`write_voice`, shared by the button and by the walk. The walk runs through the
doors so a host hears an undone move as the write it is — so the walk carries
`replaying`, which keeps a door from writing down the
step the panel is busy stepping back. The other shape was available: record at the
pointer's acts instead — release, notch, click — and no flag would be needed,
because the walk would never pass the recording. It was rejected because the
panel would then hold two lists of which writes count, one at the acts and one at
the doors, and those two lists are exactly the kind of pair that comes apart.
With the record at the doors, "every write is on the record" is a fact about the
code's shape rather than a rule somebody has to remember.

**A drag frame's `from` is that frame's own previous value, not the grab.**
`History::record` checks `is_void` *first* and returns, touching nothing, before
it looks for a tip to fold into. So the frame that carries a knob back to where
the hand picked it up has to arrive holding two *different* numbers — the value
the frame found and the value it wrote — so that it folds, and the tip it folds
into becomes void, and the stack takes the tip out. Spell `from` from the grab
instead and that last frame is void on arrival: it is dropped before it can fold,
and the history keeps a step for a drag the operator has already taken back. The
rule is written into `Command::fold` in
[`nice-common/src/history.rs`](../nice-common/src/history.rs), where the stack
lives. `nice-eq`, `nice-echo`, `nice-clone`, `nice-dist` and `nice-ecomplex`
spelled their drag frames from the grab when this crate was written, while their
own stack tests already spelled them frame by frame, so those five were corrected
in the pass that settled the rule.
`one_drag_down_a_knob_is_one_step_back` and
`a_run_of_writes_folds_onto_its_own_knob_and_a_voice_button_stands_alone`
both end with an out-and-back drag and assert that nothing is left to undo.

**The arrows stand where the voice buttons leave room.** The corner they would
have occupied — the panel's top right, where the reference card puts them —
belongs to the voice row in both builds: the row is right-aligned to
`w/2 − 24·fit` whatever the build, and the settings cog that shares that corner
in standalone is not there in a host, so nothing that is always drawn may be
counted on to make room for them. They therefore hang off the left end of the
row, on the title's line: `at = voice_x[0] − voice_half[0] − 20 − 26`, pitch 26,
glyphs 20, click boxes ±12. Measured at the smallest window the panel may be
resized to and up — 560 × 380, the reference 860 × 440, and 1 600 × 1 000 — the
redo's box ends **8.0 px** short of the first voice plate's box at all three, the
two boxes never touch each other, and the pair's floor sits at 158.5, 178 and 458
against the knobs' hit squares at 23.5, 34 and 34 and the meter captions at 144.7,
150.5 and 430.5. Those are the numbers
`the_arrows_stand_where_the_voices_leave_room` holds, at a glyph metric of 0.7 em
where Fira Code advances 0.6, so every clearance quoted is an understatement; the
assertion asks for seven pixels where the placement leaves eight, so the last
place of a subtraction is not what makes the test pass. The glyphs are fixed
pixels on a row that scales, so at the smallest window the pair is the largest
target on the panel in proportion — which is the right way for it to lean.

The ink is `Ink { z: 0.5, ..Default::default() }`: 0.5 is the depth this panel
paints its plates, captions and readouts at, so the arrows belong to the chrome
they are counted from rather than floating above it, and the tooltip prints at
0.61, which keeps the one thing that must be on top of everything above them.
The reference card's pair uses 1.0, which is its own chrome layer and not a rule.

**One save per act.** The panel writes its settings file when an act ends: a
release, a notch, a voice click, one write at the end of a walk. Not per frame —
a drag is a hundred frames, and the undo record is not a reason to rewrite a file
a hundred times a second.

**Nothing is persisted, and the two halves live apart.** The stack is in the
panel; the box the window's chord goes into is in the window. A standalone window
whose audio device disappears rebuilds its panel, and the new panel starts with
an empty history while the box it drains is the same box the window always held.
That is fine and intended: undo is this sitting-down's doing, not the patch's.

**The last thing worth knowing before reading the tests.** On two of the six
ranges, `range.unnormalize(range.normalize(x))` is not the identity: measured
over 200 008 stepped samples, 3 625 values of the Q range (0.7–12) and one of the
taper range (−1…+1) come back a unit in the last place off — `−0.4`, one of
CLASH's own numbers, returns as `−0.39999998`. A knob's drag law computes its
value through exactly that pair, so a press on RESONANCE or TAPER with no motion
after it can record a step one ulp wide. It is left as it is.
The value really was written, so the step is a true record of something that
happened; inventing a tolerance would mean a panel that quietly refuses to
remember a change it just made, and the drag path is the reviewed shape.
