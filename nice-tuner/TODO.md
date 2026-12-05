# Nice Tuner — what is not yet true

The face answers from a tuning family the factory chose: the rows in
`TUNINGS`, the derivation law that lets any seat — four strings or
eight, guitar or bass — read its notes off the chosen six, and a name
in the settings file pointing at one row. This file records what that
promise does not yet cover.

## Tier 1 — asked for by name

**Custom tunings: the list is compiled, not owned.** An operator who
plays a row the factory never printed — a personal open tuning, a
banjo fifth hung on a six-string course, a thirty-second tuning from
an annotated score — has no door: `TUNINGS` is a `static` table, the
dropdown is exactly that table, and the settings file stores one of
its names. The day the tuner grows a custom-tuning feature, most of
the machinery is already paid for:

- the derivation law (`tuning_strings`) reads any ascending six and
  answers every seat from it — it has never known a row was built-in
  or not, and it refuses a warped neck (a string lower than the one
  below it) for free;
- a row whose name begins `Bass` inherits the bass derivations the
  same way, so a custom bass tuning needs no new law;
- the dial's name cache is keyed by (tuning name, count), and
  `note_name` spells any MIDI number, so a new row names itself on
  the horseshoe;
- the settings file stores tunings by *name*, so stored pictures of
  old sessions survive a longer list; the preset picture carries the
  dropdown *position*, and appending custom rows after the builtins
  keeps every stored position honest.

What is not designed is the storage — a `custom_tunings` list beside
the preferences, six ascending numbers and a name each — and the
editor: the face has no room for a six-field grid, so the honest
candidates are a popup list shaped like the dropdown it extends, or
rows the operator edits where presets are edited. Nobody should ship
a text grid before deciding which; the note exists so the decision is
made on its merits, not in a hurry.

## Tier 2 — known, small, waiting on its reason

**The detector's floor stops above the extended bass.** The pitch
window is floored at 30 Hz — enough for the six-string bass's low B
(B0, 30.9 Hz) — but not the seven and eight-string bass seats' low F#
and F (23.1 and 21.8 Hz). Those seats can *name* those strings on the
dial; the latch will not find them. Lowering the floor is bought with
window length, and window length is latency; the trade is the
detector's own law and has not been re-priced since the bass rows
arrived.
