# nice-eq design decisions

What this crate is, why each part is shaped the way it is, and what is an
assumption rather than a fact. The behavioural contract lives in
[README.md](README.md); this file is the reasoning behind it, in the order a
reader hits it.

Numbered `A-n` labels mark design assumptions: quantities nobody published,
chosen by us, and the reason for the choice.

## Why a mode selector at all

The ask was a set of equalisers under one plugin, with `g7` first. A mode is
here a **band table**, nothing more: seven centre frequencies, seven shapes,
seven widths. Every parameter a host sees — the seven band gains, the output
trim, the analyser settings — exists whatever the mode says, so adding a mode
later cannot rename a parameter, orphan an automation lane, or move a fader on
someone's control surface. `mode` is a stepped parameter whose positions are
appended, never inserted, which is the rule every stepped selector in this
workspace follows.

That is the whole design: a mode is data read by the DSP, not a second plugin
sharing a crate. A mode change mid-playback is therefore a coefficient
crossfade, the same path a fader drag takes — no fade-to-silence machinery,
because the blend already exists for the smaller case.

## The g7 grid, and what the reference document is

`g7` is the seven-band octave ladder, ±15 dB per band, ±15 dB of output trim:
100, 200, 400, 800, 1.6 k, 3.2 k, 6.4 kHz, lowest at the left. The subject is
the 1987 BOSS GE-7; the name on this crate is ours.

The one primary document in hand is a PDF of a **redrawn GE-7 circuit
schematic** (`BOSS GE-7.pdf`, title block "BOSS GE-7", drawn by an individual,
carrying a mod note and a private e-mail address — so a fan's redraw, not a
manufacturer's service sheet, and its provenance is stated rather than
assumed). It was read geometrically, because it has no text layer at all:
Distiller outlined every label, and the file is one Letter-size page of black
ink on a 9.32 pt CAD grid. Three facts came out of it, and they are the only
things taken from it:

- the seven frequency-determining potentiometers are labelled **"10K Lin"** —
  linear-taper parts — at octave-spaced centres **100 Hz … 6.4 kHz**;
- one note reads **"Arrow indicates Up/Boost"**, which is why every fader here
  boosts upward;
- the ladder runs to **6.4 kHz** at the top, and one of its labels does not
  match the specification: the potentiometer the published figures put at
  **1.6 kHz** is written **1.5 kHz** at VR5 in this drawing. The table says
  1.6 kHz, because a drawing that renames one band cannot overrule the six
  that agree.

The published specification — the same 100 Hz … 6.4 kHz octave ladder at ±15 dB
that every retailer and manual restates — is what the table is written against,
and the drawing agrees with six of its seven labels. The manufacturer's own
service notes for the unit are linked, with the RBJ cookbook the coefficients
actually come from, in
[docs/plugin-inspiration.md](../docs/plugin-inspiration.md); those service notes
were not read part by part to derive anything here, and this crate claims no
measured match to the machine.

What the document does *not* contain is the front panel: no slider, no slot, no
knob outline anywhere in 17 046 stroke segments. So the physical pitch of the
original's faders is not something this file can testify to. The row here —
seven band rails and a trim — takes its x from this panel's own analyser axis
(A-12), which leaves the schematic and the photographs out of it entirely; an
octave ladder lands on an even spacing on a log axis in any case, and the trim,
having no frequency to be placed by, stands at the end of the axis.

Per-band topology is **not** derived from the schematic either: six TL022
triangles and a wire net do not identify which section is which without
component values read off a drawing we did not read part by part. Hence:

**A-1 — the bands are textbook sections at nominal centre frequencies.** Six
RBJ peaking bells and one high shelf, computed from the Audio-EQ-Cookbook
formulae in normalised form. No attempt is made to reproduce the GE-7's
transistor-buffered op-amp network, its headroom, or its +4 dBu output stage.
This is an equaliser *in the shape of* the GE-7's controls, not a circuit
translation.

**A-2 — bell Q = 1.4, shelf Q = 0.707.** At octave spacing, Q = 1.4 puts a
band's half-gain points roughly ±0.4 octave from its centre, so two neighbouring
bands overlap rather than standing apart. That number is chosen against a
listening criterion written as a test, and measured against it: pushing one band
to +15 dB moves its own label by 15.0 dB, the next label by 3.4 dB and any label
two steps off by less than 0.8 dB — one slider reads as one slider. With every
band at +15 dB the curve runs from +23.5 dB at the labels down to +11.2 dB in
the hand-over valley between the 3.2 kHz bell and the shelf, and no third-octave
step is larger than 4 dB. So the ladder lifts a contour and never cancels
anything anywhere: the deepest point of the all-up curve is still 11 dB *up*.
Q = 0.707 on the shelf is the maximally-flat value of the shelf's own family: a
shelving section with a higher Q overshoots just below its corner, which prints
a hump nothing asked for.

**A-3 — the shelf's corner is the band's nominal frequency, and the bell's
centre is too.** Some hardware puts a top band's corner a third of an octave
below its label so that "6.4 kHz" means "the boost you hear at 6.4 kHz" rather
than "halfway up the slope". Here the label is the corner, and what that means
differs by shape, which the measurements state plainly: a bell at its label
stands at the full lift (+15.0 dB), because a bell's label is its peak; a shelf
at its label is half way up (+7.5 dB of its +15) and reaches the full lift about
a decade higher, because a shelf's label is the middle of its transition. The
first draft of the tests asserted +15 dB at 6.4 kHz for the shelf, measured
+7.5 dB, and the tests were wrong: the number is what a corner is.

**A-7 — a corner the sample rate cannot hold is folded to 45 % of it.** At the
8 kHz rate the standalone dialog offers, 6.4 kHz is above Nyquist: designing a
section there puts its poles on the unit circle at −1 and the band rings at 4 kHz
forever. The guard is on the design frequency, not on the arithmetic: the top
band becomes a 3.6 kHz shelf, which is what "the top of the band" means at that
rate, and every section keeps an α built from a sine of 0.31 rather than one of
1e-4. The label on the panel does not move, because the parameter did not.

## Band shapes: six bells and a shelf

The top band is a high shelf, the low six are peaking bells. Three reasons, in
order of weight:

1. There is nothing above 6.4 kHz in the ladder to hand the bell's upper skirt
   back to. A bell boosts a hill and returns to unity, so a +15 dB top band
   leaves everything above 8 kHz flat: the slider named for the highest
   frequency in the chain would visibly do least at the frequencies it is named
   for, and the air of the signal would be untouched.
2. A shelf at the top of an octave ladder and a bell at the bottom are not
   symmetric choices, and they should not be. The bottom band *is* usually a
   bell in these units — the ladder continues down to 50 Hz of program material
   in a way the top does not continue above 20 kHz — and the ask keeps it a
   bell, which the response measurement supports: a 100 Hz bell still reaches
   its half-gain point near 70 Hz and leaves sub-bass rumble alone, which is
   what the slider is for.
3. The analyser shows the difference, which is the point of drawing the
   spectrum under the sliders at all: the bells read as seven hills and the top
   band reads as a step that stays up to Nyquist.

## The analyser: where the work happens

**The FFT runs on the UI thread, not the audio thread.** The audio path copies
the block into a preallocated SPSC ring — the nice-tuner handoff, which exists
for exactly this — and the editor's frame drain does the windowing, the
transform and the reduction. Four consequences, all wanted:

- an FFT can never glitch audio, at any size, because there is no FFT in the
  audio callback to glitch it with;
- with the editor closed there is no analysis cost at all, and no plan, buffer
  or scratch exists until an editor opens;
- the "agile versus resolved" tension the off/top/all switch exists to resolve
  is resolved by the consumer, which may refresh each overlay on its own
  schedule, rather than by the audio thread paying for six sizes whether or not
  anyone is watching;
- the real-time rule that decides it — `assert_process_allocs` plus
  `tests/no_alloc.rs` — stays provable: a rustfft plan allocates, so a plan
  must never be built, resized or dropped on the audio thread, and here it
  cannot be.

**A-4 — one snapshot, six sizes.** The consumer keeps the most recent 32 768
samples, and every size transforms its own tail of that one snapshot. A short
window taken from the newest samples is the agile picture; the same instant
taken through a long window is the resolved picture; overlaying them is the
point of `all`, and doing it from one snapshot is what keeps the six curves
comparable instead of six different moments.

**The three positions.** `off` copies nothing into the ring and runs no
transform — the analyser is not drawn dimmed, and there is no cost behind a
picture nobody asked for. `top` transforms the selected size only. `all`
transforms all six from the one snapshot and overlays them, selected last and
brightest. The click-to-cycle gesture lives on the spectrum area itself,
because the size is a question about that picture.

**A-8 — the view can be pointed at the input, the output, or both, and the
audio thread copies only what is asked for.** The analyser's third selector is
`in | out | both`: one snapshot per tap, two rings, and a copy made only at the
end that is being watched — one copy per block for either single tap, two
for `both`, none at all for `off`. Two rings rather than one interleaved one
because the two ends of the box have nothing to say to each other's timing: a
half-filled input ring and a half-filled output ring are two honest states,
while one ring carrying both would be a mixture that means nothing on its own.
The cost is one extra preallocated ring of the same 128 KiB, and the saving is
that watching one end pays for one end.

`both` is the useful position, and the reason it is the default: the picture is
the equaliser's own curve drawn as the difference between two spectra, with the
input behind it as the thing that was there first. So the two are drawn in the
two house inks that mean exactly that pair — green for what went in, amber for
what comes out — never blended, never the same colour at different opacity, and
the watched size last so it is the one the eye keeps. The dimmed overlay curves
of `all` keep their own tap's ink at a quarter of its strength: size and end stay
distinguishable at a glance, which is two facts per line and the reason not to
invent a third palette.

The tap is a view setting, not a sound: it changes what is copied, never what is
computed for the audio. It lives beside `off/top/all` in the header and in the
settings file, and the DSP's `Tap` type owns the copy decision because that
decision is made on the audio thread, where a boolean is a fact about cost.

**A-10 — the analyser borrows the meter's inks, and nothing else's.** Green and
amber are not invented for this picture: they are the two colours every card in
the set already paints its input bar and output bar with — `nice-echo`,
`nice-ecomplex` and `nice-pi-face` all draw input green and output amber — so a
spectrum drawn in the same pair is read as the same sentence. The two bars this
panel draws sit along its bottom edge, in at the left end and out at the right,
so the row runs the way the signal does and the analyser's colours arrive under
the picture they describe. Red stays what it has always meant in this set:
a reading that is over full scale. It appears in the plot in exactly one place,
on the 0 dBFS line and its label, and only while the watched tap has peaked above
it; at rest the line is the boring grey of a gridline, because a permanent red
rule is a decoration and a warning that is always on says nothing.

**The sizes are labelled by transform length: 1 k … 32 k.** A length of N real
samples yields N/2 + 1 magnitude bins, so "1 k bins" as the ask has it is a
1024-point transform; the label names the transform, and the README says so
rather than leaving the arithmetic to the reader. 32 768 samples is 0.68 s at
48 kHz — that is the low-frequency resolution limit the largest setting buys,
and also the reason the ring is that size.

**Bins are reduced to one value per pixel column by maximum.** 16 385 bins in
about 600 pixels is a blur, not a picture: drawing every bin would alias and
hide the partials that make a spectrum readable. One pass taking the loudest
bin per column keeps every peak the eye can resolve and costs nothing per
extra bin. Bar and interpolated are then two renderings of the same column
array, which is why switching presentation does not change what is measured —
and why a test can assert it.

**A-5 — Hann window, amplitude-correct scaling.** Hann: −31 dB sidelobes, a
6 dB/octave skirt, coherent gain 0.5, and every magnitude divided by
N·0.5/2 so a full-scale sine reads 0 dBFS. A Blackman window would hide
adjacent partials more gently than it hides the ones we want to see; a
rectangular window would put the picket fence back. The scaling is asserted in
a test with a known tone rather than left to be discovered by eye.

**A-6 — the frequency axis is logarithmic and fixed whatever the sample rate,
and the dB axis is 0 … −72 dBFS.** Above Nyquist there is nothing to draw, and a
picture whose x-axis silently changes meaning when the interface changes rate is
worse than a picture that wastes some width at 44.1 kHz. What has never moved is
that the two ends are constants rather than functions of the rate. The floor this
first fixed at 20 Hz has since come up to 50, which is a different question about
the same pair of numbers and is argued on its own in A-14. The dB end has moved
too, down to −84 in the analyser and back up to −72 in the frame, and those two
numbers are not the same thing; A-17 keeps them apart.

## The signal path

**A-11 — one input, one output.** The port map was a stereo pair until it was
reversed, and the first argument is worth keeping because it was a reasonable
one that did not survive being examined. It ran: a graphic equaliser belongs on
a stereo bus as much as in front of an amp, so be ready for one — and the
stereo declaration was never a mix, because each lane kept its own filter memory
and nothing was ever summed. What it was is a promise of four jacks, and a
promise that costs something to keep for no return: two histories of seven
biquads, a second pass of the same seven sections on every block, and one
routing decision taken in this crate that the host was always better placed to
take. Two lanes of a mono box on a stereo bus are two instances, a duplicated
send, or a downmix made before the box, and none of those three needs a second
lane inside it. The assumption record cannot settle how the hardware is wired —
the retained drawing was read for three facts and none of them is about jacks —
so this is stated as this model's own choice, and the sentence the earlier
drafts carried, that the pedal is mono, was a claim this file cannot testify to
and goes with the reversal.

So: one signal through seven sections in ladder order, one metered input, one
metered output, one analyser tap at each end. A host that hands over a wider
buffer than the layout declared gets channel 0 equalised and the other lanes
silent, which is the answer the other mono cards in the set give: silence
admits that there is no second input, where a copy would pretend there is one
and a sum would invent one.

Coefficients are recomputed once per block and crossfaded per sample against
the previous set, which is the nice-wah discipline: a stepped automation lane
moving a fader at 20 Hz would otherwise step the poles and print a click
through the speakers. The output trim slews by the same route, through zero as
a multiplier rather than as a phase inversion.

Every change arrives at the DSP as a block-wide `Controls` read, so the sample
loop touches no parameter and no atomic; the cascade's memory is `[Biquad; 7]`,
an array with a size the compiler knows, because the audio thread's allocation
is asserted to be zero and a `Vec` in that loop is how such a proof gets
quietly rewritten.

## What the view promises

One mapping function, `hz_to_x`, decides where a frequency is drawn, where its
gridline stands, which band tick lights up, what the pointer's tooltip says, and
which rail hangs over it: the nice-tuner rule that what answers a click must
move with what is on screen. A draft of this file also promised that Escape
aborts a drag. It does not, and nothing in the editor reads a key: a fader is
absolute, so the worst a lost pointer can do is leave the band where the pointer
last was, which is the value that was under it. A promise the code does not keep
was deleted rather than implemented, because an editor that swallows Escape
takes it away from whatever else wanted it.

**A-9 — a fader is a position, not a relative control.** Pressing a rail moves
the cap to the pointer and the drag follows the finger along it, because that is
what the machine's own faders do and a slider you have to circle is a lie about
the panel. Shift asks for the same travel to be worth four times less — the
press's own position and value become the datum, so holding Shift mid-drag
refines instead of jumping — which makes the full ±15 dB span cost about 1 600
pixels of pointer travel at the reference window size, roughly 100 pixels per
decibel. The wheel is the arithmetic route beside it: half a decibel a notch, a
tenth with Shift, so a band can be parked at exactly 0.0 or exactly −7.5 without
a pixel being aimed at. One mapping, `rails.db_at`, answers the drag, the drawn
cap and the readout, so what you grab is what the number says. A double-click on
a rail writes that same exact 0.0 — on the trim as on a band — and it is counted
out of presses, because this editor is handed presses and never a double-click
event: two of one rail inside 350 ms, the window the rack gives its trim corners,
so the set answers one gesture one way. Being absolute, the press that opens a
pair still puts the cap under the pointer first, and the second press clears it;
nothing is grabbed on that second press, so a hand that keeps moving after the
reset leaves the rail where the reset put it. The value goes through the same
begin, write and end the wheel uses, which is why a host hears a reset as one
move of one parameter and standalone remembers it across a restart.

**A-12 — a rail stands over the frequencies it moves.** The row used to be laid
out on a pitch of its own: eight columns across the window's width, capped at
96 pixels, so the rail a hand reached for and the bump that hand was aiming at
were two positions measured on two rulers. At the reference window the 100 Hz
rail stood over 32 Hz and the 6.4 kHz rail over 3.4 kHz; and because the pitch
was capped rather than derived, widening the window gave the picture all the new
room and left the row where it was — at 1 600 pixels wide the whole row still
stopped a little past the centre of the panel, and its 6.4 kHz rail hung over
336 Hz, 660 pixels left of the thing it was moving. Now `Layout::new` puts band
*i* at `plot.x_of(bands[i].hz)`, the same call that puts the curve, the
gridlines and the band ticks where they are, and it takes the ladder from the
mode instead of deriving one of its own: the rail, the caption under it and the
frequency behind it all come off one table, which is the only arrangement in
which the three cannot drift apart. Since the ladder is octaves and the axis is
logarithmic, the seven rails come out evenly spaced anyway, so no band moved
relative to its neighbours — what changed is where the row starts, where it
ends, and that it scales with the picture instead of against it. Two
consequences are asserted at three window sizes: a pointer over a rail reads
back as that rail's own frequency through `plot.hz_at`, and no two columns' hit
strips can meet, a strip now being sized from the tightest gap between
neighbours rather than from a pitch that assumed the gap it wanted.

The trim has no frequency, so no axis can place it, and "somewhere at the right"
had to become a stated home rather than the leftover of a pitch: it stands one
strip inside the analyser's right frame, where the level it carries comes out of
the picture. The room that leaves at the left — an eighth of the reference
window's width since A-14 took the floor up to 50 Hz, and a fifth before that,
every hertz of it below the lowest thing this ladder can touch — stands empty on
purpose. The row's ±15 dB scale hung off the first rail rather than off the edge
of the window, so it came in with the rail; before, its numerals were crowding the
panel's left edge at 640 × 460, which is the kind of thing an even pitch hides
until somebody resizes the window. That cure leaned on the axis for its position,
and A-16 reverses it: the scale is back at the edge, on a margin of its own.

**A-13 — the axis shows every minor and names what it has room for.** The ask
was numerals at 110, 120, 130 … 190, 200 and on up through the decades, and that
list cannot be drawn. A decade is 323 pixels of the reference window, and the ask
wants ten numerals in one; worse, they are not evenly spaced, because the ladder
is 10 Hz steps, which on a log axis leaves seven and a half pixels between `180`
and `190` and thirteen and a half between `900` and `990`. No readable
three-digit numeral fits in thirteen pixels, and one that did would be too small
to read off a screen from across a desk. What the ask wanted, and what is now
drawn, is the reason the numbers were wanted: a place to read a frequency off the
picture without guessing between 100 and 1 k. So the axis marks *every* minor of
*every* decade it spans — 50 … 90 Hz, 100 … 900, 1 k … 9 k, then 10 k and 20 k,
where a logarithmic axis has nothing else to show — each as a full-height line,
and the numerals are printed by fit: `printable` measures each label against the
axis frame and against its neighbours, and drops any that would touch. Where
that row of numerals stands is a separate question, answered under the frame
rather than inside it; A-17 says what moved them and what they share the row with
now.

The lines are drawn in the grid's own width, one pixel and a fraction. What was
wrong in the first version was not the ink at all. `Canvas::rectangle`'s last
argument is a z — a draw rank, lower painted first — and every ink on this panel
was opaque; the first version passed 0.13 there, which places a line *under* the
plot's own ground rectangle at 0.2. Twenty-eight lines were drawn and painted
over, and the follow-up ask was literally "put faint vertical grid lines at 50,
60, 70 …". Two lessons, both worth the writing: a feature that is present in the
code and invisible on the panel has not been made, and an argument that reads
like an alpha in a house where every other colour is opaque deserves a look at
the signature before it is trusted. The lines now sit at 0.21, above the ground
and under the dB grid at 0.22, so where a minor crosses a dB line the dB line
wins the crossing rather than being chopped by it — the ranks in that picture
mean something and a gridline should not grab one. How faint a minor is, which
is the other half of that ask and really *is* an alpha, is A-15.

The decade steps and the top of the axis never yield, so there are four fixed
points at any size and a minor buys its place only in the space left over. The
measured consequence, at the width metric the test states — eight pixels a glyph,
against the seven and a fifth the numerals actually advance at the largest size
the panel is drawn at, so the counts below are a floor and a roomier window can
only add marks: a 640 × 460 window names fifteen of the twenty-five — 50 70 100
200 300 500 700 1 k 2 k 3 k 4 k 5 k 7 k 10 k 20 k — the reference window names
seventeen, buying `400`, `6 k` and `8 k` and losing `7 k`, and a 1 600 × 1 000
window names every mark it has. A wider window is not a superset: `7 k` is
printed at 640 and not at 900, because the rule walks left to right and a minor
that has room spends that room. The set grows, it does not nest, and nothing in
the picture moves when it does. A detail the rule owes the reader: the printed
set is *not* the requested one at the top end. Above 10 k the axis has 20 k and
nothing else, because a log axis between 10 k and 20 k has no other named minor,
so 12 k and 15 k were never candidates and no wider window will produce them.

Two things the fit rule found on the way. The first was a bug in the rule
itself, caught by the test rather than by the eye: a minor looked for the next
step to its right by comparing the *step's* left edge with the minor's right
edge plus padding, so `90`, whose centre falls inside the word `100`, concluded
the next step was `1 k`, measured itself against that, and stole `100`'s numeral
at 640 × 460. The step is now found by position — the first step whose frequency
is greater than the minor's — which is what the sentence about "the space up to
the next step" always meant. The second was pre-existing: the "…Hz bins" readout
sat on the axis floor, centred 46 pixels inside the right frame, which is about
where `10 k` lives; it had been colliding with a numeral for as long as it had
had company there. It moved above the picture first, and it has since left the
picture altogether for the readout of the strip that chooses the length the
number is derived from, which is where the player's eye is when the number
changes.

**A-14 — the axis starts at 50 Hz, not 20.** A-6 fixed the two ends so that
changing the audio interface could not quietly redraw the picture, and left the
low end itself to habit: 20 Hz is the bottom of human hearing, so that is where
an axis "starts". Nothing above it agreed. The lowest band this ladder has is
100 Hz, so the frame spent its 20 … 50 stretch — two fifths of a decade, 112
pixels of the reference window as the frame is drawn now, every hertz of it below
anything these seven faders can move — on a region whose only effect was to make
the useful part of the axis smaller. From 50 Hz the picture keeps an octave of
context under the first band, which is where a low bell's skirt actually lives,
and hands the rest back to the part a reader works in: the same frame that gives
a decade 280 pixels from 20 Hz gives it 323 from 50. The consequence
is stated rather than left to be noticed. The axis begins mid-decade, so 20, 30
and 40 Hz are not marks on this panel at all and the decade of tens starts whole
at its own step; the twenty-eight lines are twenty-five; and every rail in the
row slid left, which is what A-16 is about.

**A-15 — a faint gridline is the grid's colour at a smaller alpha, not a second
grey.** The minors first had an ink of their own, chosen by counting off the
plot's ground: eleven counts over it where a decade step sits fourteen. The next
ask was "you can use the same color for the minor lines as the usual grid color
just make the alpha 0.75 instead of 1, so it blends a bit with the background",
and it is the better rule for a reason worth writing down. Two greys three
counts apart are two decisions, and they come apart the day either the ground or
the grid ink is retouched; one colour at two opacities is one grid with a
hierarchy in it. The faintness therefore lives where opacity lives —
`Color { a: 0.5, ..GRID }`, the struct-update form, since `rgb()` builds an
opaque colour and a second constructor would only double the number of places a
grid has a colour. The first number was 0.75, chosen so that the blend landed at
36, 32, 48: within a count of the grey it replaced, which is the check that the
two were one decision expressed twice. The next look asked for 0.5 instead, so
that the minors recede, and half has a meaning here that 0.75 never had. Over a
ground `g`, an ink `c` at alpha `a` lands at `g + a(c − g)`, so an alpha of a
half puts a minor exactly midway between the plot's ground and a decade step:
33, 29, 44 against the ground's 26, 22, 36 and the step's 40, 35, 52, that is
seven counts of lift where a step has fourteen. The minors are half as loud as
the grid by arithmetic rather than by a second grey someone had to keep in mind.
It was then checked rather than assumed that a rectangle honours the alpha at
all: `rect_uniform_data` writes the colour's four channels, the fragment shader
emits `coverage * color.a`, and the scene pipeline alpha-blends — because the
first version of these very lines lost what was meant as an alpha to an argument
about a z, and a translucent colour the backend ignores would have been the same
mistake wearing the right number.

**A-16 — the row's ±15 dB scale stands at the panel's edge, mirrored off the
trim.** A-12 parked it on the first rail. That was right that a scale belongs
with what it measures and wrong about how to say so: leaning on a rail means the
scale moves whenever anything moves the rail, and when A-14 brought the floor up
to 50 Hz the first rail slid a hundred pixels left at the reference window and
took the numerals with it, still no fixed distance from anything. What came back
was a request for the two ends of the row to keep equal margins to the two edges
of the window, which is the layout's own kind of sense, so the margin is now
computed rather than inherited: the mirror of the trim's, measured on the trim's
cap and not on its hit strip, because the strip is invisible and a margin kept
on nothing is a margin nobody sees. What ties the scale back to the rails is the
zero line, which runs from the numerals the whole way to the first rail. Zero is
the one mark of the seven worth that much ink — the middle of the travel, the
position every fader is parked in when the panel opens, and the datum the other
six are read against — and the six stay short ticks at the rail, so the scale
keeps its end of the line instead of drawing a ladder across the empty room. The
three numerals are right-aligned on one edge for the same reason: numbers that
measure one travel end where the scale begins. The leader has a floor: a window
too narrow to reach the rail shortens it to a tick of its own, because a
rectangle given a negative half-extent draws nothing and a zero line that
silently vanishes is worse than one that is short.

The mirroring itself has since been reversed, and A-17 says what replaced it.
What is argued here about the right-alignment stands; the leader and the six
marks at one rail have gone the same way as the mirror, and A-18 says what
replaced them. What did not survive either idea is the assumption behind both:
that the left hand margin should be read off the trim. A margin mirrored from the
trim is a distance measured from the
window's right edge, and the thing the scale has to keep clear of — the first
band's hit strip — is placed by the axis, at the left. The two move at different
rates, so the clearance between them is whatever is left over, and the ask that
reversed the mirror was this panel telling the reader so.

**A-17 — the picture is capped at −72 dBFS, both its scales print outside it, and
the column of numerals at its left stands in a gutter of its own.** Three asks
came in together and all three did the same thing to the picture: they took
something that was drawn inside it and put it outside.

*The cap.* The frame now spans 0 … −72 dBFS. The analyser's own floor is −84 and
has not moved, and the two numbers answer different questions — how low the
measurement goes, which is a property of the analyser and of what the meters
print, and how low this frame has room for, which is a property of the layout —
so there are two constants, `spectrum::FLOOR_DB` and `ui::VIEW_FLOOR_DB`, and
reading one as the other is the mistake this paragraph exists to prevent. The cap
is not an arbitrary round number cut into the middle of the grid: the picture's
dB lines are drawn at 0, −24, −48 and −72, so the floor of the frame is now the
lowest line it prints rather than twelve decibels of nothing below it, and a bar
that runs to the bottom edge stops at a number. Measured against the same 154
pixels of height, the picture gained a seventh of a scale per decibel. A column
at or under the view floor is not drawn: the analyser did measure something down
there, and the frame says so by having no room for it, which is truer than a bar
pinned to the floor line and read as a bump.

*The two scales.* The dBFS numerals and the frequency numerals are both printed
outside the frame now, at one size, `NUMERAL_SIZE` — the size the band captions
and the row's ±15 scale are set in, so the panel has one size of type for
everything that measures something. The only smaller numeral left is the live
`+x.x` above the fader being moved, which is a readout and not a scale. The
frequencies left because the cap made the frame's bottom edge its own floor line:
the numerals had been standing just inside it, so the bottom row of the picture
and its own lowest numbers were the same pixels, and a curve running down to the
floor arrived on top of the digits that say how far down it ran. They now stand
under the frame, in a band the layout buys for them, between the picture and the
meters' ticks; a test holds both distances, and one test holds the band's bottom
off the ticks by half the size the numerals are drawn at.

*The gutter.* The scale's column of numerals used to stand at the mirror of the
trim's margin, which A-16 argued for and this entry reverses. Computed from that
margin as it stood, and at the size those numerals were then set in, their right
edge landed sixteen pixels off the first band's hit strip at the reference window
and ten at 640 × 460 — and the ask was to set those numerals larger, in the
panel's own numeral size, and to add a second column of them. A clearance that
small is not a margin, it is a coincidence about the
window. So the column is tied to the frame instead: the picture begins
`GUTTER · fit` inside the panel's left edge, the numerals are right-aligned on an
edge six pixels further left, and the clearance to the first strip is then a
property of the axis — 44.9 pixels at 640 × 460, 63.2 at the reference window —
asserted in both directions, since the numerals also have to stay on the panel.
The leader that ran from the numerals to the first rail outlived the margin for
one round and then went too, and every rail got marks of its own; that is A-18.
What the change cost is the row's throw, twenty-six pixels of it:
the band under the picture comes off the faders' share, and a fader's travel at
the reference window went from 217 pixels to 191. The picture itself paid
nothing — it is the same 154 pixels of spectrum it was, both edges moved up by
the band and the height untouched.

**A-18 — every slider carries its own ruler, at six decibels, and the datum is
printed bare.** The evidence was a screenshot of the left hand end of the row at
a window bigger than the reference one, and it said three things at once. The
leader from the scale's zero to the first rail was the longest and brightest mark
in that part of the panel, and a bright horizontal rule ending on a vertical
groove reads as a slider lying on its side. The six marks that came with the
leader were `BORE` drawn on the face of the rail, which is `BORE`'s own colour,
so they were scratches rather than marks — and they were on one rail out of
eight, which is a ruler placed where one fader can see it and seven cannot. And
the middle of the scale read `+0`, an explicit sign on the one value the sign is
about, while the picture's own scale a hand lower printed `0`: the panel said
zero two ways.

The ask was to take the line away, put a stub at 0 on every slider, and step the
marks at six and twelve decibels, and all of it is better than what it replaced.
`RULER_DB` is now `-12 -6 0 6 12`, drawn beside every rail: the datum ten pixels
of it long and full `MUTED`, the four steps six and at half that colour's alpha,
which is A-15's rule — one ink, two opacities — spent on a colour that is not the
grid's. Beside the rail rather than across it, because a mark drawn on the face
of the thing it measures is hidden by whatever rides on that face, and here what
rides on it is a cap the eye is already tracking.

Six rather than five is not only the number asked for, and it is worth saying
why it holds up. Six decibels is the doubling of voltage, so the step is one the
ear and the meter both agree on; twice it fits inside a ±15 travel with three
decibels to spare, which is what keeps every stub off the ends of the travel. A
ladder of fives cannot do that: five, ten, fifteen ends *on* the end of the
travel, at the pixel the ±15 numeral already claims, and two marks claiming one
pixel is one mark too many.

The numerals stayed at the left, and they kept `+15`, `0` and `−15`. Every stub
could have been numbered — eight sliders, five numbers each — and the result
would be forty numerals saying what three say once, in a panel whose whole
typographic argument so far is that one size and one column of numbers is enough.
What the numerals carry that a stub cannot is the range: ±15 is what these faders
do, and no mark at twelve says so. The datum prints `0`, without a sign, the way
the picture prints its own zero.

## Undo, and where its two arrows stand

Ctrl-Z walks the faders, and so does a click on either of the two arrows at the
panel's top-right corner. Neither the stack nor the chord is this crate's code:
[`nice_common::history`](../nice-common/src/history.rs) holds the two stacks and
the folding rule, [`nice_common::chord`](../nice-common/src/chord.rs) turns the
window's keyboard events into "undo" or "redo", and
[`nice_common::history::buttons`](../nice-common/src/history/buttons.rs) draws
the arrows from the stack itself, so a button cannot disagree with the thing it
stands beside. What lives here is the panel's vocabulary — `Step::Gain` and
`Step::Switch`, in the two values that describe the act — and the four lines at
either end: record the write, and run the walk at the top of the frame.

Three rules decide the shape. **A step carries both values**, the value before
and the value after, because the world it returns to may have moved on: a step
can be walked a hundred frames later, after automation touched the same
parameter, and a step that had to ask what used to be there would find out too
late that nothing remembers. **A rail is one act**, so `Step::Gain` names the
column it stands in and a drag folds — however many frames the pointer took, and
however many notches of the wheel — into one step whose `from` is the earliest
value of the run; a switch has positions and no travel, names nothing, and every
click takes back on its own. **Reading and moving are apart**: `undo()` says what
Ctrl-Z would take back, and the stack is told to move only once the write has
been made, so a step the panel refused has not happened to the history either.

The stack lives in the panel and the chord box in the window, which is the one
asymmetry worth stating: a standalone window whose audio device goes away
rebuilds its panel, and the new panel starts with an empty history while the
box it writes into is the same box the window has always held. Undo is not
persisted, and never was: it is this sitting-down's doing, not the patch's.

The arrows went beside the cog first, where the rack draws theirs, and the
smallest window said no. At 640 × 460 the settings row at its longest — five
captions, five strips, and the widest bin readout there is — ends forty-eight
pixels left of the cog's centre; the cog's plate takes sixteen of those, and what
is left, thirty-two pixels, is six less than the pair needs for two glyphs and
the boxes a pointer aims at. So they stand at the top-right corner instead, on
the title's line and on the panel's right margin: the same vertical the cog and
the analyser's frame both end on, which is why the corner reads as the panel's
own edge and not as a mark dropped on it. Their size is fixed pixels rather than
scaled with the window's `fit`, as the cog's plate is, so the pair is a
twenty-four pixel target however large or small the window is drawn.
`the_arrows_stand_at_the_corner_the_panel_has` holds the corner, and
`the_settings_row_ends_well_inside_the_panel` keeps the row's numbers true for
whenever the row grows.

Only parameter writes are on the record. The window's size and place, which
device the app is listening to, and the analyser's own running state are not
steps: taking one of those back would move something the operator did not move
with their hand.

## Tests as the contract

Response questions are asked acoustically with the house Goertzel probe, in
dB, at frequencies a reader can check: a bell's centre and its half-gain
points, a shelf's floor below and plateau above, seven bands at full boost
with no hole between them, transparency at 0 dB (where the peaking section's
numerator equals its denominator *exactly*, so "flat means flat" is not a
tolerance but an identity). Stability is the Jury conditions over every band
at every rate the settings dialog offers. `tests/no_alloc.rs` proves a block, a
fader sweep, a mode switch and a rate change cost the allocator nothing, in
its own binary because a counting allocator and nice-plug's disabler cannot
share one. And one test counts transforms: `off` must ask for zero of them,
because "off does no FFT at all" is a promise about cost, not about pixels.
