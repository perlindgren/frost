//! STAGING (M4/M5): the tuner UI as a frost `Process`.
//! Becomes `src/tuner_ui.rs` at integration. Design: docs/SCENE.md.
//!
//! Layout (logical px, origin center, y up), designed for 640×458 and scaled
//! by `fit = min(w/640, h/458)`:
//!
//! ```text
//!   (preset)                    ⌂ ⌛ ↶ ↷ ⚙   icons right, name on the left spine
//!  A4 440Hz╭─────────╮Chromatic  the tube's upper rule carries the
//!        E2 │ ~wave~  │  +17.0¢   reference left and the face's word
//!  82.4Hz   ╲ (ring)  ╱           right; the trace carries the tube
//!           ╭─○──○─╮              alone; the dial row hangs on the
//!           ╰6     6╯             lower rule — count left, note right
//!   ├───────┼────┤              gauge ticks + in-tune band + needle, y −143.5
//!     ▂▃▅─────────────────── out  one rail — the listening one, y −201, ruler
//!                               ending where the `Hz` above ends; the word at
//!                               its end is the mute switch, click it
//! ```
//!
//! The face wears one of two modes (`TunerMode`, switched at the word on
//! the tube's upper rule — it stands right of the glass in both faces —
//! or F2, its shortcut from the days
//! before the row existed): the chromatic face mapped above, and Guided -
//! the
//! same face at the same seats, wearing two dials and one word more: the
//! tuning's name on the grid's upper rule, the frequency's answer across
//! the spine. One seat law rules both faces: every word they share —
//! reference, face's word, frequency, cents, latched note — prints at
//! one pixel and one size, and what Guided adds is only ever more, so
//! the flip between faces moves nothing. The three facts the detector
//! finds — frequency, cents and the latched note — wear a living,
//! breathing halo and never move; the rest print in quiet ink. They
//! stand: the frequency one grid step above
//! the osc's middle, the cents on the dials' foot row; the note answers
//! across the spine where the note dial wears it at six. Guided's
//! shoulders wear the dials: the count dial (its digits standing 4 at
//! nine o'clock, 8 at three, 6 at twelve) over the frequency's spine,
//! the note dial over the reference's — a clock, its names `E2` to `E4`
//! on the standard six wearing the ring from eight o'clock to four, the
//! latched note in its open six. A double-click on the note dial starts
//! a tune-in session; every name cleared is one string the instrument
//! answers, and all clear is what in tune looks like.

use crate::TunerSharedState;
use crate::host_controls::{HostControls, HostParameter};
use crate::settings::Settings;
use frost::{Color, Context, Process, Scene, SceneNode, Shape, Transform};
use nice_common::chord::Chords;
use nice_common::dropdown::Placement;
use nice_common::history::buttons::{Ink, Pair};
use nice_common::history::{Command, Direction, History};
use pitch::{freq_to_note, note_name};
use std::sync::{Arc, atomic::Ordering};

// The only threshold in the whole tuner is the detector's own clarity check
// (Config::min_clarity, audio thread): the panel adds no level limit of its
// own, so a window the detector is confident about is a verdict whatever its
// dB level (see process()).
/// Half-width of the gauge, in fit units: the reach of the rail under it, so
/// the gauge's two ends stand exactly over the meter's `-48` and `24` and the two
/// scales read as one instrument with one width. `cents_to_units` normalises its
/// curve by the ±50 ¢ edge, so this is the gauge's width at every knee the panel
/// offers — and forty-five units inside the window's ink border at every size,
/// with nothing drawn out there to lean on.
const GAUGE_HALF: f32 = METER_HALF;
/// Default A4 reference, in hertz (the panel can change it live:
/// `Settings::a4_ref`).
const A4_REF_HZ: f32 = 440.0;
/// Default curvature knee of the gauge scale, in cents (the panel can
/// change it live: `Settings::gauge_knee_cents`).
const GAUGE_KNEE_CENTS: f32 = 5.0;
/// Gauge mapping: sign-preserving asinh with a knee (default ±5 ¢, panel
/// param) — near-linear and readable inside a few cents, progressively
/// compressing beyond it. The curve is normalised so ±50 ¢ lands on
/// [`GAUGE_HALF`], the rail's reach; at the default knee the ±3 ¢ verdict zone
/// spans ~98 of those 518 units, 3.2× its linear size, which is the whole
/// reason the curve is there.
/// asinh over a power curve: finite slope at 0, so needle jitter near
/// perfect pitch stays calm even at steep settings.
fn cents_to_units(cents: f32, knee: f32) -> f32 {
    let k = knee.max(1.0);
    let c = cents.clamp(-50.0, 50.0) / k;
    GAUGE_HALF * c.asinh() / (50.0 / k).asinh()
}
/// Clip the segment `a..b` to the disc of radius `r` centred on the origin,
/// returning the visible part as endpoints or `None` when it misses the disc.
/// The collar ring bounds the wave with a *circle*, which the scissor cannot
/// cut: a scissor is the rectangle it is, so the trace clips each link here
/// instead. Substituting `p(t) = a + t·(b−a)` into `|p| = r` gives
/// `A t² + B t + C` with `A ≥ 0`; the disc is where that quadratic is `≤ 0`,
/// the closed interval between its two real roots, so intersecting that
/// interval with the segment's own `t ∈ [0,1]` is exactly the part to draw.
fn clip_segment_to_disc(a: [f32; 2], b: [f32; 2], r: f32) -> Option<([f32; 2], [f32; 2])> {
    let d = [b[0] - a[0], b[1] - a[1]];
    let big_a = d[0] * d[0] + d[1] * d[1];
    if big_a == 0.0 {
        // A collapsed link draws no ink whatever its position, so drop it.
        return None;
    }
    let big_b = 2.0 * (a[0] * d[0] + a[1] * d[1]);
    let big_c = a[0] * a[0] + a[1] * a[1] - r * r;
    let disc = big_b * big_b - 4.0 * big_a * big_c;
    if disc < 0.0 {
        // The infinite line misses the circle, so with `A > 0` the quadratic
        // is positive everywhere: no point of the segment is inside.
        return None;
    }
    let sq = disc.sqrt();
    let lo = ((-big_b - sq) / (2.0 * big_a)).max(0.0);
    let hi = ((-big_b + sq) / (2.0 * big_a)).min(1.0);
    if lo >= hi {
        // Root interval disjoint from the segment, or it just grazes the edge.
        return None;
    }
    let at = |t: f32| [a[0] + t * d[0], a[1] + t * d[1]];
    Some((at(lo), at(hi)))
}

/// The trace's phosphor, outermost pass first.
///
/// A CRT's spot is bright at the beam and bleeds outward, and every shape this
/// engine draws is hard-edged: a stroke cannot fade, so the falloff is
/// *stepped* — four strokes of the same chain, each wider and dimmer than the
/// one after it, the narrowest being the 1.5-unit line this face drew before
/// there was any glow at all. So the trace itself is unchanged and only the air
/// around it is new. Wide and dim first, hot core last, because draws sharing
/// an `order` keep their call order and the core has to land on top; and
/// alpha-blended throughout, because a shape cannot ask for the additive draw a
/// real accumulation would want — only a sprite can.
const PHOSPHOR: [(f32, f32); 4] = [(9.0, 0.05), (5.5, 0.10), (3.0, 0.18), (1.5, 1.0)];

/// The trace's z. The ring's ink is just under it, which is deliberate: a
/// stroke clipped at the aperture ends with its cap riding on the ring's line
/// rather than stopping short of it.
const TRACE_Z: f32 = 0.2;

/// The engine's polyline shader packs a fixed 128-point array, so a longer
/// chain has to be drawn as several strokes. Each join repeats *two* points
/// rather than one, which puts the seam vertex inside the next stroke: it is
/// then drawn with that stroke's join instead of as a butt cap facing a bend.
const POLYLINE_MAX_POINTS: usize = 128;
const CHUNK_STRIDE: usize = POLYLINE_MAX_POINTS - 2;

/// The visible part of one trace, as contiguous chains.
///
/// `points` are in the aperture's own space — origin at the ring's centre — and
/// every link is cut to the disc by [`clip_segment_to_disc`], exactly as the
/// per-link drawing cut them. A link joins the chain it touches and starts a
/// new one where it touches nothing, so a sweep that leaves the aperture and
/// comes back becomes two strokes rather than one stroke with a chord drawn
/// across the gap it left. That is the whole reason this exists: batching a
/// trace into polylines is only honest if the batch cannot draw ink where the
/// clip removed it.
fn visible_chains(points: &[[f32; 2]], r: f32) -> Vec<Vec<[f32; 2]>> {
    let mut chains: Vec<Vec<[f32; 2]>> = Vec::new();
    for pair in points.windows(2) {
        let Some((a, b)) = clip_segment_to_disc(pair[0], pair[1], r) else {
            continue;
        };
        // Touching, with slack: the cut lands both ends on the circle and
        // floating point is free to differ by an ulp about the same vertex. A
        // gap the eye could see is many units wide.
        let touches = chains.last().is_some_and(|chain| {
            let last = chain[chain.len() - 1];
            ((a[0] - last[0]).powi(2) + (a[1] - last[1]).powi(2)).sqrt() < 1e-3
        });
        if touches {
            if let Some(chain) = chains.last_mut() {
                chain.push(b);
            }
        } else {
            chains.push(vec![a, b]);
        }
    }
    chains
}

/// A chain cut into strokes the shader can hold: at most [`POLYLINE_MAX_POINTS`]
/// points each, [`CHUNK_STRIDE`] apart so neighbours repeat two points and
/// every seam is drawn as a join. A chain that already fits comes back whole,
/// and one too short to stroke comes back as nothing.
fn polyline_chunks(chain: &[[f32; 2]]) -> Vec<&[[f32; 2]]> {
    let mut chunks = Vec::new();
    let mut start = 0;
    while start + POLYLINE_MAX_POINTS < chain.len() {
        chunks.push(&chain[start..start + POLYLINE_MAX_POINTS]);
        start += CHUNK_STRIDE;
    }
    if chain.len() - start >= 2 {
        chunks.push(&chain[start..]);
    }
    chunks
}

/// One ruled line of the tube: its chord's endpoints and whether it is a
/// pronounced stroke — the half-wave rule, not the minor step.
type Rule = (([f32; 2], [f32; 2]), bool);

/// The graticule inside the tube: chords of the circle of radius `r`, in the
/// trace's own units, [`GRID_STEP`] apart from the centre outward along both
/// axes, every other one pronounced. The pronounced strokes therefore stand
/// [`HALF_WAVE`] apart — one half of the wave the trace can show — so the
/// bright columns fall exactly where the sine crosses its own middle, at every
/// note and every window size. Y takes the same fixed step: the net is square,
/// it never moves with the signal, and the loudest trace the box can print
/// (±`WAVE_HH`) stops two units shy of the first ruled horizontal. Both axes
/// count out from the centre, so the middle cross is always drawn and the mesh
/// is mid-centred by construction.
///
/// Each line comes back as the circle's *chord*, endpoints on the glass —
/// which is why nothing here or at the draw needs clipping: a chord cannot
/// leave the circle, so the mesh ends exactly where the aperture's ink does at
/// every radius the squash clamps to. A tube narrower than one step holds only
/// the cross; a radiusless one holds nothing.
fn graticule(r: f32) -> Vec<Rule> {
    let mut lines = Vec::new();
    let mut k = 0usize;
    loop {
        let d = k as f32 * GRID_STEP;
        if d >= r {
            break;
        }
        let half = (r * r - d * d).sqrt();
        let major = k.is_multiple_of(2);
        let signs: &[f32] = if d == 0.0 { &[1.0] } else { &[1.0, -1.0] };
        for s in signs {
            lines.push((([*s * d, -half], [*s * d, half]), major));
            lines.push((([-half, *s * d], [half, *s * d]), major));
        }
        k += 1;
    }
    lines
}

/// Where the collar's stroke stands around a glass of radius `ring_r`: a
/// stroke `stroke` wide centred one unit clear of the glass's edge, so the
/// wave is clipped to clean rim rather than drawn under iron. `room` is
/// the distance from the ring's centre to the window's top border, plus
/// the two-unit margin the glass itself keeps; a squashed window backs
/// the collar down toward the glass — never into it, and never past the
/// border's own margin, in that order of regret.
fn collar_r(ring_r: f32, stroke: f32, room: f32) -> f32 {
    (ring_r + 1.0 + stroke / 2.0)
        .min(room - stroke / 2.0)
        .max(ring_r)
}

/// The trace as scene nodes: every visible chain of both sweeps, stroked once
/// per [`PHOSPHOR`] pass, outermost pass first.
///
/// This is a [`Scene`] rather than a run of lines for one reason: a polyline is
/// **one draw call whatever its point count**, while a line is one call per
/// call. The trace was ~960 line segments a frame, and the engine's own
/// measurement of what a draw costs at the margin (`docs/benchmarking.md` §6:
/// 0.31–0.38 µs apiece with the uniform arena) prices that at about a third of
/// a millisecond a frame — before any glow was even asked for, which would have
/// meant three thousand draws. As strokes, both sweeps and all four passes are
/// a couple of dozen.
///
/// It is also the only route from this geometry to frost's bloom chain, which
/// reads the emission channel that canvas lines do not carry. That route is
/// deliberately not taken: §12 of the same notes measures that a bloom's reach
/// belongs to *large* sources — the pyramid averages on the way down, so a
/// 1.5-unit stroke feeds the wide levels almost nothing however high the
/// strength is set — and the twelve passes plus the one-time chain build are a
/// price a tuner has no reason to pay for a fringe. The falloff is stepped
/// here instead, for three extra strokes and no post chain.
fn trace_scene(chains: &[Vec<Vec<[f32; 2]>>], ink: [Color; 2], fit: f32) -> Scene {
    let mut root = SceneNode::default();
    for (width, level) in PHOSPHOR {
        for (trace, ink) in chains.iter().zip(ink) {
            for chain in trace {
                for chunk in polyline_chunks(chain) {
                    root.children.push(Box::new(SceneNode {
                        // The chains live in the aperture's space; the aperture
                        // rides the trace box at (0, WAVE_CY·fit), and one
                        // translate on the node puts them back on the canvas.
                        transform: Transform::translate([0.0, WAVE_CY * fit]),
                        shape: Some(Shape::Polyline {
                            points: chunk.to_vec(),
                            width: width * fit,
                            color: Color {
                                a: ink.a * level,
                                ..ink
                            },
                        }),
                        order: TRACE_Z,
                        ..Default::default()
                    }));
                }
            }
        }
    }
    Scene::new(root)
}
/// Default half-width of the in-tune band and verdict, in cents (the
/// panel can change it live: `Settings::in_tune_cents`). Drives both the
/// green zone behind the needle and the color lock; the band's *pixel*
/// width comes from [`cents_to_units`], so scale changes never alter the
/// verdict's meaning in cents.
const IN_TUNE_CENTS: f64 = 3.0;
/// ms of continuous same-note stability before latching
const LATCH_MS: f32 = 400.0;

/// The design canvas behind the main view: `process` scales everything by
/// `fit = min(w / DESIGN_W, h / DESIGN_H)`, and the default window opens at
/// this size. The height grew from 400 to 554 as the collar ring grew and the
/// panel below it was lowered — see [`RING_R`] — shrank to 540 when the note
/// and frequency rows left the stack for the ring's shoulders, to 484 when the
/// meter pair became a single rail, and to 458 when the rail's row took the
/// drum echo's own bottom margin: four fit units between the deepest ink the
/// canvas prints (the scale's numerals) and the window's bottom edge, which is
/// the margin `nice-echo` pins for its drum row in
/// `drum_meter_clears_the_taps_and_keeps_a_scaled_bottom_margin`. Getting it
/// cost the apron and nothing else — the ring-to-rail stack came down thirteen
/// units with the height's twenty-six, so the ring's crest still stands thirty
/// units under the top border and every one of the ruled line's spacings holds.
/// The editor locks its window to this ratio (`RESIZE_HINT` in lib.rs), so
/// these two numbers are the one source for the window's proportions too.
pub(crate) const DESIGN_W: f32 = 640.0;
pub(crate) const DESIGN_H: f32 = 458.0;

/// The waveform view's box in fit units: centred on x, `WAVE_CY` up, spanning
/// ±`WAVE_HW` and ±`WAVE_HH` around that centre. The A-tuned trace maps its
/// samples into it; the collar ring shares it. Lowered thirteen units when the
/// canvas took its 458-unit height, so the row under the numerals could sit on
/// the drum's margin while the crest kept the air above it (see [`DESIGN_H`]).
const WAVE_CY: f32 = 56.5;
const WAVE_HW: f32 = 240.0;
const WAVE_HH: f32 = 38.0;
/// Half a wavelength of the sweep the trace shows, in trace units, and the
/// graticule's minor step at half that. `Waveform::traces` maps a span of
/// exactly three periods (`span = 3 · rate / freq`) onto x from −1 to 1, i.e.
/// onto ±`WAVE_HW`, so six half-waves always fill the box and one is always
/// `WAVE_HW / 3`. The sweep is normalised to the nearest note's frequency, so
/// the number does not move with the note: the ruler is fixed furniture of the
/// tube, and as the note changes the wave slides across it in phase.
const HALF_WAVE: f32 = WAVE_HW / 3.0;
const GRID_STEP: f32 = HALF_WAVE / 2.0;
/// Collar ring around the waveform view, radius in fit units, concentric with
/// the trace box. Sized by the tightest clearances, both directly above and
/// below the ring's vertical extremes: its lowest point (y = −86) rests in
/// the free band over the needle's stroke (which tops out at y ≈ −127.5 under
/// the gauge at −143.5, over thirty-five units of air), and its crest
/// (y = +199, thirty units under the top border at the design aspect) is
/// clear of the toolbar line the icons and the preset name share. That line
/// hangs `24·s` — thirty-two face units at any window at or above the
/// minimum — under the top border, so its centre line (y ≈ +197) grazes two
/// units under the crest's *point* while nothing is ever inked there: the
/// name's box ends at x = −160 however long the slot is named, and the row's
/// outermost icon, the folder, stands so far back at the dense pitch that
/// its ink begins near x = +122 — where the circle sits at y ≈ +130, more
/// than fifty units under the glyph's own foot. The columns beside it —
/// reference, frequency and cents on the left, the face's word and the
/// latched note on the right — are laid out from the ring's widest point
/// outward, so the widest tabular row any of them can print still stops short
/// of the ring's ink. The ring is also the trace's window — the wave is clipped
/// to this circle — so the parts of the ±`WAVE_HW` box past the ring hold no
/// ink. Grown twice from the original 76-unit collar; each growth moved the
/// lower panel down and let the canvas grow on both sides so the margins held.
const RING_R: f32 = 142.5;

/// The dial row's centre line: the dials hang on the tube's lower rule,
/// the pronounced grid line at `WAVE_CY - HALF_WAVE` — the hub stands
/// at a rule's height and the row reads as one more line of the
/// graticule. The dials own the face's shoulders on the columns' spine,
/// one each side of the tube.
const DIAL_CY: f32 = TUBE_LINE_DOWN;
/// The knob's disc, on either dial: a circle only the size of the
/// pointer's ground. The labels left the disc for the air outside it —
/// the operator's redesign — so what is drawn is the needle's beat and
/// a rim, and every word stands clear of the chrome, of the borders
/// and of one another; the guard test measures all of it.
const DISC_PX: f32 = 36.0;

/// The needle's reach on either dial: six short of the disc's rim, so
/// its 3-unit ink never touches the chrome.
const POINTER_PX: f32 = 30.0;

/// The label ring, one law for both dials: the string names ride this
/// circle OUTSIDE the disc, from eight o'clock to four (see
/// [`string_angle`]), the count's seat digits share it at their five
/// detents, and the latched word fills the clock's open six. Measured
/// clearances: a name's box misses the disc's chrome by near five
/// units at its closest corner, the window's side by five and a bit,
/// and the ring's ink by thirteen; the widest label-ink corner stands
/// 87.3 units from the hub, inside the click door.
const LABEL_PX: f32 = 64.0;

/// The latched word out-grows the names it sits among — thirty to
/// twenty-four, the bigness the eight-to-four clock frees at six
/// o'clock pays for.
const WORD_PX: f32 = 30.0;

/// The click door on either dial: one reach, past the label ring's
/// widest ink corner (a name's box corner stands at most 87.3 units
/// from its hub) rounded up. The hand aims at the word it reads, and
/// the word must answer; the shoulder seats above keep first refusal,
/// because their boxes are named regions.
const DIAL_REACH: f32 = 88.0;

/// The count dial's click sill: half the standing digit's caps
/// (0.72 × 30 / 2, in design units). The door covers the knob and the
/// arc its digits stand on; below the sill it stays silent, because
/// the cents row — a report, not a control — now stands under this
/// dial in the same column, and no click on a readout may turn the
/// instrument's count.
const COUNT_SILL: f32 = 10.8;
/// The tube's pronounced grid lines. The upper carries the shoulders'
/// shared seats — the A4 reference on the left, the face's own word on
/// the right; the lower carries the dial row, whose hubs hang on it.
/// The trace (±`WAVE_HH` plus its widest halo) swings between them and
/// touches neither — the ruler was already laid out to hold them.
const TUBE_LINE_UP: f32 = WAVE_CY + HALF_WAVE;
const TUBE_LINE_DOWN: f32 = WAVE_CY - HALF_WAVE;
/// The oscilloscope's upper grid rule, one [`GRID_STEP`] above its
/// middle line: the frequency prints at this height in the left column
/// and the guided face's tuning word sits its answer across the spine,
/// so the two read as one row of the grid.
const GRID_RULE_UP: f32 = WAVE_CY + GRID_STEP;
/// The stepped falloff a lit word draws behind itself before its
/// core pass — the latched note and the column's two live readings,
/// all three alike. Text cannot ride frost's bloom — the bloom reads a
/// scene node's emission, and canvas text has none — so the halo is
/// *stepped* exactly as the phosphor is: the same words a little
/// wider and dimmer behind the hot core, three draws for a lit
/// numeral. And the halo is the characters', not the line's: every
/// ghost glyph stands in the core glyph's own slot and grows about
/// its own centre — the layout never scales, so no letter drifts
/// sideways from the one it haloes. Air rather than band — the widest
/// pass grows three twentieths of the size, the inner half that —
/// and the halo passes breathe under
/// [`halo_gain`]'s flicker while the core and every pixel's place stay
/// dead steady: the light is never quite still, and a fact never
/// leaves its place. The alphas sit at a half and eight ninths of
/// the trace's middle stroke: the inner pass rides just under the
/// brightest a text pass may be under its own law, and no dimmer —
/// the old pair, a tenth and less, read as nothing at all on glass.
const TEXT_HALO: [(f32, f32); 2] = [(1.15, 0.09), (1.075, 0.16)];

/// The lit halo's flicker at second `t`: two sines that never align,
/// a nervous 8.3 Hz over a rolling 2.9 Hz, summed to ±40 % of nominal
/// — as deep a swing as the old CRT dress ever wore. The depth is no
/// longer what separates this light from that discharge; the seat is:
/// the halo alphas ride the breath and the core, the colour and every
/// pixel never do. An afterglow may pulse like a sign; it may not
/// become one. Both rates complete whole cycles in the folded clock's
/// window, so the fold leaves no jump in the breath.
fn halo_gain(t: f32) -> f32 {
    let roll = (t * 2.9).fract() * std::f32::consts::TAU;
    let buzz = (t * 8.3 + 0.9).fract() * std::f32::consts::TAU;
    1.0 + 0.24 * roll.sin() + 0.165 * buzz.sin()
}

/// The columns flanking the ring — the spines every word on either side
/// of the glass centres on, in both faces — and the largest tabular
/// pitch a column can print and still stop short of ring ink on one side and
/// the window margin on the other — a pair of eight-slot rows (`832.1Hz` and
/// `A4 440Hz`) reaching ±294 with seventeen units of margin left, twenty-two
/// clear of the ring. [`ROW_REACH`] is that same line at the bottom of the
/// canvas: with the pair down to one rail — a tuner passes its signal through,
/// so the second bar only ever echoed the first — the row measures itself
/// against the reach above it, and the mute word's box is what the rail gives
/// back of it.
const COLUMN_X: f32 = 232.0;
/// The face's shoulder words — the reference and the face's name on the
/// tube's upper rule, the frequency on the grid's upper rule in both
/// faces, and the guided face's tuning as the frequency's answer across
/// the spine — all print at this one size, at seats common to both
/// faces.
/// The size is pinned by the family's longest member: Bass Standard is
/// thirteen tabular slots of 0.6·size, and at 20 that row runs 156
/// units centred on the right spine — its ink ends on the seat's own
/// 78-half click box and ten units short of the design frame. The fit
/// test walks both lines: the longest row on the lower seat, near the
/// ring, and the nine-slot name on the rule where the glass recedes.
const SHOULDER_TEXT: f32 = 20.0;
/// The bottom row's reach: the same line the widest tabular row above ends on,
/// so the row is measured ink-to-ink the way the drum's is and the mute word's
/// ink ends flush with the `Hz` over it.
const ROW_REACH: f32 = 294.0;
/// What the mute word's box costs that reach: `muted` at eleven units is the
/// longer of the two spellings the row prints and measures about thirty of
/// them, and the last five are the ink it leaves between its own end and the
/// rail's. The shorter `out` keeps thirteen, which is why the row is measured
/// against the longer one: the rail is the instrument, and it does not change
/// length when the word changes spelling.
const MUTE_ROOM: f32 = 35.0;
/// The rail's half-width, and so the ruler's spread: `ROW_REACH` less the
/// word's box. The rail reads the family's `-48..+24`, whose middle is `-12`,
/// and the widget draws the bar and its ruler symmetrically about the point it
/// is given, so this row's `-12` stands on the face's centre line whatever the
/// rail measures.
const METER_HALF: f32 = ROW_REACH - MUTE_ROOM;
/// The two ruled lines under the ring, in fit units. Each sits as far under the
/// last of the ink above it as that sits under the ring's foot — 57.5 units
/// each way, the ring's foot being `WAVE_CY − RING_R` at −86 — so the foot, the
/// gauge and the rail read as one ruled column of evenly-spaced lines. The rail
/// keeps the family's foot: its bar stands 28 units above the bottom border,
/// the house row `nice_common::meter::NUMERALS_BELOW` hangs the scale's numerals
/// 16 under it — twelve of border to their row, the same margin `nice-echo`
/// keeps — and those digits' own eight units leave the drum's four-unit margin
/// to the bottom border (see [`DESIGN_H`]).
const GAUGE_Y: f32 = -143.5;
const METER_Y: f32 = -201.0;

/// The window's smallest `fit`. The editor's aspect lock lets it shrink to
/// `MIN_SIZE`, 480 units of the 640-unit design canvas wide, so `fit` bottoms
/// at 0.75 and never lower.
const FIT_MIN: f32 = crate::MIN_SIZE.width / DESIGN_W;

/// How the toolbar's corner is scaled at a given `fit`.
///
/// The family's toolbar constants — a 28 px glyph on a 42 px pitch — were
/// drafted for the rack's chrome, which is one size, and the plugin toolbars
/// copied them as fixed pixels: the one part of this face that ignored a
/// resize, and biggest share of its corner at the smallest window. The rule
/// now is that today's size is the *minimum's* size — at `FIT_MIN` the row is
/// exactly the family's, glyph, pitch and target together — and upsizing the
/// window scales the row with it, so the toolbar keeps one proportion of its
/// corner at every size. Floored at 1.0: a panel that somehow finds itself
/// under the minimum keeps the family size rather than shrinking below it.
fn icon_scale(fit: f32) -> f32 {
    (fit / FIT_MIN).max(1.0)
}

/// The row's pitch: the distance between every pair of neighbours in the
/// corner's five glyphs, folder to cog. The touch box is half a pitch, so
/// the targets tile the row edge to edge — a click belongs to exactly one
/// glyph wherever it lands — while the glyphs keep their air through the
/// em's own margins. The rack's toolbar stands a glyph and a half apart
/// with extra air before the cog; on this face that read as five controls
/// that had wandered to the corner separately. One pitch makes them a band.
const ICON_PITCH: f32 = 30.0;

/// The two ways this face reads a pitch: the chromatic face the tuner has
/// always worn, and the string mode — the same detector aimed at an
/// instrument's strings, told which instrument. The choice is a preference
/// like A4, riding the settings file; the switch that will offer it to the
/// operator is a decision still being made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TunerMode {
    Chromatic,
    Strings,
}

/// The string counts the dial offers, left to right across its top: 4 at
/// the far left, ascending to 8 at the right — a number line, low to
/// high like the note dial's fan. Which NOTES those strings carry is the
/// tuning's business, not the dial's — four on a bass row is E1 to G2,
/// on a guitar row the four lowest of the six.
const COUNT_DEGREES: [(u8, f32); 5] = [(4, 180.0), (5, 135.0), (6, 90.0), (7, 45.0), (8, 0.0)];

/// The dial's remembered instrument: the tuning and count it was built
/// for — the cache key spelled beside its answer — the expected notes
/// low string first, and the words the note dial prints at the fan.
struct DialWords {
    tuning: &'static str,
    count: u8,
    notes: Vec<i16>,
    words: Vec<String>,
}

/// One named tuning of the dial's family: the six middle strings as MIDI
/// numbers low string first (C4 = 60), under the name players use. Every
/// other shape derives from the six (see [`tuning_strings`]), so one row
/// of six numbers answers every seat the dial offers — for a bass row,
/// the six are the six-string bass's own, B0 to C3.
struct Tuning {
    name: &'static str,
    six: [i16; 6],
}

impl Tuning {
    /// The rows named for the bass belong to the bass family: they
    /// derive their counts the way bass instruments do, not the way
    /// guitars do.
    fn bass(&self) -> bool {
        self.name.starts_with("Bass")
    }
}

/// The tunings the dropdown offers: the standard set every hardware
/// tuner in the wild carries — the lowered standards, the two drops,
/// DADGAD and the open positions. The list is APPEND-ONLY: presets carry
/// a tuning's position, so a row may join but none may move.
const TUNINGS: &[Tuning] = &[
    Tuning {
        name: "Standard",
        six: [40, 45, 50, 55, 59, 64],
    },
    Tuning {
        name: "Drop D",
        six: [38, 45, 50, 55, 59, 64],
    },
    Tuning {
        name: "Drop C",
        six: [36, 41, 48, 53, 57, 62],
    },
    Tuning {
        name: "D standard",
        six: [38, 43, 48, 53, 57, 62],
    },
    Tuning {
        name: "Eb standard",
        six: [39, 44, 49, 54, 58, 63],
    },
    Tuning {
        name: "DADGAD",
        six: [38, 45, 50, 55, 57, 62],
    },
    Tuning {
        name: "Open G",
        six: [38, 43, 50, 55, 59, 62],
    },
    Tuning {
        name: "Open D",
        six: [38, 45, 50, 54, 57, 62],
    },
    Tuning {
        name: "Open E",
        six: [40, 47, 52, 56, 59, 64],
    },
    Tuning {
        name: "Open A",
        six: [40, 45, 52, 57, 61, 64],
    },
    Tuning {
        name: "Open C",
        six: [36, 43, 48, 55, 60, 64],
    },
    // The bass half, appended after the guitar rows that came first: the
    // six are a six-string bass's own, B0 to C3, and every other count
    // derives the way the instruments do — the four a bass player stands
    // on (E1 to G2), five with the low B added, six the six themselves.
    Tuning {
        name: "Bass Standard",
        six: [23, 28, 33, 38, 43, 48],
    },
    Tuning {
        name: "Bass Drop D",
        six: [23, 26, 33, 38, 43, 48],
    },
];

/// The tuning a name asks for; an absent or unknown name is row 0, the
/// factory Standard — the same law every other preference follows when
/// the file carries no decision.
fn tuning_by_name(name: Option<&str>) -> &'static Tuning {
    TUNINGS
        .iter()
        .find(|t| Some(t.name) == name)
        .unwrap_or(&TUNINGS[0])
}

/// The dial's strings for a tuning at a count. The count is the dial's
/// question, the row the answer's author: a guitar row's four keeps the
/// four lowest, its five the five lowest, and seven and eight add the
/// extended-range lows the factory instruments wear — the seven-string's
/// B and the eight-string's low F#. A bass row derives the way basses do:
/// the four a four-string bass stands on are the six's middle (E1 to G2),
/// the five add the low B, seven the low F#, and eight the F# under the
/// six-string bass's own six. Every row ascends, so no derivation can
/// invent a string lower than the one below it.
fn tuning_strings(tuning: &Tuning, count: usize) -> Vec<i16> {
    if tuning.bass() {
        match count {
            4 => tuning.six[1..5].to_vec(),
            5 => tuning.six[..5].to_vec(),
            7 => [&[18], &tuning.six[..]].concat(),
            8 => [&[17, 18], &tuning.six[..]].concat(),
            _ => tuning.six.to_vec(),
        }
    } else {
        match count {
            4 => tuning.six[..4].to_vec(),
            5 => tuning.six[..5].to_vec(),
            7 => [&[35], &tuning.six[..]].concat(),
            8 => [&[30, 35], &tuning.six[..]].concat(),
            _ => tuning.six.to_vec(),
        }
    }
}

/// The count the dial's detent stands under. The dial turns across its
/// own top; a pointer under the centre answers as its mirror above it — a
/// hand reaching under is aiming at a side, not at a detent the dial has
/// not got. Exact ties fall to the smaller count: a hand dead between 4
/// and 5 has not committed right.
fn detent_at(dx: f32, dy: f32) -> u8 {
    let deg = dy.atan2(dx).to_degrees().abs();
    COUNT_DEGREES
        .iter()
        .min_by(|(n, a), (m, b)| {
            // Distances in thousandths of a degree: a hand dead on the
            // line is a tie by law, not by floating-point luck, and a
            // tie answers the smaller count.
            let da = ((deg - a).abs() * 1000.0).round() as i64;
            let db = ((deg - b).abs() * 1000.0).round() as i64;
            da.cmp(&db).then(n.cmp(m))
        })
        .map(|(n, _)| *n)
        .unwrap_or(6)
}

/// The note dial's angle for string `i`, on a clock face: the lowest
/// string stands at eight o'clock (210°), the highest at four (−30°),
/// and the strings between divide the eight hours — 240° — that sweep
/// up through the top. Six o'clock belongs to the latched word alone,
/// and the clock leaves 120° of open air at the bottom for it; even
/// the eight-string fan keeps a full hour between neighbours.
fn string_angle(i: usize, count: usize) -> f32 {
    let gaps = (count.max(2) - 1) as f32;
    210.0 - 240.0 * i as f32 / gaps
}

/// Which of the dial's strings the latched note is, when it is one of
/// them. A struck E#2 is nobody's string: the dial shows the note in its
/// centre and its needle stays home — no indication, because there is
/// nothing to indicate.
fn string_slot(tuning: &[i16], midi: i16) -> Option<usize> {
    tuning.iter().position(|m| *m == midi)
}

/// One frame's verdict spent on a tuning session: the string the dial
/// stands on, in tune, is cleared; nothing else moves, and nothing
/// returns. A fully cleared session keeps wearing its cleared look —
/// that is what an in-tune instrument looks like — until a double-click
/// starts the next one or the count dial changes the instrument.
fn clear_tuned(
    session: Option<Vec<bool>>,
    slot: Option<usize>,
    in_tune: bool,
) -> Option<Vec<bool>> {
    let mut session = session?;
    // One breath for both halves of the verdict: an in-tune frame that is
    // standing on this very string clears it, and nothing else moves.
    if let Some(i) = slot.filter(|i| in_tune && *i < session.len()) {
        session[i] = true;
    }
    Some(session)
}

/// A point `deg` degrees from +x at radius `rad`, about `at`: the dials'
/// own geometry, y-up like the face they stand on.
fn polar(at: [f32; 2], deg: f32, rad: f32) -> [f32; 2] {
    let r = deg.to_radians();
    [at[0] + r.cos() * rad, at[1] + r.sin() * rad]
}

/// The dial the pointer stands on, when it stands on one: the count's (and
/// which detent the hand asked for) or the note's. Both reach their label
/// ring's ink ([`DIAL_REACH`]) — the hand aims at the word it reads, and
/// the word must answer. The count dial stops at its sill ([`COUNT_SILL`]):
/// below the seats' line only the knob itself answers, because the cents
/// row reports under the dial and must never be taken for a control. The
/// note dial keeps its full circle — its names and its six o'clock word
/// are all its own.
fn dial_hit(
    mouse: Option<[f32; 2]>,
    count_at: [f32; 2],
    note_at: [f32; 2],
    reach: f32,
    knob: f32,
    sill: f32,
) -> Option<Dial> {
    let m = mouse?;
    let dx = m[0] - count_at[0];
    let dy = m[1] - count_at[1];
    let d = dx.hypot(dy);
    if d <= knob || (d <= reach && dy >= -sill) {
        Some(Dial::Count(detent_at(dx, dy)))
    } else if (m[0] - note_at[0]).hypot(m[1] - note_at[1]) <= reach {
        Some(Dial::Tune)
    } else {
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Dial {
    Count(u8),
    Tune,
}

/// The face's default string count: stored as no-key-at-all, like every
/// other preference's factory row.
const DEFAULT_STRINGS: u8 = 6;

/// Two clicks inside this window on the note dial start (or restart) the
/// tuning session.
const DOUBLE_CLICK_MS: u64 = 400;

// The tuner grew its own palette the year it learned to paint, in hex and
// beside the house one — "deep indigo, frost-style" is what its ground
// comment said all along. The census found the surfaces were the rack's
// chrome value for value; only its three signal colours were a second
// generation, and those retire to the house pair (the gauge's in-tune and
// out-of-tune hues shift a shade — the one visible ruling in `style`).
const BG: Color = nice_common::style::BACKDROP; // deep indigo, frost-style
const AMBER: Color = nice_common::style::AMBER;
const GREEN: Color = nice_common::style::GREEN;
const DIM: Color = nice_common::style::WIRE;
/// The ink of the meters' captions — the same quiet weight the echo's drum
/// row wears beside its bars.
const CAPTION: Color = nice_common::style::MUTED;
const TRACK: Color = nice_common::style::BORE;
const HOVER: Color = nice_common::style::CARD_HOVER;
const FG: Color = nice_common::style::TEXT;
/// The tube's glass, in the two colours the analyser's floor is drawn with:
/// `PLOT` is the pit every graph in the family floats its trace over, `GRID`
/// the hairlines that rule it. Taken from the palette rather than reinvented,
/// so the scope reads as one instrument with the FFT and reskins with it.
const PLOT: Color = nice_common::style::PLOT;
const GRID: Color = nice_common::style::GRID;

/// Static chrome: the background only. Gauge ticks are NOT here — they
/// follow the panel-adjustable curve and are drawn per frame in
/// [`TunerUi::process`] together with the needle they share a mapping
/// with, so chrome and reading cannot disagree about the scale.
pub fn static_scene() -> Scene {
    Scene::new(SceneNode {
        shape: Some(Shape::Background { color: BG }),
        ..Default::default()
    })
}

/// The UI state machine + immediate-mode drawing, run inside frost's frame.
pub struct TunerUi {
    shared: Arc<TunerSharedState>,
    font: Arc<[u8]>,
    icon_font: Arc<[u8]>,
    host_controls: Option<HostControls>,
    received_samples: u64,
    /// When the handoff witness may next speak in the log (epoch ms): at
    /// most one line every two seconds of real drain, for whoever chases a
    /// silent plugin with `RUST_LOG=debug` instead of reading counters off
    /// the canvas that no operator could interpret anyway.
    diag_next_ms: u64,
    #[cfg(feature = "diag")]
    diag: frost::Diagnostics,
    // smoothed display state
    needle_cents: f32, // EMA'd cents shown on the gauge
    latch_midi: i16,   // -1 = nothing latched
    /// Input meter ballistics (bar + sticky peak marker), fully unit-tested
    /// in [`crate::meter`]. The face's one rail: the tuner's output is its
    /// input, so the second bar was dropped along with the window's bottom
    /// row — see the layout diagram above.
    meter: nice_common::meter::PeakMeter,
    latch_name: &'static str,
    latch_oct: i8,
    cents_shown: f64,
    freq_shown: f64,
    stable_ms: f32,
    green_t: f32, // 0 = amber, 1 = green (lerped) // decayed meter fill, 0..1
    /// A tuning session on the note dial: one flag per string, each cleared
    /// as its string is brought in tune. `None` until the dial is
    /// double-clicked; a fully cleared session keeps wearing its cleared
    /// look — an in-tune instrument — until the next double-click.
    tune_session: Option<Vec<bool>>,
    /// The dial's expected notes and their printed words, cached by
    /// `(tuning name, count)` — see [`TunerUi::dial_words`]. `None` until
    /// string mode first asks, and again whenever the instrument changes.
    dial_words: Option<std::rc::Rc<DialWords>>,
    /// The last click on the note dial (epoch ms): a second one inside
    /// [`DOUBLE_CLICK_MS`] starts, or restarts, the session.
    note_dial_click_ms: u64,
    /// Rising-edge memory for F2 - the keyboard shortcut for the mode row.
    f2_held: bool,
    /// The halo clock in seconds, folded to a thousand so the sines'
    /// arguments keep their fractions: the lit words' halo breathes
    /// against this (see [`halo_gain`]), and an unfolded epoch would
    /// have f32 rounding off the fraction long before a flicker ever
    /// formed. The core text left this clock behind when the drift
    /// retired — only the halo still rides it.
    glow_t: f32,
    // ---- undo: what has been done at this window's controls ----
    /// What this window can take back. The stack belongs to the window and not
    /// to the plugin: a reopened editor is a new piece of work, and it starts
    /// with nothing to undo.
    history: History<Step>,
    /// The chord the window's event thread parked — Ctrl-Z one way,
    /// Ctrl-Shift-Z the other, Command for Control on macOS. Shared with the
    /// window, so a panel rebuilt after a lost device listens on the box its
    /// operator has already been pressing.
    chords: Arc<Chords>,
    /// Whether the write happening right now came out of the stack rather than
    /// out of the operator's hand. Recording is off while it is set, which is
    /// what keeps an undo from writing itself down as a step.
    replaying: bool,
    // ---- presets: the pictures this panel keeps, and the slot it stands under ----
    /// The plugin's own parameters, held for one piece of state they carry:
    /// the name of the slot this panel last saved into or loaded from. A
    /// host's blob restores it hosted, the settings file standalone, and
    /// `stored_preset` reads whichever road brought it back.
    params: Option<Arc<crate::TunerParams>>,
    /// The module that runs the save and load flows — the lists, the naming,
    /// the file. This panel owns the two icons at the corner and the
    /// contract behind them: the picture kept, the road to it behind the
    /// player, and the new name carried wherever the plugin's state goes.
    saver: nice_common::presets::Saver,
    save_hot: bool,
    load_hot: bool,
    // ---- settings page (host audio fields are read-only) ----
    page: Page,
    prev_mouse_down: bool,
    settings: Settings,
    #[cfg(feature = "standalone")]
    audio_panel: Option<nice_common::ui::AudioPanel<crate::settings::TunerPreferences>>,
    /// Rising-edge memory for Escape on the settings page.
    esc_held: bool,
    /// The audio settings currently running, updated after a successful
    /// live reconfiguration. Params outside this class apply immediately.
    applied: Settings,
    /// The settings exactly as last SAVED — boot file, APPLY, or RESET.
    /// APPLY is clickable only while the draft differs from this:
    /// when there is nothing to write, there is nothing to press.
    /// when there is nothing to write, there is nothing to press.
    saved: Settings,
    /// True when NO settings file existed at startup: a cold start is
    /// shown as a clean slate — every unset audio row a dash, nothing
    /// narrated. Applies to the whole session (choosing values lights
    /// those rows; APPLY ends coldness for good, next boot is warm).
    cold: bool,
    settings_loaded: bool,
    devices_loaded: bool,
    open_dropdown: Option<Dropdown>,
    list_scroll: f32,
    dropdown_scroll_drag: bool,
    backend_opts: Vec<(String, String)>,
    input_opts: Vec<String>,
    output_opts: Vec<String>,
    output_channel_opts: Vec<crate::settings::OutputChannels>,
    default_output_channels: Option<crate::settings::OutputChannels>,
    rate_opts: Vec<String>,
    output_rate_opts: Vec<String>,
    default_output_rate: Option<f32>,
    /// System-default device names for the current backend: the concrete
    /// value "(default)" hides, shown instead in the device rows.
    default_in: Option<String>,
    default_out: Option<String>,
    /// Capabilities of the input device selected on the settings page.
    input_channels: Option<u32>,
    default_input_channel: Option<u32>,
    /// Rate the driver itself is set to, if known — what "(default)"
    /// resolves to at startup (see main.rs / devices::driver_default_rate).
    driver_rate: Option<f32>,
    /// The backend's last read — devices, defaults, rates, buffers —
    /// taken in-process, or through a streamless child when this one
    /// is ASIO-blind while streaming (devices::snapshot_via_child).
    #[cfg(feature = "standalone")]
    snap: Option<crate::devices::Snapshot>,
    buffer_opts: Vec<String>,
    output_buffer_opts: Vec<String>,
    buffers_linked: bool,
    /// One ASIO driver clocks both directions: the output rate mirrors the
    /// sample rate and cannot be picked apart from it.
    rates_linked: bool,
    save_note: Option<String>,
    #[cfg(feature = "standalone")]
    pending_apply: Option<PendingAudioApply>,
    // ---- analysis. This is the UI thread (nice-plug's main thread, pumped
    // by frost frames): detection runs HERE, never in the audio callback.
    // The consumer half is borrowed from the shared state on open and
    // returned on close (Drop); TunerPlugin owns the producer half. ----
    rb: Option<rtrb::Consumer<f32>>,
    detector: Option<pitch::PitchDetector>,
    det_rate: f64,
    note_frequency: Option<f64>,
    waveform: Waveform,
}

#[cfg(feature = "standalone")]
struct PendingAudioApply {
    result: crossbeam::channel::Receiver<Result<(), String>>,
    settings: Settings,
}

/// Return the analysis feed so the next editor session can take it.
/// Main thread: frost tears the UI down inside the window handler.
impl Drop for TunerUi {
    fn drop(&mut self) {
        if let Some(rb) = self.rb.take() {
            self.shared.put_consumer(rb);
        }
    }
}

impl TunerUi {
    pub fn new(shared: Arc<TunerSharedState>, font: Arc<[u8]>) -> Self {
        let mut rb = shared.take_consumer();
        // A reopened editor analyzes fresh audio, not last session's backlog.
        if let Some(rb) = rb.as_mut() {
            while rb.pop().is_ok() {}
        }
        #[cfg(feature = "diag")]
        let diag =
            frost::Diagnostics::from_bytes(&crate::gui::font(), frost::DiagnosticsFlags::all())
                .expect("The tuner font must support diagnostics")
                .expose_vsync(false);
        Self {
            shared,
            font,
            icon_font: nice_common::fonts::icon_font(),
            host_controls: None,
            received_samples: 0,
            diag_next_ms: 0,
            #[cfg(feature = "diag")]
            diag,
            needle_cents: 0.0,
            latch_midi: -1,
            meter: nice_common::meter::PeakMeter::new(crate::now_epoch_ms()),
            latch_name: "–",
            latch_oct: 0,
            cents_shown: 0.0,
            freq_shown: 0.0,
            stable_ms: 0.0,
            green_t: 0.0,
            tune_session: None,
            dial_words: None,
            note_dial_click_ms: 0,
            f2_held: false,
            glow_t: 0.0,
            history: Default::default(),
            chords: Arc::new(Chords::new()),
            replaying: false,
            params: None,
            saver: nice_common::presets::Saver::new("nice-tuner-presets.ron"),
            save_hot: false,
            load_hot: false,
            page: Page::Main,
            prev_mouse_down: false,
            settings: Settings::default(),
            #[cfg(feature = "standalone")]
            audio_panel: None,
            esc_held: false,
            applied: Settings::default(),
            saved: Settings::default(),
            cold: false,
            settings_loaded: false,
            devices_loaded: false,
            open_dropdown: None,
            list_scroll: 0.0,
            dropdown_scroll_drag: false,
            backend_opts: Vec::new(),
            input_opts: Vec::new(),
            output_opts: Vec::new(),
            output_channel_opts: Vec::new(),
            default_output_channels: None,
            rate_opts: Vec::new(),
            output_rate_opts: Vec::new(),
            default_output_rate: None,
            default_in: None,
            default_out: None,
            input_channels: None,
            default_input_channel: None,
            driver_rate: None,
            #[cfg(feature = "standalone")]
            snap: None,
            buffer_opts: Vec::new(),
            output_buffer_opts: Vec::new(),
            buffers_linked: false,
            rates_linked: false,
            save_note: None,
            #[cfg(feature = "standalone")]
            pending_apply: None,
            rb,
            detector: None,
            det_rate: 0.0,
            #[cfg(feature = "standalone")]
            note_frequency: crate::standalone::NOTE_FREQUENCY.get().copied(),
            #[cfg(not(feature = "standalone"))]
            note_frequency: None,
            waveform: Waveform::default(),
        }
    }

    /// The box the window's event thread parks the undo chord in, so a panel
    /// rebuilt after a lost device listens on the box its operator has already
    /// been pressing.
    pub fn set_chords(&mut self, chords: Arc<Chords>) {
        self.chords = chords;
    }

    pub(crate) fn set_host_controls(&mut self, controls: HostControls) {
        self.host_controls = Some(controls);
        self.settings = Settings::default();
        self.settings_loaded = true; // A hosted editor never reads standalone JSON.
        self.cold = false;
        self.sync_host_settings();
        self.applied = self.settings.clone();
        self.saved = self.settings.clone();
    }

    /// The parameters whose state names the slot this panel stands under.
    /// Standalone they ride in from the plugin's boot; hosted, from the
    /// same Arc the host turns — the name row and the window caption ask
    /// them where a reopened panel would otherwise open nameless.
    pub fn set_params(&mut self, params: Arc<crate::TunerParams>) {
        self.params = Some(params);
    }

    fn is_hosted(&self) -> bool {
        self.host_controls.is_some()
    }

    fn sync_host_settings(&mut self) {
        let Some(host) = &self.host_controls else {
            return;
        };
        let muted = host.params.mute.value();
        self.settings.muted = Some(muted);
        self.shared.muted.store(muted, Ordering::Relaxed);
        let a4 = host.params.a4_ref.value();
        self.settings.a4_ref = Some(a4);
        self.settings.in_tune_cents = Some(host.params.in_tune_cents.value());
        self.settings.gauge_knee_cents = Some(host.params.gauge_knee_cents.value());
        self.shared
            .a4_ref_bits
            .store((a4 as f64).to_bits(), Ordering::Relaxed);
    }

    fn is_audio_field(dd: Dropdown) -> bool {
        matches!(
            dd,
            Dropdown::Backend
                | Dropdown::Input
                | Dropdown::InputCh
                | Dropdown::Output
                | Dropdown::OutputCh
                | Dropdown::InputBuffer
                | Dropdown::OutputBuffer
                | Dropdown::Rate
                | Dropdown::OutputRate
        )
    }

    fn host_audio_value(&self, dd: Dropdown) -> Option<String> {
        let host = self.host_controls.as_ref()?;
        let inputs = self.shared.input_channels.load();
        let outputs = self.shared.output_channels.load();
        let channels = |count| {
            if count > 0 {
                format!(
                    "{count} {}",
                    if count == 1 { "channel" } else { "channels" }
                )
            } else {
                "Unavailable".into()
            }
        };
        let rate = self.shared.sample_rate_hz.load();
        Some(match dd {
            Dropdown::Backend => format!("{} host", host.api),
            Dropdown::Input => channels(inputs),
            Dropdown::Output => channels(outputs),
            Dropdown::InputCh => {
                if inputs > 0 {
                    "1 (mono)".into()
                } else {
                    "Unavailable".into()
                }
            }
            Dropdown::OutputCh => match outputs {
                0 => "Unavailable".into(),
                1 => "Mono".into(),
                2 => "Stereo".into(),
                _ => channels(outputs),
            },
            Dropdown::Rate | Dropdown::OutputRate => {
                if rate.is_finite() && rate > 0.0 {
                    fmt_rate(rate as f32)
                } else {
                    "Unavailable".into()
                }
            }
            _ => return None,
        })
    }

    /// Drain the RT feed and run pitch detection — on this (UI) thread, so
    /// the bursty window search can at worst delay the needle, never glitch
    /// audio. Called once per frost frame, including while the settings page
    /// is up (state keeps warming behind it).
    fn analyze(&mut self) {
        let Some(rb) = self.rb.as_mut() else { return };
        let rate = self.shared.sample_rate_hz.load();
        if rate > 0.0
            && (self.det_rate != rate || (self.note_frequency.is_none() && self.detector.is_none()))
        {
            self.detector = self.note_frequency.is_none().then(|| {
                pitch::PitchDetector::new(pitch::Config {
                    sample_rate: rate,
                    min_freq: 30.0,   // 5-string bass B0
                    max_freq: 2100.0, // harmonics up past the guitar's E7 territory
                    ..Default::default()
                })
            });
            self.det_rate = rate;
            self.waveform.reset(rate);
        }
        if self.det_rate <= 0.0 {
            return;
        }
        // Catch-up cap: after a long pump stall, analyze the most recent
        // audio rather than grinding through a stale backlog. Older samples
        // are dropped from the head (Consumer side: legal in SPSC).
        const MAX_DRAIN: usize = 16384; // ~0.34 s
        if rb.slots() > MAX_DRAIN {
            self.waveform.samples.clear();
            let skip = rb.slots() - MAX_DRAIN;
            self.waveform.pending_frames += skip;
            for _ in 0..skip {
                let _ = rb.pop();
            }
        }
        const CHUNK: usize = 4096;
        let mut buf = [0f32; CHUNK];
        // Meter levels come from the audio thread (pre-mix, hottest
        // channel RMS + sample peak): averaging the mono downmix would
        // understate one live channel beside a silent sibling by 6 dB.
        let mut drained = false;
        while rb.slots() > 0 {
            let want = rb.slots().min(CHUNK);
            if rb.pop_entire_slice(&mut buf[..want]).is_err() {
                break;
            }
            self.waveform.push(&buf[..want]);
            self.received_samples = self.received_samples.wrapping_add(want as u64);
            drained = true;
            if let Some(hz) = self.note_frequency {
                self.shared.freq_hz.store(hz);
                self.shared.clarity.store(1.0);
                self.shared.rms.store(self.shared.input_rms.load());
                self.shared
                    .last_detection_ms
                    .store(crate::now_epoch_ms(), Ordering::Relaxed);
            } else if let Some(d) = self
                .detector
                .as_mut()
                .and_then(|detector| detector.push_samples(&buf[..want]))
            {
                self.shared.freq_hz.store(d.freq_hz);
                self.shared.clarity.store(d.clarity);
                self.shared.rms.store(d.rms);
                self.shared
                    .last_detection_ms
                    .store(crate::now_epoch_ms(), Ordering::Relaxed);
            }
        }
        // The handoff witnesses — the four counters that used to stand in the
        // settings page's footer for nobody to read — now speak only where an
        // operator chasing a silent plugin can send them. At most one line
        // every two seconds of real drain, and compiled out of shipped builds
        // entirely (frost's `log` carries `release_max_level_off`).
        let now = crate::now_epoch_ms();
        if drained && now >= self.diag_next_ms {
            self.diag_next_ms = now + 2_000;
            log::debug!(
                "handoff: {} calls, {} fed to the ring, {} read by the ui, {} lost",
                self.shared.process_calls.load(Ordering::Relaxed),
                self.shared.feed_samples.load(Ordering::Relaxed),
                self.received_samples,
                self.shared.dropped_samples.load(Ordering::Relaxed),
            );
        }
        // Two-layer metering, both updated every frame:
        //   bar   — current level (RMS), EMA with fast attack / moderate
        //           release, always chasing the ongoing signal;
        //   peak  — the max of frame peaks, STICKS for 1 s (wall-clock, so
        //           the hold is fps-independent); any frame that beats the
        //           held peak jumps to it and RESETS the 1 s timer; once
        //           expired it eases down toward the current bar level.
        let db_of = |a: f64| -> f32 {
            if a > 1e-7 {
                (20.0 * a.log10()) as f32
            } else {
                -120.0
            }
        };
        let (rms_db, frame_peak_db) = if drained {
            (
                db_of(self.shared.input_rms.load() as f64),
                db_of(self.shared.input_peak.load() as f64),
            )
        } else {
            (-120.0, -120.0)
        };
        self.meter
            .tick(rms_db, frame_peak_db, crate::now_epoch_ms());
        // The engine keeps metering the output (`tp_out` in lib.rs) whether
        // or not a rail shows it: with a pass-through box the second bar
        // only echoed this one, so the face dropped it — the numbers still
        // land in the shared state for whoever logs them.
    }
}

impl Process for TunerUi {
    fn process(&mut self, ctx: &mut Context, dt: f32) {
        #[cfg(feature = "diag")]
        self.diag.process(ctx, dt);
        let dt = dt.clamp(0.0, 0.25); // tolerate host pauses
        // Standalone reads its settings file on the first frame. Hosted editors
        // already seeded their settings from parameters in set_host_controls().
        if !self.settings_loaded {
            let (settings, _) = Settings::load();
            // Cold: no file, or a file that holds no decision (a bare
            // geometry written by window moves does not count).
            self.cold = !Settings::exists() || settings.is_blank();
            self.applied = settings.clone();
            self.saved = settings.clone();
            self.settings = settings;
            self.settings_loaded = true;
            #[cfg(feature = "standalone")]
            if let Some((applied, error)) = crate::STANDALONE_BOOT.get() {
                self.applied = applied.clone();
                if let Some(error) = error {
                    self.open_settings_page();
                    self.save_note = Some(error.clone());
                }
            }
        }
        self.sync_host_settings();
        #[cfg(feature = "standalone")]
        if !self.is_hosted() {
            self.poll_audio_apply();
        }
        // One step, if the operator asked for one — by the chord the window's
        // event thread heard, or by a click on the arrows at the corner. It runs
        // here, above everything the frame reads, so the picture drawn below is
        // the picture after the walk. Requests are handled in event order.
        // While the settings page owns the frame there is nothing here to walk:
        // its rows are a draft of the audio setup, not the live controls, so an
        // ask that arrived while it was up is drained and dropped, not deferred.
        let ask = self.chords.take();
        // A name field that is open owns every key: a Ctrl-Z typed toward
        // half a preset name belongs to the naming, not to the stack — so
        // the chord is drained and dropped, not deferred. (The same law the
        // settings page states for its own rows, one layer further up.)
        let ask = if self.saver.naming() { None } else { ask };
        if self.page == Page::Main
            && let Some(direction) = ask
        {
            self.apply_history(direction);
        }
        self.analyze();
        self.waveform.advance(dt);

        // ---- read shared state (updated by analyze(), above) --------------
        // The detector already applied its clarity gate
        // (push_samples only yields confident windows), so "signal present"
        // here is simply a *fresh* detection: nothing else decides whether
        // the needle answers. A level threshold used to sit here — the input
        // gate the panel once offered a choice of — and it did nothing the
        // detector's own confidence check had not already done. So the test
        // fits in one line: a detection under 500 ms old, and nothing else.
        let freq = self.shared.freq_hz.load();
        let a4 = self.shared.a4_ref();
        let last_ms = self.shared.last_detection_ms.load(Ordering::Relaxed);
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let signal = last_ms != 0 && now_ms.saturating_sub(last_ms) < 500;
        // The halo clock: folded to a thousand seconds so the sines'
        // arguments keep their fractions, and both flicker rates (2.9
        // and 8.3 Hz) complete whole cycles in that window — the fold
        // leaves no jump in the breath. Only the lit words' halo reads
        // this; every core pass and every pixel's place is steady.
        self.glow_t = (now_ms % 1_000_000) as f32 / 1000.0;

        // ---- note latch / stability ---------------------------------------
        if let Some(note) = signal.then(|| freq_to_note(freq, a4)) {
            if note.midi == self.latch_midi {
                self.stable_ms += dt * 1000.0;
            } else {
                self.latch_midi = note.midi;
                self.latch_name = note.name;
                self.latch_oct = note.octave;
                self.stable_ms = 0.0;
            }
            self.cents_shown = note.cents;
            self.freq_shown = freq;
        } else {
            self.stable_ms = (self.stable_ms - dt * 500.0).max(0.0);
        }
        let stable = self.stable_ms >= LATCH_MS;
        let in_tune = signal
            && stable
            && self.cents_shown.abs()
                <= self.settings.in_tune_cents.unwrap_or(IN_TUNE_CENTS as f32) as f64;

        // ---- string mode: the face's aim, and the string the needle found ----
        // F2 flips the face by keyboard, the same flip the mode row offers
        // on the upper rule — one press, one flip, a rising edge like Escape.
        let f2 = ctx.key_down(frost::KeyCode::F2);
        if f2 && !self.f2_held {
            self.set_mode(match self.tuner_mode() {
                TunerMode::Chromatic => TunerMode::Strings,
                TunerMode::Strings => TunerMode::Chromatic,
            });
        }
        self.f2_held = f2;
        // The detector is the same instrument either way; what changes is who
        // the reading is for. A latched note that is one of the dial's strings
        // has a slot; any other struck note is nobody's string and gets the
        // dial's centre and nothing else.
        let mode = self.tuner_mode();
        let words = self.dial_words(self.string_count());
        let slot = if signal {
            string_slot(&words.notes, self.latch_midi)
        } else {
            None
        };
        if mode == TunerMode::Strings {
            self.tune_session = clear_tuned(self.tune_session.take(), slot, in_tune);
        }

        // ---- color lerp amber→green (≈200 ms) ------------------------------
        let target = if in_tune { 1.0 } else { 0.0 };
        let k = 1.0 - (-dt / 0.08).exp(); // EMA factor
        self.green_t += (target - self.green_t) * k;
        let main = Color {
            r: AMBER.r + (GREEN.r - AMBER.r) * self.green_t,
            g: AMBER.g + (GREEN.g - AMBER.g) * self.green_t,
            b: AMBER.b + (GREEN.b - AMBER.b) * self.green_t,
            a: 1.0,
        };
        let main = if signal { main } else { DIM };

        // ---- needle: EMA toward clamped cents, spring to 0 when silent ----
        let wanted = if signal {
            (self.cents_shown.clamp(-50.0, 50.0) as f32) * 1.0
        } else {
            0.0
        };
        let nk = if signal {
            1.0 - (-dt / 0.08).exp()
        } else {
            1.0 - (-dt / 0.15).exp()
        };
        self.needle_cents += (wanted - self.needle_cents) * nk;

        // ---- draw (Context derefs to Canvas) -------------------------------
        let (w, h) = ctx.size();
        let fit = (w / DESIGN_W).min(h / DESIGN_H).max(0.35);

        // Mouse edge + page routing. The settings page exists only in the
        // standalone app: inside a host, the host owns the audio system.
        let down = ctx.mouse_button_down(frost::MouseButton::Left);
        let clicked = down && !self.prev_mouse_down;
        self.prev_mouse_down = down;
        if self.page == Page::Settings {
            self.process_settings_page(ctx, clicked);
            return;
        }
        {
            // The corner: the settings cog, and the two arrows beside it. No
            // plate behind the icon — as the echo's cog says, the bare icon
            // is the family's way, and the arrows beside it wear none either.
            let s = icon_scale(fit);
            // The cog hangs `24·s` under the top border: nine units of air
            // above a touch box of `15·s`, and at the minimum window exactly
            // the 24 the corner has always kept — the scaled touch box
            // outgrew the old fixed ceiling first of all, and a target
            // clipped by a border is a target the pointer leaves.
            let cog = [w / 2.0 - 26.0 * fit, h / 2.0 - 24.0 * s];
            let arrows = Self::arrows(cog, s);
            // The cog's target is the row's target: one touch box, scaled once.
            let cog_grab = arrows.touch;
            if clicked
                && self.open_dropdown.is_none()
                && let Some(point) = ctx.mouse_position()
                && let Some(direction) = arrows.press(&self.history, point)
            {
                // Asked for, not done: the walk runs at the top of the next
                // frame, through the same door the chord uses. A popup owns the
                // pointer while it is open, so the pair waits for it to close.
                self.chords.note(direction);
            }
            let mouse = ctx.mouse_position();
            // The preset icons answer next to the arrows: the disk only while
            // there is work to keep — and since every control on the face,
            // the host's four and the window's own three alike, records its
            // act, the history knows work wherever the operator left it.
            // The folder is always live — there is always a picture to come
            // back to. Both open the module's list, and the
            // module runs everything after that — the naming, the file, the
            // contract. While a list is up it owns the pointer, and while a
            // dropdown is up the corner waits with the arrows: no double-ask.
            let list_up = self.saver.active();
            if clicked
                && self.open_dropdown.is_none()
                && !list_up
                && let Some(at) = mouse
            {
                if self.history.can_undo() && nice_common::presets::Saver::save_hit(&arrows, at) {
                    self.saver.open();
                } else if nice_common::presets::Saver::load_hit(&arrows, at) {
                    self.saver.open_load();
                }
            }
            self.save_hot = self.history.can_undo()
                && !list_up
                && mouse.is_some_and(|at| nice_common::presets::Saver::save_hit(&arrows, at));
            self.load_hot = !list_up
                && mouse.is_some_and(|at| nice_common::presets::Saver::load_hit(&arrows, at));
            let hov = point_in(ctx.mouse_position(), cog[0], cog[1], cog_grab, cog_grab);
            ctx.text(
                cog[0],
                cog[1],
                &self.icon_font,
                nice_common::fonts::ICON_SETTINGS, // with the two arrows beside it
                arrows.size, // one row, one size — and that size is `icon_scale`'s
                400.0,
                // The ink every bare cog in the family wears: ready and
                // untouched, amber when the pointer asks.
                if hov { AMBER } else { nice_common::style::LIVE },
                0.41,
            );
            // The name this panel stands under, printed on the left column's
            // spine at the height the icons sit at: one corner, one row of
            // type and one row of icons, with the note and the frequency
            // falling down the same spine under it. Its box is as wide to the
            // right as it is to the left border — and never wider than the
            // ring's reach allows, so however the slot is named, no name
            // leans on the ring's crest or into the icons' margin. That box
            // is 144 design units, which is about eleven glyphs at the size
            // below: a longer name ends in dots where the column ends.
            self.state_caption();
            let (name_x, room) = name_room(w, fit);
            let name_size = 22.0 * fit;
            let name = nice_common::presets::ellipsize(
                &mut |text: &str, size| ctx.text_width(&self.font, text, size, 700.0),
                &self.caption(),
                name_size,
                room,
            );
            ctx.text(name_x, cog[1], &self.font, name, name_size, 700.0, FG, 0.4);
            arrows.draw(ctx, &self.icon_font, &self.history, mouse);
            // The two icons and, while either list is open, the list itself:
            // the module owns the drawing and the flows, and this panel hands
            // it the picture and the frame's click and receives the outcome.
            // The popup rides at the popups' depth, so frost's sort puts it
            // over the face wherever this runs — the place here is chosen
            // only so it runs before every early return below, and a list
            // never blanks for a frame.
            self.saver.remember(self.stored_preset());
            let picture = if self.saver.active() {
                self.capture_picture()
            } else {
                Vec::new()
            };
            let outcome = self.saver.chrome(
                ctx,
                &self.font,
                &self.icon_font,
                [w, h],
                fit,
                &arrows,
                self.history.can_undo(),
                self.save_hot,
                self.load_hot,
                clicked,
                dt,
                move || nice_common::presets::Payload::Values(picture),
            );
            match outcome {
                Some(nice_common::presets::Outcome::Saved { name }) => {
                    // The contract, discharged by the panel: the picture is
                    // kept, the road to it is behind the player, and the
                    // name goes wherever this plugin's state goes — the
                    // host's blob hosted, the settings file standalone.
                    self.history = History::default();
                    self.store_preset(Some(name));
                    self.commit_live_preferences();
                }
                Some(nice_common::presets::Outcome::Loaded { name, payload }) => {
                    // A load is a save read backwards — and the `Default` row
                    // carries neither name nor numbers: the panel's own
                    // factory picture answers, under the module's word, so
                    // the offer and the answer read alike. A picture in a
                    // tongue this panel does not speak answers the same way.
                    let worn = match &payload {
                        nice_common::presets::Payload::Values(values) if !values.is_empty() => {
                            Some(values)
                        }
                        _ => None,
                    };
                    match worn {
                        Some(values) => self.apply_picture(values),
                        None => self.load_default(),
                    }
                    self.history = History::default();
                    let stored = name
                        .filter(|_| worn.is_some())
                        .unwrap_or_else(|| nice_common::presets::DEFAULT.to_owned());
                    self.store_preset(Some(stored));
                    self.commit_live_preferences();
                }
                None => {}
            }
            if hov && clicked {
                self.open_settings_page();
                return;
            }
        }
        let font = &self.font;
        let knee = self.settings.gauge_knee_cents.unwrap_or(GAUGE_KNEE_CENTS);
        let in_tune_cents = self.settings.in_tune_cents.unwrap_or(IN_TUNE_CENTS as f32);
        let x = cents_to_units(self.needle_cents, knee) * fit;
        // The drawn extents, named once. The click regions at the end of this
        // function use these same values, so a resized window or a steeper curve
        // moves what answers to a click along with what is on screen.
        let gauge_y = GAUGE_Y * fit;
        let band_hh = 9.0 * fit;
        let gauge_hh = 16.0 * fit;
        let band_half = cents_to_units(in_tune_cents, knee) * fit;
        let gauge_half = cents_to_units(50.0, knee) * fit;
        // The three ruled lines, from the constants that own them: the ring's
        // foot, the gauge and the rail, 57.5 units apart each way, the rail's
        // row ending the canvas on the drum's bottom margin.
        let meter_y = METER_Y * fit;
        let column_x = COLUMN_X * fit;

        // Collar ring around the waveform view, concentric with the trace
        // box and sized by RING_R (see the constant for every clearance it
        // keeps). Collar, not hairline: a stroke five times the graticule's
        // own, so the mouth of the analyser reads as cast rather than
        // drawn — and the collar stands outside the glass rather than on
        // its edge [`collar_r`], a unit of bare tube between the two, so
        // the wave reaches a clean rim instead of being drawn under cast
        // iron. The window is still the glass: the wave is clipped to
        // `ring_r`, so the ring reads as the aperture the signal shines
        // through rather than a line laid over it. A window squashed below
        // the design height floors `fit` at 0.35, which can pull the top
        // border into the ring's margin; clamping keeps the whole collar
        // inside the room above the centre, backing down onto the glass's
        // own edge before it would cross the border or bite into the tube.
        let ring_r = (RING_R * fit).min(h / 2.0 - (WAVE_CY + 2.0) * fit).max(0.0);
        let ring_visible = ring_r > 2.0 * fit;
        if ring_visible {
            let collar_w = 6.5 * fit;
            let ring_out = collar_r(ring_r, collar_w, h / 2.0 - (WAVE_CY + 2.0) * fit);
            // The tube's glass goes down first: the family's graph pit, so the
            // phosphor has a dark to bleed across and the ring reads as the
            // mouth of an analyser rather than a line over the page.
            ctx.circle(0.0, WAVE_CY * fit, ring_r, PLOT, 0.05);
            // The graticule is laid out in design units and scaled here: a
            // chord `d` units from the centre of a tube of radius `r` is a
            // chord `d·fit` from the centre of the tube actually drawn, whose
            // radius is `ring_r = r·fit`. The rule's own z's keep it under the
            // ring's ink at 0.15 and the trace at 0.2, and the pronounced
            // strokes ride a higher z than the minors, so where the rule
            // crosses itself the half-wave line wins.
            for ((a, b), major) in graticule(ring_r / fit) {
                ctx.line(
                    a[0] * fit,
                    WAVE_CY * fit + a[1] * fit,
                    b[0] * fit,
                    WAVE_CY * fit + b[1] * fit,
                    if major {
                        GRID
                    } else {
                        Color { a: 0.55, ..GRID }
                    },
                    if major { 1.25 } else { 0.75 } * fit,
                    if major { 0.1 } else { 0.08 },
                );
            }
            ctx.ring(
                0.0,
                WAVE_CY * fit,
                ring_out,
                collar_w,
                Color { a: 0.45, ..DIM },
                0.15,
            );
        }

        // Three periods of the ideal note frequency (including A tuning), in the free area
        // above the gauge. All sample retention and drawing stay on the UI thread.
        if signal {
            let sweep_hz = freq_to_note(self.freq_shown, a4).nearest_freq;
            let traces = self.waveform.traces(sweep_hz, 481);
            // Ring-relative points: the box the trace maps into is ±`WAVE_HW`
            // by ±`WAVE_HH` about the ring's centre, so the aperture's circle
            // is the origin's to be cut against, and the centre's height
            // returns on the scene's own translate. A window squashed enough to
            // hide the ring has no aperture to respect, so its trace runs
            // uncut — the same rule the per-link drawing followed.
            let chains: Vec<Vec<Vec<[f32; 2]>>> = traces
                .iter()
                .map(|points| {
                    let points: Vec<[f32; 2]> = points
                        .iter()
                        .map(|[x, y]| [x * WAVE_HW * fit, y * WAVE_HH * fit])
                        .collect();
                    if ring_visible {
                        visible_chains(&points, ring_r)
                    } else {
                        vec![points]
                    }
                })
                .collect();
            // The older sweep at a third of the ink, as the two-sweep view has
            // always had it; the glow passes ride whatever ink they are given.
            let ink = [
                Color {
                    a: main.a * 0.3,
                    ..main
                },
                main,
            ];
            ctx.draw_scene(&trace_scene(&chains, ink, fit));
        }

        // Gauge ticks: dynamic (they follow the panel-adjustable curve),
        // sharing the needle's mapping so they can never lie about it.
        for cents in (-50..=50).step_by(10) {
            let tx = cents_to_units(cents as f32, knee) * fit;
            let long = cents % 50 == 0;
            ctx.rectangle(
                tx,
                gauge_y,
                0.75 * fit,
                if long { 9.0 } else { 4.5 } * fit,
                if long { DIM } else { TRACK },
                0.04,
            );
        }

        // in-tune zone behind the needle — panel-adjustable width, same
        // nonlinear mapping, so its edges sit exactly where the needle
        // reads ±the configured window
        ctx.rectangle(
            0.0,
            gauge_y,
            band_half,
            band_hh,
            Color { a: 0.15, ..GREEN },
            0.05,
        );
        // needle
        ctx.line(
            x,
            gauge_y - gauge_hh,
            x,
            gauge_y + gauge_hh,
            main,
            2.5 * fit,
            0.2,
        );
        // The faces share their seats: every word both of them own
        // prints at one pixel and one size, so switching modes moves
        // nothing — a calm flip is the law. What the chromatic face
        // reports, the guided face reports at the same pixels; what
        // Guided offers more (the tuning's word and the two dials,
        // both on the row under the rule) is added around the shared
        // ink without touching it. The reference holds the rule's left
        // shoulder and the face's own word its right (drawn after this
        // branch, in both); the two live readings stand in the left
        // column — the frequency on the grid's upper rule, the cents
        // on the dials' foot row — and the latched note answers across
        // the spine at the note dial's open six, where the chromatic
        // face prints the very same word in the bare air.
        // Nothing latched yet: no word at all. The plain dash this seat
        // used to wear — and, before it, the octave-0 placeholder that
        // leaked out as "–0" — are retired: the glass reports, it does
        // not promise, and neither face has anything to say about a
        // note it has never heard.
        let label = if self.latch_midi < 0 {
            None
        } else {
            Some(format!("{}{}", self.latch_name, self.latch_oct))
        };
        // cents readout: TABULAR on a fixed pitch — every glyph lands in
        // its own digit-width slot (see draw_tabular). Constant glyph
        // count alone was not enough: `ctx.text` centers the INK box,
        // and `+` versus `−` carry visibly different ink widths, so the
        // whole line shifted a hair whenever the sign flipped. Slotted
        // layout cannot: nothing depends on what the glyphs look like.
        // No signal, no reading: a bare dash, not a confident "+00.0¢" —
        // and in fact no dash either: the glass reports, it does not
        // promise, and both faces have kept that law from the first
        // frame the seats shared. The latched note and the A4 reference
        // are memory and intent, not readings; those stay.
        let cents_s = if signal {
            let cents = self.cents_shown;
            trim_zeros(&format!(
                "{}{:04.1}¢",
                if cents >= 0.0 { "+" } else { "−" },
                cents.abs()
            ))
        } else {
            "—".to_string()
        };
        let freq_s = frequency_readout(signal.then_some(self.freq_shown));
        let a4_s = a4_readout(a4);
        if signal {
            // The two live readings wear the note's halo: the same
            // three passes on exact pixels — the halo breathing
            // openly, the core fixed — so the column reads as one
            // family of lit glass, not print.
            self.glow_tabular_still(
                ctx,
                -column_x,
                GRID_RULE_UP * fit,
                &freq_s,
                Some('.'),
                SHOULDER_TEXT * fit,
                550.0,
                FG,
                0.2,
            );
            self.glow_tabular_still(
                ctx,
                -column_x,
                (DIAL_CY - LABEL_PX) * fit,
                &cents_s,
                Some('.'),
                30.0 * fit,
                600.0,
                main,
                0.2,
            );
        }
        self.draw_tabular(
            ctx,
            -column_x,
            TUBE_LINE_UP * fit,
            &a4_s,
            None,
            SHOULDER_TEXT * fit,
            550.0,
            DIM,
            0.2,
        );
        if mode == TunerMode::Chromatic {
            // The bare face: no dial to turn, no tuning to name — and
            // the note word stands in the air where the Guided dial
            // wears it, one call and one pixel and one halo with it.
            // The flip dresses the word in a dial or undresses it; the
            // word itself never moves, never changes colour, never
            // changes size.
            self.draw_latched_word(
                ctx,
                [column_x, DIAL_CY * fit],
                fit,
                label.as_deref(),
                slot.is_some(),
                main,
            );
        } else {
            // The tuning, on the grid's upper rule - the frequency's
            // answer across the spine, one row and one size with it,
            // under the face's word. This face's one added option:
            // what the dial expects to hear. Its click opens the
            // dropdown the face's whole tuning story hangs from - the
            // dial's strings ARE this row's tuning, frame by frame.
            self.draw_tabular(
                ctx,
                column_x,
                GRID_RULE_UP * fit,
                self.tuning().name,
                None,
                SHOULDER_TEXT * fit,
                550.0,
                DIM,
                0.2,
            );
            // The dials, one to a shoulder: what the instrument has, and
            // what it just heard. The note dial wears the latched word
            // at its open six - the same call the bare face draws.
            self.draw_count_dial(
                ctx,
                [-column_x, DIAL_CY * fit],
                fit,
                self.string_count() as u8,
            );
            self.draw_note_dial(
                ctx,
                [column_x, DIAL_CY * fit],
                fit,
                &words,
                slot,
                label.as_deref(),
                main,
            );
        }
        // The face's own name, on the rule's right shoulder in both
        // faces, at the one common size: a click here switches faces,
        // the same rising-edge flip F2 carries. It stands in both modes
        // by necessity — a switch you can only reach from one side of
        // the door is not a switch — and at the one pixel in both, the
        // reference mirroring it from the rule's left shoulder; the
        // hand learns one place for each and keeps it across the flip.
        // It prints flat, like the reference and the tuning: the glow
        // is the dress of the live words only — the note, the
        // frequency, the cents.
        self.draw_tabular(
            ctx,
            column_x,
            TUBE_LINE_UP * fit,
            if mode == TunerMode::Strings {
                "Guided"
            } else {
                "Chromatic"
            },
            None,
            SHOULDER_TEXT * fit,
            550.0,
            DIM,
            0.2,
        );
        // The drum's rail, minus the drum's knob — and minus its twin: a
        // tuner passes its signal through untouched, so the second bar
        // only ever echoed the first. One green rail owns the row, the
        // listening signal's level and held peak, and the row measures itself
        // ink-to-ink as the drum's does: the word's ink ends on the columns'
        // reach, the rail takes the rest of it, and the ruler's own middle —
        // −12 dB on the rail's −48..+24 scale, the family's extended read —
        // stands on the face's centre line, because the widget draws the bar
        // and its ruler symmetrically about the rail's centre.
        // The house row, like the family's other feet: the bar stands
        // twenty-eight above the bottom border and the numerals hang the
        // house sixteen under it. What used to be the one stated exception
        // — the drop measured through at twenty-six — is gone; the ten
        // units it borrowed came out of the ruled column instead, whose
        // gaps now stand 57.5 each way, and the chain of crest, ring,
        // gauge, rail and numerals stays closed by the witness in this
        // file exactly as before.
        self.meter.draw_rail(
            ctx,
            font,
            [0.0, meter_y],
            METER_HALF * fit,
            fit,
            nice_common::meter::INCOMING,
            nice_common::meter::RAIL_TOP_DB,
        );
        // The mute truth lives in one quiet word outboard of the rail's
        // right end: `out` in the caption's ink while the output answers,
        // `muted` in the amber of the silence it makes. The word is the
        // switch — it answers the click the OUT rail and its caption used
        // to take from two places. It is right-aligned rather than centred on
        // a point of its own, because the promise this row makes is about its
        // edge: the longer spelling grows inboard, toward the rail, and never
        // out through the border.
        let muted = self.shared.muted.load(Ordering::Relaxed);
        let (word, size, weight, ink) = if muted {
            ("muted", 11.0, 550.0, AMBER)
        } else {
            ("out", 12.0, 700.0, CAPTION)
        };
        let word_w = ctx.text_width(font, word, size * fit, weight);
        let caption_out_x = mute_word_x(word_w, fit);
        ctx.text(
            caption_out_x,
            meter_y,
            font,
            word,
            size * fit,
            weight,
            ink,
            0.2,
        );
        let out_caption_hovered = point_in(
            ctx.mouse_position(),
            caption_out_x,
            meter_y,
            (word_w / 2.0 + 10.0 * fit).max(24.0 * fit),
            10.0 * fit,
        );
        // Asked, not yet answered: the toggle runs at the frame's click
        // routing below, where the preset list — if one is up — outranks it
        // for the pointer, as it outranks everything drawn under its popup.
        let mute_asked = clicked && self.open_dropdown.is_none() && out_caption_hovered;
        if out_caption_hovered && self.open_dropdown.is_none() && !self.saver.active() {
            nice_common::tooltip::draw(
                ctx,
                font,
                if muted {
                    "Output muted — click to unmute"
                } else {
                    "Output active — click to mute"
                },
                fit,
            );
        }

        // Escape closes an open dropdown: the same rising edge the settings page
        // uses, and the same rule - it un-changes, it never writes.
        let esc = ctx.key_down(frost::KeyCode::Escape);
        if esc && !self.esc_held && self.open_dropdown.take().is_some() {
            self.list_scroll = 0.0;
        }
        self.esc_held = esc;
        // Clicking a control where it is shown opens the setting it displays: the
        // green band is the in-tune window, the gauge behind it its curve, and
        // the frequency column the A4 reference it is computed from. The inner
        // region is tested first on purpose — the band sits inside the gauge, and
        // the one you aimed at must be the one that answers. (The meter opens
        // nothing now — its gate stopped being a choice — it only reports.)
        // Selection goes through the same `pick` the settings page uses, so dirty
        // state, Apply and persistence cannot diverge between the two.
        let mouse = ctx.mouse_position();
        // String mode's dials own their label rings outright; the
        // reference, the face's word and the gauge doors are identical
        // in both faces, so a click that answers on one face answers
        // the same on the other.
        let dials = mode == TunerMode::Strings;
        let dial_cy = DIAL_CY * fit;
        // The band is the drawn band, the gauge reaches its outermost
        // tick, and the common controls answer at their one seats in
        // both faces — the reference on the rule's left shoulder, the
        // face's word on its right — with one added door for the guided
        // face, the tuning under the word. All of it scaled by the same
        // fit the drawing uses. The named seats are tested BEFORE the
        // dials: the door already stands nine units under the tuning
        // box's lowest row (hub to box: 97, reach: 88), and the order
        // keeps that law whatever the ring grows to — the word you
        // aimed at answers, never the dial under it.
        let wanted = if point_in(mouse, 0.0, gauge_y, band_half, band_hh) {
            Some(Dropdown::InTune)
        } else if point_in(mouse, 0.0, gauge_y, gauge_half, gauge_hh) {
            Some(Dropdown::GaugeCurve)
        } else if point_in(mouse, -column_x, TUBE_LINE_UP * fit, 78.0 * fit, 16.0 * fit) {
            Some(Dropdown::A4)
        } else if dials && point_in(mouse, column_x, GRID_RULE_UP * fit, 78.0 * fit, 16.0 * fit) {
            Some(Dropdown::Tuning)
        } else if point_in(mouse, column_x, TUBE_LINE_UP * fit, 78.0 * fit, 16.0 * fit) {
            Some(Dropdown::Mode)
        } else {
            None
        };
        let dial = if dials && wanted.is_none() {
            dial_hit(
                mouse,
                [-column_x, dial_cy],
                [column_x, dial_cy],
                DIAL_REACH * fit,
                DISC_PX * fit,
                COUNT_SILL * fit,
            )
        } else {
            None
        };
        // The popup is drawn over these regions, so it takes the click first and the
        // regions only see what it refused.
        let mut consumed = false;
        if self.open_dropdown.is_some() {
            consumed = self.draw_dropdown(
                ctx,
                [w, h],
                fit,
                Placement::Centred([110.0 * fit, 11.0 * fit]),
                0.5,
                clicked,
            );
        }
        // One owner per click: a preset list that is up has the pointer (the
        // module read this same press at the corner), and its popup outranks
        // every region under it. Otherwise the mute asked first — and the
        // regions answer only what the mute and the dropdown both refused.
        if clicked && !consumed && !self.saver.active() {
            if let Some(dial) = dial {
                match dial {
                    Dial::Count(n) => self.set_string_count(n),
                    Dial::Tune => {
                        // Two clicks inside the window start, or restart, the
                        // session; a lone click only leaves its mark.
                        let again = self.note_dial_click_ms != 0
                            && now_ms.saturating_sub(self.note_dial_click_ms) < DOUBLE_CLICK_MS;
                        if again {
                            self.tune_session = Some(vec![false; self.string_count()]);
                        }
                        self.note_dial_click_ms = now_ms;
                    }
                }
            } else if mute_asked {
                self.set_muted(!muted);
            } else {
                match wanted {
                    Some(dd) if self.open_dropdown == Some(dd) => self.open_dropdown = None,
                    Some(dd) => {
                        self.open_dropdown = Some(dd);
                        self.list_scroll = 0.0;
                        self.dropdown_scroll_drag = false;
                    }
                    None => self.open_dropdown = None,
                }
            }
        }
        // Hovering one of those regions says what it is and what it currently holds,
        // in the same words the dropdown will use, so the click is not a guess about
        // an unlabelled strip of pixels. Suppressed while a dropdown is open — the
        // popup covers this part of the view and a tooltip under it would be noise —
        // and while a preset list is open, whose words are already on the screen.
        if self.open_dropdown.is_none()
            && !self.saver.active()
            && let (Some(dd), Some(_)) = (wanted, mouse)
        {
            let mut rows = self.dropdown_rows(dd).0;
            let at = self.selected_index(dd).min(rows.len() - 1);
            let text = format!("{}  {}", setting_name(dd), rows.swap_remove(at).0);
            nice_common::tooltip::draw(ctx, &self.font, &text, fit);
        }
        // The dials speak too, in the same voice: what they are, and what
        // the session has cleared so far. A dial under the pointer leaves
        // `wanted` empty on purpose, so these words and the region words
        // above cannot ever draw over one another in one frame.
        if self.open_dropdown.is_none() && !self.saver.active() && mouse.is_some() {
            match dial {
                Some(Dial::Count(_)) => {
                    let text = format!(
                        "STRINGS  {}  ·  click to aim at another instrument",
                        self.string_count()
                    );
                    nice_common::tooltip::draw(ctx, &self.font, &text, fit);
                }
                Some(Dial::Tune) => {
                    let text = match &self.tune_session {
                        None => "TUNE-IN  double-click the dial, then tune each string".to_owned(),
                        Some(done) => {
                            let cleared = done.iter().filter(|cleared| **cleared).count();
                            if cleared == done.len() {
                                "TUNE-IN  in tune, double-click to restart tuning".to_owned()
                            } else {
                                format!(
                                    "TUNE-IN  {} of {} strings cleared, \
                                     double-click to restart tuning",
                                    cleared,
                                    done.len()
                                )
                            }
                        }
                    };
                    nice_common::tooltip::draw(ctx, &self.font, &text, fit);
                }
                None => {}
            }
        }
    }
}

// ============================================================================
// Settings page — backend/device/buffer configuration for the standalone app.
// Hand-rolled widgets on frost's immediate canvas (rectangles + text + mouse
// edges); the static scene underneath is page-agnostic.
// ============================================================================

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Main,
    Settings,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Dropdown {
    Backend,
    Rate,
    InputBuffer,
    OutputBuffer,
    Input,
    Output,
    OutputCh,
    OutputRate,
    /// Plugin-param pickers. In a host the host renders these controls;
    /// standalone has none, so the panel plays that role — same atomics the
    /// `process()` mirror feeds in host mode (see lib.rs).
    InputCh,
    A4,
    /// Editor look/judgement params (verdict window, gauge steepness).
    InTune,
    GaugeCurve,
    /// The output mute, as a row beside its three siblings — the same
    /// BoolParam the word at the meter's end answers to.
    Mute,
    /// The dial's tuning (string mode): a preference like the string
    /// count, not a host parameter — no host is asked to track which
    /// strings an instrument wears.
    Tuning,
    /// Which face the window wears: Chromatic, or the Guided one with its
    /// dials and tunings. Also this window's own preference — a face is
    /// how the player reads, not a parameter the host should own.
    Mode,
}

/// What a centred popup calls the setting it is offering: it floats in the middle
/// of the window with no row beside it to say where it came from.
fn setting_name(dd: Dropdown) -> &'static str {
    match dd {
        Dropdown::Backend => "AUDIO BACKEND",
        Dropdown::Rate => "SAMPLE RATE",
        Dropdown::InputBuffer => "INPUT BUFFER SIZE",
        Dropdown::OutputBuffer => "OUTPUT BUFFER SIZE",
        Dropdown::Input => "INPUT DEVICE",
        Dropdown::Output => "OUTPUT DEVICE",
        Dropdown::OutputCh => "OUTPUT CHANNELS",
        Dropdown::OutputRate => "OUTPUT SAMPLE RATE",
        Dropdown::InputCh => "INPUT CHANNEL",
        Dropdown::A4 => "A4 REFERENCE",
        Dropdown::InTune => "IN-TUNE WINDOW",
        Dropdown::GaugeCurve => "GAUGE CURVE",
        Dropdown::Mute => "OUTPUT MUTE",
        Dropdown::Tuning => "TUNING",
        Dropdown::Mode => "MODE",
    }
}

/// Sensible tuning-standards list; 440 sits mid-list.
const A4_OPTIONS: [f32; 9] = [
    432.0, 438.0, 439.0, 440.0, 441.0, 442.0, 443.0, 444.0, 446.0,
];
/// Verdict / green-band half-width choices, cents (3.0 = the original).
const IN_TUNE_OPTIONS: [f32; 7] = [1.0, 2.0, 3.0, 4.0, 5.0, 7.0, 10.0];
/// Gauge curvature knee choices, cents (5.0 = the original steep middle).
const GAUGE_KNEE_OPTIONS: [f32; 6] = [3.0, 4.0, 5.0, 7.0, 10.0, 20.0];

/// One act on one of the panel's live controls, carrying both of its
/// values.
///
/// Both are carried because the state a step walks back to may have moved on:
/// a step can be taken back a hundred frames later, after the host has moved
/// the same parameter or the settings file has been rewritten, and a step that
/// had to ask what used to be there would find out too late that nothing
/// remembers. That is the rule [`nice_common::history`] is built on; what lives
/// here is only this panel's vocabulary.
///
/// The seven are everything this panel lets a pointer change by itself: the
/// A4 reference on the frequency column, the in-tune window on the green
/// band, the gauge curve on the gauge, the output mute on the word at the
/// meter's end — and the three facts no host tracks: which face the window
/// wears, how many strings the dial counts, and which tuning the dial
/// expects. Each is chosen from a list of rows, or toggled, or clicked to
/// a detent — nothing on this panel travels under the pointer, and the wheel
/// is read nowhere — so every step is an act already whole, and nothing
/// folds. The three the host does not own are steps for the same reason the
/// four it does are: the disk opens on a history with work in it, and a
/// face, a count or a stringing the operator changed and never saved is
/// unsaved work as much as a moved reference is.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Step {
    /// A4 reference, hertz.
    A4 { from: f32, to: f32 },
    /// In-tune window, cents.
    InTune { from: f32, to: f32 },
    /// Gauge curve knee, cents.
    GaugeCurve { from: f32, to: f32 },
    /// Output mute, in the spelling the host parameter uses: 1.0 mutes.
    Mute { from: f32, to: f32 },
    /// Which face the window wears — the window's own fact, no host
    /// tracks it, but the operator acted on it and the disk must hear.
    Mode { from: TunerMode, to: TunerMode },
    /// The instrument the dial counts: 4..=8 strings.
    Count { from: u8, to: u8 },
    /// The tuning the dial expects, spelled the way the preference
    /// spells it — a name of the list, which is append-only.
    Tuning {
        from: &'static str,
        to: &'static str,
    },
}

/// The door a history walk writes back through: one of the four the
/// host owns, or one of the three the window owns outright — the face
/// it wears, the instrument it counts, the tuning it expects. The host
/// is asked nothing about the last three, and they belong to a preset
/// just the same.
enum Move {
    Host(HostParameter, f32),
    Mode(TunerMode),
    Count(u8),
    Tuning(&'static str),
}

impl Step {
    /// The step one write of one control makes, both values in the units that
    /// control's door spells them in.
    fn of(parameter: HostParameter, from: f32, to: f32) -> Self {
        match parameter {
            HostParameter::A4 => Step::A4 { from, to },
            HostParameter::InTune => Step::InTune { from, to },
            HostParameter::GaugeCurve => Step::GaugeCurve { from, to },
            HostParameter::Mute => Step::Mute { from, to },
        }
    }

    /// The door this step writes back through, and the end of it the walk is
    /// heading for: `from` going back, `to` going forward.
    fn leg(&self, direction: Direction) -> Move {
        fn end<T>(direction: Direction, from: T, to: T) -> T {
            match direction {
                Direction::Undo => from,
                Direction::Redo => to,
            }
        }
        match self {
            Step::A4 { from, to } => Move::Host(HostParameter::A4, end(direction, *from, *to)),
            Step::InTune { from, to } => {
                Move::Host(HostParameter::InTune, end(direction, *from, *to))
            }
            Step::GaugeCurve { from, to } => {
                Move::Host(HostParameter::GaugeCurve, end(direction, *from, *to))
            }
            Step::Mute { from, to } => Move::Host(HostParameter::Mute, end(direction, *from, *to)),
            Step::Mode { from, to } => Move::Mode(end(direction, *from, *to)),
            Step::Count { from, to } => Move::Count(end(direction, *from, *to)),
            Step::Tuning { from, to } => Move::Tuning(end(direction, *from, *to)),
        }
    }
}

impl Command for Step {
    fn label(&self) -> String {
        // The words the control itself prints: the name its dropdown floats
        // under, and the value with the unit the row it was clicked on shows.
        // Mute has no dropdown — it is the caption, so it says the caption.
        // The three facts no host owns say the words their own doors print:
        // the rule's word, the tooltip's count, the tuning row's name.
        match self {
            Step::A4 { to, .. } => format!("A4 REFERENCE {to:.0} Hz"),
            Step::InTune { to, .. } => format!("IN-TUNE WINDOW {to:.0} \u{a2}"),
            Step::GaugeCurve { to, .. } => format!("GAUGE CURVE {to:.0} \u{a2} knee"),
            Step::Mute { to, .. } => {
                if *to >= 0.5 {
                    "OUTPUT — MUTED".to_string()
                } else {
                    "OUTPUT — MUTE OFF".to_string()
                }
            }
            Step::Mode { to, .. } => format!(
                "MODE {}",
                match to {
                    TunerMode::Chromatic => "Chromatic",
                    TunerMode::Strings => "Guided",
                }
            ),
            Step::Count { to, .. } => format!("STRINGS {to}"),
            Step::Tuning { to, .. } => format!("TUNING {to}"),
        }
    }

    fn gesture(&self) -> Option<(u8, u64, u64)> {
        // Nothing, for every kind: a step here is a choice of a row, and two
        // choices on one control are two acts. A number for any of them would
        // name an act-group the stack folds on, and the only thing it could
        // fold is a click the operator meant on its own.
        None
    }

    fn fold(&mut self, later: &Self) {
        // The stack only ever calls this for two steps whose gestures matched,
        // and no step here has one, so there is nothing to absorb.
        let _ = later;
    }

    fn is_void(&self) -> bool {
        match self {
            Step::A4 { from, to }
            | Step::InTune { from, to }
            | Step::GaugeCurve { from, to }
            | Step::Mute { from, to } => from == to,
            Step::Mode { from, to } => from == to,
            Step::Count { from, to } => from == to,
            Step::Tuning { from, to } => from == to,
        }
    }
}

fn point_in(p: Option<[f32; 2]>, cx: f32, cy: f32, hw: f32, hh: f32) -> bool {
    p.is_some_and(|[x, y]| (x - cx).abs() <= hw && (y - cy).abs() <= hh)
}

fn clip_port(s: &str, n: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= n {
        return s.to_owned();
    }
    // Keep the channel/port suffix visible, where JACK names usually differ.
    let head = n / 3;
    let tail = n.saturating_sub(head + 1);
    format!(
        "{}…{}",
        chars[..head].iter().collect::<String>(),
        chars[chars.len() - tail..].iter().collect::<String>()
    )
}

fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_owned()
    } else {
        format!("{}…", s.chars().take(n - 1).collect::<String>())
    }
}

/// UI-owned rolling history; 0.22 seconds covers two three-period sweeps near the
/// detector's 30 Hz lower bound. No changes to the audio callback are needed.
#[derive(Default)]
struct Waveform {
    samples: std::collections::VecDeque<f32>,
    rate: f64,
    limit: usize,
    sweep_time: f64,
    pending_frames: usize,
}

impl Waveform {
    fn reset(&mut self, rate: f64) {
        self.rate = rate;
        self.sweep_time = 0.0;
        self.pending_frames = 0;
        self.limit = (rate * 0.22).ceil() as usize + 2;
        self.samples = std::collections::VecDeque::with_capacity(self.limit);
    }

    // Predict elapsed sweep time using the frame dt, then correct to the
    // actual audio clock. Callback batches and UI stalls must not introduce
    // phase jitter; with no new audio, keep the last capture stationary.
    fn advance(&mut self, dt: f32) {
        if self.rate <= 0.0 {
            return;
        }
        let dt = f64::from(dt.max(0.0));
        let predicted = self.sweep_time + dt;
        self.sweep_time = predicted + (self.pending_frames as f64 / self.rate - dt);
        self.pending_frames = 0;
    }

    fn push(&mut self, samples: &[f32]) {
        self.pending_frames += samples.len();
        for &sample in samples {
            if self.samples.len() == self.limit {
                self.samples.pop_front();
            }
            self.samples
                .push_back(if sample.is_finite() { sample } else { 0.0 });
        }
    }

    // Keep the last complete sweep and overlay the current partial sweep.
    // Never splice samples of different ages inside a single connected trace.
    fn traces(&self, frequency: f64, count: usize) -> [Vec<[f32; 2]>; 2] {
        let empty = || [Vec::new(), Vec::new()];
        if !frequency.is_finite() || frequency <= 0.0 || count < 2 || self.samples.is_empty() {
            return empty();
        }
        let span = 3.0 * self.rate / frequency;
        if !span.is_finite() || span <= 0.0 {
            return empty();
        }
        let end = self.sweep_time * self.rate - 1.0;
        let boundary = (end / span).floor() * span;
        let oldest = end - (self.samples.len() - 1) as f64;
        let peak = self
            .samples
            .iter()
            .fold(0.0f32, |p, v| p.max(v.abs()))
            .max(1e-6);
        let sample = |at: f64| {
            let index = (at - oldest).clamp(0.0, (self.samples.len() - 1) as f64);
            let lo = index.floor() as usize;
            let hi = (lo + 1).min(self.samples.len() - 1);
            (self.samples[lo] * (1.0 - index.fract() as f32)
                + self.samples[hi] * index.fract() as f32)
                / peak
        };
        let trace = |start: f64, stop: f64| {
            if start < oldest || start < 0.0 || stop <= start {
                return Vec::new();
            }
            let fraction = ((stop - start) / span).min(1.0);
            let steps = ((count - 1) as f64 * fraction).ceil() as usize;
            (0..=steps)
                .map(|i| {
                    let t = (i as f64 / (count - 1) as f64).min(fraction);
                    [(t * 2.0 - 1.0) as f32, sample(start + t * span)]
                })
                .collect()
        };
        [trace(boundary - span, boundary), trace(boundary, end)]
    }
}

/// Blank padding zeros without moving the remaining slots. Keep the zero
/// immediately before a decimal point: "+00.7¢" → "+ 0.7¢", "0.0" → "0.0".
fn trim_zeros(s: &str) -> String {
    let mut c: Vec<char> = s.chars().collect();
    // Skip a leading sign so the zero run is found where it lives.
    let start = usize::from(matches!(
        c.first(),
        Some('+') | Some('-') | Some('\u{2212}') | Some(' ')
    ));
    let mut end = start;
    while end < c.len() && c[end] == '0' {
        end += 1;
    }
    if end > start && c.get(end) == Some(&'.') {
        end -= 1;
    }
    for x in &mut c[start..end] {
        *x = ' ';
    }
    c.into_iter().collect()
}

/// Place the requested anchor glyph at the origin, or center the slots if it
/// is absent (the idle cents dash, and any cell whose slot count never
/// changes). Blanks occupy slots without being drawn.
fn tabular_glyphs(
    text: &str,
    pitch: f32,
    anchor: Option<char>,
) -> impl Iterator<Item = (char, f32)> + '_ {
    let anchor = anchor
        .and_then(|want| text.chars().position(|ch| ch == want))
        .map_or_else(|| (text.chars().count() as f32 - 1.0) / 2.0, |i| i as f32);
    text.chars()
        .enumerate()
        .filter_map(move |(i, ch)| (ch != ' ').then_some((ch, (i as f32 - anchor) * pitch)))
}

/// The frequency cell: `82.4Hz`. Six digit slots padded on the left and
/// the unit hard against them — the reading and its unit are one word.
/// The idle cell is not the same length as a reading; it is the same
/// *alignment*: four blanks, then the dash in the tenths slot with the
/// unit nailed beside it, so centring the seven slots puts every glyph
/// exactly where a live reading lands the same glyph. The dash reports
/// what the tube sees — nothing — in the place the number will occupy.
fn frequency_readout(frequency: Option<f64>) -> String {
    let frequency = frequency.map_or_else(
        || "    —".to_owned(),
        |hz| trim_zeros(&format!("{hz:06.1}")),
    );
    format!("{frequency}Hz")
}

/// The reference column: `A4 440Hz`. The reference is always three digits —
/// the parameter runs 415 to 466 Hz — so this cell is eight slots wide at
/// every setting and nothing inside it ever changes length. It is drawn on
/// its own centre rather than pivoted on a glyph: raising the pitch to 442
/// swaps one digit in its own slot, the label and the unit hold theirs, and
/// the cell's outer edges land where the frequency column's already land.
fn a4_readout(a4: f64) -> String {
    format!("A4 {a4:.0}Hz")
}

/// Where the preset name is printed and how wide it may run: centred on the
/// left column's spine, as far to the right as it is to the window's left
/// border, and never so wide that its right edge reaches the ring's reach
/// (`RING_R` and a twelve-unit gap) — on a panel wider than the design aspect
/// that is the bound that bites, since the name's own centre stays left of it.
/// Returns `(x, room)`, `room` being the width `ellipsize` measures against.
fn name_room(width: f32, fit: f32) -> (f32, f32) {
    let x = -COLUMN_X * fit;
    let border = -width / 2.0 + 16.0 * fit;
    let ring_reach = -(RING_R + 12.0) * fit;
    (x, (2.0 * (x - border).min(ring_reach - x)).max(1.0))
}

/// Where to centre the mute word so its ink ends on the row's reach:
/// right-aligned, given the width the word measures at this size. Centring it
/// on a point of its own would put the flushness of its right edge at the
/// font's mercy, and the edge is the whole promise — that the row ends where
/// the `Hz` above it ends, whether the output answers or sits muted.
fn mute_word_x(word: f32, fit: f32) -> f32 {
    ROW_REACH * fit - word / 2.0
}

fn fmt_rate(r: f32) -> String {
    if r.fract() == 0.0 {
        format!("{} Hz", r as u32)
    } else {
        format!("{r:.1} Hz")
    }
}

impl TunerUi {
    fn open_settings_page(&mut self) {
        #[cfg(feature = "standalone")]
        {
            self.audio_panel = None;
        }

        if self.is_hosted() {
            self.sync_host_settings();
            self.open_dropdown = None;
            self.save_note = None;
            self.page = Page::Settings;
            return;
        }
        #[cfg(feature = "standalone")]
        if crate::standalone::control::available() {
            self.page = Page::Settings;
            return;
        }
        // File contents arrive on the first frame (see process); opening
        // the page additionally pays for device enumeration, which can
        // load ASIO drivers and must stay lazy.
        if !self.devices_loaded {
            let (_, warning) = Settings::load();
            self.save_note = warning;
            #[cfg(feature = "standalone")]
            {
                self.backend_opts = crate::devices::available_backends()
                    .into_iter()
                    .map(|b| (b.id, b.label))
                    .collect();
            }
            self.refresh_devices();
            self.devices_loaded = true;
        } else if self.settings.backend.as_deref() == Some("jack") {
            self.refresh_devices();
        }
        self.open_dropdown = None;
        self.page = Page::Settings;
    }

    /// nice-plug's backend key for the devices module (standalone only;
    /// the plugin build has no devices to enumerate). Unset means what
    /// effective_args will boot: `dummy` — the panel enumerates nothing,
    /// exactly as the app connects to nothing.
    #[cfg(feature = "standalone")]
    fn backend_key(&self) -> &str {
        self.settings
            .backend
            .as_deref()
            .unwrap_or(crate::settings::BACKEND_WHEN_UNSET)
    }

    /// (Re-)enumerate devices for the selected backend; selections that the
    /// new backend cannot offer fall back to "(system default)".
    /// Read the current backend ONCE: devices, defaults, rates, buffers.
    ///
    /// ASIO is asked through a child process, because asking in process is not
    /// free while audio runs: a capability query opens the driver it asks about,
    /// and the SDK's own host code keeps one driver per process — measured on the SDK
    /// binding this workspace used before `azo`, where the second load answered
    /// `DriverAlreadyExists` and the temporary handle shut the live driver down
    /// on the way out, so a query here would silence the stream with nothing
    /// reported. `azo` does not enforce that rule — its worker keeps a TABLE of
    /// drivers in one apartment (`azo-0.6.1/src/worker.rs:140-144`) — which is how
    /// this host is able to carry a second driver at all: one driver per `Host`, so
    /// a pair and the copy riding another interface never share an apartment
    /// (`nice_common::asio_io`). A settings page opening a third, unnamed driver
    /// beside two live ones is still what it always was. What this process may
    /// answer while a stream owns the driver is unknowns by design (see
    /// `devices::asio_stream_live`). The child opens no
    /// stream, so it loads the SELECTED driver freely and answers its real
    /// rates, channels and buffer ranges. The parent's own view is unioned in
    /// as well — while a stream is running its ASIO capability answers are
    /// unknowns by design, so the union adds
    /// driver names, which cost nothing to read, and nothing else.
    #[cfg(feature = "standalone")]
    fn take_snapshot(&mut self) {
        let backend = self.backend_key().to_owned();
        let input = self.settings.input_device.clone();
        let output = self.settings.output_device.clone();
        let in_proc = || crate::devices::snapshot(&backend, input.as_deref(), output.as_deref());
        self.snap = if backend == "asio" {
            match crate::devices::snapshot_via_child(&backend, input.as_deref(), output.as_deref())
            {
                Some(mut s) => {
                    let p = in_proc();
                    s.inputs.extend(p.inputs);
                    s.inputs.sort();
                    s.inputs.dedup();
                    s.outputs.extend(p.outputs);
                    s.outputs.sort();
                    s.outputs.dedup();
                    s.rates.extend(p.rates);
                    s.rates.sort_by(f32::total_cmp);
                    s.rates.dedup();
                    s.buffers.extend(p.buffers);
                    s.buffers.sort_unstable();
                    s.buffers.dedup();
                    s.output_buffers.extend(p.output_buffers);
                    s.output_buffers.sort_unstable();
                    s.output_buffers.dedup();
                    if s.output_rates.is_empty() {
                        s.output_rates = p.output_rates;
                    }
                    if s.default_output_rate.is_none() {
                        s.default_output_rate = p.default_output_rate;
                    }
                    if s.output_channel_options.is_empty() {
                        s.output_channel_options = p.output_channel_options;
                    }
                    if s.default_output_channels.is_none() {
                        s.default_output_channels = p.default_output_channels;
                    }
                    if s.output_buffer_pref.is_none() {
                        s.output_buffer_pref = p.output_buffer_pref;
                    }
                    if s.def_in.is_none() {
                        s.def_in = p.def_in;
                    }
                    if s.def_out.is_none() {
                        s.def_out = p.def_out;
                    }
                    if s.driver_rate.is_none() {
                        s.driver_rate = p.driver_rate;
                    }
                    if s.buffer_pref.is_none() {
                        s.buffer_pref = p.buffer_pref;
                    }
                    if s.input_channels.is_none() {
                        s.input_channels = p.input_channels;
                    }
                    if s.default_input_channel.is_none() {
                        s.default_input_channel = p.default_input_channel;
                    }
                    Some(s)
                }
                None => Some(in_proc()),
            }
        } else {
            Some(in_proc())
        };
        if let Some(frames) = self.live_jack_buffer()
            && let Some(snapshot) = self.snap.as_mut()
        {
            snapshot.buffer_pref = Some(frames);
            snapshot.output_buffer_pref = Some(frames);
        }
    }

    /// The snapshot's stream side onto the option lists, with the
    /// stored-value keep rule (a value the settings file holds is
    /// never dropped just because this moment's enumeration missed it).
    #[cfg(feature = "standalone")]
    fn apply_stream_snap(&mut self) {
        let Some(s) = self.snap.clone() else {
            return;
        };
        self.rate_opts = s.rates.iter().map(|r| fmt_rate(*r)).collect();
        self.output_rate_opts = s.output_rates.iter().map(|r| fmt_rate(*r)).collect();
        self.default_output_rate = s.default_output_rate;
        if self
            .settings
            .output_sample_rate
            .is_some_and(|rate| !s.output_rates.contains(&rate))
        {
            self.settings.output_sample_rate = None;
        }
        self.buffer_opts = s.buffers.iter().map(|b| b.to_string()).collect();
        self.output_buffer_opts = s.output_buffers.iter().map(|b| b.to_string()).collect();
        self.set_buffers_linked(s.buffers_linked);
        self.set_rates_linked(s.rates_linked);
        self.apply_input_channels(s.input_channels, s.default_input_channel);
        self.output_channel_opts = s.output_channel_options.clone();
        self.default_output_channels = s.default_output_channels;
        if self
            .settings
            .output_channels
            .is_some_and(|route| !self.output_channel_opts.contains(&route))
        {
            self.settings.output_channels = None;
        }
        // QUERIED, REMEMBERED: a driver rate once learned is never
        // cleared by a later blind refresh (driver busy, enumeration
        // hiccup) — the page would forget the truth in front of the
        // user's eyes. New answers overwrite; silence keeps the last.
        self.driver_rate = s.driver_rate;
        if let Some(p) = self.settings.period_size
            && !self.buffer_opts.contains(&p.to_string())
        {
            self.buffer_opts.insert(0, p.to_string());
        }
        if let Some(p) = self.settings.output_period_size
            && !self.output_buffer_opts.contains(&p.to_string())
        {
            self.output_buffer_opts.insert(0, p.to_string());
        }
        if let Some(r) = self.settings.sample_rate
            && !self.rate_opts.contains(&fmt_rate(r))
        {
            self.rate_opts.insert(0, fmt_rate(r));
        }
    }

    /// Selecting a backend adopts its default devices, then queries their
    /// preferred channel, stream rate and input/output buffers.
    #[cfg(feature = "standalone")]
    fn adopt_backend_defaults(&mut self) {
        // Selecting a backend is a fresh device selection, even in a warm
        // session. Query and adopt that backend's real defaults.
        self.settings.input_channel = None;
        self.settings.sample_rate = None;
        self.settings.output_sample_rate = None;
        self.settings.period_size = None;
        self.settings.output_period_size = None;
        self.settings.output_channels = None;
        // Devices fall to the probed defaults — which under ASIO is NO
        // device: `default_device_names("asio")` nominates nothing rather
        // than loading registered drivers one by one until one reports an
        // input, so the rows show dashes here and wait for the user to name
        // one. Other backends do have a system default to fall to.
        self.settings.input_device.clone_from(&self.default_in);
        self.settings.output_device = if self.backend_key() == "asio" {
            // One ASIO driver per process is not this application's policy
            // but the API's own rule: input and output must be the SAME
            // interface, and the input-capable one owns that choice.
            self.settings.input_device.clone()
        } else {
            self.default_out.clone()
        };
        // The adopted devices are new stream truth: re-read with them
        // in hand, then adopt the device's stream defaults too.
        self.take_snapshot();
        self.apply_stream_snap();
        self.adopt_stream_defaults();
    }

    /// The devices changed (adopted with a backend, or
    /// overridden by hand): buffer and sample rate follow the NOW
    /// selected device's queried defaults, whenever one is known.
    #[cfg(feature = "standalone")]
    fn adopt_stream_defaults(&mut self) {
        if self.settings.sample_rate.is_none() {
            self.settings.sample_rate = self.driver_rate;
        }
        if self.settings.period_size.is_none() {
            self.settings.period_size = self.snap.as_ref().and_then(|s| s.buffer_pref);
        }
        if self.settings.output_period_size.is_none() {
            self.settings.output_period_size =
                self.snap.as_ref().and_then(|s| s.output_buffer_pref);
        }
        self.sync_linked_buffers();
        self.sync_linked_rates();
    }

    fn refresh_devices(&mut self) {
        #[cfg(feature = "standalone")]
        {
            self.take_snapshot();
            if let Some(s) = self.snap.clone() {
                self.input_opts = s.inputs;
                self.output_opts = s.outputs;
                self.default_in = s.def_in;
                self.default_out = s.def_out;
            }
            // The same read carries the stream side — applying it here
            // means ONE enumeration pass per backend switch; a second
            // child spin-up would just pay the same cost again.
            self.apply_stream_snap();
        }
        // JACK choices are graph ports: never add a vanished selection back
        // into the list of available routes. Its saved name remains visible
        // in the field, and Apply explains why it must be replaced.
        if self.settings.backend.as_deref() == Some("jack") {
            return;
        }
        // A saved device the current enumeration does not list is KEPT,
        // not dropped: ASIO enumeration is driver-flaky (cold starts,
        // driver-busy moments), and silently nulling the user's choice
        // here persisted "back to default" files on the next Apply.
        // Instead the saved name joins the option list, so it stays
        // visible and re-selectable even while enumeration is blind.
        if let Some(d) = &self.settings.input_device
            && !self.input_opts.contains(d)
        {
            self.input_opts.insert(0, d.clone());
        }
        if let Some(d) = &self.settings.output_device
            && !self.output_opts.contains(d)
        {
            self.output_opts.insert(0, d.clone());
        }
    }

    fn refresh_stream_options(&mut self) {
        #[cfg(feature = "standalone")]
        {
            self.take_snapshot();
            self.apply_stream_snap();
        }
    }

    #[cfg(any(feature = "standalone", test))]
    fn set_buffers_linked(&mut self, linked: bool) {
        self.buffers_linked = linked;
        self.sync_linked_buffers();
        if linked && self.open_dropdown == Some(Dropdown::OutputBuffer) {
            self.open_dropdown = None;
        }
    }

    fn sync_linked_buffers(&mut self) {
        if self.buffers_linked {
            self.settings.output_period_size = self.settings.period_size;
        }
    }

    /// The rate pair mirrors the buffer pair, including who may call it:
    /// the standalone snapshot applies it, and the tests apply it by hand.
    #[cfg(any(feature = "standalone", test))]
    fn set_rates_linked(&mut self, linked: bool) {
        self.rates_linked = linked;
        self.sync_linked_rates();
        if linked && self.open_dropdown == Some(Dropdown::OutputRate) {
            self.open_dropdown = None;
        }
    }

    fn sync_linked_rates(&mut self) {
        if self.rates_linked {
            self.settings.output_sample_rate = self.settings.sample_rate;
        }
    }

    /// Whether a row exists in this mode — not merely greyed, absent.
    /// Hosted, the two block-size rows are cut: the host owns the block
    /// size, and the only number the plugin could echo is the last block it
    /// was handed, which grows whenever the host's pump wakes a beat late
    /// (CLAP declares the whole range as legal, `min_frames_count: 1`
    /// upward). A row that can only flicker answers no question anyone
    /// could act on. Standalone keeps them: there, 64 frames is a choice
    /// the operator made, and confirming it is the row's whole job.
    fn row_visible(&self, dd: Dropdown) -> bool {
        !(self.is_hosted() && matches!(dd, Dropdown::InputBuffer | Dropdown::OutputBuffer))
    }

    fn dropdown_disabled(&self, dd: Dropdown) -> bool {
        (self.is_hosted() && Self::is_audio_field(dd))
            || self.is_applying()
            || (dd == Dropdown::InputCh && self.settings.backend.as_deref() == Some("jack"))
            // One ASIO driver per process is asio-sys law, not this app's
            // policy. The output row already mirrors the input driver, so
            // offering to repoint it only offers a pair that cannot open —
            // and a second driver cannot even be loaded to be asked.
            || (dd == Dropdown::Output && self.settings.backend.as_deref() == Some("asio"))
            || (dd == Dropdown::OutputBuffer && self.buffers_linked)
            || (dd == Dropdown::OutputRate && self.rates_linked)
            || (matches!(dd, Dropdown::OutputCh | Dropdown::OutputRate)
                && (self
                    .settings
                    .output_device
                    .as_ref()
                    .or(self.default_out.as_ref())
                    .is_none()
                    || if dd == Dropdown::OutputCh {
                        self.output_channel_opts.is_empty()
                    } else {
                        self.output_rate_opts.is_empty()
                    }))
    }

    fn is_applying(&self) -> bool {
        #[cfg(feature = "standalone")]
        {
            self.pending_apply.is_some()
        }
        #[cfg(not(feature = "standalone"))]
        {
            false
        }
    }

    fn apply_blocker(&self) -> Option<String> {
        if self.is_hosted() {
            return None;
        }
        if self.is_applying() {
            return Some("Applying audio settings…".into());
        }
        if !self.audio_dirty() {
            return None;
        }
        #[cfg(feature = "standalone")]
        {
            let snapshot = match &self.snap {
                Some(snapshot) => snapshot,
                None => return Some("Device information is not available".into()),
            };
            if let Err(error) = snapshot.resolve_settings(&self.settings) {
                return Some(error);
            }
            if !crate::standalone::control::available() {
                return Some("Live audio configuration is unavailable".into());
            }
            None
        }
        #[cfg(not(feature = "standalone"))]
        {
            Some("Audio settings are controlled by the host".into())
        }
    }

    #[cfg(feature = "standalone")]
    fn poll_audio_apply(&mut self) {
        if let Some(error) = crate::standalone::control::take_error() {
            self.applied = Settings::default();
            self.open_settings_page();
            self.save_note = Some(format!("Audio stopped: {error}"));
        }
        let Some(pending) = self.pending_apply.as_ref() else {
            return;
        };
        let result = match pending.result.try_recv() {
            Ok(result) => result,
            Err(crossbeam::channel::TryRecvError::Empty) => return,
            Err(crossbeam::channel::TryRecvError::Disconnected) => {
                Err("The audio worker stopped while applying settings".into())
            }
        };
        let pending = self.pending_apply.take().unwrap();
        match result {
            Ok(()) => {
                self.applied = pending.settings.clone();
                self.applied.input_channel =
                    self.applied.input_channel.or(self.default_input_channel);
                self.save_applied_settings(pending.settings);
            }
            Err(error) => {
                self.shared
                    .input_channel
                    .store(self.applied.input_channel.unwrap_or(1));
                eprintln!("Could not apply audio settings:\n{error}");
                self.save_note = Some(format!("Could not apply audio settings: {error}"));
            }
        }
    }

    /// Window geometry is independent of the draft and may have changed while
    /// an audio Apply was pending. Always capture its latest value before saving.
    fn with_current_window(&self, mut settings: Settings) -> Settings {
        let size = self.shared.logical_size();
        let position = *self.shared.window_pos.lock().unwrap();
        let previous = Settings::load().0.window.or(settings.window);
        let (width, height) = if size.width.is_finite()
            && size.height.is_finite()
            && size.width > 0.0
            && size.height > 0.0
        {
            (size.width, size.height)
        } else {
            // An audio Apply can finish while the window is minimized.
            previous
                .filter(|window| {
                    window.width > 0.0
                        && window.height > 0.0
                        && window.width.is_finite()
                        && window.height.is_finite()
                })
                .map(|window| (window.width, window.height))
                .unwrap_or((crate::DEFAULT_SIZE.width, crate::DEFAULT_SIZE.height))
        };
        settings.window = Some(crate::settings::WindowGeom {
            x: position
                .map(|point| point.0)
                .or(previous.and_then(|window| window.x)),
            y: position
                .map(|point| point.1)
                .or(previous.and_then(|window| window.y)),
            width,
            height,
        });
        settings
    }

    fn save_applied_settings(&mut self, settings: Settings) {
        let settings = self.with_current_window(settings);
        let result = settings.save();
        self.record_apply_save(settings, result);
    }

    fn record_apply_save(&mut self, settings: Settings, result: Result<(), String>) {
        match result {
            Ok(()) => {
                self.settings = settings.clone();
                self.saved = settings.clone();
                self.applied = settings;
                self.applied.input_channel =
                    self.applied.input_channel.or(self.default_input_channel);
                self.cold = false;
                self.page = Page::Main;
                self.open_dropdown = None;
                self.dropdown_scroll_drag = false;
                self.devices_loaded = false;
                self.save_note = None;
            }
            Err(error) => {
                self.page = Page::Settings;
                self.save_note = Some(format!("Could not save settings: {error}"));
            }
        }
    }

    fn reset_settings_draft(&mut self) {
        if let Some(host) = &self.host_controls {
            for (parameter, value) in [
                (HostParameter::A4, 440.0),
                (HostParameter::InTune, 3.0),
                (HostParameter::GaugeCurve, 5.0),
            ] {
                host.set(parameter, value);
            }
            self.save_note = None;
            return;
        }
        let window = self.settings.window;
        self.settings = Settings {
            window,
            ..Default::default()
        };
        // The remembered slot is not a default to restore — it is the name
        // of the picture last kept, and RESET has not made one disappear.
        self.settings.preferences.current_preset = self.stored_preset();
        self.shared
            .a4_ref_bits
            .store(440f64.to_bits(), Ordering::Relaxed);
        self.refresh_devices();
        self.save_note = Some("Defaults selected — Apply to save".into());
    }

    fn leave_settings(&mut self) {
        // An in-flight Apply must finish before another navigation action can
        // race its save. BACK and Escape are temporarily disabled while waiting.
        if self.is_applying() {
            return;
        }
        if self.is_hosted() {
            self.page = Page::Main;
            self.open_dropdown = None;
            self.dropdown_scroll_drag = false;
            self.save_note = None;
            return;
        }
        self.settings = self.applied.clone();
        self.shared.a4_ref_bits.store(
            (self.settings.a4_ref.unwrap_or(440.0) as f64).to_bits(),
            Ordering::Relaxed,
        );
        self.shared
            .input_channel
            .store(self.settings.input_channel.unwrap_or(1));
        self.page = Page::Main;
        self.open_dropdown = None;
        self.dropdown_scroll_drag = false;
        self.list_scroll = 0.0;
        self.devices_loaded = false;
        self.save_note = None;
    }

    /// Reconcile a channel selection with the selected device's real
    /// capabilities. Zero was the removed Auto option, not a channel.
    #[cfg(any(feature = "standalone", test))]
    fn apply_input_channels(&mut self, count: Option<u32>, default: Option<u32>) {
        self.input_channels = count.filter(|&n| n > 0);
        self.default_input_channel =
            default.filter(|&ch| ch > 0 && self.input_channels.is_some_and(|count| ch <= count));
        if self
            .settings
            .input_channel
            .is_some_and(|ch| ch == 0 || self.input_channels.is_some_and(|count| ch > count))
        {
            self.settings.input_channel = None;
        }
        if self.settings.input_channel.is_none() {
            self.settings.input_channel = self.default_input_channel;
        }
        // Draft only. The running stream's channel count is whatever was
        // applied, and `standalone::audio` publishes that to the plugin when it
        // opens the stream; a draft must not reach the audio state.
    }

    /// PipeWire can apply its quantum only after a JACK client activates.
    /// CPAL's earlier device query is then stale; the audio callback publishes
    /// the actual block size. Use it only for the currently applied backend.
    fn live_jack_buffer(&self) -> Option<u32> {
        if cfg!(all(target_os = "linux", feature = "standalone"))
            && self.settings.backend.as_deref() == Some("jack")
            && self.applied.backend.as_deref() == Some("jack")
            && !self.is_applying()
        {
            let frames = self.shared.buffer_frames.load();
            return (frames > 0).then_some(frames);
        }
        None
    }

    fn displayed_jack_buffer(&self) -> Option<u32> {
        // A pending selection must stay visible until Apply succeeds.
        (self.settings.period_size == self.applied.period_size
            && self.settings.output_period_size == self.applied.output_period_size)
            .then(|| self.live_jack_buffer())
            .flatten()
    }

    /// A live JACK block size or queried backend/device default.
    fn buffer_default(&self, dd: Dropdown) -> Option<u32> {
        if let Some(frames) = self.live_jack_buffer() {
            return Some(frames);
        }
        #[cfg(feature = "standalone")]
        {
            self.snap.as_ref().and_then(|snapshot| {
                if dd == Dropdown::InputBuffer || self.buffers_linked {
                    snapshot.buffer_pref
                } else {
                    snapshot.output_buffer_pref
                }
            })
        }
        #[cfg(not(feature = "standalone"))]
        {
            let _ = dd;
            None
        }
    }

    /// Best-known driver rate. A fresh query wins; otherwise the value
    /// remembered at boot — the file's rate EQUALS what this process
    /// started with, so it was driver-resolved, not a draft the user
    /// is choosing right now. Queried once, remembered: a blind
    /// moment never erases the truth into a dash.
    fn driver_rate_known(&self) -> Option<f32> {
        self.driver_rate.or_else(|| {
            self.settings
                .sample_rate
                .filter(|r| self.applied.sample_rate == Some(*r))
        })
    }

    /// The concrete value the default hides — shown wherever the word
    /// "(default)" used to stand. None = genuinely unknowable (no system
    /// default device, silent driver) → rendered as an em dash.
    fn default_label(&self, dd: Dropdown) -> Option<String> {
        Some(match dd {
            // The backend has NO default: a backend is only ever what
            // the user chose. Row 0 renders as "\u{2014}" — the honest
            // "nothing chosen" head — and RESET falls back to it.
            Dropdown::Backend => return None,
            Dropdown::Input => self.default_in.clone()?,
            Dropdown::Output => self.default_out.clone()?,
            Dropdown::OutputCh => self.default_output_channels?.label(),
            Dropdown::Rate => fmt_rate(self.driver_rate_known()?),
            Dropdown::OutputRate => fmt_rate(self.default_output_rate?),
            Dropdown::InputBuffer | Dropdown::OutputBuffer => self.buffer_default(dd)?.to_string(),
            Dropdown::InputCh => self.default_input_channel?.to_string(),
            Dropdown::A4 => "440".to_owned(),
            Dropdown::InTune => format!("{IN_TUNE_CENTS:.0}"),
            Dropdown::GaugeCurve => format!("{GAUGE_KNEE_CENTS:.0}"),
            Dropdown::Mute => "Off".to_owned(),
            Dropdown::Tuning => TUNINGS[0].name.to_owned(),
            Dropdown::Mode => "Chromatic".to_owned(),
        })
    }

    /// The ONE list a dropdown shows, is selected from, and is picked
    /// from: row 0 is the default — its concrete value, colored green — and
    /// the default never reappears among the plain options. Picking row
    /// 0 means "follow the default", which keeps tracking hardware
    /// (system device, driver rate) where a pinned option would freeze
    /// a snapshot. Pairs are (display label, raw value); second item of
    /// the tuple is the default row's raw value ("follow" sentinel).
    fn dropdown_rows(&self, dd: Dropdown) -> (Vec<(String, String)>, String) {
        if self.settings.backend.as_deref() == Some("jack") && dd == Dropdown::OutputCh {
            let left = self
                .settings
                .output_device
                .as_ref()
                .or(self.default_out.as_ref());
            let mut rows = vec![("Mono (no right output)".into(), String::new())];
            rows.extend(
                self.output_opts
                    .iter()
                    .filter(|name| Some(*name) != left)
                    .map(|name| (name.clone(), name.clone())),
            );
            return (rows, String::new());
        }
        // Plain options: (display label, raw value it selects).
        let opts: Vec<(String, String)> = match dd {
            Dropdown::Backend => self
                .backend_opts
                .iter()
                .map(|(id, l)| (l.clone(), id.clone()))
                .collect(),
            Dropdown::Input | Dropdown::Output => {
                let list = match dd {
                    Dropdown::Input => &self.input_opts,
                    _ => &self.output_opts,
                };
                list.iter().map(|n| (n.clone(), n.clone())).collect()
            }
            Dropdown::Rate | Dropdown::OutputRate => (if dd == Dropdown::Rate {
                &self.rate_opts
            } else {
                &self.output_rate_opts
            })
            .iter()
            .map(|l| (l.clone(), l.split(' ').next().unwrap_or("").to_owned()))
            .collect(),
            Dropdown::InputBuffer | Dropdown::OutputBuffer => {
                let options = if dd == Dropdown::InputBuffer {
                    &self.buffer_opts
                } else {
                    &self.output_buffer_opts
                };
                options
                    .iter()
                    .map(|value| (value.clone(), value.clone()))
                    .collect()
            }
            Dropdown::OutputCh => self
                .output_channel_opts
                .iter()
                .map(|route| (route.label(), route.raw()))
                .collect(),
            Dropdown::InputCh => (1..=self.input_channels.unwrap_or(0))
                .map(|ch| (ch.to_string(), ch.to_string()))
                .collect(),
            Dropdown::A4 => A4_OPTIONS
                .iter()
                .map(|v| (format!("{v:.0}Hz"), format!("{v:.0}")))
                .collect(),
            Dropdown::InTune => IN_TUNE_OPTIONS
                .iter()
                .map(|v| (format!("{v:.0} \u{a2}"), format!("{v:.0}")))
                .collect(),
            Dropdown::GaugeCurve => GAUGE_KNEE_OPTIONS
                .iter()
                .map(|v| (format!("{v:.0} \u{a2} knee"), format!("{v:.0}")))
                .collect(),
            Dropdown::Mute => vec![("Off".into(), "0".into()), ("Muted".into(), "1".into())],
            Dropdown::Tuning => TUNINGS
                .iter()
                .map(|t| (t.name.to_owned(), t.name.to_owned()))
                .collect(),
            Dropdown::Mode => vec![
                ("Chromatic".into(), "0".into()),
                ("Guided".into(), "1".into()),
            ],
        };
        // Raw value of the default row ("" when unknowable: the row
        // still exists — "\u{2014}" — and still means follow).
        let def_raw = self.default_raw(dd);
        // The tuner's live params are tables whose entries are the values
        // themselves, the default included. A default row would lift `5` out
        // of its place between 4 and 7 and put it on top, where it reads as
        // a value the list was arranged around; they keep the table's own
        // order, and the default is marked in place.
        // Everything else — devices, rates, channels — has a default that is
        // not one of its own options ("Default", "System default") and needs
        // its own row.
        if matches!(
            dd,
            Dropdown::A4
                | Dropdown::InTune
                | Dropdown::GaugeCurve
                | Dropdown::Mute
                | Dropdown::Tuning
                | Dropdown::Mode
        ) {
            return (opts, def_raw);
        }
        let head = self.default_label(dd).unwrap_or_else(|| "\u{2014}".into());
        let mut rows = vec![(head, def_raw.clone())];
        rows.extend(
            opts.into_iter()
                .filter(|(_, raw)| raw.is_empty() || raw != &def_raw),
        );
        (rows, def_raw)
    }

    /// The raw value the default row selects ("" = unknowable default).
    fn default_raw(&self, dd: Dropdown) -> String {
        if self.settings.backend.as_deref() == Some("jack") && dd == Dropdown::OutputCh {
            return String::new();
        }
        match dd {
            // "" = no default to follow (see default_label).
            Dropdown::Backend => String::new(),
            Dropdown::Input => self.default_in.clone().unwrap_or_default(),
            Dropdown::Output => self.default_out.clone().unwrap_or_default(),
            Dropdown::OutputCh => self
                .default_output_channels
                .map(|route| route.raw())
                .unwrap_or_default(),
            Dropdown::OutputRate => self
                .default_output_rate
                .map(|r| r.to_string())
                .unwrap_or_default(),
            Dropdown::Rate => self
                .driver_rate_known()
                .map(|r| r.to_string())
                .unwrap_or_default(),
            Dropdown::InputBuffer | Dropdown::OutputBuffer => self
                .buffer_default(dd)
                .map(|value| value.to_string())
                .unwrap_or_default(),
            Dropdown::InputCh => self
                .default_input_channel
                .map(|ch| ch.to_string())
                .unwrap_or_default(),
            Dropdown::A4 => "440".to_owned(),
            Dropdown::InTune => format!("{IN_TUNE_CENTS:.0}"),
            Dropdown::GaugeCurve => format!("{GAUGE_KNEE_CENTS:.0}"),
            Dropdown::Mute => "0".to_owned(),
            Dropdown::Tuning => TUNINGS[0].name.to_owned(),
            Dropdown::Mode => "0".to_owned(),
        }
    }

    /// The raw value the row shows right now (unset settings resolve to
    /// their default — that IS the current truth).
    fn current_raw(&self, dd: Dropdown) -> String {
        if self.settings.backend.as_deref() == Some("jack") && dd == Dropdown::OutputCh {
            return self.settings.jack_output_right.clone().unwrap_or_default();
        }
        match dd {
            Dropdown::Backend => self.settings.backend.clone().unwrap_or_default(),
            Dropdown::Input => self
                .settings
                .input_device
                .clone()
                .or_else(|| self.default_in.clone())
                .unwrap_or_default(),
            Dropdown::Output => self
                .settings
                .output_device
                .clone()
                .or_else(|| self.default_out.clone())
                .unwrap_or_default(),
            Dropdown::OutputRate => self
                .settings
                .output_sample_rate
                .or(self.default_output_rate)
                .map(|r| r.to_string())
                .unwrap_or_default(),
            Dropdown::Rate => self
                .settings
                .sample_rate
                .map(|r| r.to_string())
                .or_else(|| self.driver_rate_known().map(|r| r.to_string()))
                .unwrap_or_default(),
            Dropdown::InputBuffer | Dropdown::OutputBuffer => {
                let period = if dd == Dropdown::InputBuffer {
                    self.settings.period_size
                } else {
                    self.settings.output_period_size
                };
                self.displayed_jack_buffer()
                    .or(period)
                    .map(|p| p.to_string())
                    .unwrap_or_else(|| {
                        self.buffer_default(dd)
                            .map(|value| value.to_string())
                            .unwrap_or_default()
                    })
            }
            Dropdown::OutputCh => self
                .settings
                .output_channels
                .or(self.default_output_channels)
                .map(|route| route.raw())
                .unwrap_or_default(),
            Dropdown::InputCh => self
                .settings
                .input_channel
                .or(self.default_input_channel)
                .map(|ch| ch.to_string())
                .unwrap_or_default(),
            Dropdown::A4 => (self.shared.a4_ref() as f32).to_string(),
            Dropdown::InTune => format!(
                "{:.0}",
                self.settings.in_tune_cents.unwrap_or(IN_TUNE_CENTS as f32)
            ),
            Dropdown::GaugeCurve => format!(
                "{:.0}",
                self.settings.gauge_knee_cents.unwrap_or(GAUGE_KNEE_CENTS)
            ),
            Dropdown::Mute => (if self.shared.muted.load(Ordering::Relaxed) {
                "1"
            } else {
                "0"
            })
            .to_owned(),
            Dropdown::Tuning => self.tuning().name.to_owned(),
            Dropdown::Mode => (if self.tuner_mode() == TunerMode::Strings {
                "1"
            } else {
                "0"
            })
            .to_owned(),
        }
    }

    /// The row carrying the current truth: row 0 while the setting is
    /// unset (or set to exactly the default), else the matching option,
    /// else row 0 again (unknown value = shown as following default).
    fn selected_index(&self, dd: Dropdown) -> usize {
        let current = self.current_raw(dd);
        self.dropdown_rows(dd)
            .0
            .iter()
            .position(|(_, raw)| *raw == current)
            .unwrap_or(0)
    }

    /// True when the current value follows or equals the default.
    fn is_default(&self, dd: Dropdown) -> bool {
        let current = self.current_raw(dd);
        current.is_empty() || current == self.default_raw(dd)
    }

    /// The open dropdown, drawn last so it floats above whichever page asked for
    /// it. `Some(anchor)` hangs the list off that control, as a settings row does;
    /// `None` puts it in the middle of the window, which is what a control painted
    /// on the main view needs - there is no row under it to hang from. Returns true
    /// when the popup consumed the click, so the caller stops routing that click.
    fn draw_dropdown(
        &mut self,
        ctx: &mut Context,
        window: [f32; 2],
        fit: f32,
        place: Placement,
        z: f32,
        clicked: bool,
    ) -> bool {
        let Some(dd) = self.open_dropdown else {
            return false;
        };
        let (items, default) = self.dropdown_rows(dd);
        let selected = self.selected_index(dd);
        // The A4's header names its setting by reading it: the box is
        // about one number, and it reads "A4 440Hz" - the same spelling
        // the shoulder wears. Every other dropdown keeps its title.
        let head = if dd == Dropdown::A4 {
            format!("A4 {:.0}Hz", self.shared.a4_ref())
        } else {
            setting_name(dd).to_owned()
        };
        let response = nice_common::dropdown::draw_dropdown(
            ctx,
            &self.font,
            window,
            fit,
            place,
            z,
            clicked,
            &items,
            selected,
            &default,
            &head,
            self.settings.backend.as_deref() == Some("jack")
                && matches!(dd, Dropdown::Input | Dropdown::Output | Dropdown::OutputCh),
            &mut self.list_scroll,
            &mut self.dropdown_scroll_drag,
        );
        if let Some(index) = response.picked {
            self.pick(dd, index);
        }
        response.consumed
    }
    fn pick(&mut self, dd: Dropdown, idx: usize) {
        if self.dropdown_disabled(dd) {
            return;
        }
        self.save_note = None;
        // The raw value lives on the same row the user clicked — no
        // index arithmetic anywhere. Row 0 carries the default's raw
        // value; the setting is stored as None (follow) exactly then.
        let (rows, def_raw) = self.dropdown_rows(dd);
        let Some((_, raw)) = rows.get(idx).cloned() else {
            return;
        };
        let at_default = raw.is_empty() || raw == def_raw;
        match dd {
            Dropdown::Backend => {
                // A backend row is always a CHOICE, stored as `Some(key)`:
                // this dropdown has no "follow the default" value, because
                // booting silent until the user speaks is the rule
                // (`BACKEND_WHEN_UNSET`), and a row that meant "whatever the
                // system host is" would be exactly the accident that rule
                // exists to prevent. On Windows the rows are ASIO and no
                // audio: no `"auto"` row is offered there, because there is
                // no system host for it to mean.
                self.settings.backend = if at_default { None } else { Some(raw) };
                self.settings.input_channel = None;
                self.settings.jack_output_right = None;
                self.refresh_devices();
                #[cfg(feature = "standalone")]
                self.adopt_backend_defaults();
            }
            Dropdown::Input => {
                self.settings.input_device = if at_default { None } else { Some(raw) };
                self.settings.input_channel = None;
                self.settings.period_size = None;
                self.settings.sample_rate = None;
                // ASIO shares one driver. CoreAudio and other backends
                // retain the independently selected output device.
                if self.settings.backend.as_deref() == Some("asio") {
                    self.settings.output_device = self.settings.input_device.clone();
                }
                self.refresh_stream_options();
                #[cfg(feature = "standalone")]
                self.adopt_stream_defaults();
            }
            Dropdown::Output => {
                self.settings.output_device = if at_default { None } else { Some(raw) };
                if self.settings.jack_output_right.as_ref()
                    == self
                        .settings
                        .output_device
                        .as_ref()
                        .or(self.default_out.as_ref())
                {
                    self.settings.jack_output_right = None;
                }
                self.settings.output_channels = None;
                self.settings.output_sample_rate = None;
                self.settings.output_period_size = None;
                // Duplex constraint: the output device narrows the buffer
                // range too — recompute.
                self.refresh_stream_options();
                #[cfg(feature = "standalone")]
                self.adopt_stream_defaults();
            }
            Dropdown::OutputCh if self.settings.backend.as_deref() == Some("jack") => {
                self.settings.jack_output_right = if raw.is_empty() { None } else { Some(raw) };
            }
            Dropdown::OutputCh => {
                self.settings.output_channels = if at_default {
                    None
                } else {
                    crate::settings::OutputChannels::parse(&raw)
                };
            }
            Dropdown::OutputRate => {
                self.settings.output_sample_rate = if at_default { None } else { raw.parse().ok() };
            }
            Dropdown::Rate => {
                self.settings.sample_rate = if at_default { None } else { raw.parse().ok() };
                self.sync_linked_rates();
            }
            Dropdown::InputBuffer => {
                self.settings.period_size = if at_default { None } else { raw.parse().ok() };
                self.sync_linked_buffers();
            }
            Dropdown::OutputBuffer => {
                self.settings.output_period_size = if at_default { None } else { raw.parse().ok() };
            }
            // The input channel belongs to the stream: it is opened with as
            // many planes as the applied setting names. A draft must therefore
            // not reach the audio state — picking a channel the running stream
            // does not have selects a plane that is not there, which is silence
            // for the meter and the monitor until APPLY rebuilds the stream.
            Dropdown::InputCh => {
                self.settings.input_channel = if at_default { None } else { raw.parse().ok() };
            }
            // Params are live the moment they are picked (no restart needed);
            // the door they go through is the one a history walk walks back
            // through, and it records the step and persists it there.
            Dropdown::A4 => {
                self.write_parameter(HostParameter::A4, raw.parse().unwrap_or(A4_REF_HZ))
            }
            // Editor look/judgement: applied the instant they are picked
            // (draw + verdict re-read settings every frame).
            Dropdown::InTune => self.write_parameter(
                HostParameter::InTune,
                raw.parse().unwrap_or(IN_TUNE_CENTS as f32),
            ),
            Dropdown::GaugeCurve => self.write_parameter(
                HostParameter::GaugeCurve,
                raw.parse().unwrap_or(GAUGE_KNEE_CENTS),
            ),
            Dropdown::Mute => {
                self.write_parameter(HostParameter::Mute, if raw == "1" { 1.0 } else { 0.0 })
            }
            // The tuning is this window's own business — no host
            // parameter — but it is an act all the same: the history
            // records it, and the note dial hears it on the very next
            // frame: the strings it expects ARE this tuning's strings,
            // so choosing Drop D moves the dial's lowest tick from E2
            // to D2 with no other door to walk.
            Dropdown::Tuning => self.set_tuning(tuning_by_name(Some(raw.as_str()))),
            // The face switch the function key once carried alone, and
            // an act like any other: the history hears it too, so a
            // face the operator changed unlocks the disk that saves it.
            // The factory Chromatic leaves no trace; a session started
            // on one face is nobody's session on the other, and the
            // host is asked nothing — no parameter of its tracks which
            // face a window wears.
            Dropdown::Mode => self.set_mode(if raw == "1" {
                TunerMode::Strings
            } else {
                TunerMode::Chromatic
            }),
        }
        self.open_dropdown = None;
        self.list_scroll = 0.0;
    }

    /// Draw `text` glyph-by-glyph on a fixed advance pitch (FiraCode is
    /// monospaced, so one digit's width is THE pitch). Each glyph is
    /// ink-centered inside its own slot. The selected anchor stays fixed when
    /// signs, hidden zeros or the number of digits change; `None` centres the
    /// whole run of slots, which is the right pivot for a cell that never
    /// changes length. Whole-string `ctx.text`
    /// cannot promise that: its centering follows the ink box, and glyph ink
    /// varies (+ vs −, and future fonts).
    #[allow(clippy::too_many_arguments)] // immediate-mode draw call, as in frost
    fn draw_tabular(
        &self,
        ctx: &mut Context,
        cx: f32,
        cy: f32,
        text: &str,
        anchor: Option<char>,
        size: f32,
        weight: f32,
        color: Color,
        z: f32,
    ) {
        // The advance is the face's law, not a measurement: FiraCode is
        // monospaced at 0.6 em at every weight, so one digit's slot is
        // six tenths of the size it is drawn at — nice-echo measures the
        // same face by the same arithmetic and pins it in a test. Asking
        // the shaper was the lazy way, and it is the resize's enemy:
        // every new fractional size meant a shaping query per pass per
        // readout, exactly in the frames drawn inside a mouse message.
        // Nothing here measures font at all now; the rasters are frost's
        // to cache, lazily, whole-pixel into the atlas as glyphs land.
        // If the shipped face ever changes, this constant changes with
        // it — same law, same warning, as nice-echo's estimate.
        self.draw_tabular_in_slots(
            ctx,
            cx,
            cy,
            text,
            anchor,
            0.6 * size,
            size,
            weight,
            color,
            z,
        );
    }

    /// The same words laid on slots of one's own choosing — the pass
    /// that grows a halo needs the core's slots, not slots grown with
    /// its own size, or every letter would drift sideways from the one
    /// it haloes and the glow would belong to the line, not to the
    /// characters.
    #[allow(clippy::too_many_arguments)] // immediate-mode draw call, as in frost
    fn draw_tabular_in_slots(
        &self,
        ctx: &mut Context,
        cx: f32,
        cy: f32,
        text: &str,
        anchor: Option<char>,
        slot: f32,
        size: f32,
        weight: f32,
        color: Color,
        z: f32,
    ) {
        let font = std::sync::Arc::clone(&self.font);
        if slot <= 0.0 {
            // Font cannot be shaped: fall back to a plain draw rather
            // than silently vanishing.
            ctx.text(cx, cy, &font, text, size, weight, color, z);
            return;
        }
        for (ch, offset) in tabular_glyphs(text, slot, anchor) {
            let mut buf = [0u8; 4];
            ctx.text(
                cx + offset,
                cy,
                &font,
                ch.encode_utf8(&mut buf),
                size,
                weight,
                color,
                z,
            );
        }
    }

    /// Tabular numerals under a breathing halo, parked on exact
    /// pixels: each letter a little bigger, dimmer, in its own slot,
    /// behind the core pass — stepped the way the trace's bleed is
    /// stepped. Text
    /// carries no emission for frost's bloom to read, so the halo is
    /// drawn, not lit — and the halo passes breathe under
    /// [`halo_gain`] while the core holds its alpha and every pass
    /// holds its pixel. The detected fact neither drifts nor flinches;
    /// only its light moves, and only a little.
    #[allow(clippy::too_many_arguments)] // immediate-mode draw call, as in frost
    fn glow_tabular_still(
        &self,
        ctx: &mut Context,
        cx: f32,
        cy: f32,
        text: &str,
        anchor: Option<char>,
        size: f32,
        weight: f32,
        color: Color,
        z: f32,
    ) {
        self.glow_passes(ctx, cx, cy, text, anchor, size, weight, color, z);
    }

    /// The passes behind a lit word: stepped halo, hot core, every
    /// pass on the word's exact pixels. The halo alphas ride
    /// [`halo_gain`]'s flicker; the core's alpha is the colour
    /// it was given. What breathes is the afterglow, never the fact.
    #[allow(clippy::too_many_arguments)] // immediate-mode draw call, as in frost
    fn glow_passes(
        &self,
        ctx: &mut Context,
        cx: f32,
        cy: f32,
        text: &str,
        anchor: Option<char>,
        size: f32,
        weight: f32,
        color: Color,
        z: f32,
    ) {
        let gain = halo_gain(self.glow_t);
        // The ghosts ride the CORE's slots: each letter grows in its
        // own place and about its own centre, so the glow is local to
        // every character. Had the ghosts scaled their slots with
        // their size, letters away from the anchor would have slid
        // sideways off their cores and the halo would have smeared
        // along the line.
        for (scale, alpha) in TEXT_HALO {
            self.draw_tabular_in_slots(
                ctx,
                cx,
                cy,
                text,
                anchor,
                0.6 * size,
                size * scale,
                weight,
                Color {
                    a: alpha * gain,
                    ..color
                },
                z,
            );
        }
        self.draw_tabular(ctx, cx, cy, text, anchor, size, weight, color, z);
    }

    /// The count dial: what instrument the face is aimed at. Sturdy by
    /// request — a pit, a rim, the five counts spelled as digits on the
    /// arc the dial turns across (4 far left, 5, 6 up, 7, 8 right), and
    /// a pointer standing on the current one. The digit stands in the
    /// enabled colour with a bolder body; the others wait in chrome.
    fn draw_count_dial(&self, ctx: &mut Context, at: [f32; 2], fit: f32, count: u8) {
        let r = DISC_PX * fit;
        ctx.circle(at[0], at[1], r, PLOT, 0.05);
        ctx.ring(at[0], at[1], r, 2.0 * fit, Color { a: 0.45, ..DIM }, 0.15);
        let font = std::sync::Arc::clone(&self.font);
        for (n, deg) in COUNT_DEGREES {
            let on = n == count;
            // Bare digits, no ticks: the pointer standing under one of
            // them already says which detent is chosen, and a marker
            // beside a number only repeats the answer twice. They ride
            // the label ring outside the disc ([`LABEL_PX`]) — the same
            // law the note dial's names keep.
            let text_at = polar(at, deg, LABEL_PX * fit);
            ctx.text(
                text_at[0],
                text_at[1],
                &font,
                n.to_string(),
                (if on { 30.0 } else { 22.0 }) * fit,
                if on { 700.0 } else { 550.0 },
                if on { AMBER } else { DIM },
                0.2,
            );
        }
        // The pointer: a stub from the hub out to the standing detent —
        // the dial's one moving part, and the AMBER of a set control,
        // because which instrument is aimed at is a decision, not a reading.
        let deg = COUNT_DEGREES
            .iter()
            .find(|(n, _)| *n == count)
            .map(|(_, d)| *d)
            .unwrap_or(90.0);
        let tip = polar(at, deg, POINTER_PX * fit);
        ctx.line(at[0], at[1], tip[0], tip[1], AMBER, 3.0 * fit, 0.2);
        ctx.circle(at[0], at[1], 3.5 * fit, AMBER, 0.22);
    }

    /// How the fanned names are spelled: two and a half dozen units on
    /// the clocks with hours to spare, stepping down as the seats crowd
    /// — twenty-two at seven, twenty at eight — so the crown pair's ink
    /// keeps its gap on the label ring. The struck name grows no size:
    /// colour and weight carry the indication, and every seat must stay
    /// clear of its neighbours and of the word at six.
    fn dial_name_size(count: usize) -> f32 {
        match count {
            0..=6 => 24.0,
            7 => 22.0,
            _ => 20.0,
        }
    }

    /// The note dial: what the instrument just heard, told against the
    /// tuning. The strings ride the label ring OUTSIDE the disc as a
    /// clock face — the neck laid out low to high, the lowest string at
    /// eight o'clock, the highest at four (see [`string_angle`]) — the
    /// note names they expect, `E2` to `E4` on the standard six and
    /// whatever the chosen tuning spells; the clock's open six wears the
    /// note the latch caught, `E2` or `E#2` when nobody's string was
    /// struck, out-grown to [`WORD_PX`]. A session started by
    /// double-click lights every name in the enabled colour; a string
    /// brought in tune puts its name back to the resting tone - cleared
    /// is done, not spent - and all resting together is what an in-tune
    /// instrument looks like. A
    /// struck off-tuning note moves nothing on the ring: with no name to
    /// light, the needle stays home and only the six o'clock word
    /// speaks.
    #[allow(clippy::too_many_arguments)] // immediate-mode draw call, as in frost
    fn draw_note_dial(
        &self,
        ctx: &mut Context,
        at: [f32; 2],
        fit: f32,
        dial: &DialWords,
        slot: Option<usize>,
        label: Option<&str>,
        main: Color,
    ) {
        let r = DISC_PX * fit;
        ctx.circle(at[0], at[1], r, PLOT, 0.05);
        ctx.ring(at[0], at[1], r, 2.0 * fit, Color { a: 0.45, ..DIM }, 0.15);
        let count = dial.notes.len();
        let session = self.tune_session.clone();
        let font = std::sync::Arc::clone(&self.font);
        for i in 0..count {
            let deg = string_angle(i, count);
            let done = session.as_deref().is_some_and(|s| s.get(i) == Some(&true));
            let active = slot == Some(i);
            let color = if done || session.is_none() {
                // At rest, and again once a string is brought in tune:
                // the fan's own resting tone. A cleared name does not
                // fade to spent chrome — the operator asked for the
                // resting colour back — so the session tells its story
                // through what stays amber, not through what goes dark.
                // All resting-tone together is what an in-tune
                // instrument looks like.
                Color { a: 0.95, ..DIM }
            } else {
                AMBER
            };
            // The name rides the label ring outside the disc — these
            // are the words you tune to, and dim chrome they were not —
            // and wears the dial's resting tone at rest and once
            // cleared; only the session's waiting strings burn amber.
            // The struck string's name takes the needle's own ink and
            // the bolder body; it grows no size, so every seat stays
            // clear of its neighbours and of the word at six.
            let at_word = polar(at, deg, LABEL_PX * fit);
            ctx.text(
                at_word[0],
                at_word[1],
                &font,
                dial.words.get(i).map(String::as_str).unwrap_or(""),
                Self::dial_name_size(count) * fit,
                if active { 700.0 } else { 600.0 },
                if active { main } else { color },
                0.2,
            );
        }
        // The needle follows a struck string and only a struck string.
        if let Some(i) = slot.filter(|i| *i < count) {
            let tip = polar(at, string_angle(i, count), POINTER_PX * fit);
            ctx.line(at[0], at[1], tip[0], tip[1], main, 3.0 * fit, 0.2);
        }
        ctx.circle(at[0], at[1], 3.0 * fit, main, 0.22);
        // The latched note, at the clock's open six — midway between the
        // eight and four o'clock names, the hub above it and every
        // needle stopping short inside the disc: the one seat the dial's
        // own clearance test proves free of both names and needles, and
        // big enough now to read first.
        self.draw_latched_word(ctx, at, fit, label, slot.is_some(), main);
    }

    /// The latched note: the fact itself, haloed the way the column's
    /// two live readings are — three passes on the letters' exact
    /// pixels, the halo breathing, the core and its place
    /// fixed; a fact neither drifts nor flinches about what was
    /// struck. Struck in the face's live colour
    /// while a string answers for it, quiet ink while none does. Both
    /// faces print it from this one call at this one seat — a `WORD_PX`
    /// below the dial's hub — so Guided wears the dial around the word
    /// and Chromatic lets the very same pixels stand in the bare air:
    /// switching faces moves no word at all.
    fn draw_latched_word(
        &self,
        ctx: &mut Context,
        dial_at: [f32; 2],
        fit: f32,
        label: Option<&str>,
        live: bool,
        main: Color,
    ) {
        // Nothing heard yet: the six stays empty. A seat reports a
        // fact or holds its air; it never wears a placeholder.
        let Some(label) = label else { return };
        self.glow_tabular_still(
            ctx,
            dial_at[0],
            dial_at[1] - LABEL_PX * fit,
            label,
            None,
            WORD_PX * fit,
            600.0,
            if live { main } else { FG },
            0.25,
        );
    }

    /// Defaults stay green while hovered or open. An unset value is a
    /// placeholder, not a concrete default, and keeps the regular colors.
    fn value_color(&self, dd: Dropdown, highlighted: bool) -> Color {
        if self.is_default(dd) && self.value_text(dd) != "\u{2014}" {
            GREEN
        } else if highlighted {
            AMBER
        } else {
            FG
        }
    }

    fn value_text(&self, dd: Dropdown) -> String {
        if let Some(value) = self.host_audio_value(dd) {
            return value;
        }
        if self.settings.backend.as_deref() == Some("jack") {
            match dd {
                Dropdown::OutputCh => {
                    return self
                        .settings
                        .jack_output_right
                        .as_deref()
                        .map(|name| clip_port(name, 26))
                        .unwrap_or_else(|| "Mono".into());
                }
                Dropdown::Input => {
                    return self
                        .settings
                        .input_device
                        .as_ref()
                        .or(self.default_in.as_ref())
                        .map(|name| clip_port(name, 26))
                        .unwrap_or_else(|| "—".into());
                }
                Dropdown::Output => {
                    return self
                        .settings
                        .output_device
                        .as_ref()
                        .or(self.default_out.as_ref())
                        .map(|name| clip_port(name, 26))
                        .unwrap_or_else(|| "—".into());
                }
                _ => {}
            }
        }
        if matches!(dd, Dropdown::InputBuffer | Dropdown::OutputBuffer)
            && let Some(frames) = self.displayed_jack_buffer()
        {
            return frames.to_string();
        }
        match dd {
            Dropdown::Backend => match self.settings.backend.as_deref() {
                // Nothing chosen yet: a bare dash. The tuner boots SILENT
                // (dummy) until a backend is chosen — no default is ever
                // contacted.
                None => "\u{2014}".to_string(),
                Some(id) => self
                    .backend_opts
                    .iter()
                    .find(|(i, _)| i == id)
                    .map(|(_, l)| l.clone())
                    .unwrap_or_else(|| id.to_owned()),
            },
            Dropdown::OutputRate => self
                .settings
                .output_sample_rate
                .or(self.default_output_rate)
                .map(fmt_rate)
                .unwrap_or_else(|| "—".into()),
            Dropdown::Rate => match self.settings.sample_rate {
                Some(r) => fmt_rate(r),
                // Cold start: nothing chosen, nothing narrated. Warm
                // and unset: "follow the driver" IS the state — show
                // the number (queried or remembered), colored green.
                None if self.cold => "\u{2014}".into(),
                None => self
                    .driver_rate_known()
                    .map(fmt_rate)
                    .unwrap_or_else(|| "\u{2014}".into()),
            },
            Dropdown::InputBuffer | Dropdown::OutputBuffer => {
                match if dd == Dropdown::InputBuffer {
                    self.settings.period_size
                } else {
                    self.settings.output_period_size
                } {
                    // Same rule as Backend: unset is unset — the dropdown's
                    // green default row names the value that follows (the live
                    // driver-granted block size); the button stays a dash.
                    None => self
                        .buffer_default(dd)
                        .map(|value| value.to_string())
                        .unwrap_or_else(|| "\u{2014}".into()),
                    Some(p) => p.to_string(),
                }
            }
            // Devices follow the same cold rule: on a fresh install the
            // panel does not announce the system default before the
            // user has shown any interest in devices at all. Warm and
            // unset, "follow the system default" is the state — name it.
            Dropdown::Input => self
                .settings
                .input_device
                .clone()
                .or_else(|| {
                    if self.cold {
                        None
                    } else {
                        self.default_in.clone()
                    }
                })
                .map(|d| clip(&d, 26))
                .unwrap_or_else(|| "\u{2014}".into()),
            Dropdown::Output => self
                .settings
                .output_device
                .clone()
                .or_else(|| {
                    if self.cold {
                        None
                    } else {
                        self.default_out.clone()
                    }
                })
                .map(|d| clip(&d, 26))
                .unwrap_or_else(|| "\u{2014}".into()),
            Dropdown::OutputCh => self
                .settings
                .output_channels
                .or(self.default_output_channels)
                .map(|route| route.label())
                .unwrap_or_else(|| "—".into()),
            Dropdown::InputCh => self
                .settings
                .input_channel
                .or(self.default_input_channel)
                .map(|ch| format!("channel {ch}"))
                .unwrap_or_else(|| "\u{2014}".into()),
            Dropdown::A4 => format!("{:.1} Hz", self.shared.a4_ref()),
            Dropdown::InTune => format!(
                "{:.0} \u{a2} window",
                self.settings.in_tune_cents.unwrap_or(IN_TUNE_CENTS as f32)
            ),
            Dropdown::GaugeCurve => format!(
                "{:.0} \u{a2} knee",
                self.settings.gauge_knee_cents.unwrap_or(GAUGE_KNEE_CENTS)
            ),
            Dropdown::Mute => {
                if self.shared.muted.load(Ordering::Relaxed) {
                    "Muted".into()
                } else {
                    "Off".into()
                }
            }
            Dropdown::Tuning => self.tuning().name.to_owned(),
            Dropdown::Mode => {
                if self.tuner_mode() == TunerMode::Strings {
                    "Guided".into()
                } else {
                    "Chromatic".into()
                }
            }
        }
    }

    /// Whether Apply needs to replace audio streams. Other parameters are
    /// already live and need only persistence.
    fn audio_dirty(&self) -> bool {
        let (a, s) = (&self.applied, &self.settings);
        a.backend != s.backend
            || a.input_device != s.input_device
            || a.output_device != s.output_device
            || a.jack_output_right != s.jack_output_right
            || a.output_channels != s.output_channels
            || a.sample_rate != s.sample_rate
            || a.output_sample_rate != s.output_sample_rate
            // The stream is opened with as many input planes as this names, so
            // a wider selection is a different stream — not a live parameter.
            || a.input_channel != s.input_channel
            || a.period_size != s.period_size
            || a.output_period_size != s.output_period_size
            || a.input_latency != s.input_latency
            || a.output_cushion != s.output_cushion
    }

    /// Anything to write at all: draft differs from the last save.
    /// Window GEOMETRY is excluded — it persists directly on resize
    /// independently of draft preferences, so counting it
    /// would keep APPLY perpetually "dirty" for merely using the app.
    fn apply_dirty(&self) -> bool {
        let (a, s) = (&self.saved, &self.settings);
        a.backend != s.backend
            || a.input_device != s.input_device
            || a.output_device != s.output_device
            || a.jack_output_right != s.jack_output_right
            || a.output_channels != s.output_channels
            || a.sample_rate != s.sample_rate
            || a.output_sample_rate != s.output_sample_rate
            || a.period_size != s.period_size
            || a.output_period_size != s.output_period_size
            || a.input_latency != s.input_latency
            || a.output_cushion != s.output_cushion
            || a.a4_ref != s.a4_ref
            || a.input_channel != s.input_channel
            || a.in_tune_cents != s.in_tune_cents
            || a.gauge_knee_cents != s.gauge_knee_cents
    }

    #[cfg(feature = "standalone")]
    fn process_shared_audio_panel(&mut self, ctx: &mut Context, clicked: bool) {
        use nice_common::ui::{AudioPanel, Event};
        let mut panel = self.audio_panel.take().unwrap_or_else(|| {
            let mut panel = AudioPanel::new(
                self.settings.clone(),
                self.applied.clone(),
                self.saved.clone(),
                self.cold,
            );
            panel.refresh();
            panel.note = self.save_note.clone();
            panel
        });
        panel.live_frames = Some(self.shared.buffer_frames.load());
        // No extra rows: the shared panel is the audio panel here, exactly the one
        // nice-nam shows. The tuner's params live on its main view.
        let extras = Vec::new();
        let size = self.shared.logical_size();
        let window = nice_common::ui::window_geometry(
            [size.width, size.height],
            *self.shared.window_pos.lock().unwrap(),
            panel.draft.window,
        );
        let event = panel.process(
            ctx,
            &self.font,
            clicked,
            extras,
            window,
            crate::standalone::control::available(),
            crate::standalone::control::request,
        );
        match event {
            Some(Event::ExtraPicked(..)) => {}
            Some(Event::Back) => {
                self.page = Page::Main;
                self.devices_loaded = false;
            }
            Some(Event::Applied) => {
                self.applied = panel.applied.clone();
                self.saved = panel.saved.clone();
                self.cold = false;
                self.page = Page::Main;
                self.devices_loaded = false;
                self.shared.input_channel.store(
                    panel
                        .snapshot
                        .resolve_settings(&panel.applied)
                        .ok()
                        .and_then(|s| s.input_channel)
                        .unwrap_or(1),
                );
            }
            Some(Event::Reset) | None => {}
        }
        self.applied = panel.applied.clone();
        self.saved = panel.saved.clone();
        self.cold = panel.cold;
        self.settings = panel.draft.clone();
        self.shared.a4_ref_bits.store(
            (self.settings.a4_ref.unwrap_or(440.0) as f64).to_bits(),
            Ordering::Relaxed,
        );
        self.audio_panel = Some(panel);
    }

    fn process_settings_page(&mut self, ctx: &mut Context, clicked: bool) {
        #[cfg(feature = "standalone")]
        if !self.is_hosted() {
            self.process_shared_audio_panel(ctx, clicked);
            return;
        }

        let (w, h) = ctx.size();
        let fit = (w / 720.0).min(h / 440.0).max(0.45);
        let mouse = ctx.mouse_position();
        let font = std::sync::Arc::clone(&self.font);
        let z = 0.4f32;

        // Escape changes nothing — it UN-changes: close an open dropdown,
        // or leave the page with drafts unsaved. Never a write, never a
        // restart.
        let esc = ctx.key_down(frost::KeyCode::Escape);
        if esc && !self.esc_held {
            if self.open_dropdown.is_some() {
                self.open_dropdown = None;
                self.list_scroll = 0.0;
            } else {
                self.leave_settings();
                return;
            }
        }
        self.esc_held = esc;

        // Audio first, in signal order: what feeds me, which channel of it,
        // what I answer through, then the stream's shape. Then the panel's
        // own four settings — the ones a pointer on the face also reaches —
        // collected here because a page is where one goes to take stock of
        // them together. Nothing about listening is a row here: the meter
        // reports the level and no longer asks what to ignore.
        const ROWS: [(&str, Dropdown); 13] = [
            ("Backend", Dropdown::Backend),
            ("Input device", Dropdown::Input),
            ("Input channel", Dropdown::InputCh),
            ("Output device", Dropdown::Output),
            ("Output channels", Dropdown::OutputCh),
            ("Input buffer size", Dropdown::InputBuffer),
            ("Output buffer size", Dropdown::OutputBuffer),
            ("Input sample rate", Dropdown::Rate),
            ("Output sample rate", Dropdown::OutputRate),
            ("In-tune window", Dropdown::InTune),
            ("Gauge curve", Dropdown::GaugeCurve),
            ("A4 frequency", Dropdown::A4),
            ("Output mute", Dropdown::Mute),
        ];
        // Standalone, thirteen rows fit above the bottom action buttons at
        // the design size, with room still over; hosted, the two block-size
        // rows are absent (see `row_visible`), and what remains is the
        // host's wiring above and the panel's own voice below — the four
        // plugin settings answer to the operator in every mode, not to
        // whoever owns the audio system.
        let rows = ROWS
            .into_iter()
            .filter(|(_, dd)| self.row_visible(*dd))
            .collect::<Vec<_>>();
        let row_y = |i: usize| h / 2.0 - 32.0 * fit - i as f32 * 24.0 * fit;
        // Left column: genuinely LEFT-aligned. ctx.text centers INK, so
        // each label is centered at margin + half its measured width —
        // long names can no longer spill past the left screen edge.
        let lx = -w / 2.0 + 18.0 * fit;
        // Right column: value buttons, three characters wider, anchored by
        // their RIGHT edge at the screen margin — they cannot spill right
        // no matter how wide the dropdown text grows.
        let charw = ctx
            .text_width(&font, "0", 23.4 * fit, 550.0)
            .max(14.0 * fit);
        let bhw = 165.0 * fit + 3.0 * charw;
        let bx = w / 2.0 - 18.0 * fit - bhw;
        let bhh = 11.0 * fit;

        for (i, (label, dd)) in rows.iter().enumerate() {
            let label = if self.is_hosted() {
                match dd {
                    Dropdown::Input => "Host inputs",
                    Dropdown::Output => "Host outputs",
                    _ => *label,
                }
            } else if self.settings.backend.as_deref() == Some("jack") {
                match dd {
                    Dropdown::Input => "Input source",
                    Dropdown::Output => "Output left / mono",
                    Dropdown::OutputCh => "Output right",
                    _ => *label,
                }
            } else {
                *label
            };
            let y = row_y(i);
            let disabled = self.dropdown_disabled(*dd);
            let open = !disabled && self.open_dropdown == Some(*dd);
            let hov = !disabled && point_in(mouse, bx, y, bhw, bhh);
            let lw = ctx.text_width(&font, label, 21.6 * fit, 550.0);
            ctx.text(lx + lw / 2.0, y, &font, label, 21.6 * fit, 550.0, DIM, z);
            ctx.rectangle(bx, y, bhw, bhh, if open || hov { HOVER } else { TRACK }, z);
            ctx.text(
                bx,
                y,
                &font,
                self.value_text(*dd),
                23.4 * fit,
                550.0,
                if disabled {
                    DIM
                } else {
                    self.value_color(*dd, hov || open)
                },
                z + 0.01,
            );
        }

        // Apply is enabled only when a complete, supported configuration
        // can be applied without restarting the application.
        let by = -h / 2.0 + 30.0 * fit;
        let apply_label = if self.is_hosted() { "DONE" } else { "APPLY" };
        let blocker = self.apply_blocker();
        let aw = (ctx.text_width(&font, apply_label, 23.4 * fit, 700.0) + 26.0 * fit) / 2.0;
        let ax = w / 2.0 - 32.0 * fit - aw; // right-aligned with a margin
        // Nothing differs from the last save: the button stays, greyed,
        // and swallows nothing — there is no click when there is no do.
        let dirty =
            (self.is_hosted() || self.apply_dirty() || self.audio_dirty()) && blocker.is_none();
        let back = !self.is_applying()
            && point_in(mouse, -w / 2.0 + 90.0 * fit, by, 65.0 * fit, 15.0 * fit);
        let reset = !self.is_applying() && point_in(mouse, 0.0, by, 65.0 * fit, 15.0 * fit);
        let apply = dirty && point_in(mouse, ax, by, aw, 15.0 * fit);
        ctx.rectangle(
            -w / 2.0 + 90.0 * fit,
            by,
            65.0 * fit,
            15.0 * fit,
            if back { HOVER } else { TRACK },
            z,
        );
        ctx.text(
            -w / 2.0 + 90.0 * fit,
            by,
            &font,
            "BACK",
            23.4 * fit,
            650.0,
            if self.is_applying() {
                DIM
            } else if back {
                AMBER
            } else {
                FG
            },
            z + 0.01,
        );
        ctx.rectangle(
            0.0,
            by,
            65.0 * fit,
            15.0 * fit,
            if reset { HOVER } else { TRACK },
            z,
        );
        ctx.text(
            0.0,
            by,
            &font,
            "RESET",
            23.4 * fit,
            650.0,
            if reset { AMBER } else { DIM },
            z + 0.01,
        );
        ctx.rectangle(
            ax,
            by,
            aw,
            15.0 * fit,
            if apply {
                HOVER
            } else if dirty {
                TRACK
            } else {
                BG
            },
            z,
        );
        ctx.text(
            ax,
            by,
            &font,
            apply_label,
            23.4 * fit,
            700.0,
            if apply {
                AMBER
            } else if dirty {
                GREEN
            } else {
                DIM
            },
            z + 0.01,
        );

        // The diagnostics that used to print here — Calls, Feed, Read, Lost,
        // the in/out levels, the editor flag — moved to the log (see
        // `analyze`): a user can attach a log file, they cannot attach an
        // interpretation of four counters, and the levels have proper meters
        // on the face already.

        // Transient status only, on demand — no standing banner text.
        if let Some(note) = self.save_note.as_ref().or(blocker.as_ref()) {
            ctx.text(
                0.0,
                by + 34.0 * fit,
                &font,
                clip(note, 90),
                21.6 * fit,
                550.0,
                AMBER,
                z,
            );
        }

        // Open dropdown: drawn last (on top), items hit first.
        let row = rows
            .iter()
            .position(|(_, d)| Some(*d) == self.open_dropdown)
            .unwrap_or(0);
        if self.draw_dropdown(
            ctx,
            [w, h],
            fit,
            Placement::Row([bx, row_y(row)], [bhw, bhh]),
            z,
            clicked,
        ) {
            return;
        }

        if clicked {
            if self.open_dropdown.is_some() {
                self.open_dropdown = None;
                self.list_scroll = 0.0;
            } else {
                for (i, (_, dd)) in rows.iter().enumerate() {
                    if !self.dropdown_disabled(*dd) && point_in(mouse, bx, row_y(i), bhw, bhh) {
                        if self.settings.backend.as_deref() == Some("jack")
                            && matches!(dd, Dropdown::Input | Dropdown::Output | Dropdown::OutputCh)
                        {
                            self.refresh_devices();
                        }
                        self.open_dropdown = Some(*dd);
                        self.list_scroll = 0.0;
                        self.dropdown_scroll_drag = false;
                        break;
                    }
                }
                if back {
                    self.leave_settings();
                    return;
                }
                if reset {
                    self.reset_settings_draft();
                }
                if apply {
                    if self.is_hosted() {
                        self.leave_settings();
                        return;
                    }
                    #[cfg(feature = "standalone")]
                    if self.audio_dirty() {
                        let request = self
                            .snap
                            .as_ref()
                            .ok_or_else(|| "Device information is not available".to_string())
                            .and_then(|snapshot| snapshot.resolve_settings(&self.settings))
                            .and_then(crate::standalone::control::request);
                        match request {
                            Ok(result) => {
                                self.pending_apply = Some(PendingAudioApply {
                                    result,
                                    settings: self.settings.clone(),
                                });
                                self.save_note = Some("Applying audio settings…".into());
                            }
                            Err(error) => self.save_note = Some(error),
                        }
                        return;
                    }
                    self.save_applied_settings(self.settings.clone());
                }
            }
        }
    }
}

impl TunerUi {
    /// Where one of the four stands right now, in the units its step carries.
    /// A setting the panel never decided resolves to the default its row shows,
    /// which is the same truth the drawing reads.
    fn parameter_value(&self, parameter: HostParameter) -> f32 {
        match parameter {
            HostParameter::A4 => self.shared.a4_ref() as f32,
            HostParameter::InTune => self.settings.in_tune_cents.unwrap_or(IN_TUNE_CENTS as f32),
            HostParameter::GaugeCurve => self.settings.gauge_knee_cents.unwrap_or(GAUGE_KNEE_CENTS),
            HostParameter::Mute => {
                if self.shared.muted.load(Ordering::Relaxed) {
                    1.0
                } else {
                    0.0
                }
            }
        }
    }

    /// The one door of the four live controls, which the pointer's acts and a
    /// history walk both go through: the cell the audio thread and the drawing
    /// read, the setting they resolve from, the host parameter when this editor
    /// is embedded, and — from the main view of the standalone app — the
    /// settings file. An undone value leaves the panel by the door a clicked one
    /// would, so the walk needs no machinery of its own.
    ///
    /// The old value is read before anything moves: the step says where the
    /// control stood, not where the last frame left it.
    fn write_parameter(&mut self, parameter: HostParameter, value: f32) {
        let from = self.parameter_value(parameter);
        // A control left exactly at its default value is not a decision, so the
        // setting goes back to following the default — the rule its dropdown's
        // default row follows as well.
        match parameter {
            HostParameter::A4 => {
                self.shared
                    .a4_ref_bits
                    .store((value as f64).to_bits(), Ordering::Relaxed);
                self.settings.a4_ref = (value != A4_REF_HZ).then_some(value);
            }
            HostParameter::InTune => {
                self.settings.in_tune_cents = (value != IN_TUNE_CENTS as f32).then_some(value);
            }
            HostParameter::GaugeCurve => {
                self.settings.gauge_knee_cents = (value != GAUGE_KNEE_CENTS).then_some(value);
            }
            HostParameter::Mute => {
                let muted = value >= 0.5;
                self.shared.muted.store(muted, Ordering::Relaxed);
                // Mute has no default row to fall back to: the file remembers
                // which way the caption was left, however it got there.
                self.settings.muted = Some(muted);
            }
        }
        if let Some(host) = &self.host_controls {
            host.set(parameter, value);
        }
        self.record(Step::of(parameter, from, value));
        self.commit_live_preferences();
    }

    /// A live control has already changed the running view and the DSP, so the
    /// audio baseline takes the new preferences with it and the standalone app
    /// writes them to its file. What a walk leaves the panel at is as much what
    /// the operator left it with as what their own hand left, so it belongs in
    /// the file too — one write at the end of an act, never one per frame.
    fn commit_live_preferences(&mut self) {
        if self.page != Page::Main {
            return;
        }
        self.applied.preferences = self.settings.preferences.clone();
        if crate::STANDALONE_MODE.load(Ordering::Relaxed) && !self.is_hosted() {
            let mut settings = self.with_current_window(self.saved.clone());
            settings.preferences = self.settings.preferences.clone();
            match settings.save() {
                Ok(()) => self.saved = settings,
                Err(error) => self.save_note = Some(format!("Could not save settings: {error}")),
            }
        }
    }

    /// Write a step down, unless it was the history that moved the value: a step
    /// that recorded itself would leave the operator undoing an undo, and the
    /// step back they asked for would be the thing that got taken back.
    fn record(&mut self, step: Step) {
        if !self.replaying {
            self.history.record(step);
        }
    }

    /// Walk one step of the history, whichever way was asked for.
    ///
    /// The tip is read, run, and only then is the stack told to move: a step the
    /// panel refused has not happened either. Running it means the one door the
    /// operator's own hand uses, with recording off for the duration so a host
    /// hears a walk's write as the write it is. This view prints no news of its
    /// own, so the two arrows are all that a walk says.
    fn apply_history(&mut self, direction: Direction) {
        let Some(step) = match direction {
            Direction::Undo => self.history.undo(),
            Direction::Redo => self.history.redo(),
        }
        .copied() else {
            return;
        };
        let movement = step.leg(direction);
        self.replaying = true;
        match movement {
            Move::Host(parameter, value) => self.write_parameter(parameter, value),
            Move::Mode(mode) => self.set_mode(mode),
            Move::Count(count) => self.set_string_count(count),
            Move::Tuning(name) => {
                if let Some(row) = TUNINGS.iter().find(|t| t.name == name) {
                    self.set_tuning(row)
                }
            }
        }
        self.replaying = false;
        self.history.commit(direction);
    }

    /// The output caption's toggle: the same door, with the state spelled the
    /// way the host parameter spells it.
    fn set_muted(&mut self, muted: bool) {
        self.write_parameter(HostParameter::Mute, if muted { 1.0 } else { 0.0 });
    }

    /// Which face this window wears. The mode is a preference like A4, not
    /// a host parameter — no host parameter tracks which face a window
    /// shows — and the mode row on the upper rule, and F2, both flip it.
    fn tuner_mode(&self) -> TunerMode {
        match self.settings.tuner_mode.as_deref() {
            Some("strings") => TunerMode::Strings,
            _ => TunerMode::Chromatic,
        }
    }

    /// The instrument the dial stands for: one of its counts — four,
    /// five, six, seven or eight — or the factory six. Any other stored
    /// number is a file from a stranger.
    fn string_count(&self) -> usize {
        match self.settings.strings {
            Some(n @ (4..=8)) => n as usize,
            _ => DEFAULT_STRINGS as usize,
        }
    }

    /// The tuning the dial expects: the dropdown's choice, or Standard.
    fn tuning(&self) -> &'static Tuning {
        tuning_by_name(self.settings.tuning.as_deref())
    }

    /// The dial's instrument, remembered: the expected notes and the
    /// words the note dial prints for them, rebuilt only when the
    /// tuning's name or the count says the instrument changed —
    /// nice-echo's geometry-cache law, aimed at the words: formatted
    /// once per instrument and never per frame, so a resize step costs
    /// the dial no formatting and no shaping, only frost's own lazy
    /// atlas hits as the glyphs land at their new whole-pixel size.
    /// An `Rc` rather than a borrow so the frame can keep reading the
    /// words across the mutable stretches of `process`.
    fn dial_words(&mut self, count: usize) -> std::rc::Rc<DialWords> {
        let tuning = self.tuning();
        if self
            .dial_words
            .as_ref()
            .is_none_or(|w| w.tuning != tuning.name || w.count as usize != count)
        {
            let notes = tuning_strings(tuning, count);
            let words = notes
                .iter()
                .map(|&midi| {
                    let (name, oct) = note_name(midi);
                    format!("{name}{oct}")
                })
                .collect();
            self.dial_words = Some(std::rc::Rc::new(DialWords {
                tuning: tuning.name,
                count: count as u8,
                notes,
                words,
            }));
        }
        std::rc::Rc::clone(self.dial_words.as_ref().expect("just cached"))
    }

    /// The dial's answer becomes the preference: the same door every live
    /// change walks — write, record, persist. Not a host parameter
    /// (nothing outside this window is asked to track an instrument),
    /// but the history hears it just the same: an instrument changed
    /// and never undone is unsaved work, and the disk must open for
    /// it. A session counted for the old string count is nobody's
    /// session for the new one. The count says how many strings,
    /// never which notes: the chosen tuning answers that, bass or not.
    fn set_string_count(&mut self, count: u8) {
        if !matches!(count, 4..=8) || count as usize == self.string_count() {
            return;
        }
        let from = self.string_count() as u8;
        self.settings.strings = (count as usize != DEFAULT_STRINGS as usize).then_some(count);
        self.tune_session = None;
        self.record(Step::Count { from, to: count });
        self.commit_live_preferences();
    }

    /// Which face this window wears: the one door the rule's word, F2
    /// and the dropdown's row all walk. A preference, not a host
    /// parameter — no host tracks which face a window shows — but an
    /// act like any other, recorded so a face the operator changed
    /// unlocks the disk that saves it. A session laid out on one face
    /// is nobody's session on the other.
    fn set_mode(&mut self, mode: TunerMode) {
        let from = self.tuner_mode();
        self.settings.tuner_mode = match mode {
            TunerMode::Chromatic => None,
            TunerMode::Strings => Some("strings".to_owned()),
        };
        self.tune_session = None;
        self.record(Step::Mode { from, to: mode });
        self.commit_live_preferences();
    }

    /// The tuning the dial expects: the dropdown's chosen row, through
    /// the one door that writes it. The window's own business — no
    /// host is asked to track an instrument's strings — but an act
    /// like any other, recorded so the disk opens for it; and the
    /// dial hears it on the very next frame, the strings it expects
    /// being this tuning's strings. A session started under one
    /// tuning is nobody's session for the next.
    fn set_tuning(&mut self, row: &'static Tuning) {
        let from = self.tuning().name;
        self.settings.tuning = (row.name != TUNINGS[0].name).then(|| row.name.to_owned());
        self.tune_session = None;
        self.record(Step::Tuning { from, to: row.name });
        self.commit_live_preferences();
    }

    // ---- presets: the picture, the slot, the caption ----------------------

    /// The slot name the plugin's state carries: a DAW or the rack restored
    /// it with the session, the standalone seeded it from the settings file.
    /// `None` until the first save or load — the panel belongs to no slot.
    fn stored_preset(&self) -> Option<String> {
        let params = self.params.as_ref()?;
        match params.current_preset.read() {
            Ok(name) => name.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    /// Say which slot this picture is kept under: in the plugin's state,
    /// where the host's blob will carry it, and in the draft, whose next
    /// commit mirrors it into the settings file — the standalone's own
    /// session. One statement, both roads.
    fn store_preset(&mut self, name: Option<String>) {
        if let Some(params) = &self.params {
            match params.current_preset.write() {
                Ok(mut slot) => *slot = name.clone(),
                Err(poisoned) => *poisoned.into_inner() = name.clone(),
            }
        }
        self.settings.preferences.current_preset = name;
    }

    /// The panel's whole picture, in the vocabulary a preset is written
    /// in: every setting the face owns, each at the value the face
    /// itself shows, under the id the host sees — the four it tracks
    /// (reference, window, curve, mute) and the three it does not (the
    /// face worn, the strings counted, the tuning expected). And
    /// [`Self::apply_picture`] is the same vocabulary read back. The
    /// values are the plain numbers (Hz and cents), the mute and the
    /// face at 1 or 0, so a preset stays honest across a rebuild
    /// that reorders nothing but certainly renames no ids.
    fn capture_picture(&self) -> nice_common::presets::Values {
        vec![
            ("a4_ref".to_owned(), self.shared.a4_ref()),
            (
                "in_tune_cents".to_owned(),
                self.settings.in_tune_cents.unwrap_or(IN_TUNE_CENTS as f32) as f64,
            ),
            (
                "gauge_knee_cents".to_owned(),
                self.settings.gauge_knee_cents.unwrap_or(GAUGE_KNEE_CENTS) as f64,
            ),
            (
                "mute".to_owned(),
                self.shared.muted.load(Ordering::Relaxed) as u8 as f64,
            ),
            // Which face the picture wears: the Guided dials are half
            // the face, and a picture of a Guided face that loads bare
            // is no picture of it at all.
            (
                "mode".to_owned(),
                (self.tuner_mode() == TunerMode::Strings) as u8 as f64,
            ),
            // The instrument too: a picture of a six-string face is a
            // six-string picture. Counted, never named — the dial's
            // detents are the vocabulary.
            ("strings".to_owned(), self.string_count() as f64),
            // And strung to its tuning: a position on the list, which is
            // append-only so a saved position always finds its row.
            (
                "tuning".to_owned(),
                TUNINGS
                    .iter()
                    .position(|t| t.name == self.tuning().name)
                    .unwrap_or(0) as f64,
            ),
        ]
    }

    /// Write a whole picture in one go — a load, or a preset recalled after
    /// an edit. Every setting travels the one door an operator edit uses, so
    /// the atom, the draft, the file and the host all hear it in the same
    /// act; a jump across the whole board records no undo steps, and the
    /// preferences commit once, like any other act. Ids this panel does not
    /// own it leaves alone.
    fn apply_picture(&mut self, values: &nice_common::presets::Values) {
        self.replaying = true;
        for (id, value) in values {
            if id == "strings" {
                // Not a host parameter — the instrument is this window's
                // own business — so it walks in past the door, straight
                // onto the preference. A number the dial has no detent for
                // is some other panel's business entirely, and stays that.
                let count = value.round() as u8;
                if matches!(count, 4..=8) && count as usize != self.string_count() {
                    self.settings.strings =
                        (count as usize != DEFAULT_STRINGS as usize).then_some(count);
                    // A session counted for the old string count is
                    // nobody's session for the new one.
                    self.tune_session = None;
                }
                continue;
            }
            if id == "tuning" {
                // A row of the tuning list, by position — and a position
                // the list has not grown to is another panel's business.
                if let Some(row) = TUNINGS.get(value.round() as usize)
                    && row.name != self.tuning().name
                {
                    self.settings.tuning =
                        (row.name != TUNINGS[0].name).then(|| row.name.to_owned());
                    self.tune_session = None;
                }
                continue;
            }
            if id == "mode" {
                // 1 is the Guided face, 0 the Chromatic one; any other
                // number is some other panel's vocabulary, and the face
                // stays as it was. A session started on one face is
                // nobody's session on the other.
                let worn = value.round();
                if worn == 0.0 || worn == 1.0 {
                    self.settings.tuner_mode = (worn == 1.0).then(|| "strings".to_owned());
                    self.tune_session = None;
                }
                continue;
            }
            let parameter = match id.as_str() {
                "a4_ref" => HostParameter::A4,
                "in_tune_cents" => HostParameter::InTune,
                "gauge_knee_cents" => HostParameter::GaugeCurve,
                "mute" => HostParameter::Mute,
                _ => continue,
            };
            self.write_parameter(parameter, *value as f32);
        }
        self.replaying = false;
    }

    /// What the load list's `Default` row turns out to mean here: every
    /// setting at the place this plugin was built — read off a fresh
    /// `TunerParams` rather than typed in, so the answer tracks the factory
    /// and cannot drift from it.
    fn load_default(&mut self) {
        let born = crate::TunerParams::default();
        self.apply_picture(&nice_common::presets::Values::from([
            ("a4_ref".to_owned(), born.a4_ref.value() as f64),
            (
                "in_tune_cents".to_owned(),
                born.in_tune_cents.value() as f64,
            ),
            (
                "gauge_knee_cents".to_owned(),
                born.gauge_knee_cents.value() as f64,
            ),
            ("mute".to_owned(), born.mute.value() as u8 as f64),
            // The factory's instrument is not in TunerParams — no host
            // parameter was ever carved for it — so the dial's own
            // factory constant answers here, in the same voice.
            ("strings".to_owned(), DEFAULT_STRINGS as f64),
            // And row 0 of the tuning list is the factory's stringing.
            ("tuning".to_owned(), 0.0),
            // The factory wears the bare Chromatic face — the one face
            // the tuner has always worn, and the mode row's default.
            ("mode".to_owned(), 0.0),
        ]));
    }

    /// The caption this panel would like: the slot it stands under, or the
    /// module's word for a picture that belongs to no slot. `nice-plugin`
    /// reads it back through the window state's `title_suffix` and prefixes
    /// the plugin's name — the family's rule for a caption, standalone and
    /// under a rack that knows the arrangement.
    fn caption(&self) -> String {
        self.stored_preset()
            .unwrap_or_else(|| nice_common::presets::LIVE.to_owned())
    }

    /// Say this panel's caption out loud, by leaving it where the window
    /// layer reads it: `nice-plugin` asks the window state for
    /// `title_suffix` every frame — renaming its own window in the
    /// standalone, offering the same words to a host of this family.
    fn state_caption(&self) {
        let suffix = self.caption();
        let mut title = match self.shared.window_title.lock() {
            Ok(title) => title,
            Err(poisoned) => poisoned.into_inner(),
        };
        if title.as_deref() != Some(suffix.as_str()) {
            *title = Some(suffix);
        }
    }

    /// The row the cog anchors: folder, disk, undo and redo stepping left at
    /// [`ICON_PITCH`], the cog itself one pitch from the redo — all five
    /// glyphs one equal pitch apart, glyph and pitch and target scaled
    /// together by [`icon_scale`], the family's glyph size at the minimum
    /// window and growing with the window above it.
    fn arrows(cog: [f32; 2], scale: f32) -> Pair {
        let (pitch, size) = (
            ICON_PITCH * scale,
            nice_common::fonts::TOOLBAR_ICON_SIZE * scale,
        );
        Pair {
            // Two pitches back from the cog: the redo lands exactly one
            // pitch from it, and every glyph in the row one pitch from its
            // neighbour — targets tiling edge to edge at every joint.
            at: [cog[0] - 2.0 * pitch, cog[1]],
            pitch,
            size,
            touch: 0.5 * pitch,
            ink: Ink {
                // The depth this corner's glyph is drawn at, so the arrows
                // belong to the chrome they stand in.
                z: 0.4,
                ..Default::default()
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        COLUMN_X, COUNT_DEGREES, COUNT_SILL, DESIGN_W, DIAL_CY, DIAL_REACH, DISC_PX, GRID_RULE_UP,
        LABEL_PX, POINTER_PX, SHOULDER_TEXT, TEXT_HALO, TUBE_LINE_UP, TUNINGS, WORD_PX,
        clear_tuned, detent_at, halo_gain, string_angle, string_slot, tuning_by_name,
        tuning_strings,
    };
    use super::{Dropdown, Step, TunerMode, TunerUi, setting_name};
    use super::{
        FIT_MIN, GAUGE_KNEE_OPTIONS, GAUGE_Y, GRID_STEP, HALF_WAVE, METER_HALF, METER_Y, MUTE_ROOM,
        PHOSPHOR, POLYLINE_MAX_POINTS, RING_R, ROW_REACH, WAVE_CY, WAVE_HH, WAVE_HW, a4_readout,
        cents_to_units, clip_segment_to_disc, collar_r, fmt_rate, frequency_readout, graticule,
        icon_scale, mute_word_x, name_room, polyline_chunks, tabular_glyphs, trace_scene,
        trim_zeros, visible_chains,
    };
    use crate::TunerSharedState;
    use frost::{Color, Shape};
    use nice_common::history::{Command, Direction};
    use std::sync::Arc;

    fn channel_ui() -> TunerUi {
        TunerUi::new(Arc::new(TunerSharedState::new()), Arc::from([]))
    }

    #[test]
    fn the_wave_clip_keeps_only_the_part_of_a_link_inside_the_ring() {
        // A disc of radius 10 on the origin — the ring-relative space the
        // trace is mapped into. A link spanning the disc keeps its chord:
        // both ends land exactly on the circle at y = 0, x = ±10.
        let (a, b) = clip_segment_to_disc([-20.0, 0.0], [20.0, 0.0], 10.0).unwrap();
        assert!((a[0] + 10.0).abs() < 1e-4 && a[1].abs() < 1e-4);
        assert!((b[0] - 10.0).abs() < 1e-4 && b[1].abs() < 1e-4);
        // An off-centre chord enters and leaves at the circle's own y-slices:
        // |x| = sqrt(100 − 36) = 8 at y = ±6 — here one end inside, one out.
        let (a, b) = clip_segment_to_disc([-8.0, 6.0], [20.0, 6.0], 10.0).unwrap();
        assert!((a[0] + 8.0).abs() < 1e-4);
        assert!((b[0] - 8.0).abs() < 1e-4 && (b[1] - 6.0).abs() < 1e-4);
        // Wholly inside survives untouched; wholly outside leaves nothing.
        let (a, b) = clip_segment_to_disc([-1.0, 2.0], [3.0, -2.0], 10.0).unwrap();
        assert_eq!(a, [-1.0, 2.0]);
        assert_eq!(b, [3.0, -2.0]);
        assert!(clip_segment_to_disc([20.0, 20.0], [30.0, 25.0], 10.0).is_none());
        // Grazes past the far side without entering: the line meets the
        // circle, but beyond t = 1, so the segment itself misses.
        assert!(clip_segment_to_disc([12.0, 0.0], [20.0, 0.0], 10.0).is_none());
        // A collapsed link draws no ink and is dropped, inside or not.
        assert!(clip_segment_to_disc([1.0, 1.0], [1.0, 1.0], 10.0).is_none());
    }

    /// The batched trace must draw exactly what the per-link drawing drew and
    /// no more: chains end where the aperture's circle does, and a sweep that
    /// leaves it and comes back becomes two strokes rather than one stroke with
    /// a chord across the gap it left — the difference between a clipped wave
    /// and a clipped wave with a line drawn through it.
    #[test]
    fn the_trace_is_cut_into_chains_that_never_bridge_the_aperture() {
        let r = 10.0;
        // Wholly inside: one chain, its points as they came.
        let inside = [[-5.0, 0.0], [0.0, 1.0], [5.0, 0.0]];
        assert_eq!(visible_chains(&inside, r), vec![inside.to_vec()]);
        // Entering on one side and leaving the other: the outer points are
        // pulled onto the circle, so what is left is the chord the clip keeps.
        let crossing = [
            [-20.0, 0.0],
            [-12.0, 0.0],
            [0.0, 0.0],
            [12.0, 0.0],
            [20.0, 0.0],
        ];
        let chains = visible_chains(&crossing, r);
        assert_eq!(chains.len(), 1);
        assert_eq!(chains[0].len(), 3);
        assert!((chains[0][0][0] + 10.0).abs() < 1e-4);
        assert!((chains[0][2][0] - 10.0).abs() < 1e-4);
        // Out at the top-right and back in at the bottom-right: two chains, and
        // the fourteen units between them are ink the batch must not invent.
        let around = [
            [0.0, 0.0],
            [8.0, 8.0],
            [12.0, 12.0],
            [20.0, 0.0],
            [12.0, -12.0],
            [8.0, -8.0],
            [0.0, 0.0],
        ];
        let chains = visible_chains(&around, r);
        assert_eq!(
            chains.len(),
            2,
            "the exit and the re-entry became one chain"
        );
        let a = chains[0][chains[0].len() - 1];
        let b = chains[1][0];
        let gap = ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt();
        assert!(gap > 1.0, "the chains sit {gap} apart: a bridge would show");
        for chain in &chains {
            for p in chain {
                assert!(
                    (p[0].powi(2) + p[1].powi(2)).sqrt() <= r + 1e-3,
                    "a chain point escaped the aperture: {p:?}"
                );
            }
        }
        // And a trace too short to be a line draws nothing rather than a dot.
        assert!(visible_chains(&[[0.0, 0.0]], r).is_empty());
    }

    /// The engine's point array is fixed, so a chain longer than it is drawn as
    /// several strokes. Two points are repeated at each seam — not one — which
    /// puts the seam vertex inside the next stroke, so it is drawn with that
    /// stroke's join instead of as a butt cap facing a bend.
    #[test]
    fn a_long_chain_is_cut_into_strokes_that_share_their_seams() {
        let chain: Vec<[f32; 2]> = (0..481).map(|i| [i as f32, 0.0]).collect();
        let chunks = polyline_chunks(&chain);
        assert!(
            chunks.iter().all(|c| c.len() <= POLYLINE_MAX_POINTS),
            "a stroke longer than the shader's array draws only its first points"
        );
        assert!(
            chunks.iter().all(|c| c.len() >= 2),
            "a stroke with one point in it draws nothing"
        );
        assert!(chunks.len() > 1, "481 points do not fit in one stroke");
        // The only repeats are the seams, two points each, and the chain's own
        // ends survive: the stroke stops where the clip said it stops.
        let drawn: usize = chunks.iter().map(|c| c.len()).sum();
        assert_eq!(drawn, chain.len() + 2 * (chunks.len() - 1));
        for pair in chunks.windows(2) {
            let seam = pair[0].len() - 2;
            assert_eq!(pair[0][seam], pair[1][0]);
            assert_eq!(pair[0][seam + 1], pair[1][1]);
        }
        assert_eq!(chunks[0][0], chain[0]);
        let last = chunks[chunks.len() - 1];
        assert_eq!(last[last.len() - 1], chain[chain.len() - 1]);
        // A chain that fits comes back whole; one too short to stroke, vanishes.
        assert_eq!(polyline_chunks(&[[0.0, 0.0], [1.0, 0.0]]).len(), 1);
        assert!(polyline_chunks(&[[0.0, 0.0]]).is_empty());
    }

    /// The reason the trace became strokes at all: a whole faceful of it — both
    /// sweeps, the full aperture, four phosphor passes apiece — is a couple of
    /// dozen draws. Drawn link by link, the same pixels cost ~960.
    #[test]
    fn a_whole_trace_is_a_few_dozen_draws_not_a_thousand() {
        const WHITE: Color = Color {
            r: 1.0,
            g: 1.0,
            b: 1.0,
            a: 1.0,
        };
        // One sweep across the box the trace maps into, at the design size.
        let points: Vec<[f32; 2]> = (0..481)
            .map(|i| {
                let x = i as f32 / 480.0 * 2.0 - 1.0;
                [x * WAVE_HW, (x * 6.0).sin() * WAVE_HH]
            })
            .collect();
        let chains = vec![visible_chains(&points, RING_R); 2];
        let scene = trace_scene(&chains, [WHITE, WHITE], 1.0);
        let strokes = scene.root.children.len();
        assert!(strokes > 0, "the trace became nothing at all");
        assert!(
            strokes <= 40,
            "{strokes} strokes for a whole trace: that is not batching"
        );
        for node in &scene.root.children {
            let Some(Shape::Polyline { points, .. }) = &node.shape else {
                panic!("every trace node is a polyline");
            };
            assert!(points.len() <= POLYLINE_MAX_POINTS);
        }
    }

    /// The core pass is the line this face drew before there was any glow, and
    /// every pass above it only adds air: wider, dimmer, and drawn first, so
    /// the hot core lands on top of them.
    #[test]
    fn the_phosphor_falloff_leaves_the_core_stroke_as_it_was() {
        let (core, hot) = PHOSPHOR[PHOSPHOR.len() - 1];
        assert_eq!(core, 1.5);
        assert_eq!(hot, 1.0);
        for pair in PHOSPHOR.windows(2) {
            assert!(pair[0].0 > pair[1].0, "the passes shrink inward");
            assert!(pair[0].1 < pair[1].1, "and brighten inward");
        }
        assert!(PHOSPHOR[0].1 < 0.1, "the outermost pass is air, not a band");
    }

    /// The tube is ruled like the analyser it now shares a floor with: the
    /// pronounced strokes stand one half-wave apart — the half-wave of the
    /// sweep the trace actually shows, which is always three periods across
    /// the box — so the bright columns land where the sine crosses its own
    /// middle at every note. The minors halve that, and the loudest trace the
    /// box can print stays clear of the first ruled horizontal.
    #[test]
    fn the_graticules_pronounced_strokes_measure_one_half_wave() {
        // The box is 2·WAVE_HW = 480 units and the span `Waveform::traces`
        // maps into it is three periods, so a half-wave is 80 units — exact,
        // and the same whatever note is nearest.
        assert_eq!(HALF_WAVE, 80.0);
        assert_eq!(GRID_STEP, 40.0);
        // And the rule as the mesh actually lays it, not the constant behind
        // it: the loudest trace the box can print (±WAVE_HH) stops shy of the
        // first ruled horizontal.
        let first_rule = graticule(RING_R)
            .iter()
            .filter(|((a, b), _)| (a[1] - b[1]).abs() < 1e-6)
            .map(|((a, _), _)| a[1].abs())
            .filter(|y| *y > 0.5)
            .fold(f32::MAX, f32::min);
        assert!(
            WAVE_HH < first_rule,
            "the loudest trace would touch the first horizontal rule"
        );
        let mut majors: Vec<f32> = graticule(RING_R)
            .iter()
            .filter(|(_, major)| *major)
            .filter(|((a, b), _)| (a[0] - b[0]).abs() < 1e-6)
            .map(|((a, _), _)| a[0])
            .collect();
        majors.sort_by(f32::total_cmp);
        assert_eq!(
            majors,
            vec![-HALF_WAVE, 0.0, HALF_WAVE],
            "at the design size the pronounced columns are the middle and one half-wave each way"
        );
    }

    /// The mesh cannot escape the tube because there is nothing to escape:
    /// every line is the circle's own chord, endpoints on the glass, half the
    /// circle's ordinate at its offset. And it is mid-centred — every line has
    /// its mirror, so the cross sits dead centre at every radius the squash
    /// clamps to.
    #[test]
    fn every_graticule_line_is_a_chord_that_ends_on_the_glass() {
        let r = RING_R;
        let lines = graticule(r);
        // Cross, then three steps each way on both axes: fourteen draws is a
        // ruled tube, and anything much past that is graph paper.
        assert_eq!(lines.len(), 14);
        for ((a, b), _) in &lines {
            for p in [a, b] {
                let reach = (p[0] * p[0] + p[1] * p[1]).sqrt();
                assert!(
                    (reach - r).abs() < 1e-3,
                    "an endpoint left the glass: {p:?}"
                );
            }
            assert!(
                (a[0] - b[0]).abs() < 1e-6 || (a[1] - b[1]).abs() < 1e-6,
                "not an axis line: {a:?}..{b:?}"
            );
            // The chord's law: half its length is the circle at its offset.
            let (d, half) = if (a[0] - b[0]).abs() < 1e-6 {
                (a[0], (b[1] - a[1]) / 2.0)
            } else {
                (a[1], (b[0] - a[0]) / 2.0)
            };
            assert!((half - (r * r - d * d).sqrt()).abs() < 1e-3);
        }
        let neg = |p: [f32; 2]| [-p[0], -p[1]];
        for ((a, b), major) in &lines {
            assert!(
                lines.contains(&((neg(*b), neg(*a)), *major)),
                "the mesh is not mid-centred: {a:?}..{b:?}"
            );
        }
    }

    /// A squashed window floors `fit` and clamps the radius; the mesh follows
    /// the radius it is given rather than the one it was drawn at — a tube
    /// narrower than one step keeps only the middle cross, and a radiusless
    /// one keeps nothing, the same retreat the disc and ring make in `process`
    /// where all three are gated on `ring_visible`.
    #[test]
    fn a_squashed_tube_keeps_the_cross_and_nothing_else() {
        for r in [GRID_STEP, GRID_STEP * 0.5, 20.0] {
            let lines = graticule(r);
            assert_eq!(
                lines.len(),
                2,
                "a tube of radius {r} should hold the cross alone"
            );
            assert!(
                lines.iter().all(|(_, major)| *major),
                "the cross is pronounced"
            );
            assert!(lines.iter().all(|((a, b), _)| {
                (a[0] == b[0] && a[0] == 0.0) || (a[1] == b[1] && a[1] == 0.0)
            }));
        }
        assert!(graticule(0.0).is_empty());
    }

    /// The collar stands off the glass, not on it: in a roomy window its
    /// inner edge clears the aperture by a unit, so the trace is clipped
    /// to a clean rim; a squashed window backs it down toward the glass
    /// and stops at the glass's own edge — never into the tube — while
    /// the border's margin keeps the whole stroke inside the canvas.
    #[test]
    fn the_collar_stands_off_the_glass_and_yields_to_the_border() {
        let stroke = 6.5;
        let r = std::hint::black_box(84.0);
        let roomy = collar_r(r, stroke, 200.0);
        assert!(
            roomy - stroke / 2.0 > r,
            "the stroke's inner edge stands off the glass"
        );
        // Room to the border minus the margin, give or take: as it closes
        // in, the collar backs toward the glass...
        let snug = collar_r(r, stroke, roomy + stroke / 2.0);
        assert!(snug <= roomy && snug >= r);
        // ...and a window with no room at all parks it on the glass edge,
        // never inside the aperture the wave shines through.
        let crushed = collar_r(r, stroke, 10.0);
        assert_eq!(crushed, r, "no room: the collar rides the glass edge");
        assert!(crushed - stroke / 2.0 <= r);
    }

    /// The clock's seats are ink-apart at every count. The names ride
    /// the label ring — three glyphs wide because sharp-spelled strings
    /// exist — the latched word fills the open six, and every name box
    /// is separated from the word's box on at least one axis; every
    /// adjacent pair of names keeps its hour, every box stands clear of
    /// the disc's chrome, and every needle tip stays inside the disc
    /// and out of the word. The clock names, the word reads, the needle
    /// points, and none of them share a pixel at 4, 5, 6, 7 or 8 strings.
    #[test]
    fn the_clock_seats_never_walk_over_one_another() {
        // The face's own arithmetic: tabular slots are 0.6 of the size,
        // FiraCode's caps are 0.72 of it, the needle is 3 wide, and the
        // word is three glyphs of WORD_PX at its widest.
        let r = f64::from(LABEL_PX);
        let word_y = -r;
        let word_hw = 0.6 * f64::from(WORD_PX) * 1.5;
        let word_hh = 0.72 * f64::from(WORD_PX) / 2.0;
        let disc = f64::from(DISC_PX);
        for count in [4usize, 5, 6, 7, 8] {
            // Const-fold this loop and the seats stop being computed
            // and start being definitions: black_box keeps the angles
            // live calls whose answers the test learns.
            let count = std::hint::black_box(count);
            let s = f64::from(TunerUi::dial_name_size(count));
            let name_hw = 0.6 * s * 1.5;
            let name_hh = 0.72 * s / 2.0;
            let mut prev: Option<[f64; 2]> = None;
            for i in 0..count {
                let th = f64::from(string_angle(i, count)).to_radians();
                // polar(), frost's y up: the names ride the ring and
                // the word sits south of the hub.
                let p = [r * th.cos(), r * th.sin()];
                assert!(
                    p[0].abs() > word_hw + name_hw || (p[1] - word_y).abs() > word_hh + name_hh,
                    "the {count}-string name {i} at ({}, {}) crowds the six o'clock word",
                    p[0],
                    p[1]
                );
                // The box's closest possible reach toward the hub is the
                // radius less its half-diagonal: even turned worstwise,
                // it must not lean on the disc's chrome.
                assert!(
                    r - (name_hw * name_hw + name_hh * name_hh).sqrt() >= disc + 3.0,
                    "name {i} of {count} leans on the disc"
                );
                if let Some(q) = prev {
                    assert!(
                        (p[0] - q[0]).abs() > 2.0 * name_hw || (p[1] - q[1]).abs() > 2.0 * name_hh,
                        "names {i} and {} of {count} share a pixel",
                        i - 1
                    );
                }
                prev = Some(p);
                let tip = [
                    f64::from(POINTER_PX) * th.cos(),
                    f64::from(POINTER_PX) * th.sin(),
                ];
                assert!(
                    tip[0].abs() > word_hw + 1.5 || (tip[1] - word_y).abs() > word_hh + 1.5,
                    "the needle at name {i} of {count} stabs the latched word"
                );
            }
            assert!(
                r - word_hh >= disc + 3.0,
                "the latched word leans on the disc"
            );
        }
    }

    /// The toolbar's scale law: the family's fixed pixels — a 28 px glyph
    /// with an 18 px target — are the size at the *smallest* window, the row
    /// grows with the window above it, and nothing shrinks below that floor.
    /// These are the sizes the tuner had as fixed pixels for its whole life.
    #[test]
    fn the_toolbar_is_the_family_size_at_the_smallest_window() {
        use nice_common::fonts::{TOOLBAR_ICON_SIZE, TOOLBAR_ICON_TOUCH};
        assert_eq!(FIT_MIN, 0.75, "MIN_SIZE is 480 of the 640 design units");
        assert_eq!(icon_scale(FIT_MIN), 1.0);
        assert_eq!(icon_scale(0.5), 1.0, "never below the family size");
        assert!(
            (icon_scale(1.0) - 4.0 / 3.0).abs() < 1e-6,
            "the design window grows the row a third"
        );
        let at_min = TunerUi::arrows([294.0, 0.0], icon_scale(FIT_MIN));
        assert_eq!(at_min.size, TOOLBAR_ICON_SIZE, "today's glyph is the floor");
        assert!(
            at_min.touch < TOOLBAR_ICON_TOUCH,
            "the row's targets are its own law — half its pitch, not the rack's"
        );
        let at_design = TunerUi::arrows([294.0, 0.0], icon_scale(1.0));
        for (small, large) in [
            (at_min.size, at_design.size),
            (at_min.pitch, at_design.pitch),
            (at_min.touch, at_design.touch),
        ] {
            assert!(
                (large - small * 4.0 / 3.0).abs() < 1e-4,
                "every length on the row rides one scale"
            );
        }
    }

    /// Five glyphs — folder, disk, undo, redo and the cog — stand one pitch
    /// apart, and the touch box is half a pitch, so the targets tile the
    /// whole band edge to edge: a click belongs to exactly one glyph
    /// wherever it lands, and the row reads as one dense group of window
    /// tools rather than five that wandered to the corner separately. The
    /// rack's rhythm — a glyph and a half apart, extra air before the cog —
    /// measures looser at every scale.
    #[test]
    fn the_five_glyphs_stand_one_pitch_apart() {
        use nice_common::presets::positions;
        for scale in [1.0, 4.0 / 3.0, 2.0] {
            let cog = [294.0 * scale, 0.0];
            let p = TunerUi::arrows(cog, scale);
            let [load, save] = positions(&p);
            let row = [load, save, p.at, p.redo(), cog];
            for pair in row.windows(2) {
                assert!(
                    (pair[1][0] - pair[0][0] - p.pitch).abs() < 1e-3,
                    "the corner's five glyphs should stand one equal pitch \
                     apart at scale {scale}: {:?}",
                    row.iter().map(|x| x[0]).collect::<Vec<_>>()
                );
            }
            assert!(
                (2.0 * p.touch - p.pitch).abs() < 1e-4,
                "the targets tile every joint: edge to edge, neither gap nor overlap"
            );
            assert!(
                p.pitch < 1.5 * p.size,
                "denser than the rack's rhythm of a glyph and a half"
            );
        }
    }

    /// The row scales, but it is anchored to the cog's corner at the same
    /// proportion, so it can never walk left far enough to reach the name:
    /// the name lives on the left spine, its box capped at the ring's reach
    /// — the far side of the face. Both sides of that argument grow with
    /// `fit`, and the margin stays a constant share at every size.
    #[test]
    fn the_row_never_crosses_into_the_names_lane() {
        for fit in [FIT_MIN, 1.0, 2.0, 4.0, 16.0] {
            // The corner the face actually places the cog at: the window is
            // aspect-locked, so half its width is 320·fit.
            let cog = [320.0 * fit - 26.0 * fit, 0.0];
            let p = TunerUi::arrows(cog, icon_scale(fit));
            let folder = nice_common::presets::positions(&p)[0][0]; // the row's left entry
            assert!(
                folder > 0.0,
                "at fit {fit} the folder crossed the centre into the name's lane"
            );
        }
    }

    #[test]
    fn successful_apply_returns_to_main_but_save_failure_stays_in_settings() {
        let mut ui = channel_ui();
        ui.page = super::Page::Settings;
        let next = crate::settings::Settings {
            preferences: crate::settings::TunerPreferences {
                a4_ref: Some(432.0),
                ..Default::default()
            },
            backend: Some("dummy".into()),
            ..Default::default()
        };
        ui.record_apply_save(next.clone(), Err("disk is read-only".into()));
        assert!(ui.page == super::Page::Settings);
        assert_eq!(ui.saved, crate::settings::Settings::default());
        assert!(ui.save_note.as_ref().unwrap().contains("disk is read-only"));
        ui.record_apply_save(next.clone(), Ok(()));
        assert!(ui.page == super::Page::Main);
        assert_eq!(ui.saved, next);
        assert!(!ui.audio_dirty());
        assert!(!ui.apply_dirty());
        assert!(ui.save_note.is_none());
    }

    #[test]
    fn back_and_reset_do_not_commit_drafts_and_back_restores_live_preferences() {
        let mut ui = channel_ui();
        let saved = crate::settings::Settings {
            preferences: crate::settings::TunerPreferences {
                a4_ref: Some(432.0),
                ..Default::default()
            },
            backend: Some("dummy".into()),
            ..Default::default()
        };
        ui.record_apply_save(saved.clone(), Ok(()));
        ui.page = super::Page::Settings;
        ui.reset_settings_draft();
        assert_eq!(ui.saved, saved);
        assert_eq!(ui.shared.a4_ref(), 440.0);
        ui.leave_settings();
        assert!(ui.page == super::Page::Main);
        assert_eq!(ui.settings, saved);
        assert_eq!(ui.saved, saved);
        assert_eq!(ui.shared.a4_ref(), 432.0);
    }

    #[test]
    fn apply_captures_size_changes_that_happened_while_audio_was_pending() {
        let ui = channel_ui();
        let pending = crate::settings::Settings {
            window: Some(crate::settings::WindowGeom {
                x: None,
                y: None,
                width: 640.0,
                height: 400.0,
            }),
            ..Default::default()
        };
        ui.shared
            .set_logical_size(nice_plug::editor::dpi::LogicalSize::new(900.0, 600.0));
        *ui.shared.window_pos.lock().unwrap() = Some((30, 40));
        let current = ui.with_current_window(pending).window.unwrap();
        assert_eq!((current.width, current.height), (900.0, 600.0));
        assert_eq!((current.x, current.y), (Some(30), Some(40)));
    }

    #[cfg(feature = "standalone")]
    #[test]
    fn back_waits_for_an_in_flight_apply_to_finish() {
        let mut ui = channel_ui();
        ui.page = super::Page::Settings;
        let (_reply, result) = crossbeam::channel::bounded(1);
        ui.pending_apply = Some(super::PendingAudioApply {
            result,
            settings: ui.settings.clone(),
        });
        ui.leave_settings();
        assert!(ui.page == super::Page::Settings);
        assert!(ui.pending_apply.is_some());
    }

    fn hosted_ui(
        events: std::rc::Rc<std::cell::RefCell<Vec<(crate::host_controls::HostParameter, f32)>>>,
    ) -> TunerUi {
        let mut ui = channel_ui();
        let params = Arc::new(crate::TunerParams::default());
        ui.set_params(Arc::clone(&params));
        ui.set_host_controls(crate::host_controls::HostControls::for_test(
            params,
            move |parameter, value| events.borrow_mut().push((parameter, value)),
        ));
        ui
    }

    #[test]
    fn hosted_audio_fields_are_read_only_and_report_actual_operating_conditions() {
        let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut ui = hosted_ui(events.clone());
        assert!(ui.settings_loaded);
        assert!(ui.settings.backend.is_none());
        assert_eq!(ui.value_text(Dropdown::Rate), "Unavailable");
        // The block-size rows are not greyed hosted — they are absent. The
        // host owns the block size, and the last block handed over is not a
        // setting anyone chose or can act on.
        assert!(!ui.row_visible(Dropdown::InputBuffer));
        assert!(!ui.row_visible(Dropdown::OutputBuffer));
        ui.shared.input_channels.store(2);
        ui.shared.output_channels.store(1);
        ui.shared.sample_rate_hz.store(44100.0);
        assert_eq!(ui.value_text(Dropdown::Input), "2 channels");
        assert_eq!(ui.value_text(Dropdown::Output), "1 channel");
        assert_eq!(ui.value_text(Dropdown::OutputCh), "Mono");
        assert_eq!(ui.value_text(Dropdown::OutputRate), "44100 Hz");
        for dd in [
            Dropdown::Backend,
            Dropdown::Input,
            Dropdown::InputCh,
            Dropdown::Output,
            Dropdown::OutputCh,
            Dropdown::Rate,
            Dropdown::OutputRate,
            Dropdown::InputBuffer,
            Dropdown::OutputBuffer,
        ] {
            assert!(ui.dropdown_disabled(dd));
            let before = ui.settings.clone();
            ui.pick(dd, 0);
            assert_eq!(ui.settings, before);
        }
        assert!(events.borrow().is_empty());
    }

    #[test]
    fn the_page_collects_the_settings_the_panel_owns_in_every_mode() {
        // The four settings the face reaches by pointer are rows here too —
        // and they keep answering to the operator hosted, because they are
        // the plugin's voice, not the host's wiring.
        let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut ui = hosted_ui(events.clone());
        for dd in [
            Dropdown::InTune,
            Dropdown::GaugeCurve,
            Dropdown::A4,
            Dropdown::Mute,
        ] {
            assert!(ui.row_visible(dd), "{dd:?} is absent from the page");
            assert!(!ui.dropdown_disabled(dd), "{dd:?} is greyed hosted");
        }
        // The mute row carries the truth, its default is Off, and its pick
        // walks the same parameter door every other live control uses —
        // atom, draft and host all told, in one act.
        assert_eq!(ui.current_raw(Dropdown::Mute), "0");
        assert_eq!(ui.selected_index(Dropdown::Mute), 0);
        assert_eq!(ui.value_text(Dropdown::Mute), "Off");
        ui.pick(Dropdown::Mute, 1);
        assert_eq!(ui.current_raw(Dropdown::Mute), "1");
        assert_eq!(ui.value_text(Dropdown::Mute), "Muted");
        assert!(
            events
                .borrow()
                .contains(&(crate::host_controls::HostParameter::Mute, 1.0))
        );
        // And the walk back answers too — undo silences the claim again.
        ui.apply_history(nice_common::history::Direction::Undo);
        assert_eq!(ui.current_raw(Dropdown::Mute), "0");
    }

    #[test]
    fn a_preset_picture_walks_in_and_out_through_the_operators_door() {
        let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut ui = hosted_ui(events.clone());
        use crate::host_controls::HostParameter;
        use std::sync::atomic::Ordering;
        // A picture is the face's own truth in the ids the host sees: plain
        // values, not table positions — a preset written by this build stays
        // honest across a future rebuild that reorders a list.
        ui.write_parameter(HostParameter::A4, 442.0);
        ui.write_parameter(HostParameter::InTune, 4.0);
        ui.write_parameter(HostParameter::Mute, 1.0);
        let picture = ui.capture_picture();
        let value_of = |id: &str| {
            picture
                .iter()
                .find(|(key, _)| key == id)
                .map(|(_, value)| *value)
        };
        assert_eq!(value_of("a4_ref"), Some(442.0));
        assert_eq!(value_of("in_tune_cents"), Some(4.0));
        assert_eq!(value_of("gauge_knee_cents"), Some(5.0));
        assert_eq!(value_of("mute"), Some(1.0));
        // And back: a load writes through the one door an operator edit
        // uses — the host hears every id it owns, the atoms follow, an id
        // this panel does not own stays where it is, and the whole-board
        // jump records no undo steps to walk back one setting at a time.
        events.borrow_mut().clear();
        ui.history = Default::default();
        ui.apply_picture(&vec![
            ("a4_ref".to_owned(), 432.0),
            ("mute".to_owned(), 0.0),
            ("someone_elses_param".to_owned(), 7.0),
        ]);
        assert!(events.borrow().contains(&(HostParameter::A4, 432.0)));
        assert!(events.borrow().contains(&(HostParameter::Mute, 0.0)));
        assert_eq!(
            events.borrow().len(),
            2,
            "an id this panel does not own writes nothing"
        );
        assert_eq!(ui.shared.a4_ref(), 432.0);
        assert!(!ui.shared.muted.load(Ordering::Relaxed));
        assert!(!ui.history.can_undo());
        // The instrument travels with the picture too — and it is the one
        // setting that walks past the host's door, because no host was
        // ever asked to track a string count. The dial's detents are the
        // vocabulary, so a number without one is left where it was.
        assert_eq!(
            value_of("strings"),
            Some(6.0),
            "the factory face aims at six"
        );
        ui.apply_picture(&vec![("strings".to_owned(), 8.0)]);
        assert_eq!(ui.string_count(), 8);
        assert_eq!(
            events.borrow().len(),
            2,
            "the instrument asks nothing of the host"
        );
        ui.apply_picture(&vec![("strings".to_owned(), 5.0)]);
        assert_eq!(ui.string_count(), 5, "five is a seat the dial has");
        ui.apply_picture(&vec![("strings".to_owned(), 3.0)]);
        assert_eq!(
            ui.string_count(),
            5,
            "a count the dial has no detent for stays put"
        );
        // The tuning travels with the picture too — a position on the
        // list, whose head is the factory Standard.
        assert_eq!(
            value_of("tuning"),
            Some(0.0),
            "the factory face is strung Standard"
        );
        ui.apply_picture(&vec![("tuning".to_owned(), 1.0)]);
        assert_eq!(ui.tuning().name, "Drop D");
        assert_eq!(
            events.borrow().len(),
            2,
            "the tuning asks nothing of the host either"
        );
        ui.apply_picture(&vec![("tuning".to_owned(), 999.0)]);
        assert_eq!(
            ui.tuning().name,
            "Drop D",
            "a row the list has not grown to is left alone"
        );
        // The face travels with the picture too: 1 wears the Guided
        // dials, 0 the bare Chromatic face, and a picture of a Guided
        // face that loads bare is no picture of it at all. A number
        // neither 0 nor 1 is some other panel's vocabulary.
        assert_eq!(value_of("mode"), Some(0.0), "the factory face is Chromatic");
        ui.set_mode(TunerMode::Strings);
        let guided = ui.capture_picture();
        assert_eq!(
            guided.iter().find(|(k, _)| k == "mode").map(|(_, v)| *v),
            Some(1.0),
            "a Guided face captures its face"
        );
        ui.apply_picture(&vec![("mode".to_owned(), 0.0)]);
        assert_eq!(
            ui.tuner_mode(),
            TunerMode::Chromatic,
            "and the picture dresses the face back"
        );
        ui.apply_picture(&vec![("mode".to_owned(), 7.0)]);
        assert_eq!(ui.tuner_mode(), TunerMode::Chromatic, "7 is nobody's face");
        assert_eq!(
            events.borrow().len(),
            2,
            "the face asks nothing of the host either"
        );
    }

    #[test]
    fn the_panel_wears_the_slot_it_stands_under() {
        let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut ui = hosted_ui(events);
        // Before the first save or load the picture belongs to no slot, and
        // the name row and the caption say the module's word for that.
        assert_eq!(ui.caption(), nice_common::presets::LIVE);
        ui.store_preset(Some("Open A".to_owned()));
        assert_eq!(ui.caption(), "Open A");
        assert_eq!(ui.stored_preset().as_deref(), Some("Open A"));
        // The name now stands where a reopened panel can read it back: the
        // plugin state, whose reader the host's state blob carries, and the
        // draft, whose next commit is the standalone's settings file.
        assert_eq!(
            ui.settings.preferences.current_preset.as_deref(),
            Some("Open A")
        );
        // And where the window layer reads it: `title_suffix` is the stated
        // caption, shown on the standalone's title bar and put on the
        // module's tab by a rack that knows the arrangement.
        ui.state_caption();
        assert_eq!(
            ui.shared.window_title.lock().unwrap().as_deref(),
            Some("Open A")
        );
        // The `Default` row's answer is the plugin's own factory picture —
        // read off a fresh `TunerParams`, not typed into this file, and
        // written through the same door as any other picture.
        let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut ui = hosted_ui(events.clone());
        ui.write_parameter(crate::host_controls::HostParameter::A4, 442.0);
        events.borrow_mut().clear();
        ui.load_default();
        assert_eq!(ui.shared.a4_ref(), 440.0);
        assert!(
            events
                .borrow()
                .contains(&(crate::host_controls::HostParameter::A4, 440.0))
        );
    }

    #[test]
    fn hosted_preferences_notify_the_host_and_navigation_never_saves_standalone_settings() {
        use crate::host_controls::HostParameter;
        let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut ui = hosted_ui(events.clone());
        ui.open_settings_page();
        assert!(ui.page == super::Page::Settings);
        for (dd, raw) in [
            (Dropdown::A4, "442"),
            (Dropdown::InTune, "7"),
            (Dropdown::GaugeCurve, "10"),
        ] {
            assert!(!ui.dropdown_disabled(dd));
            let index = ui
                .dropdown_rows(dd)
                .0
                .iter()
                .position(|(_, value)| value == raw)
                .unwrap();
            ui.pick(dd, index);
        }
        assert_eq!(
            *events.borrow(),
            vec![
                (HostParameter::A4, 442.0),
                (HostParameter::InTune, 7.0),
                (HostParameter::GaugeCurve, 10.0)
            ]
        );
        let saved = ui.saved.clone();
        ui.leave_settings();
        assert!(ui.page == super::Page::Main);
        assert_eq!(ui.saved, saved); // Host mode has no JSON save/commit operation.
        assert_eq!(events.borrow().len(), 3); // Closing must not undo live host edits.
        events.borrow_mut().clear();
        ui.reset_settings_draft();
        assert_eq!(
            *events.borrow(),
            vec![
                (HostParameter::A4, 440.0),
                (HostParameter::InTune, 3.0),
                (HostParameter::GaugeCurve, 5.0)
            ]
        );
    }

    #[test]
    fn mute_is_a_live_host_parameter_and_does_not_dirty_audio_settings() {
        use crate::host_controls::HostParameter;
        use std::sync::atomic::Ordering;
        let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut ui = hosted_ui(events.clone());
        let baseline = ui.saved.clone();
        ui.set_muted(true);
        assert!(ui.shared.muted.load(Ordering::Relaxed));
        assert_eq!(ui.settings.muted, Some(true));
        assert_eq!(*events.borrow(), vec![(HostParameter::Mute, 1.0)]);
        assert!(!ui.audio_dirty());
        assert_eq!(ui.saved, baseline);
        ui.set_muted(false);
        assert_eq!(events.borrow().last(), Some(&(HostParameter::Mute, 0.0)));
    }

    #[test]
    fn output_rate_picker_follows_only_the_output_device_default() {
        let mut ui = channel_ui();
        assert!(ui.dropdown_disabled(Dropdown::OutputRate));
        ui.settings.output_device = Some("Speakers".into());
        ui.output_rate_opts = vec![fmt_rate(44100.0), fmt_rate(48000.0)];
        ui.driver_rate = Some(48000.0);
        assert_eq!(ui.value_text(Dropdown::OutputRate), "—");
        ui.default_output_rate = Some(44100.0);
        assert!(!ui.dropdown_disabled(Dropdown::OutputRate));
        assert_eq!(ui.value_text(Dropdown::OutputRate), fmt_rate(44100.0));
        assert!(ui.is_default(Dropdown::OutputRate));
        let rows = ui.dropdown_rows(Dropdown::OutputRate).0;
        assert_eq!(rows.iter().filter(|(_, raw)| raw == "44100").count(), 1);
        ui.pick(Dropdown::OutputRate, 1);
        assert_eq!(ui.settings.output_sample_rate, Some(48000.0));
        assert!(ui.audio_dirty());
        assert!(!ui.is_default(Dropdown::OutputRate));
        ui.pick(Dropdown::OutputRate, 0);
        assert_eq!(ui.settings.output_sample_rate, None);
        assert!(ui.is_default(Dropdown::OutputRate));
    }

    #[test]
    fn output_channel_picker_requires_a_device_and_shows_its_default() {
        use crate::settings::OutputChannels::{Mono, Stereo};
        let mut ui = channel_ui();
        assert!(ui.dropdown_disabled(Dropdown::OutputCh));
        ui.settings.output_device = Some("Speakers".into());
        ui.output_channel_opts = vec![Mono(1), Mono(2), Stereo([1, 2])];
        ui.default_output_channels = Some(Stereo([1, 2]));
        assert!(!ui.dropdown_disabled(Dropdown::OutputCh));
        assert_eq!(ui.value_text(Dropdown::OutputCh), "1–2 (stereo)");
        assert!(ui.is_default(Dropdown::OutputCh));
        let rows = ui.dropdown_rows(Dropdown::OutputCh).0;
        assert_eq!(rows[0].1, "1,2");
        assert_eq!(rows.iter().filter(|(_, raw)| raw == "1,2").count(), 1);
        ui.pick(Dropdown::OutputCh, 2);
        assert_eq!(ui.settings.output_channels, Some(Mono(2)));
        assert!(ui.audio_dirty());
        assert!(ui.apply_dirty());
        ui.pick(Dropdown::OutputCh, 0);
        assert_eq!(ui.settings.output_channels, None);
        assert_eq!(ui.value_text(Dropdown::OutputCh), "1–2 (stereo)");
    }

    #[cfg(feature = "standalone")]
    #[test]
    fn incomplete_audio_settings_disable_apply_and_unknown_defaults_stay_unset() {
        let mut ui = channel_ui();
        // A backend this build offers, with nothing selected under it, so what
        // blocks Apply here is the missing choices and not the backend word.
        // Windows offers one backend, which is why this is a `cfg!` and not a
        // constant: `"core-audio"` is refused there, and for other reasons.
        ui.settings.backend = Some(if cfg!(windows) { "asio" } else { "core-audio" }.into());
        ui.snap = Some(crate::devices::Snapshot::default());
        assert!(ui.apply_blocker().is_some());
        assert_eq!(ui.buffer_default(Dropdown::InputBuffer), None);
        assert_eq!(ui.buffer_default(Dropdown::OutputBuffer), None);
        assert_eq!(ui.value_text(Dropdown::InputBuffer), "—");
        assert_eq!(ui.value_text(Dropdown::OutputBuffer), "—");
        // A word no platform offers: refused, in the words this platform uses
        // for a backend it cannot open.
        ui.settings.backend = Some("unsupported-backend".into());
        let blocker = ui.apply_blocker().unwrap();
        assert!(
            blocker.contains(if cfg!(windows) {
                "ASIO"
            } else {
                "not supported by the standalone application"
            }),
            "{blocker}"
        );
    }

    #[cfg(all(target_os = "linux", feature = "standalone"))]
    #[test]
    fn jack_picker_preserves_named_destinations_and_supports_optional_right_output() {
        let mut ui = channel_ui();
        ui.settings.backend = Some("jack".into());
        ui.default_in = Some("instrument:capture_1".into());
        ui.default_out = Some("interface:playback_L".into());
        ui.output_opts = vec!["interface:playback_L".into(), "interface:playback_R".into()];
        ui.output_channel_opts = vec![crate::settings::OutputChannels::Mono(1)];
        ui.applied = ui.settings.clone();
        ui.saved = ui.settings.clone();
        let (rows, _) = ui.dropdown_rows(Dropdown::OutputCh);
        assert_eq!(
            rows,
            vec![
                ("Mono (no right output)".into(), String::new()),
                ("interface:playback_R".into(), "interface:playback_R".into()),
            ]
        );
        assert!(!ui.dropdown_disabled(Dropdown::OutputCh));
        assert!(ui.dropdown_disabled(Dropdown::InputCh));
        ui.pick(Dropdown::OutputCh, 1);
        assert_eq!(
            ui.settings.jack_output_right.as_deref(),
            Some("interface:playback_R")
        );
        assert_eq!(ui.current_raw(Dropdown::OutputCh), "interface:playback_R");
        assert!(ui.audio_dirty());
        assert!(ui.apply_dirty());
        ui.pick(Dropdown::OutputCh, 0);
        assert_eq!(ui.settings.jack_output_right, None);
        assert_eq!(ui.value_text(Dropdown::OutputCh), "Mono");
        assert!(!ui.audio_dirty());
        let long = "Very long audio interface name:playback_FR";
        let label = super::clip_port(long, 26);
        assert_eq!(label.chars().count(), 26);
        assert!(label.ends_with("playback_FR"));
    }

    #[cfg(all(target_os = "linux", feature = "standalone"))]
    #[test]
    fn jack_buffer_display_follows_callbacks_instead_of_saved_or_probed_size() {
        let mut ui = channel_ui();
        ui.settings.backend = Some("jack".into());
        ui.settings.period_size = Some(1024);
        ui.settings.output_period_size = Some(1024);
        ui.applied = ui.settings.clone();
        ui.saved = ui.settings.clone();
        ui.set_buffers_linked(true);
        ui.buffer_opts = crate::devices::JACK_BUFFER_CHOICES
            .iter()
            .map(u32::to_string)
            .collect();
        ui.snap = Some(crate::devices::Snapshot {
            buffer_pref: Some(1024),
            output_buffer_pref: Some(1024),
            ..Default::default()
        });
        assert_eq!(ui.value_text(Dropdown::InputBuffer), "1024");
        for frames in [64, 48, 32] {
            ui.shared.buffer_frames.store(frames);
            for dd in [Dropdown::InputBuffer, Dropdown::OutputBuffer] {
                assert_eq!(ui.value_text(dd), frames.to_string());
                assert_eq!(ui.current_raw(dd), frames.to_string());
                assert_eq!(ui.buffer_default(dd), Some(frames));
                assert_eq!(ui.dropdown_disabled(dd), dd == Dropdown::OutputBuffer);
                assert!(ui.is_default(dd));
            }
            assert!(!ui.audio_dirty());
            assert!(!ui.apply_dirty());
        }
        let rows = ui.dropdown_rows(Dropdown::InputBuffer).0;
        let index = rows.iter().position(|(_, raw)| raw == "128").unwrap();
        ui.pick(Dropdown::InputBuffer, index);
        assert_eq!(ui.value_text(Dropdown::InputBuffer), "128");
        assert_eq!(ui.value_text(Dropdown::OutputBuffer), "128");
        assert!(ui.audio_dirty());
        ui.settings = ui.applied.clone();
        // Displaying the live answer must not rewrite the startup request.
        assert_eq!(ui.settings.period_size, Some(1024));
        ui.settings.backend = Some("alsa".into());
        assert_eq!(ui.live_jack_buffer(), None);
        assert_eq!(ui.value_text(Dropdown::InputBuffer), "1024");
        ui.settings.backend = Some("jack".into());
        ui.applied.backend = None;
        assert_eq!(ui.live_jack_buffer(), None);
    }

    #[test]
    fn linked_output_buffer_follows_input_and_cannot_be_picked() {
        let mut ui = channel_ui();
        ui.buffer_opts = vec!["64".into(), "128".into()];
        ui.output_buffer_opts = vec!["256".into()];
        ui.settings.period_size = Some(64);
        ui.settings.output_period_size = Some(256);
        ui.open_dropdown = Some(Dropdown::OutputBuffer);
        ui.set_buffers_linked(true);
        assert!(ui.dropdown_disabled(Dropdown::OutputBuffer));
        assert!(!ui.dropdown_disabled(Dropdown::InputBuffer));
        assert!(ui.open_dropdown.is_none());
        assert_eq!(ui.value_text(Dropdown::OutputBuffer), "64");
        ui.pick(Dropdown::OutputBuffer, 1);
        assert_eq!(ui.settings.output_period_size, Some(64));
        ui.pick(Dropdown::InputBuffer, 2);
        assert_eq!(ui.settings.period_size, Some(128));
        assert_eq!(ui.settings.output_period_size, Some(128));
        ui.pick(Dropdown::InputBuffer, 0);
        assert_eq!(ui.settings.period_size, None);
        assert_eq!(ui.settings.output_period_size, None);
    }

    /// One ASIO driver per process is asio-sys law: the output row carries
    /// the input driver's name, cannot be repointed, and its buffer and rate
    /// are the driver's single values.
    #[test]
    fn asio_locks_output_device_buffer_and_rate_to_the_input_driver() {
        let mut ui = channel_ui();
        ui.settings.backend = Some("asio".into());
        ui.settings.input_device = Some("FlexASIO".into());
        ui.settings.output_device = Some("FlexASIO".into());
        assert!(ui.dropdown_disabled(Dropdown::Output));
        assert!(!ui.dropdown_disabled(Dropdown::Input));
        assert_eq!(ui.value_text(Dropdown::Output), "FlexASIO");
        ui.set_buffers_linked(true);
        assert!(ui.dropdown_disabled(Dropdown::OutputBuffer));
        let before = ui.settings.output_device.clone();
        ui.pick(Dropdown::Output, 1);
        assert_eq!(
            ui.settings.output_device, before,
            "a disabled row must not change"
        );
        ui.settings.sample_rate = Some(44100.0);
        ui.settings.output_sample_rate = Some(48000.0);
        ui.set_rates_linked(true);
        assert!(ui.dropdown_disabled(Dropdown::OutputRate));
        assert_eq!(ui.settings.output_sample_rate, Some(44100.0), "one clock");
        ui.pick(Dropdown::OutputRate, 0);
        assert_eq!(ui.settings.output_sample_rate, Some(44100.0));
        ui.settings.sample_rate = Some(48000.0);
        ui.sync_linked_rates();
        assert_eq!(ui.settings.output_sample_rate, Some(48000.0));
    }

    #[test]
    fn separate_output_buffer_can_be_changed_without_changing_input() {
        let mut ui = channel_ui();
        ui.output_buffer_opts = vec!["256".into()];
        ui.settings.period_size = Some(64);
        ui.set_buffers_linked(false);
        assert!(!ui.dropdown_disabled(Dropdown::OutputBuffer));
        ui.pick(Dropdown::OutputBuffer, 1);
        assert_eq!(ui.settings.period_size, Some(64));
        assert_eq!(ui.settings.output_period_size, Some(256));
        assert!(ui.audio_dirty());
        assert!(ui.apply_dirty());
    }

    #[test]
    fn channel_dropdown_uses_device_count_without_auto_or_invented_default() {
        let mut ui = channel_ui();
        for count in [1, 2, 12] {
            ui.settings.input_channel = None;
            ui.apply_input_channels(Some(count), None);
            let (rows, default) = ui.dropdown_rows(Dropdown::InputCh);
            assert!(default.is_empty());
            assert_eq!(rows.len(), count as usize + 1);
            assert!(rows[0].1.is_empty());
            for channel in 1..=count {
                assert_eq!(rows[channel as usize].1, channel.to_string());
            }
            assert_eq!(ui.value_text(Dropdown::InputCh), "—");
            assert_eq!(ui.settings.input_channel, None);
        }
    }

    #[test]
    fn channel_choice_and_unset_round_trip_without_promoting_runtime_fallback() {
        let mut ui = channel_ui();
        ui.apply_input_channels(Some(2), None);
        ui.pick(Dropdown::InputCh, 2);
        assert_eq!(ui.settings.input_channel, Some(2));
        assert_eq!(ui.shared.input_channel.load(), 1);
        assert_eq!(ui.value_text(Dropdown::InputCh), "channel 2");
        ui.pick(Dropdown::InputCh, 0);
        assert_eq!(ui.settings.input_channel, None);
        assert_eq!(ui.value_text(Dropdown::InputCh), "—");
        assert!(ui.current_raw(Dropdown::InputCh).is_empty());
    }

    #[test]
    fn reported_channel_default_is_selected_and_stale_choices_are_cleared() {
        let mut ui = channel_ui();
        ui.apply_input_channels(Some(4), Some(3));
        assert_eq!(ui.settings.input_channel, Some(3));
        assert_eq!(ui.shared.input_channel.load(), 1);
        assert_eq!(ui.value_text(Dropdown::InputCh), "channel 3");
        let rows = ui.dropdown_rows(Dropdown::InputCh).0;
        assert_eq!(rows[0], ("3".into(), "3".into()));
        assert_eq!(rows.iter().filter(|(_, raw)| raw == "3").count(), 1);

        // Switching to a smaller device cannot leave an invalid channel
        // selected; a default outside its capabilities is invalid too.
        ui.apply_input_channels(Some(1), Some(3));
        assert_eq!(ui.settings.input_channel, None);
        assert_eq!(ui.value_text(Dropdown::InputCh), "—");
        ui.settings.input_channel = Some(0); // legacy Auto
        ui.apply_input_channels(Some(1), None);
        assert_eq!(ui.settings.input_channel, None);
    }

    /// The channel belongs to the stream, which is opened with as many input
    /// planes as the applied setting names. Picking a wider channel must
    /// therefore be APPLY's business — and APPLY must rebuild the stream —
    /// rather than silently aim the meter and the monitor at a plane that is
    /// not there, which is what a live pick did: instant silence, no error, and
    /// an APPLY that changed nothing because the draft was already stored.
    #[test]
    fn a_wider_channel_is_an_audio_change_not_a_live_parameter() {
        let mut ui = channel_ui();
        ui.apply_input_channels(Some(4), Some(1));
        ui.applied.input_channel = Some(1);
        ui.settings.input_channel = Some(1);
        ui.shared.input_channel.store(1);
        assert!(!ui.audio_dirty());
        let third = ui
            .dropdown_rows(Dropdown::InputCh)
            .0
            .iter()
            .position(|(_, raw)| *raw == "3")
            .expect("a four-port driver offers channel 3");
        ui.pick(Dropdown::InputCh, third);
        assert_eq!(ui.settings.input_channel, Some(3));
        assert_eq!(
            ui.shared.input_channel.load(),
            1,
            "the running stream still has one plane"
        );
        assert!(ui.audio_dirty(), "a wider channel needs a wider stream");
    }

    #[test]
    fn unknown_channel_count_does_not_offer_guessed_channels() {
        let mut ui = channel_ui();
        for count in [None, Some(0)] {
            ui.apply_input_channels(count, None);
            let rows = ui.dropdown_rows(Dropdown::InputCh).0;
            assert_eq!(rows.len(), 1);
            assert!(rows[0].1.is_empty());
            assert_eq!(ui.value_text(Dropdown::InputCh), "—");
        }
    }

    #[test]
    fn waveform_shows_three_periods_ending_at_the_latest_sample() {
        let mut waveform = super::Waveform::default();
        waveform.reset(48000.0);
        let samples: Vec<_> = (0..6000)
            .map(|i| (std::f64::consts::TAU * i as f64 / 100.0).sin() as f32)
            .collect();
        waveform.push(&samples);
        waveform.advance(0.016);
        assert_eq!(waveform.samples.len(), samples.len().min(waveform.limit));
        let [points, current] = waveform.traces(480.0, 301);
        assert_eq!(points.len(), 301);
        assert_eq!(points[0][0], -1.0);
        assert_eq!(points[300][0], 1.0);
        assert!((current.last().unwrap()[1] - samples[5999]).abs() < 1e-5);
        for (i, point) in points.iter().enumerate() {
            assert!((point[1] - samples[5400 + i]).abs() < 1e-5);
        }
        waveform.reset(44100.0);
        assert!(waveform.traces(440.0, 301).iter().all(Vec::is_empty));
        assert!(waveform.traces(f64::NAN, 301).iter().all(Vec::is_empty));
    }

    #[test]
    fn scope_is_phase_stable_with_irregular_frame_times_and_audio_batches() {
        let rate = 48000.0;
        let hz = pitch::freq_to_note(82.41, 440.0).nearest_freq;
        let mut scope = super::Waveform::default();
        scope.reset(rate);
        let mut index = 0usize;
        for (frames, dt) in [(6000, 0.016), (743, 0.021), (1297, 0.009), (0, 0.1)] {
            let samples: Vec<_> = (index..index + frames)
                .map(|i| (std::f64::consts::TAU * hz * i as f64 / rate).sin() as f32)
                .collect();
            index += frames;
            scope.push(&samples);
            scope.advance(dt);
            for [x, y] in scope.traces(hz, 481).into_iter().flatten() {
                let expected = (3.0 * std::f64::consts::TAU * (f64::from(x) + 1.0) / 2.0).sin();
                assert!((f64::from(y) - expected).abs() < 0.001);
            }
        }
    }

    #[test]
    fn scope_retraces_only_at_edges_and_current_trace_reaches_newest_sample() {
        let mut scope = super::Waveform::default();
        scope.reset(48000.0);
        scope.push(&(0..6000).map(|i| i as f32).collect::<Vec<_>>());
        scope.advance(0.016);
        let traces = scope.traces(480.0, 301);
        for trace in &traces {
            assert_eq!(trace.first().unwrap()[0], -1.0);
            for pair in trace.windows(2) {
                assert!(pair[1][0] > pair[0][0]);
                assert!(pair[1][1] >= pair[0][1]);
            }
        }
        assert_eq!(traces[0].last().unwrap()[0], 1.0);
        assert!(traces[1].last().unwrap()[0] < 1.0);
        assert_eq!(traces[1].last().unwrap()[1], 1.0);
    }

    #[test]
    fn forced_note_drains_waveform_without_creating_a_pitch_detector() {
        let mut ui = channel_ui();
        let (mut producer, consumer) = rtrb::RingBuffer::new(1024);
        ui.rb = Some(consumer);
        ui.note_frequency = Some(440.0);
        ui.shared.sample_rate_hz.store(48000.0);
        ui.shared.input_rms.store(0.5);
        producer.push_entire_slice(&[0.25; 512]).unwrap();
        ui.analyze();
        assert!(ui.detector.is_none());
        assert_eq!(ui.shared.freq_hz.load(), 440.0);
        assert_eq!(ui.shared.rms.load(), 0.5);
        assert_eq!(ui.waveform.samples.len(), 512);
        assert!(
            ui.shared
                .last_detection_ms
                .load(std::sync::atomic::Ordering::Relaxed)
                > 0
        );
    }

    #[test]
    fn trim_zeros_hides_padding_but_keeps_the_zero_before_the_decimal() {
        assert_eq!(trim_zeros("0055.0"), "  55.0");
        assert_eq!(trim_zeros("0005.0"), "   5.0");
        assert_eq!(trim_zeros("+00.7¢"), "+ 0.7¢");
        assert_eq!(trim_zeros("−00.0¢"), "− 0.0¢");
        assert_eq!(trim_zeros("0440.0"), " 440.0");
        assert_eq!(trim_zeros("+05.2¢"), "+ 5.2¢");
        assert_eq!(trim_zeros("0.7"), "0.7");
        assert_eq!(trim_zeros("0.0"), "0.0");
        assert_eq!(trim_zeros("440.0"), "440.0");
        for s in ["0055.0", "0440.0", "440.0", "+00.7¢", "0.7"] {
            assert_eq!(trim_zeros(s).chars().count(), s.chars().count());
        }
    }

    #[test]
    fn cents_decimal_replaces_idle_dash_at_the_same_position() {
        let idle: Vec<_> = tabular_glyphs("—", 12.0, Some('.')).collect();
        assert_eq!(idle, [('—', 0.0)]);
        for (reading, visible) in [
            ("+00.0¢", "+0.0¢"),
            ("−00.7¢", "−0.7¢"),
            ("+05.2¢", "+5.2¢"),
            ("−50.0¢", "−50.0¢"),
            ("+100.0¢", "+100.0¢"),
        ] {
            let text = trim_zeros(reading);
            let glyphs: Vec<_> = tabular_glyphs(&text, 12.0, Some('.')).collect();
            assert_eq!(
                glyphs.iter().find(|(ch, _)| *ch == '.').unwrap().1,
                idle[0].1
            );
            assert_eq!(glyphs.iter().find(|(ch, _)| *ch == '¢').unwrap().1, 24.0);
            assert_eq!(glyphs.iter().map(|(ch, _)| ch).collect::<String>(), visible);
        }
    }

    #[test]
    fn the_frequency_column_holds_every_reading_in_the_same_slots() {
        // Padded to six slots and anchored on the decimal, the unit hard
        // against the digits: every reading in the tuner's range lands
        // its digits, dot and unit in the same positions. The idle cell
        // is shorter than a reading but not shifted — centring its seven
        // slots puts its dash in the tenths slot and nails the unit to
        // the same pair of slots every reading uses. Past 10 000 Hz the
        // digits would grow a slot; the tuner's 30–2100 Hz range never
        // gets there.
        let position = |text: &str, ch| {
            tabular_glyphs(text, 12.0, Some('.'))
                .find(|(glyph, _)| *glyph == ch)
                .map(|(_, x)| x)
        };
        for (hz, visible) in [
            (0.7, "0.7"),
            (5.2, "5.2"),
            (55.0, "55.0"),
            (440.0, "440.0"),
            (1000.0, "1000.0"),
        ] {
            let text = frequency_readout(Some(hz));
            assert_eq!(text.strip_suffix("Hz").unwrap().trim(), visible);
            assert_eq!(position(&text, '.'), Some(0.0));
            assert_eq!(
                position(&text, 'H'),
                position(&frequency_readout(None), 'H')
            );
            assert_eq!(
                position(&text, 'z'),
                position(&frequency_readout(None), 'z')
            );
        }
        assert_eq!(frequency_readout(Some(82.4)), "  82.4Hz");
    }

    #[test]
    fn the_reference_column_never_stirs_whatever_the_pitch_is_set_to() {
        // `A4`, three digits, `Hz`: eight slots at every setting the parameter
        // allows (it runs 415 to 466), so centring the run of slots holds the
        // label and the unit still while the digits swap in place.
        for a4 in [415.0, 440.0, 440.5, 442.0, 466.0] {
            assert_eq!(a4_readout(a4).chars().count(), 8, "{a4}");
        }
        assert_eq!(a4_readout(440.0), "A4 440Hz");
        let offsets = |glyphs: &[(char, f32)]| glyphs.iter().map(|(_, x)| *x).collect::<Vec<_>>();
        let base: Vec<_> = tabular_glyphs(&a4_readout(440.0), 12.0, None).collect();
        let raised: Vec<_> = tabular_glyphs(&a4_readout(432.0), 12.0, None).collect();
        assert_eq!(offsets(&base), offsets(&raised));
        // Eight slots at pitch 12 reach ±42 either way of the column's
        // centre: one slot narrower than the nine-slot frequency cell
        // it once balanced, and still centred on the spine.
        assert_eq!(
            (base.first().unwrap().1, base.last().unwrap().1),
            (-42.0, 42.0),
            "centred, and no wider than the frequency column beside it"
        );
        // Spaces hold a slot without being drawn.
        assert_eq!(
            base.into_iter().map(|(ch, _)| ch).collect::<String>(),
            "A4440Hz"
        );
    }

    /// The room is the whole promise the name lives in: centred on the spine,
    /// inside the border, short of the ring — and never zero, which is what a
    /// bound measured the wrong way round would have said (the ring lies to the
    /// RIGHT of the name's centre, so the distance runs `reach - x`).
    #[test]
    fn the_names_box_is_centred_on_the_left_column_and_stops_short_of_the_ring() {
        // Design size: 72 units from the spine to the left border, so the box
        // spans -304..-160 — the border binds, the ring's reach at -154.5 does not.
        let (x, room) = name_room(640.0, 1.0);
        assert_eq!((x, room), (-232.0, 144.0));
        assert_eq!(x - room / 2.0, -304.0, "flush with the ink border");
        assert_eq!(x + room / 2.0, -160.0);
        assert!(x + room / 2.0 < -(RING_R + 12.0));
        // A panel wider than the design aspect: the ring's reach binds instead,
        // so the name never grows toward the crest.
        let (x, room) = name_room(1600.0, 1.0);
        assert_eq!((x, room), (-232.0, 155.0));
        // And the smallest window still leaves a name something to sit in.
        let (x, room) = name_room(224.0, 0.35);
        assert!(x < 0.0);
        assert!((room - 50.4).abs() < 1e-3, "{room}");
    }

    /// The meter row's promise, read the way it is drawn: the mute word's ink
    /// ENDS on the columns' reach, so the longer spelling grows inboard, toward
    /// the rail, and never out through the border. The rail's own length is a
    /// constant measured against that longer spelling, which is what keeps the
    /// instrument the same length in both states — the row's `−12`, being the
    /// middle of the widget's `−48..+24` ruler drawn symmetrically about the centre it is
    /// handed, stays on the face's centre line at any width.
    #[test]
    fn the_meter_row_ends_flush_with_the_column_above_it() {
        // Word widths are what the font reports at the moment of drawing, so
        // the test brings its own: `out` at twelve units, `muted` at eleven,
        // and the scaled ends of the range the window can be resized to.
        for (word, fit) in [(22.0, 1.0), (31.0, 1.0), (8.0, 0.35), (62.0, 2.5)] {
            let x = mute_word_x(word, fit);
            assert!(
                (x + word / 2.0 - ROW_REACH * fit).abs() < 1e-3,
                "{word} at {fit}: the word's edge is not the reach"
            );
            // The reach is inside the window's ink border — sixteen units in
            // from a 640-unit canvas — at every scale the row is drawn at.
            let border = 304.0 * fit;
            assert!(
                ROW_REACH * fit < border,
                "{word} at {fit}: the reach itself left the ink border"
            );
            assert!(
                x - word / 2.0 > METER_HALF * fit,
                "{word} at {fit}: the word leans on the rail"
            );
        }
        // The reserve is the row's whole arithmetic, and it holds exactly:
        // reach = rail + word's box.
        let (rail, reserve) = (METER_HALF, MUTE_ROOM);
        assert_eq!(rail + reserve, ROW_REACH);
    }

    /// The drum's bottom margin, in this face: four fit units between the
    /// window's lower edge and the deepest ink the canvas prints. That ink is
    /// the meter's numerals — the bar stands the house twenty-eight above the
    /// bottom border, `nice_common::meter` hangs their row the house
    /// [`nice_common::meter::NUMERALS_BELOW`] under it at every size, and a
    /// numeral sixteen units tall reaches eight more under the row it is
    /// centred on: the same foot `nice-echo`'s meter row keeps. Pinned across
    /// window sizes, as `nice-echo` pins its own — along with the two
    /// clearances the height cut could have spent instead: the air over the
    /// ring's crest, and the even spacing of the three ruled lines.
    #[test]
    fn the_canvas_ends_a_drums_margin_under_its_lowest_ink() {
        const NUMERAL_HALF_HEIGHT: f32 = 8.0;
        const CREST_MARGIN: f32 = 30.0;
        const RULE_GAP: f32 = 57.5;
        let aspect = super::DESIGN_W / super::DESIGN_H;
        for w in [super::DESIGN_W, 480.0, 1_600.0] {
            let h = w / aspect;
            let fit = (w / super::DESIGN_W).min(h / super::DESIGN_H).max(0.35);
            let feet = (METER_Y - nice_common::meter::NUMERALS_BELOW - NUMERAL_HALF_HEIGHT) * fit;
            assert!(
                (feet + h / 2.0 - 4.0 * fit).abs() < 1e-3,
                "{w} wide: {} of air under the numerals, the drum leaves {}",
                feet + h / 2.0,
                4.0 * fit
            );
            let crest = (WAVE_CY + RING_R) * fit;
            assert!(
                (h / 2.0 - crest - CREST_MARGIN * fit).abs() < 1e-3,
                "{w} wide: {} of air over the crest",
                h / 2.0 - crest
            );
            let foot = (WAVE_CY - RING_R) * fit;
            assert!(
                ((foot - GAUGE_Y * fit) - RULE_GAP * fit).abs() < 1e-3,
                "{w} wide: the ring's foot and the gauge drifted apart"
            );
            assert!(
                ((GAUGE_Y * fit - METER_Y * fit) - RULE_GAP * fit).abs() < 1e-3,
                "{w} wide: the gauge and the rail drifted apart"
            );
        }
    }

    #[test]
    fn gauge_scale_endpoints_symmetry_and_midroom() {
        // Endpoints land exactly on the gauge edges — and those edges are the
        // meter's `-48` and `24`, the two scales being drawn to one reach — at
        // EVERY selectable knee (the panel can pick any of them).
        for &knee in &GAUGE_KNEE_OPTIONS {
            assert!((cents_to_units(50.0, knee) - METER_HALF).abs() < 1e-2);
            assert!((cents_to_units(-50.0, knee) + METER_HALF).abs() < 1e-2);
            // Odd and monotone — the gauge never folds.
            let mut prev = f32::MIN;
            let mut c = -50.0f32;
            while c <= 50.0 {
                let x = cents_to_units(c, knee);
                assert!(x > prev, "monotone at {c} knee {knee}");
                assert!(
                    (cents_to_units(-c, knee) + x).abs() < 1e-2,
                    "odd at {c} knee {knee}"
                );
                prev = x;
                c += 0.5;
            }
            // The point of it all: the ±3 ¢ verdict zone is ≥ 3× its own linear
            // span at the DEFAULT knee — stated against the gauge's width
            // rather than a number, so growing the gauge cannot quietly
            // weaken it.
            if (knee - 5.0).abs() < 0.01 {
                let linear = 3.0 / 50.0 * METER_HALF;
                assert!(
                    cents_to_units(3.0, knee) >= 3.0 * linear,
                    "mid gains too little room"
                );
            }
            // …and smaller knees never shrink it.
            if knee <= 5.0 {
                assert!(cents_to_units(3.0, knee) >= cents_to_units(3.0, 5.0));
            }
            // Beyond-range input (EMA overshoot) cannot escape the gauge.
            assert!(cents_to_units(80.0, knee) <= METER_HALF + 1e-2);
        }
        // The 10 ¢ mark sits inside the gauge's midpoint at the default knee:
        // the edges really do compress. Measured against the width, not a
        // number, so the gauge growing cannot weaken the claim.
        assert!(
            cents_to_units(10.0, 5.0) < METER_HALF / 2.0,
            "edges compress too weakly"
        );
    }

    /// The row a picker shows for a value, so a test can name the value it
    /// means to pick rather than a position in a list.
    fn row(ui: &TunerUi, dd: Dropdown, raw: &str) -> usize {
        ui.dropdown_rows(dd)
            .0
            .iter()
            .position(|(_, value)| value == raw)
            .unwrap_or_else(|| panic!("the {} list has no {raw} row", setting_name(dd)))
    }

    #[test]
    fn a_step_names_the_control_and_where_it_left_it() {
        let cents = "\u{a2}";
        let a4 = Step::A4 {
            from: 440.0,
            to: 432.0,
        };
        let window = Step::InTune { from: 3.0, to: 5.0 };
        let knee = Step::GaugeCurve { from: 5.0, to: 7.0 };
        let mute_on = Step::Mute { from: 0.0, to: 1.0 };
        let mute_off = Step::Mute { from: 1.0, to: 0.0 };
        assert_eq!(a4.label(), "A4 REFERENCE 432 Hz");
        assert_eq!(window.label(), format!("IN-TUNE WINDOW 5 {cents}"));
        assert_eq!(knee.label(), format!("GAUGE CURVE 7 {cents} knee"));
        assert_eq!(mute_on.label(), "OUTPUT — MUTED");
        assert_eq!(mute_off.label(), "OUTPUT — MUTE OFF");

        // Nothing folds, because nothing travels: every one of the four is a row
        // the pointer chose, so a step belongs to no longer act and two choices
        // on one control stay two separate things to take back.
        for step in [a4, window, knee, mute_on] {
            assert_eq!(step.gesture(), None, "{} claims an act", step.label());
        }
        // And a write that left the control where it stood is no step at all.
        let slip = Step::A4 {
            from: 440.0,
            to: 440.0,
        };
        assert!(slip.is_void());
        assert!(!mute_on.is_void());
    }

    #[test]
    fn two_picks_on_one_control_are_two_steps_a_walk_returns_one_at_a_time() {
        let mut ui = channel_ui();
        let (down, up) = (row(&ui, Dropdown::A4, "432"), row(&ui, Dropdown::A4, "446"));
        ui.pick(Dropdown::A4, down);
        ui.pick(Dropdown::A4, up);
        assert_eq!(ui.shared.a4_ref(), 446.0);
        // The first step back lands on 432 and not on 440: the panel saw two
        // clicks, and undoing one of them leaves the other in place.
        ui.apply_history(Direction::Undo);
        assert_eq!(ui.shared.a4_ref(), 432.0);
        ui.apply_history(Direction::Undo);
        assert_eq!(ui.shared.a4_ref(), 440.0);
        assert!(
            !ui.history.can_undo(),
            "the panel started with nothing to take back"
        );
        ui.apply_history(Direction::Redo);
        ui.apply_history(Direction::Redo);
        assert_eq!(ui.shared.a4_ref(), 446.0);
        assert!(!ui.history.can_redo(), "and the walk ran out both ways");
    }

    #[test]
    fn a_walk_writes_the_older_value_through_the_same_host_door() {
        use crate::host_controls::HostParameter;
        let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut ui = hosted_ui(events.clone());
        let (a4, window) = (
            row(&ui, Dropdown::A4, "442"),
            row(&ui, Dropdown::InTune, "7"),
        );
        ui.pick(Dropdown::A4, a4);
        ui.pick(Dropdown::InTune, window);
        events.borrow_mut().clear();
        ui.apply_history(Direction::Undo);
        assert_eq!(*events.borrow(), vec![(HostParameter::InTune, 3.0)]);
        assert_eq!(
            ui.settings.in_tune_cents, None,
            "back to following the default"
        );
        // A walk is not an act: the record still holds the two picks and nothing
        // the walk itself wrote, so the next step back is the other click.
        ui.apply_history(Direction::Undo);
        assert_eq!(
            *events.borrow(),
            vec![(HostParameter::InTune, 3.0), (HostParameter::A4, 440.0)]
        );
        assert_eq!(ui.settings.a4_ref, None);
        assert!(!ui.history.can_undo());
        ui.apply_history(Direction::Redo);
        ui.apply_history(Direction::Redo);
        assert_eq!(ui.shared.a4_ref(), 442.0);
        assert_eq!(ui.settings.in_tune_cents, Some(7.0));
    }

    #[test]
    fn two_toggles_of_the_output_caption_are_two_steps() {
        use crate::host_controls::HostParameter;
        use std::sync::atomic::Ordering;
        let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut ui = hosted_ui(events.clone());
        ui.set_muted(true);
        ui.set_muted(false);
        events.borrow_mut().clear();
        // The last act was the second toggle, so taking it back mutes the output
        // again rather than cancelling both presses at once.
        ui.apply_history(Direction::Undo);
        assert!(ui.shared.muted.load(Ordering::Relaxed));
        assert_eq!(*events.borrow(), vec![(HostParameter::Mute, 1.0)]);
        assert_eq!(ui.settings.muted, Some(true));
    }

    #[test]
    fn a_pick_that_changed_nothing_is_no_step_and_leaves_the_redo() {
        let mut ui = channel_ui();
        let (wide, default) = (
            row(&ui, Dropdown::InTune, "7"),
            row(&ui, Dropdown::InTune, "3"),
        );
        ui.pick(Dropdown::InTune, wide);
        ui.apply_history(Direction::Undo);
        assert!(ui.history.can_redo());
        // The default row again while the control already holds that value: the
        // panel writes the number it had, which is no act — and a no-act must
        // not be allowed to eat the step the operator was still standing behind.
        ui.pick(Dropdown::InTune, default);
        assert!(ui.history.can_redo(), "a slip is not a new direction");
        assert!(!ui.history.can_undo(), "and it left no step behind");
        ui.apply_history(Direction::Redo);
        assert_eq!(ui.settings.in_tune_cents, Some(7.0));
    }

    #[test]
    fn the_arrows_stand_where_the_cogs_line_has_room() {
        // The cog scales with the panel and the pair does not, so the room on
        // that line has to hold at every size the window can be resized to: the
        // two the panel is configured with, and a big one on top.
        for (w, h) in [
            (crate::MIN_SIZE.width, crate::MIN_SIZE.height),
            (crate::DEFAULT_SIZE.width, crate::DEFAULT_SIZE.height),
            (1_600.0f32, 1_000.0),
        ] {
            let fit = (w / super::DESIGN_W).min(h / super::DESIGN_H).max(0.35);
            let s = super::icon_scale(fit);
            let cog = [w / 2.0 - 26.0 * fit, h / 2.0 - 24.0 * s];
            let arrows = TunerUi::arrows(cog, s);
            let cog_grab = arrows.touch;
            // The cog's joint is one pitch like every other: the redo's box
            // meets the cog's edge to edge, so no press can answer for both.
            assert!(
                arrows.redo()[0] + arrows.touch <= cog[0] - cog_grab + 1e-3,
                "the pair crowds the cog at {w} x {h}: the redo's box ends at {}, \
                 the cog's grab begins at {}",
                arrows.redo()[0] + arrows.touch,
                cog[0] - cog_grab
            );
            // Whole click boxes, inside the window on every side: a target that
            // hangs off an edge is a target the pointer leaves.
            assert!(
                arrows.redo()[0] + arrows.touch <= w / 2.0,
                "the redo's box leaves the right edge at {w} x {h}"
            );
            assert!(
                arrows.at[0] - arrows.touch > -w / 2.0,
                "the undo's box leaves the left edge at {w} x {h}"
            );
            assert!(
                arrows.at[1] + arrows.touch <= h / 2.0,
                "the pair's box leaves the top edge at {w} x {h}: its ceiling is {}, \
                 the edge is at {}",
                arrows.at[1] + arrows.touch,
                h / 2.0
            );
        }
    }

    // ---- string mode ------------------------------------------------------

    /// The count dial's five detents — 4 far left, 5, 6 up, 7, 8 right —
    /// answer wherever the hand asks, mirror included: a hand reaching
    /// under the centre is aiming at that side. Exact ties fall to the
    /// smaller count.
    #[test]
    fn the_count_dial_answers_where_the_hand_asks() {
        let detent = |deg: f32| {
            let r = deg.to_radians();
            detent_at(r.cos(), r.sin())
        };
        assert_eq!(detent(180.0), 4);
        assert_eq!(detent(135.0), 5);
        assert_eq!(detent(90.0), 6);
        assert_eq!(detent(45.0), 7);
        assert_eq!(detent(0.0), 8);
        assert_eq!(detent(-90.0), 6, "below the centre answers the same side");
        assert_eq!(detent(-135.0), 5);
        assert_eq!(detent(22.5), 7, "dead between 7 and 8 falls to the smaller");
        assert_eq!(detent(67.5), 6, "dead between 6 and 7 falls to the smaller");
        assert_eq!(
            detent(112.5),
            5,
            "dead between 5 and 6 falls to the smaller"
        );
        assert_eq!(
            detent(157.5),
            4,
            "dead between 4 and 5 falls to the smaller"
        );
    }

    /// The tuning list is the wild's standard set — lowered standards,
    /// the two drops, DADGAD and the open positions — with the factory
    /// six, the guitar's EADGBE from E2 up to E4, at its head: an absent
    /// name answers Standard, an unknown name answers nothing, and no two
    /// rows may share a name, or the stored name would be ambiguous.
    #[test]
    fn the_tuning_list_is_the_wilds_standard_set() {
        assert_eq!(TUNINGS[0].name, "Standard");
        assert_eq!(TUNINGS[0].six, [40, 45, 50, 55, 59, 64], "EADGBE");
        for row in TUNINGS {
            assert!(
                row.six.windows(2).all(|pair| pair[1] > pair[0]),
                "{}/{} must ascend",
                row.name,
                row.six.len()
            );
            assert_eq!(
                TUNINGS
                    .iter()
                    .filter(|other| other.name == row.name)
                    .count(),
                1,
                "two rows answer to {}",
                row.name
            );
        }
        assert_eq!(tuning_by_name(Some("Drop D")).name, "Drop D");
        assert_eq!(tuning_by_name(None).name, "Standard");
        assert_eq!(
            tuning_by_name(Some("Some Stranger's Tuning")).name,
            "Standard",
            "an unknown name is no decision at all"
        );
    }

    /// Every count derives from whichever six the operator chose, and
    /// the row says how: a guitar row's four keeps the four lowest, its
    /// five the five lowest, seven adds the seven-string's low B, eight
    /// the eight-string's low F#. A bass row derives the way basses do —
    /// four is the four middle (E1 to G2 on the standard bass), five
    /// adds the low B, seven the low F#, eight a second low string
    /// under the six's own six. And the law holds for every row, so
    /// Drop D's seven-string is that row's own six under a low B. Every
    /// count ascends: a string lower than the one below it is a warped
    /// neck, not a tuning.
    #[test]
    fn every_count_derives_from_whichever_six() {
        for row in TUNINGS {
            assert_eq!(tuning_strings(row, 6), row.six.to_vec());
            assert_eq!(tuning_strings(row, 5), row.six[..5].to_vec());
            if row.bass() {
                assert_eq!(
                    tuning_strings(row, 4),
                    row.six[1..5].to_vec(),
                    "a bass four is {}/{}'s four middle",
                    row.name,
                    row.six.len()
                );
                let seven = tuning_strings(row, 7);
                assert_eq!(seven[0], 18, "the bass seven's low F#");
                assert_eq!(&seven[1..], &row.six[..]);
                let eight = tuning_strings(row, 8);
                assert_eq!(&eight[..2], &[17, 18], "and a second low under it");
                assert_eq!(&eight[2..], &row.six[..]);
            } else {
                assert_eq!(
                    tuning_strings(row, 4),
                    row.six[..4].to_vec(),
                    "a guitar four keeps {}/{}'s four lowest",
                    row.name,
                    row.six.len()
                );
                let seven = tuning_strings(row, 7);
                assert_eq!(
                    seven[0],
                    35,
                    "the seven-string's low B, in {}/{}",
                    row.name,
                    row.six.len()
                );
                assert_eq!(&seven[1..], &row.six[..]);
                let eight = tuning_strings(row, 8);
                assert_eq!(
                    &eight[..2],
                    &[30, 35],
                    "and the eight-string's low F# under it"
                );
                assert_eq!(&eight[2..], &row.six[..]);
            }
            for count in [4usize, 5, 6, 7, 8] {
                let strings = tuning_strings(row, count);
                assert_eq!(strings.len(), count);
                assert!(
                    strings.windows(2).all(|pair| pair[1] > pair[0]),
                    "{} at {count} must ascend: {strings:?}",
                    row.name
                );
            }
        }
        // And the bass rows are the six-string bass's own: B0 to C3,
        // and Drop D's low D under the B.
        assert_eq!(
            tuning_by_name(Some("Bass Standard")).six,
            [23, 28, 33, 38, 43, 48]
        );
        assert_eq!(
            tuning_by_name(Some("Bass Drop D")).six,
            [23, 26, 33, 38, 43, 48]
        );
    }

    /// The rule's words, the guided face's tuning and the frequency all
    /// print at one size, and the size is pinned by the family's longest
    /// member: Bass Standard — thirteen tabular slots — must end on its
    /// seat's own click box and short of the design frame. The longest
    /// row stands on the worse line, the tuning's seat on the upper grid
    /// rule, nearer the ring than the rule itself; the nine-slot name
    /// keeps the rule, where the glass recedes.
    #[test]
    fn the_widest_row_fits_its_shoulder() {
        let widest = TUNINGS
            .iter()
            .map(|t| t.name.chars().count())
            .max()
            .unwrap();
        assert_eq!(widest, 13, "Bass Standard is the family's longest word");
        let name = "Chromatic".chars().count() as f32;
        assert_eq!(name, 9.0, "the face's name, at nine slots");
        assert_eq!(a4_readout(440.0).chars().count(), 8);
        let half = 0.3 * SHOULDER_TEXT * widest as f32;
        let shorter = 0.3 * SHOULDER_TEXT * name;
        assert!(half <= 78.0, "the ink ends on the seat's own click box");
        assert!(
            COLUMN_X + half <= DESIGN_W / 2.0 - 8.0,
            "and stops short of the frame"
        );
        // Both lines walk the glass: chrome (ring, collar, stroke)
        // reckoned inside eight units of RING_R, each word's box at its
        // worst point — the bottom edge, nearest the ring's centre.
        // The longest row stands on the worse line, the tuning's seat.
        let reach = RING_R + 8.0;
        let hh = 0.36 * SHOULDER_TEXT;
        let low_chord = (reach * reach - ((GRID_RULE_UP - WAVE_CY) - hh).powi(2)).sqrt();
        assert!(
            COLUMN_X - half >= low_chord + 2.0,
            "the lower seat's longest row clears the nearer glass: {} against {}",
            COLUMN_X - half,
            low_chord,
        );
        // The rule carries the nine-slot name, where the glass recedes.
        let high_chord = (reach * reach - ((TUBE_LINE_UP - WAVE_CY) - hh).powi(2)).sqrt();
        assert!(
            COLUMN_X - shorter >= high_chord + 2.0,
            "the rule's name clears the glass with room: {} against {}",
            COLUMN_X - shorter,
            high_chord,
        );
    }

    /// The dial's expected notes and the names it fans are one cached
    /// answer, spelled the way players read them: the standard six is
    /// E2 to E4, a picked row re-names the arc from its own six, and the
    /// derived counts carry the factory lows by name — the same sharp
    /// spelling the latched centre wears, so dial and centre cannot
    /// disagree about what a string is called.
    #[test]
    fn the_note_dial_fans_the_expected_names() {
        let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut ui = hosted_ui(events);
        assert_eq!(
            ui.dial_words(6).words,
            ["E2", "A2", "D3", "G3", "B3", "E4"],
            "the standard six, low to high"
        );
        ui.pick(Dropdown::Tuning, 1); // Drop D
        assert_eq!(
            ui.dial_words(6).words[0],
            "D2",
            "the arc re-names with the chosen row"
        );
        let eight = ui.dial_words(8);
        assert_eq!(
            eight.words.iter().map(String::as_str).collect::<Vec<_>>(),
            ["F#1", "B1", "D2", "A2", "D3", "G3", "B3", "E4"],
            "the extended lows keep their names under the dropped sixth"
        );
        // The bass rows carry the bass octave under the same counts:
        // four strings on Bass Standard are E1 to G2, and the six are
        // the six-string bass's own, B0 to C3.
        ui.pick(Dropdown::Tuning, 11); // Bass Standard
        assert_eq!(
            ui.dial_words(4).words,
            ["E1", "A1", "D2", "G2"],
            "the fan reads the bass octave under four"
        );
        assert_eq!(
            ui.dial_words(6).words,
            ["B0", "E1", "A1", "D2", "G2", "C3"],
            "and six is the six-string bass's own six"
        );
    }

    /// The dropdown and the dial are one story: the dial's expected
    /// notes ARE the chosen tuning's strings, frame by frame. Under Drop
    /// D the needle answers the low D and not the open E; under Standard
    /// it is the other way round.
    #[test]
    fn the_dial_expects_the_tunings_notes() {
        let drop_d = tuning_strings(tuning_by_name(Some("Drop D")), 6);
        assert_eq!(string_slot(&drop_d, 38), Some(0), "D2 is Drop D's lowest");
        assert_eq!(
            string_slot(&drop_d, 40),
            None,
            "E2 is nobody's under Drop D"
        );
        let standard = tuning_strings(tuning_by_name(None), 6);
        assert_eq!(string_slot(&standard, 40), Some(0));
        assert_eq!(string_slot(&standard, 38), None);
    }

    /// The note dial is a clock: the lowest string stands at eight
    /// o'clock (210°), the highest at four (−30°), and the strings
    /// between divide the 240° through the top — at every count. Six
    /// o'clock belongs to the latched word alone, so no seat crosses
    /// past its anchor into the open 120°; even the eight-string pitch
    /// keeps more than a full clock hour of arch between neighbours, and
    /// an odd count stands one name due north.
    #[test]
    fn the_strings_stand_clock_from_eight_to_four() {
        for count in [4usize, 5, 6, 7, 8] {
            // Const-fold this loop and the anchor angles stop being
            // computed and start being definitions: black_box keeps
            // `string_angle` a live call whose answer the test learns
            // rather than one it recites.
            let count = std::hint::black_box(count);
            assert_eq!(string_angle(0, count), 210.0, "lowest string at eight");
            assert_eq!(string_angle(count - 1, count), -30.0, "highest at four");
            for i in 1..count - 1 {
                assert!(
                    string_angle(i, count) < string_angle(i - 1, count),
                    "string {i} must sit right of its lower neighbour"
                );
                assert!(
                    string_angle(i, count) > -30.0 && string_angle(i, count) < 210.0,
                    "and every interior name inside the clock's arch"
                );
            }
            // The widest clock is the eight-string's, and even its
            // hours stand far enough apart for their boxes to keep the
            // clearance law's gap.
            let pitch = string_angle(0, count) - string_angle(1, count);
            assert!(pitch > 34.0, "the {count}-string pitch is {pitch}°");
            // Anchors mirrored about the top, and the odd count's middle
            // name standing due north: the clock is centred, not rotated.
            assert!(
                (string_angle(0, count) + string_angle(count - 1, count) - 180.0).abs() < 1e-3,
                "the clock stays centred on the top"
            );
            if count % 2 == 1 {
                assert_eq!(string_angle(count / 2, count), 90.0);
            }
        }
    }

    /// A latched note is somebody's string when — and only when — it is
    /// exactly one. A struck E#2 (MIDI 41) is nobody's: the dial's centre
    /// says so, and its needle stays home.
    #[test]
    fn only_a_struck_string_has_a_slot() {
        let six = &tuning_by_name(None).six;
        assert_eq!(string_slot(six, 40), Some(0));
        assert_eq!(string_slot(six, 64), Some(5));
        assert_eq!(string_slot(six, 41), None, "E#2 is nobody's string");
        assert_eq!(string_slot(six, 35), None, "the low B belongs to a seven");
    }

    /// A session spends its verdict on the string it stands on, in tune,
    /// and nowhere else. Nothing moves before it is asked to — no
    /// session, no verdict — and a fully cleared session keeps wearing
    /// its cleared look: that is what an in-tune instrument looks like,
    /// and the dial keeps saying so until the next double-click starts
    /// the next session.
    #[test]
    fn a_session_clears_the_string_it_stands_on() {
        let fresh = Some(vec![false; 6]);
        assert_eq!(
            clear_tuned(None, Some(0), true),
            None,
            "no session, no verdict"
        );
        assert_eq!(
            clear_tuned(fresh.clone(), None, true),
            fresh,
            "in tune under nobody's string clears nothing"
        );
        assert_eq!(
            clear_tuned(fresh.clone(), Some(2), false),
            fresh,
            "a string under someone else's window clears nothing"
        );
        assert_eq!(
            clear_tuned(fresh, Some(2), true),
            Some(vec![false, false, true, false, false, false])
        );
        let almost = Some(vec![true, true, true, true, true, false]);
        let done = clear_tuned(almost, Some(5), true);
        assert_eq!(
            done,
            Some(vec![true; 6]),
            "the last string clears like any other"
        );
        assert_eq!(
            clear_tuned(done, Some(5), false),
            Some(vec![true; 6]),
            "and nothing comes back: cleared is spent"
        );
    }

    /// Each dial claims its own label ring and no more: a click on a
    /// digit or a name answers to its dial — which detent the hand asked
    /// for is the count dial's own law — and the air between the two
    /// belongs to neither, so the face's other regions keep their clicks.
    /// The note dial's claim is the full disc out to the widest ink
    /// corner of a label box; the count dial's stops at its sill, because
    /// the cents row reports beneath it and no readout may turn the
    /// count — the knob below the sill stays the knob, all the same.
    /// Corners of the bounding square are nobody's target.
    #[test]
    fn the_dials_answer_for_their_own_rings() {
        use super::{Dial, dial_hit};
        let count_at = [-COLUMN_X, DIAL_CY];
        let note_at = [COLUMN_X, DIAL_CY];
        let door =
            |m: Option<[f32; 2]>| dial_hit(m, count_at, note_at, DIAL_REACH, DISC_PX, COUNT_SILL);
        assert_eq!(door(None), None);
        assert_eq!(
            door(Some([count_at[0] - DIAL_REACH + 1.0, count_at[1]])),
            Some(Dial::Count(4)),
            "the count dial answers out where its digits stand"
        );
        assert_eq!(
            door(Some([count_at[0], count_at[1] + LABEL_PX])),
            Some(Dial::Count(6)),
            "a click on the standing digit answers: the door reaches the numbers"
        );
        // The seats stand ON the sill's line, so the sill sits at the
        // standing digit's half cap: even the lowest ink of the 0° and
        // 180° digits answers.
        assert_eq!(
            door(Some([
                count_at[0] + LABEL_PX,
                count_at[1] - COUNT_SILL + 0.5
            ])),
            Some(Dial::Count(8)),
            "the rightmost seat answers across its whole digit"
        );
        // The cents row: dead south under the hub, six times the sill
        // deep. A report, not a control - it answers nothing.
        assert_eq!(
            door(Some([count_at[0], count_at[1] - LABEL_PX])),
            None,
            "the cents row under the dial answers nothing"
        );
        // The knob is the knob everywhere: below the sill too.
        assert_eq!(
            door(Some([count_at[0], count_at[1] - DISC_PX + 1.0])),
            Some(Dial::Count(6)),
            "the knob answers under the sill too - it is the knob"
        );
        // The widest name's outer corner — the three-ish o'clock seat's
        // box reaches 87.1 units from its hub — still stands inside the
        // door, because the hand aims at the ink it reads.
        let th = (-30.0_f32).to_radians();
        let (hw, hh) = (0.6 * 24.0 * 1.5, 0.72 * 24.0 / 2.0);
        let ink = [
            note_at[0] + LABEL_PX * th.cos() + hw,
            note_at[1] + LABEL_PX * th.sin() - hh,
        ];
        assert_eq!(
            door(Some(ink)),
            Some(Dial::Tune),
            "a click on a name's outer corner still starts the tuning"
        );
        assert_eq!(door(Some(note_at)), Some(Dial::Tune));
        // The note dial keeps its whole circle: the latched word at six,
        // same depth as the cents, answers in full — its own voice.
        assert_eq!(
            door(Some([note_at[0], note_at[1] - LABEL_PX])),
            Some(Dial::Tune),
            "the latched word answers: the note dial has no sill"
        );
        assert_eq!(
            door(Some([note_at[0], note_at[1] + DIAL_REACH + 1.0])),
            None,
            "one unit past the door's reach answers nothing"
        );
        assert_eq!(door(Some([0.0, DIAL_CY])), None);
        let corner = [count_at[0] - 75.0, count_at[1] + 75.0];
        assert!(
            door(Some(corner)).is_none(),
            "the box corner stands {} units from the hub, past the door",
            (corner[0] - count_at[0]).hypot(corner[1] - count_at[1]),
        );
    }

    /// The dials stand clear of everything they neighbour: the ring's
    /// ink, the window's sides, the gauge under them and the rail below
    /// that. The arithmetic is the drawing's own — a disc of `DISC_PX`
    /// centred at (±`COLUMN_X`, `DIAL_CY`) and every label box riding
    /// the `LABEL_PX` ring outside it, the names and latched word three
    /// glyphs wide, the count's digits one — measured, not asserted
    /// from the constants' definitions.
    #[test]
    fn the_dials_stand_clear_of_their_neighbours() {
        // Measured at runtime on purpose: folded to their constants, these
        // guards would recite the definitions' arithmetic back to
        // themselves instead of measuring what the face draws. The ink
        // model is the face's own: tabular slots 0.6 of the size, and
        // FiraCode's caps 0.72 of it.
        let (mut ring_air, mut side_air, mut gauge_air, mut rail_air) =
            (f64::MAX, f64::MAX, f64::MAX, f64::MAX);
        let mut seat = |p: [f64; 2], hw: f64, hh: f64| {
            for sx in [-hw, hw] {
                for sy in [-hh, hh] {
                    let c = [p[0] + sx, p[1] + sy];
                    // The gauge ring's ink rides RING_R about (0, WAVE_CY).
                    ring_air =
                        ring_air.min(c[0].hypot(c[1] - f64::from(WAVE_CY)) - f64::from(RING_R));
                    side_air = side_air.min(f64::from(DESIGN_W) / 2.0 - c[0].abs());
                    // The gauge's ink reaches 16 units up from its line.
                    gauge_air = gauge_air.min(c[1] - (f64::from(GAUGE_Y) + 16.0));
                    rail_air = rail_air.min(c[1] - f64::from(METER_Y));
                }
            }
        };
        let x = f64::from(COLUMN_X);
        let y = f64::from(DIAL_CY);
        let r = f64::from(LABEL_PX);
        // The discs, square-boxed: conservative over their own roundness.
        for side in [x, -x] {
            seat([side, y], f64::from(DISC_PX), f64::from(DISC_PX));
        }
        for count in [4usize, 5, 6, 7, 8] {
            let count = std::hint::black_box(count);
            let s = f64::from(TunerUi::dial_name_size(count));
            for i in 0..count {
                let th = f64::from(string_angle(i, count)).to_radians();
                seat(
                    [x + r * th.cos(), y + r * th.sin()],
                    0.6 * s * 1.5,
                    0.72 * s / 2.0,
                );
            }
            // The latched word at six — three glyphs of WORD_PX.
            seat(
                [x, y - r],
                0.6 * f64::from(WORD_PX) * 1.5,
                0.72 * f64::from(WORD_PX) / 2.0,
            );
            // And every seat the count dial could be standing on.
            for (n, deg) in COUNT_DEGREES {
                let s = if usize::from(n) == count { 30.0 } else { 22.0 };
                let th = f64::from(deg).to_radians();
                seat(
                    [-x + r * th.cos(), y + r * th.sin()],
                    0.6 * s / 2.0,
                    0.72 * s / 2.0,
                );
            }
        }
        assert!(
            ring_air >= 8.0,
            "the labels nick the ring's ink: {ring_air} units of air"
        );
        assert!(
            side_air >= 5.0,
            "the labels crowd the window's sides: {side_air}"
        );
        assert!(gauge_air >= 20.0, "the labels crowd the gauge: {gauge_air}");
        assert!(rail_air >= 40.0, "the labels crowd the rail: {rail_air}");
    }

    /// The tube's pronounced rules hold the phosphor in its bed: the
    /// trace swings to `WAVE_HH` plus the widest halo's own half, and
    /// the rules are `HALF_WAVE` out. The readouts left the rules for
    /// the calm left column, but the gap they leave still seats a
    /// numeral's height and then some — which is why the ruler was
    /// worth keeping when the words moved out.
    #[test]
    fn the_trace_swings_between_its_rules_clear_of_both() {
        let widest = PHOSPHOR.iter().map(|(width, _)| *width).fold(0.0, f32::max) / 2.0;
        let air = HALF_WAVE - (WAVE_HH + widest);
        assert!(
            air >= 30.0,
            "the rules stand {air} above the trace's widest reach: a numeral \
             would have its height and then some"
        );
    }

    /// The lit text's halo is air and it breathes. No pass
    /// reaches the phosphor's middle stroke - a numeral wears a glow,
    /// not a coat - and the widest pass grows no more than three
    /// twentieths of the size, the inner no more than half that, and
    /// grows it about each letter's own centre rather
    /// than the line's (the layout rides the core's slots). `halo_gain` wanders
    /// about one on two rates that never align, and the breath shows:
    /// deep as the old CRT's own swing - two-fifths of nominal - yet
    /// never reaching half either way. What keeps it an afterglow and
    /// not a discharge is no longer its depth but its seat: only the
    /// halo alphas ride the
    /// breath, and it never stands quite
    /// still, because light off glass never does. The core's alpha and
    /// every pixel's place are outside this law on purpose: they move
    /// for nobody.
    #[test]
    fn the_halo_is_air_and_it_breathes() {
        for (i, &(scale, alpha)) in TEXT_HALO.iter().enumerate() {
            let sill = if i == 0 { 1.15 } else { 1.075 };
            assert!(
                scale > 1.0 && scale <= sill,
                "a halo pass hugs the word: {scale} over {sill}"
            );
            assert!(
                alpha < PHOSPHOR[PHOSPHOR.len() - 2].1,
                "no text pass reaches the trace's own middle stroke: {alpha}"
            );
        }
        let mut low = f32::MAX;
        let mut high = f32::MIN;
        let mut wobble = 0.0_f32;
        let mut last = halo_gain(0.0);
        for step in 1..10_000 {
            let t = std::hint::black_box(step as f32) * 0.017;
            let gain = halo_gain(std::hint::black_box(t));
            wobble += (gain - last).abs();
            last = gain;
            low = low.min(gain);
            high = high.max(gain);
        }
        assert!(
            low > 0.5 && high < 1.5 && high - low > 0.75,
            "the breath runs deep and still stays an afterglow: {low}..{high}"
        );
        let per_frame = wobble / 9_999.0;
        assert!(
            per_frame > 0.005,
            "the breath is too steady to notice: {per_frame:.4} of nominal per frame"
        );
    }

    /// The dropdown's pick is the tuning's one door: choosing a row
    /// stores the name (Standard, the default, leaves no trace), the
    /// dial hears it through the same preference the next frame, and the
    /// host is asked nothing — no parameter of its tracks an
    /// instrument's strings. It is an act all the same: the history
    /// hears it, as the disk-door test beside this one proves.
    #[test]
    fn picking_a_tuning_moves_the_dial_and_leaves_the_default_nameless() {
        let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut ui = hosted_ui(events.clone());
        ui.tune_session = Some(vec![false; 6]);
        ui.pick(Dropdown::Tuning, 1);
        assert_eq!(ui.settings.tuning.as_deref(), Some("Drop D"));
        assert_eq!(ui.tuning().name, "Drop D");
        assert_eq!(ui.tune_session, None, "the old tuning's session retires");
        ui.pick(Dropdown::Tuning, 0);
        assert_eq!(
            ui.settings.tuning, None,
            "Standard is the default: no decision to store"
        );
        assert!(
            events.borrow().is_empty(),
            "the host is asked nothing about strings"
        );
    }

    /// The face switches its own face: the mode row's pick stores the
    /// decision (Chromatic, the default, leaves no trace), retires a
    /// session started on the other side of the door, and asks the host
    /// nothing — no parameter of its tracks which face a window wears.
    /// The act still reaches the history: the face is half the picture
    /// a preset keeps.
    #[test]
    fn the_face_switches_its_own_face() {
        let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut ui = hosted_ui(events.clone());
        assert_eq!(ui.tuner_mode(), TunerMode::Chromatic, "the factory face");
        ui.pick(Dropdown::Mode, 1);
        assert_eq!(ui.settings.tuner_mode.as_deref(), Some("strings"));
        assert_eq!(ui.tuner_mode(), TunerMode::Strings);
        ui.tune_session = Some(vec![false; 6]);
        ui.pick(Dropdown::Mode, 0);
        assert_eq!(
            ui.settings.tuner_mode, None,
            "Chromatic is the default: no decision to store"
        );
        assert_eq!(ui.tune_session, None, "the other face's session retires");
        assert!(
            events.borrow().is_empty(),
            "the host is asked nothing about faces"
        );
    }

    /// The three facts no host tracks — which face the window wears,
    /// how many strings the dial counts, which tuning the dial expects
    /// — are acts like any other: the pick, the dial click and the
    /// function key each leave one step, so a board touched only at
    /// Guided's own controls opens the disk exactly as one with a moved
    /// reference does. The undo walk takes them back one at a time,
    /// asks the host nothing on the way (none of them is its business),
    /// and the redo walk puts the whole board back.
    #[test]
    fn the_owns_three_facts_are_acts_the_disk_and_undo_hear() {
        let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut ui = hosted_ui(events.clone());
        assert!(!ui.history.can_undo(), "a board nobody touched is no work");
        ui.pick(Dropdown::Mode, 1);
        assert!(ui.history.can_undo(), "a face changed is work");
        ui.set_string_count(7);
        ui.pick(Dropdown::Tuning, 1);
        assert_eq!(
            Step::Mode {
                from: TunerMode::Chromatic,
                to: TunerMode::Strings
            }
            .label(),
            "MODE Guided"
        );
        assert_eq!(Step::Count { from: 6, to: 7 }.label(), "STRINGS 7");
        assert_eq!(
            Step::Tuning {
                from: "Standard",
                to: "Drop D"
            }
            .label(),
            "TUNING Drop D"
        );
        events.borrow_mut().clear();
        ui.apply_history(Direction::Undo);
        assert_eq!(
            ui.tuning().name,
            "Standard",
            "the stringing steps back first"
        );
        ui.apply_history(Direction::Undo);
        assert_eq!(ui.string_count(), 6, "then the instrument");
        ui.apply_history(Direction::Undo);
        assert_eq!(ui.tuner_mode(), TunerMode::Chromatic, "then the face");
        assert!(
            !ui.history.can_undo(),
            "and the board started with nothing to take back"
        );
        assert!(
            events.borrow().is_empty(),
            "not one step back asked anything of the host"
        );
        ui.apply_history(Direction::Redo);
        ui.apply_history(Direction::Redo);
        ui.apply_history(Direction::Redo);
        assert_eq!(ui.tuner_mode(), TunerMode::Strings);
        assert_eq!(ui.string_count(), 7);
        assert_eq!(ui.tuning().name, "Drop D");
        // A slip the walk leaves nothing to walk: re-picking the row the
        // board already holds changes nothing and records no step.
        let before = ui.history.can_redo();
        ui.pick(Dropdown::Mode, 1);
        assert_eq!(ui.history.can_redo(), before, "a no-act eats no redo");
    }
}
