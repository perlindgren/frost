# Structural graph editing

The rack document is an ordered series-parallel expression, independent of pixel
coordinates and column spans:

- `Plugin(id)` is one existing CLAP instance.
- `Series(children)` passes each child's output to the next child.
- `Parallel(children)` feeds the same input to every child, in top-to-bottom
  order, and sums their outputs at a local join.
- `Empty` is the rack with no plugins (input passes to output).

A plugin ID occurs exactly once. Editing never clones an instance, changes its ID,
resets its parameters, or silently distributes a shared processor across paths.
Audio reconfiguration still follows the existing stop/snapshot/reuse protocol.

## Operations and drag events

| Intent | Operation | Drop zone |
|---|---|---|
| Insert in series before a plugin | `Before(target)` | Left of its card |
| Insert in series after a plugin | `After(target)` | Right of its card, before its existing outgoing connection |
| Create a local parallel branch above a plugin | `Above(target)` | Top of / directly above its card; above its outgoing wire |
| Create a local parallel branch below a plugin | `Below(target)` | Bottom of / directly below its card; below its outgoing wire |
| Insert before a complete fork | `BeforeFork(scope)` | Wire immediately before that fork's split |
| Insert after a complete fork | `AfterFork(scope)` | Wire immediately after that fork's join |
| Add at the end | `Append(id)` | A new CLAP file without a local drop target |
| Remove an instance | `Remove(id)` | Card's × |

Moving is **detach, insert, normalize**, as one transaction:

1. Validate unique IDs and that the target exists. Capture the exact group for a
   wire target before detaching anything. Every visible fork carries its own
   group scope; the first card's identity does not identify a nested fork.
2. Remove the moving plugin from its old position, closing its serial gap. An
   emptied branch disappears rather than becoming an implicit dry-signal branch.
3. Insert around the target plugin (or outside the targeted fork). Every subtree
   not involved in the edit retains its wiring and branch order.
4. Remove empty groups, unwrap one-child groups, flatten adjacent serial groups,
   and flatten directly nested parallel groups in order. Thus redundant splits
   and joins fold into a single multiway junction whenever equivalent.
5. Validate the resulting expression and its audio widths before adopting it. An
   arrangement whose widths disagree is answered by folding the wire a card needs
   folded rather than by refusing the gesture, and the fold is written into the
   expression with it; see *Width folds* below. Failed edits leave the running
   document and plugin states intact.

Normalization does not distribute `Series(Parallel(...), Parallel(...))` into
independent paths: doing that would duplicate plugin instances and change sound.
Moving a plugin beside another affects that one plugin, not its whole former
branch. Moving within a branch, between branches, out of a fork, or across stages
uses precisely the same operation.

Internal drags and OS file drops use the same hit-test and operations. A new file
is given a new ID, appended, then moved to its selected target. Card faces take
precedence over nearby wires. The incoming/outgoing fork wire carries its exact
scope and shows a normal vertical insertion bar; the circles themselves are not
drop targets. A
release on the dragged card or in distant empty space cancels an internal move.
Escape and loss of pointer likewise cancel. A release without a drag still opens
the editor. Numeric controls/meters retain priority over graph dragging.

## Agreed example sequence

`S(...)` means series, `P(...)` means ordered parallel branches. T = Tuner,
D = Dist, E = Echo, C = Ecomplex, W = Wah.

| Action | Result |
|---|---|
| Start | `S(T, P(S(D,C), E))` |
| Echo between Dist and Ecomplex | `S(T,D,E,C)` |
| Dist below Ecomplex | `S(T,E,P(C,D))` |
| Tuner left of Dist | `S(E,P(C,S(T,D)))` |
| Dist right of Ecomplex, before join | `S(E,P(S(C,D),T))` |
| Add Wah before Tuner | `S(E,P(S(C,D),S(W,T)))` |
| Wah below Dist | `S(E,P(S(C,P(D,W)),T))` |
| Echo above Ecomplex | `P(S(P(E,C),P(D,W)),T)` |
| Dist right of Echo | `P(S(P(S(E,D),C),W),T)` |
| Wah right of Dist | `P(S(E,D,W),C,T)` |

Both the expression tests and a replay through GUI hit-testing cover this
sequence. Additional tests cover all move pairs/directions in small nested racks,
branch isolation during DSP lowering, normalization, invalid IDs/targets,
adjacent/self moves, removals, exact fork scopes, settings/geometry round trips,
and non-overlapping nested layout. The opt-in native CLAP recovery test exercises
parallel/serial moves and removal using the repository's Tuner export.

## Execution, display, and persistence

The audio compiler lowers the expression directly into plugin, mixer and explicit
channel-map nodes. Each parallel group owns its own mixer: an unrelated branch
at the same visual column is never joined there. The deterministic execution
priority follows branches top-to-bottom, while respecting dependencies. Buffers,
latency compensation, timing observations and native lifetime management stay in
the existing engine/CLAP adapter.

The structural canvas derives slots, cables, split/join rings and drop scopes
from that same expression. It does not reconstruct connections from coordinates.
Scroll extents account for chain length, not merely the number of stages.

RON saves the expression in the first plugin entry's optional `routing` record.
All live cards retain the shared expression, so deleting its first instance does
not lose routing. Plain string tags (`kind: "parallel"`, `kind: "series"`,
`kind: "plugin"` with `id`) survive the shared settings code's RON value and
window-geometry updates. A plugin wearing a fold adds `fold: true`; a card without
one writes no extra field, so every file written before folds existed is byte for
byte the file it was, and a fold worn by anything that is not a plugin is refused
rather than read as a shape nobody wrote. Plugin states, paths, trims, mute/pause
and editor geometry retain their existing format. No JSON or dependency changes
are needed.

Old stage/branch/span files are imported when their spans have an unambiguous
structured interpretation. Their legacy metadata remains a compatibility
projection, not the authority after migration. Crossing spans are refused for
structural editing rather than guessed or silently rewired. The legacy reader
and renderer remain available for such old files, and autosave does not panic.
The restored three-branch rack is an unambiguous import.

### Width folds

A card whose input width differs from the wire reaching it can still be seated:
its plugin record carries `fold: true` beside its `id`, and that word is the whole
of the mechanism. The audio compiler folds the arriving wire to the card's own
input wherever the card stands in the expression, using the same channel-map node
the rack's two jacks use — a stereo pair averaged into one channel, a single
channel duplicated into two — so the circle the canvas draws on that wire is drawn
because the graph has the node, never because the canvas expected one.

Three rules keep it narrow:

- The fold belongs to the card, not to the column. A drag carries it and a removal
  takes it away, and a card standing where the widths already agree keeps the word
  and grows nothing: no node, no circle, no change to the sound.
- It buys nothing for the card behind it. Folding the second card of a chain leaves
  a third refused by name if its own wire still disagrees, which is what separates
  a conversion a document names from a licence to convert anywhere.
- Where the arrangement folds anyway, the word is not written. The rack's own
  jacks and the head of a branch convert as part of the split and the mix, so a
  card seated there is never asked to want it.

An operator is told which way a drop went: an arrangement that needed a fold is
answered with the card's name and both widths, in the same sentence the refusal
uses and with a different ending.

The lane projection at `Flow::lanes` cannot say any of this — a lane is a span and
a list of cards — so a rack whose expression no longer exists comes back without
its folds, exactly as it comes back without its nested forks. That is one more
reason the expression, and not the compatibility projection, is what the rack
saves and reloads.

New nested documents should be edited with this version of Nice Rack; an older
binary understands only the compatibility lane projection and cannot preserve
all nested routing semantics.

### A rack inside a rack says its width

A card can be a rack, and a rack has two rows that name its jacks. Nothing in
CLAP lets a plugin tell its host that its buses changed shape — the port list
answers about the layout the host selected, not about the row the operator has
just moved — so a hosted rack publishes its ends as three hidden,
non-automatable parameters instead: the input width, the output width, and a
revision that moves whenever its document does. An ordinary parameter query
reads all three; the generic parameter view never sees them.

A rack holding a rack reads them on its own beat, a quarter second at a time,
and follows what it hears:

- The card is asked to wear the announced pair through its own port-config
  list, the same question a drag asks, and then the plan is asked what it can
  wire — the drop's own door, so the three rules above are the whole law here
  too, fold and refusal included.
- The announcement, or the engine's refusal of it, is said on the message line
  with the card's name in it. Each announcement is followed once: a refusal is
  remembered as said, and the same words are not refused again every quarter
  second.
- What moves is the wiring between the holder's jacks, never the jacks: the
  pair a caller selected at the start is that caller's to keep, and a
  narrower channel is carried on it the way a mono output has always been
  carried on a stereo pair.

A revision that moved with no width moving is a nested document edited behind a
panel the outer rack never opened, and the byte-state kept for that card is
yesterday's picture; the outer rack asks every instance what it is on that beat,
so the next save writes what the plugins say they are now.

## Equivalent drop slots

The UI caches a semantic drop table for each routing expression and dragged ID.
Candidates are compared by their complete normalized result **after detachment**.
Each distinct ordered graph has one canonical target and one insertion marker:

- After A / before its serial successor B share the cable midpoint.
- Below A / above adjacent parallel sibling B share the gap midpoint when both
  actually produce the same local graph. Forking a member of a longer serial
  branch is not confused with adding an outer parallel branch.
- A serial endpoint next to a fork shares the fork's adjacent wire target.
- After a join / before the next split share one serial slot.
- Card-face and wire above/below gestures use the same Above/Below operation;
  the old Over/Under variants have been removed.
- Self/adjacent moves that reproduce the unchanged document have no drop marker.

Branch order is part of equivalence: top-to-bottom execution is preserved.
Internal moves and external file drops use this same table. Pointer movement and
scrolling reuse it; the potentially more expensive graph comparisons run only
when the routing or dragged instance changes.

## A hosted card's editor gets a window of its own

A click on a card of a hosted rack opens that card's editor in a top-level
frame window, the standalone's answer rebuilt without the `winit` loop a hosted
rack does not own: `rack-window-input` registers one class and makes frames
(`open_frame`), their procedure fills the frame with the editor seated in it on
every `WM_SIZE` and hides it — destroys nothing — when the operator closes it,
and the panel's existing frame beat is where the seat is kept (`Frames` in
`nice-rack/src/frames.rs`). The frame answers to the host's own top-level
window, named through `nice_plugin::WindowState` (`adopted`, a weak baseview
handle, so a window the host took back answers nothing): it minimises with the
host and the panel's death takes it down. The embed is the same CLAP
`create`/`set_parent` door the standalone uses, and so is the settle — once a
resized frame's operator lets go and the frame stands still for a beat, the
plugin's own `adjust_size` answers what shape it may be and the frame snaps to
it — as is the remembering: that same beat writes the resting rectangle to the
rack's `editor_geometry`, one document write per drag rather than per frame.
Neither the settle nor the remembering runs *during* a drag: the window
manager's modal drag loop runs on the very thread the panel is drawn on, and a
`resize_editor`, a `SetWindowPos` and a document write made from inside that
loop — sixty a second, one per drag step, as an earlier revision did — compete
with the drag for the thread, and moving and resizing card windows were
sluggish for it. The frame procedure marks the grab (`WM_ENTERSIZEMOVE` to
`WM_EXITSIZEMOVE`, move or size noted from the first `WM_MOVING` or
`WM_SIZING`), and the seat beats against the mark: a title-bar move parks the
editor's forced paints (`nice_common::frame::park_paint`, and the paint pump
sleeps while the mark stands — a window being moved needs no repaints, and a
paint forced into the drag loop is paid by the drag), a sizing move parks
nothing — its client chases the border and the editor follows live — and the
moment the drag lets go, the beat settles, snaps and remembers, once.
A title-bar close, a card struck from the
roster, the plugin closing its own view and the panel's death each take the
seat down through the host, the plugin told before its child window dies; an
editor is a view, so the instance and its state keep their seats through all of
it, and a nested rack behind that editor keeps publishing its widths.

Where no window can be opened — a refusing plugin, a platform whose frame
doors are not built — the click falls back to the parameter overlay and says
so, which is what every hosted click used to do. One clock rules each frame:
the seat stamps the editor's child with `nice_common::frame::host_paces`, the
beat law every panel of the family reads, so the paint pump's retrace beat is
the only drummer; unmarked the panel would also keep baseview's 15 ms redraw
timer, and the two clocks together read on the header as 117 fps over a 60 Hz
display. The nested rack that reported that reading beat to a second drummer
of another shape — inside the standalone it was the rack's own inline poke
and the paint pump, one beat apart — and that drummer answers the same law
where it lives: the poke stamps its tick on the child and the pump stands
down while the tick is fresh (`docs/windows-editor-frames.md`).
