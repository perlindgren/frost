//! The allpass chain, the modulator that walks it, the feedback wire, and the
//! four stage counts the selector offers.
//!
//! A phaser is a standing waveform as surely as a wah is: identical
//! first-order allpass sections — each a source-follower stage with its
//! own cutoff — cascaded, and the output summed with the dry signal. An
//! allpass moves phase and leaves magnitude alone, so nothing is ever
//! cut; cancellation happens only where the phase-shifted copy rejoins
//! the original, and a notch appears exactly where the stages have
//! together turned an odd multiple of half a cycle around. Their
//! arithmetic is exact: one section's phase runs from 0° at DC to −180°
//! at Nyquist, passing −90° at its cutoff frequency (see [`allpass_a`]),
//! so a chain of `n` runs from 0° to −180·n° and crosses every odd
//! multiple of −180° once each — `n`/2 notches, which is why the
//! selector's four positions make one, two, three and five of them. That
//! is not a compromise of the model; it is what the model *is*, and it is
//! what the hardware measures.
//!
//! Where the notches land follows from the same sentence. A single
//! section's phase is −2·atan(g/t) at the warped frequency g = tan(π f
//! /fs), with t = tan(π f_c /fs): the chain of `n` equal sections
//! cancels where `n`·2·atan(g/t) is an odd multiple of π, which makes
//! the notches exactly tan(π/(2n), 3π/(2n), …) times `t` — for four
//! stages, tan 22.5° ≈ 0.414 and tan 67.5° ≈ 2.414, on the warped scale
//! that keeps the statement true at every sample rate. Two stages have
//! one notch, exactly at the stage frequency, and that single hole
//! sailing through the mids is what "thinner and more liquid" is made
//! of; ten have five, and their upper holes bunch up against Nyquist.
//!
//! **What the selector does, and what it stopped doing.** This panel used
//! to offer five named settings — SCRIPT 90, SCRIPT 45, BLOCK 90, BLOCK
//! 45, SIGNATURE 90 — which was two switches' worth of wiring wearing a
//! pedal's name. The names are gone. The selector now says what it always
//! physically chose, how many sections the output is summed after, and the
//! feedback resistor is a switch of its own beside it. Those two axes were
//! the entire difference between the five rows, and the models the rows
//! were chasing arrive from here as presets over these two numbers — the
//! route `DECISIONS.md` §9 records, with what a saved session loses in the
//! move.
//!
//! The angle a position prints — 45° at two stages, 90° at four, 135° at
//! six, 225° at ten — is [`angle_deg`], and it is this family's *naming*
//! arithmetic rather than a measurement: 45° per notch, which for the even
//! chains on offer is 22.5° per section, extrapolated from the two names
//! the crate shipped with ('45 was its two-stage position and '90 its
//! four-stage one). Nothing on the board turns through that angle. The
//! physical one a section reaches at its chain's first cancellation is
//! 180°/`n` — 90°, 45°, 30°, 18° — and it *falls* as sections are added,
//! the opposite way round. The tests assert both, so the label cannot be
//! mistaken for the physics later. Six and ten sections likewise go past
//! anything this family's hardware was wired as: four was the circuit, and
//! the wider taps are an extension the model offers and no pedal did.
//!
//! The sweep's ends are the published consensus of the static analyses — a
//! labelled guess, since no box ever stated one — and one rail serves every
//! position, because no analysis gives any wiring a different range. Every
//! number the switch and the selector move slews to its new place, so a
//! flip is a walk, never a click. Feedback cannot move a cancellation:
//! where the chain's phase says odd multiples of −180°, the output still
//! sums toward silence — but it partly fills those holes and blooms the
//! band around them, which is exactly what a whoosh is made of. Whether it
//! blooms or fills at the stage frequency itself follows from the stage
//! count, and [`Phase::process_mono`]'s tests hold the closed form for
//! every position. Everything here is fixed-size and allocation-free so
//! the audio thread stays clean under `nice-plug`'s `assert_process_allocs`.

/// The span the filter coefficients are recomputed over. A host block is
/// chopped into these, so the coefficient refresh rate — and with it the
/// resolution of both automation and the sweep — never depends on how
/// large a block the host happens to hand us.
pub const BLOCK: usize = 64;

/// The number of allpass sections the chain can be told to run: ten, the
/// longest of the four taps the selector offers. Every section always runs
/// whatever the position says, so moving the tap never meets stale memory,
/// and a walk from two sections to ten passes through every section it
/// passes on the way. Four is what the famous circuit had; six and ten are
/// the model reaching past it, which the header says out loud.
pub const MAX_STAGES: usize = 10;

/// The taps the selector offers, in selector order: how many of the chain's
/// sections the output is summed after. Two and four are the two this family
/// shipped under names — the '45's "two of the four stages bypassed" and the
/// '90's whole chain — and six and ten extend the same switch past the
/// hardware. Every count is even, which is what makes [`angle_deg`] a whole
/// number of degrees and [`notch_count`] exact.
pub const STAGES: [usize; 4] = [2, 4, 6, 10];

/// The position the plugin opens on: the four-section chain, the wiring the
/// family is known by, with the feedback switch open as the script-era board
/// ran.
pub const DEFAULT_STAGE_INDEX: usize = 1;

/// The most cancellations any position can put in the band — the ten-section
/// chain's five. The editor's notch ticks and the shared cells are sized by
/// it, and a query past a chain's own [`notch_count`] answers `0.0`.
pub const MAX_NOTCHES: usize = MAX_STAGES / 2;

/// The ratio the feedback switch closes the loop with when it says ON, and
/// `0.0` when it says OFF. Published analyses give the resistor (22–24 K) and
/// not its digital equivalent, so this number is taste, not measurement, and
/// `TODO.md` keeps the debt. One sample of delay at a ratio under 1 makes the
/// loop stable by the same argument as [`allpass_a`]'s coefficient: the
/// allpasses hand back what they are given, so the loop can never grow.
pub const FEEDBACK_RATIO: f32 = 0.25;

/// The sweep's bottom: the stage frequency at the modulator's foot. The consensus
/// resistor and capacitor values put the notches' rest position near 58 Hz,
/// which this rail's bottom brackets — and nobody ever published the rail's
/// ends, so `DECISIONS.md` §3 owns the pair as a labelled guess.
pub const SWEEP_LO_HZ: f32 = 100.0;

/// ...and its top, the least published number in the crate: "the top short of
/// an air band". One rail serves every stage count because no analysis gives
/// any wiring of this circuit a different range.
pub const SWEEP_HI_HZ: f32 = 1_600.0;

/// How fast a selector or switch move walks the tap, the feedback and the
/// sweep to their new places, in seconds. The same 20 ms the wah gives its
/// treadle: below the speed of a hand on a toggle, far above one audio
/// block, so the toggle never prints a click through the changes it
/// causes.
const SLEW: f32 = 0.020;

/// How fast the mixer follows its target, in seconds, and how fast the
/// trim does — the same constant the wah spends on both. Quicker than
/// the sweep: a level that lags the dry signal by tens of milliseconds
/// is its own audible artifact.
const GAIN_SLEW: f32 = 0.010;

// What a position is made of used to be a table row, and the row carried a
// name, a sweep and a trim. All three are gone on purpose: the sweep is one
// rail for every position ([`SWEEP_LO_HZ`], [`SWEEP_HI_HZ`]), the trim was
// 0 dB in all five rows and now lives with the player's OUT knob alone, and
// the two things a position actually chooses are its stage count — read out of
// [`STAGES`] by [`stages_of`] — and whether the feedback wire is closed, read
// by [`feedback_ratio`]. A SCRIPT / BLOCK / EVH model is a pair of those two
// numbers, which is exactly why they are parameters now and not rows: a preset
// can name a pair, and a host can automate either half.

/// How many notches a stage count puts inside one sweep of the band: the
/// chain's phase covers `stages`·180°, and an odd multiple of 180° cancels.
/// Two sections: one. Four: two. Six: three. Ten: five.
///
/// `stages / 2` and not `div_ceil`: in an odd chain the last odd multiple
/// lands exactly on Nyquist, where `tan` leaves no frequency to name, so the
/// count floors. Every count the selector offers is even, where the two
/// spellings agree — the distinction is here for whatever the list grows
/// next, because the free [`notch_hz`] guards its index on exactly this.
pub const fn notch_count(stages: usize) -> usize {
    stages / 2
}

/// The angle a stage count is labelled with: 45° per notch, which for these
/// even chains is 22.5° per section — 45° at two, 90° at four, 135° at six,
/// 225° at ten.
///
/// **This is a name, not a reading.** It is the arithmetic behind the two
/// labels this crate shipped with ('45 was two sections, '90 was four)
/// carried up the switch. No section turns through this angle: the phase one
/// section reaches at its chain's first cancellation is `180° / stages`,
/// which *falls* as sections are added — 90°, 45°, 30°, 18°. The test
/// `the_labelled_angle_is_not_the_physical_one` keeps the two apart.
pub const fn angle_deg(stages: usize) -> u32 {
    45 * notch_count(stages) as u32
}

/// The selector value's table position: the nearest tap by index. A drag
/// through the middle of the range steps through the taps, and the slews
/// inside [`Phase`] walk every dependent number to each one — which is what
/// a selector, as opposed to a morph pedal, should sound like at its detents.
///
/// Total by construction: the value is clamped before it is rounded, so a
/// host's absurd 99 is the last tap and a hand-typed −7 the first. A NaN
/// loses both comparisons, survives the clamp, and lands on the first tap
/// through `as usize` rather than as a panic.
pub fn stage_index(value: f32) -> usize {
    let last = (STAGES.len() - 1) as f32;
    value.clamp(0.0, last).round() as usize
}

/// The stage count a selector value names: rounded, clamped, and total for
/// exactly the reason [`stage_index`] is.
pub fn stages_of(value: f32) -> usize {
    STAGES[stage_index(value)]
}

/// What walks the rail: the shape of the modulator's one cycle.
///
/// **The sine is this model's choice, not a verified reading of the hardware.**
/// The owner's correction — that the circuit family drives its ganged JFET gates
/// from a *triangle*, a capacitor charged and discharged, so the real sweep has a
/// constant velocity and reverses instantly at each end while a sine arrives at
/// each end stopped dead — is on the record, and so is the fact that nobody here
/// re-read a schematic to confirm it, nor measured the hardware's ramp in any
/// way. Same two turnarounds, opposite manners of reaching them. `DECISIONS.md`
/// §10 keeps the whole of that, including what is unknown.
///
/// The two shapes here are built to agree on *where* the extremes fall — crest
/// at a quarter of the cycle, bottom at three quarters, mid-travel and climbing
/// at the top of it — so choosing one moves the sweep's velocity profile and
/// nothing else. That is deliberate: it keeps a frozen sweep, and every closed
/// form measured on one, identical between the shapes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LfoShape {
    /// `(1 + sin φ) / 2`, the curve this plugin sounded like before the shape
    /// was a parameter.
    Sine,
    /// The same travel at constant velocity, which is what an integrator fed by
    /// a square wave produces.
    Triangle,
}

impl LfoShape {
    /// The positions' names, in parameter order: index 0 is the curve that was
    /// here first, so the plugin's default is its own lowest position. One list
    /// for the host's parameter labels and the panel's plates, so a switch cannot
    /// offer a position in one and not the other.
    pub const LABELS: [&'static str; 2] = ["SINE", "TRIANGLE"];

    /// The parameter integer this shape sits at.
    pub const fn index(self) -> i32 {
        match self {
            LfoShape::Sine => 0,
            LfoShape::Triangle => 1,
        }
    }

    /// The shape a parameter integer names, total the way [`stage_index`] is:
    /// anything outside the two positions reads an end rather than failing, so a
    /// hand-edited settings file or a host's stray 7 reaches a real curve.
    pub const fn from_index(index: i32) -> LfoShape {
        if index <= 0 {
            LfoShape::Sine
        } else {
            LfoShape::Triangle
        }
    }
}

/// How a normalized modulator position maps onto the rail between its two ends.
///
/// The two differ in what the sweep spends its travel doing. Logarithmic travel
/// moves equal *ratios* in equal steps, so on a 100 Hz–1.6 kHz rail — four
/// octaves — the notches crawl through the bass and rush across the upper
/// mids. Linear travel moves equal *hertz* in equal steps, which is what the
/// JFET's own physics points at: a channel resistance of
/// `R ≈ 1/[k(V_p − V_gs)]` makes `f_c = 1/(2πRC)` proportional to gate voltage,
/// so a triangle on the gate is a triangle in hertz. A derivation from a device
/// model, not a measurement of any pedal — §10 keeps that limit, and the rail's
/// own ends are a guess (§3), so neither law has anything to be checked against.
///
/// The honest way to state the difference is as *travel*, not time: measured
/// against the rail's own middle, its geometric mean, the log law is symmetric
/// about it and spends exactly half its travel above, while the linear law
/// spends `(f_hi − √(f_lo·f_hi)) / (f_hi − f_lo)` — four fifths on this rail, and
/// the number the panel's tooltip speaks. Time follows travel exactly under the
/// triangle and only roughly under the sine, which is why the crate says travel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SweepLaw {
    /// Equal ratios in equal steps — the travel this plugin shipped with.
    Log,
    /// Equal hertz in equal steps — the travel a JFET's physics implies, and a
    /// derivation nobody here has measured (§10).
    Linear,
}

impl SweepLaw {
    /// The positions' names, in parameter order, lowest first — the one list
    /// behind both the host's labels and the panel's plates.
    pub const LABELS: [&'static str; 2] = ["LOG", "LINEAR"];

    /// The parameter integer this law sits at.
    pub const fn index(self) -> i32 {
        match self {
            SweepLaw::Log => 0,
            SweepLaw::Linear => 1,
        }
    }

    /// The law a parameter integer names, total for the same reason
    /// [`LfoShape::from_index`] is.
    pub const fn from_index(index: i32) -> SweepLaw {
        if index <= 0 {
            SweepLaw::Log
        } else {
            SweepLaw::Linear
        }
    }
}

/// The ratio the feedback switch's two positions mean. A closed switch is
/// [`FEEDBACK_RATIO`]; an open one is `0.0`, which leaves the sample loop bit
/// identical to the chain that ran before the switch existed.
pub fn feedback_ratio(on: bool) -> f32 {
    if on { FEEDBACK_RATIO } else { 0.0 }
}

/// The stage frequency at a normalized modulator position, on the logarithmic
/// scale: equal swings of the position move equal *ratios*, so the notches
/// travel a musically even distance instead of a fixed number of hertz.
///
/// **That is a choice, and not a fidelity claim.** The hardware is nearer the
/// other law — [`SweepLaw::Linear`] explains why, and [`sweep_hz_at`] is the
/// dispatch — and the rail's ends are themselves a guess (§3), so neither law
/// can be checked against a measured sweep today. Both are parameters now, and
/// `DECISIONS.md` §10 owns the difference. The endpoints are guarded the way the
/// wah guards its sweep, because a hand-edited settings file is a user error,
/// not a license to take the logarithm of zero.
pub fn sweep_hz(t: f32, lo_hz: f32, hi_hz: f32) -> f32 {
    let lo = lo_hz.clamp(10.0, 20_000.0);
    let hi = hi_hz.clamp(lo, 22_000.0);
    let t = t.clamp(0.0, 1.0);
    (lo.ln() + (hi / lo).ln() * t).exp()
}

/// The modulator's normalized position, 0..1, for a phase in radians.
///
/// Both shapes start mid-travel and climbing at `phase = 0` and put their crest
/// at π/2 and their bottom at 3π/2, so the sweep's extremes stay where every
/// test and every readout expects them and only the velocity between them
/// changes. The triangle is written as three linear pieces rather than as a
/// transform of the sine because the pieces *are* the point: a constant slope,
/// and a corner at each end.
pub fn lfo_position(shape: LfoShape, phase: f32) -> f32 {
    match shape {
        LfoShape::Sine => (1.0 + phase.sin()) * 0.5,
        LfoShape::Triangle => {
            let u = (phase / (2.0 * std::f32::consts::PI)).rem_euclid(1.0);
            if u < 0.25 {
                0.5 + 2.0 * u
            } else if u < 0.75 {
                1.5 - 2.0 * u
            } else {
                2.0 * u - 1.5
            }
        }
    }
}

/// The stage frequency a position names under a law, between two ends. The
/// guards are [`sweep_hz`]'s, repeated on the linear arm so a hand-edited
/// settings file meets a clamp there too rather than a negative frequency.
pub fn sweep_hz_at(law: SweepLaw, t: f32, lo_hz: f32, hi_hz: f32) -> f32 {
    match law {
        SweepLaw::Log => sweep_hz(t, lo_hz, hi_hz),
        SweepLaw::Linear => {
            let lo = lo_hz.clamp(10.0, 20_000.0);
            let hi = hi_hz.clamp(lo, 22_000.0);
            lo + (hi - lo) * t.clamp(0.0, 1.0)
        }
    }
}

/// The two modulator shapes, crossfaded. `mix` 0 is a pure [`LfoShape::Sine`]
/// and 1 a pure [`LfoShape::Triangle`]; between them the position walks from one
/// curve to the other, which is what makes the shape a parameter rather than a
/// click. The endpoints short-circuit so a settled plugin computes the plain
/// [`lfo_position`] result bit for bit and only the walk pays for the extra
/// terms.
fn blend_position(mix: f32, phase: f32) -> f32 {
    if mix <= 0.0 {
        return lfo_position(LfoShape::Sine, phase);
    }
    if mix >= 1.0 {
        return lfo_position(LfoShape::Triangle, phase);
    }
    let sine = lfo_position(LfoShape::Sine, phase);
    let triangle = lfo_position(LfoShape::Triangle, phase);
    sine + (triangle - sine) * mix
}

/// The allpass coefficient for a section with its −90° crossing at `fc`.
/// With `g = tan(π f / fs)` as the warped frequency coordinate, the
/// section `H = (a + z⁻¹) / (1 + a z⁻¹)` has phase −2·atan(g / t), where
/// `t = tan(π fc / fs)`: 0° at DC, exactly −90° at `f = fc`, −180° at
/// Nyquist — the digital mirror of the analog allpass the hardware
/// built, with the sign the summing amp wants. And `t > 0` puts `a`
/// strictly inside the unit circle for every finite `t`: `a → −1` only
/// as `fc → 0` and `a → +1` only at Nyquist, so every section here is
/// stable, always, for any frequency the parameters can name.
fn allpass_a(fc: f32, rate: f32) -> f32 {
    let t = (std::f32::consts::PI * fc / rate).tan();
    (t - 1.0) / (t + 1.0)
}

/// A cancellation frequency from the stage frequency and the stage
/// count: section phase −2·atan(g/t), chain −2·n·atan(g/t), cancellation
/// where that is an odd multiple of π — so section `notch` sits at
/// ψ = (2·notch + 1)·π / (2n) and `g = t·tan ψ`, warped back to hertz.
/// Below Nyquist the warp is what keeps the ratios honest at 8 kHz
/// sample rates as well as 192.
pub fn notch_hz(fc: f32, notch: usize, stages: usize, rate: f32) -> f32 {
    debug_assert!(notch < notch_count(stages));
    let psi = (2 * notch + 1) as f32 * std::f32::consts::PI / (2 * stages) as f32;
    let t = (std::f32::consts::PI * fc / rate).tan();
    (t * psi.tan()).atan() * rate / std::f32::consts::PI
}

/// One parameter set as the audio thread sees it: plain values, read
/// fresh from the [`nice_plug::prelude::Params`] every block. A struct,
/// so the filter asks for its whole control state at the top of each
/// block and nothing inside the sample loop touches an atomic.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Controls {
    /// The sweep rate in hertz, as the speed knob is labeled.
    pub speed: f32,
    /// The stage selector as a float, 0 .. 3, read by [`stages_of`] — a float
    /// rather than an integer because that is how a host automates a selector,
    /// and the morph between taps mid-automation is the plugin's own promise.
    pub mode: f32,
    /// The feedback switch: closed (ON) or open (OFF). Two positions, and the
    /// filter slews between them, so a host that writes it in one block still
    /// gets a walk rather than a click.
    pub feedback: bool,
    /// What walks the rail — a sine or the hardware's triangle. Discrete, and
    /// crossfaded on the same slew as the tap for the same reason
    /// [`Controls::feedback`] is: both change the frequency this block runs at,
    /// so a step in either would be a step in the output.
    pub shape: LfoShape,
    /// How the position maps onto the rail — equal ratios or equal hertz.
    /// Discrete, and blended geometrically between the two.
    pub law: SweepLaw,
    /// How deep the notches cut, 0 dry .. 1 the summer's own half.
    pub depth: f32,
    /// The dry/wet blend after the phaser, 0 dry .. 1 wet.
    pub mix: f32,
    /// The output trim in decibels.
    pub gain_db: f32,
}

impl Default for Controls {
    fn default() -> Self {
        // The four-section tap, the wire open, the sine on the logarithmic
        // rail — the two new axes sit at the end of the list that this plugin
        // has always sounded like, so a default instance is bit-identical to
        // the one that shipped before they existed.
        Self {
            speed: 0.5,
            mode: DEFAULT_STAGE_INDEX as f32,
            feedback: false,
            shape: LfoShape::Sine,
            law: SweepLaw::Log,
            depth: 1.0,
            mix: 1.0,
            gain_db: 0.0,
        }
    }
}

/// One allpass's memory: the input and output a sample back, and per
/// section that is the whole of it — which is why four of them were
/// cheap and the hardware could afford them. Ten is what the longest tap
/// this plugin offers costs, and an allpass is two multiply-accumulates.
#[derive(Clone, Copy, Default)]
struct Allpass {
    x1: f32,
    y1: f32,
}

impl Allpass {
    /// `y[n] = a·x[n] + x[n−1] − a·y[n−1]`, two multiply-accumulates of
    /// actual work. The coefficient arrives every sample because it is
    /// being crossfaded, not because the section wants advice.
    fn process(&mut self, a: f32, x: f32) -> f32 {
        let y = a * x + self.x1 - a * self.y1;
        self.x1 = x;
        self.y1 = y;
        y
    }
}

/// The phaser itself: ten allpasses, one shared modulator, and the smoothed state
/// that carries between blocks.
pub struct Phase {
    rate: f32,
    /// The LFO's phase in radians, wrapped to `0..2π` every block. Phase,
    /// not time: a speed change continues the sweep from where it stands
    /// instead of snapping the modulator to a new clock, which is the whole
    /// difference between a tempo change and a thump.
    phase: f32,
    /// The last block's sweep position, 0..1, and the stage frequency it
    /// ran at — the editor's needle and readout.
    lfo: f32,
    center: f32,
    /// The sweep's ends, held in logarithms and mid-slew. Every position
    /// shares one rail today ([`SWEEP_LO_HZ`]–[`SWEEP_HI_HZ`], `DECISIONS.md`
    /// §3), so these sit on the constants; the slew is kept because a preset
    /// that ever wants its own ends needs a target changed and nothing else,
    /// and because on the log scale a ratio slews as musically as a frequency
    /// does.
    ln_lo: f32,
    ln_hi: f32,
    /// The stage tap, held as a continuous count — 2.0 on the first position,
    /// 10.0 on the last, and between two positions the output is the two tap
    /// points crossfaded. Every section always runs, so the tap is the only
    /// thing the selector moves, and this is what keeps that walk silent.
    stages: f32,
    /// The mixer and trim states, likewise mid-slew.
    depth: f32,
    mix: f32,
    gain_db: f32,
    /// The feedback ratio mid-slew — the switch wires the resistor in or out
    /// over the same 20 ms the tap walks — and the one-sample memory the loop
    /// closes through: the network's wet output as of the previous sample.
    feedback: f32,
    fb_bus: f32,
    /// The two curve choices, mid-walk: 0 is the first position of each axis
    /// (sine, logarithmic) and 1 the second (triangle, linear). They are held as
    /// blends rather than read as enums because both change the frequency this
    /// block runs at, and a frequency that steps is a click. `new` seeds them
    /// from the controls, so a phaser built at its defaults computes the plain
    /// curves and pays nothing for a possibility it is not using.
    shape_mix: f32,
    law_mix: f32,
    /// The allpass coefficient as the last block left it — the blend's
    /// start. One number for all the sections, because the hardware's
    /// ganged capacitor kept their cutoffs equal, and the notch
    /// arithmetic needs them that way.
    previous: f32,
    /// The linear gain the last block ended on, blended to likewise.
    previous_gain: f32,
    /// ...and the same for the four numbers a selector or switch move walks:
    /// the tap, the wire, and the summer's two weights. A slew may advance once
    /// a block — that is what a block is for — but a *step* once a block is
    /// what a click is made of, so each of these is interpolated across the
    /// block from where the last one left it, exactly as the coefficient and
    /// the gain already were. `a_move_between_positions_arrives_without_a_click`
    /// is the witness that this is not decoration: the widest move the panel
    /// offers steps by a tenth of full scale per sample without it.
    previous_stages: f32,
    previous_feedback: f32,
    previous_depth: f32,
    previous_mix: f32,
    stages_mem: [Allpass; MAX_STAGES],
}

impl Phase {
    /// A phaser ready for `rate`, parked at the controls it is handed so
    /// that activation — or a sample-rate change — begins where the
    /// last block left the sweep, not with a slew from wherever the
    /// defaults sat.
    pub fn new(rate: f32, controls: &Controls) -> Self {
        let mut phase = Self {
            rate: rate.max(1.0),
            phase: 0.0,
            lfo: 0.5,
            center: 0.0,
            ln_lo: SWEEP_LO_HZ.max(10.0).ln(),
            ln_hi: SWEEP_HI_HZ.max(10.0).ln(),
            stages: stages_of(controls.mode) as f32,
            depth: controls.depth,
            mix: controls.mix,
            gain_db: controls.gain_db,
            feedback: feedback_ratio(controls.feedback),
            fb_bus: 0.0,
            shape_mix: controls.shape.index() as f32,
            law_mix: controls.law.index() as f32,
            previous: 0.0,
            previous_gain: 1.0,
            // Every walked number starts where the controls say it stands, so
            // the first block interpolates from the state to itself — a fresh
            // phaser opens at its position rather than sweeping up to it.
            previous_stages: stages_of(controls.mode) as f32,
            previous_feedback: feedback_ratio(controls.feedback),
            previous_depth: controls.depth,
            previous_mix: controls.mix,
            stages_mem: [Allpass::default(); MAX_STAGES],
        };
        // Which coefficient, and at what gain, is `set_rate`'s question.
        phase.set_rate(rate);
        phase
    }

    /// Re-derive every sample-rate-dependent constant. The coefficient is
    /// recomputed from where the sweep and the slews already stand, so a
    /// rate change that happens live crossfades through the blend like
    /// any other recalculation.
    pub fn set_rate(&mut self, rate: f32) {
        self.rate = rate.max(1.0);
        let fc = self.center_at(self.lfo);
        self.center = fc;
        self.previous = allpass_a(fc, self.rate);
        self.previous_gain = db_to_gain(self.gain_db);
    }

    /// Silence's memory: the stored samples, but not the sweep — a reset
    /// should still keep walking from where the modulator stands rather than
    /// restart it under the player's feet. The feedback bus empties with
    /// the rest: whatever the ring was mid-flight, the reset says it
    /// never was.
    pub fn reset(&mut self) {
        self.stages_mem = [Allpass::default(); MAX_STAGES];
        self.fb_bus = 0.0;
    }

    /// Where the modulator stood for the last block, 0..1 — the editor's
    /// needle, the same number the sweep ran on.
    pub fn lfo_position(&self) -> f32 {
        self.lfo
    }

    /// The stage frequency the last block ran at. The editor draws the
    /// notches from this, because this is the thread that knows the
    /// sample rate.
    pub fn center_hz(&self) -> f32 {
        self.center
    }

    /// Where the `index`th notch sits at the sweep's current standing:
    /// the exact [`notch_hz`] at whole stage counts, and mid-move —
    /// when the tap crossfade leaves a fractional count — the same
    /// arithmetic on the fraction, which tracks the hole's travel as the
    /// crossfade walks it. A notch that the chain no longer reaches
    /// answers `0.0`, and the editor skips its tick: walking down to the
    /// two-section position, a chain's upper notches genuinely leave
    /// through the roof rather than blinking out.
    ///
    /// Total over the whole range the editor can ask about: the publisher
    /// queries every one of the [`MAX_NOTCHES`] cells each block whatever
    /// the position says, and the exact free function guards its index
    /// precisely because this method is the total one in front of it.
    pub fn notch_hz(&self, index: usize) -> f32 {
        let whole = self.stages.round();
        if (self.stages - whole).abs() < 1e-3 {
            // The same sentinel the fractional branch gives for a notch
            // past the chain's reach — which at a settled two-section
            // position is the whole of notches one to four's family.
            if index >= notch_count(whole as usize) {
                0.0
            } else {
                notch_hz(self.center, index, whole as usize, self.rate)
            }
        } else {
            let psi = (2.0 * index as f32 + 1.0) * std::f32::consts::PI / (2.0 * self.stages);
            if psi >= std::f32::consts::FRAC_PI_2 {
                0.0
            } else {
                let t = (std::f32::consts::PI * self.center / self.rate).tan();
                (t * psi.tan()).atan() * self.rate / std::f32::consts::PI
            }
        }
    }

    /// Run one block — up to [`BLOCK`] samples, in and out separate
    /// buffers; the caller copies through if the host asked for in-place.
    /// One circuit board, one ganged capacitor bank, one signal path:
    /// this is the only voice the machine has.
    pub fn process_mono(&mut self, controls: &Controls, input: &[f32], output: &mut [f32]) {
        let n = input.len().min(output.len()).min(BLOCK);
        let target = self.begin_block(controls, n);
        let previous = self.previous;
        let gain_target = db_to_gain(self.gain_db);
        let gain_from = self.previous_gain;
        // The four numbers a selector or switch move walks, from where the last
        // block left them to where this block's slew has brought them. The slew
        // is allowed to advance once a block; the *value* is not allowed to
        // step once a block, so each is interpolated across the block exactly
        // as the coefficient and the gain have always been. Without this the
        // widest move the panel offers prints a tenth of full scale per sample
        // at the block's first edge — measured, not guessed.
        let stages = (self.previous_stages, self.stages);
        let feedback = (self.previous_feedback, self.feedback);
        let depth = (self.previous_depth, self.depth);
        let mix = (self.previous_mix, self.mix);
        let mut fb_bus = self.fb_bus;
        for (i, out) in output[..n].iter_mut().enumerate() {
            let u = (i as f32 + 1.0) / n as f32;
            let a = previous + (target - previous) * u;
            let walked = |(from, to): (f32, f32)| from + (to - from) * u;
            let stages = walked(stages);
            let feedback = walked(feedback);
            let half_depth = walked(depth) * 0.5;
            let wet = walked(mix);
            let dry = 1.0 - wet;
            let x = input[i];
            // The feedback wire, in the one place it can sit without
            // touching either invariant below: the network's wet output,
            // a sample old, joins the input. The switch closes this loop
            // inside the wet path when it says ON, through
            // [`FEEDBACK_RATIO`]; OFF is a `0.0` here and leaves the
            // arithmetic bit-identical to the open chain.
            let mut w = x + feedback * fb_bus;
            for stage in self.stages_mem.iter_mut() {
                w = stage.process(a, w);
            }
            let tap = self.tapped(stages);
            fb_bus = tap;
            // The hardware's summer: dry and chain at equal weight, a
            // half each. Depth is that weighting's travel from
            // dry-only — `d = 0` is silence's share for the wet side —
            // so the notch bottoms land exactly on the circuit's own
            // cancellation at `d = 1`, and `d = 0` is the dry signal
            // bit for bit.
            let ph = x * (1.0 - half_depth) + tap * half_depth;
            *out = (x * dry + ph * wet) * (gain_from + (gain_target - gain_from) * u);
        }
        self.fb_bus = fb_bus;
        self.end_block(target, gain_target);
    }

    /// The wet signal at a continuous stage tap: every section has
    /// already run this sample, and a section's `y1` *is* its output for
    /// the sample just processed — so the tap is pure arithmetic over the
    /// sections' results. `stages` 2.0 reads after the second section,
    /// 10.0 after the tenth, and 3.5 mid-move is the honest crossfade
    /// between neighbours, which is what keeps a selector that changes
    /// the tap silent.
    fn tapped(&self, stages: f32) -> f32 {
        let below = (stages as usize).clamp(1, MAX_STAGES);
        let frac = stages - below as f32;
        // `y1` of section k is that section's output for the sample just
        // processed.
        let at = |k: usize| self.stages_mem[k - 1].y1;
        if frac <= 0.0 || below >= MAX_STAGES {
            at(below)
        } else {
            at(below) * (1.0 - frac) + at(below + 1) * frac
        }
    }

    /// The block's shared advance — the slews, the held controls for the
    /// rate handler, the modulator's walk, and the coefficient the blend will
    /// arrive at. The sweep reads ahead by a block rather than per
    /// sample; sixty-four samples at any rate a DAW runs is below the
    /// grain of a sweep nobody could mistake for fast anyway.
    fn begin_block(&mut self, controls: &Controls, n: usize) -> f32 {
        let n = (n.max(1)) as f32;
        let slew = 1.0 - (-n / (self.rate.max(1.0) * SLEW)).exp();
        self.ln_lo += (SWEEP_LO_HZ.max(10.0).ln() - self.ln_lo) * slew;
        self.ln_hi += (SWEEP_HI_HZ.max(10.0).ln() - self.ln_hi) * slew;
        self.stages += (stages_of(controls.mode) as f32 - self.stages) * slew;
        // The feedback switch wires the resistor in and out on the same walk
        // as the tap, so a flip rings up over the 20 ms — exactly the sound of
        // a hand finding the toggle mid-song, and the reason the switch is a
        // slewed parameter rather than a branch in the sample loop.
        self.feedback += (feedback_ratio(controls.feedback) - self.feedback) * slew;
        // The two curve axes walk on the same slew as the tap and the wire.
        // Either one, taken literally, changes the frequency this block runs at
        // — the shape by moving the position for a given phase, the law by
        // remapping the whole rail — so both are blended rather than switched,
        // and [`Phase::center_at`] and [`blend_position`] settle exactly on their
        // endpoints so nothing is paid once a walk is over.
        self.shape_mix += (controls.shape.index() as f32 - self.shape_mix) * slew;
        self.law_mix += (controls.law.index() as f32 - self.law_mix) * slew;
        let gain_slew = 1.0 - (-n / (self.rate.max(1.0) * GAIN_SLEW)).exp();
        self.depth += (controls.depth - self.depth) * gain_slew;
        self.mix += (controls.mix - self.mix) * gain_slew;
        self.gain_db += (controls.gain_db - self.gain_db) * gain_slew;
        // The modulator walks. `speed = 0` is the frozen sweep the tests lean
        // on and the one thing the parameter's floor — 0.05 Hz, so the
        // effect is never mistaken for stopped — politely refuses.
        let advance = 2.0 * std::f32::consts::PI * controls.speed.max(0.0) * n / self.rate;
        self.phase = (self.phase + advance) % (2.0 * std::f32::consts::PI);
        let t = blend_position(self.shape_mix, self.phase);
        self.lfo = t;
        self.center = self.center_at(t);
        allpass_a(self.center, self.rate)
    }

    fn end_block(&mut self, target: f32, gain: f32) {
        self.previous = target;
        self.previous_gain = gain;
        // The four walked numbers, likewise: what this block interpolated *to*
        // is what the next one interpolates *from*, which is the whole of the
        // continuity.
        self.previous_stages = self.stages;
        self.previous_feedback = self.feedback;
        self.previous_depth = self.depth;
        self.previous_mix = self.mix;
    }

    /// The stage frequency for a modulator position, through the slews: the
    /// walk between the rail's ends, mid-slew included, under wherever the
    /// law's blend has got to.
    ///
    /// The logarithmic arm is [`sweep_hz`] on the slewed ends, called directly
    /// and not recomputed, so a plugin settled on its default law arrives at
    /// exactly the frequencies it always arrived at. The linear arm is
    /// [`sweep_hz_at`]'s. Between them the two candidate frequencies are
    /// interpolated in the logarithm — a ratio's worth of travel, positive by
    /// construction, which is the same reason the rail itself is held in
    /// logarithms.
    fn center_at(&self, t: f32) -> f32 {
        let lo = self.ln_lo.exp().clamp(10.0, 20_000.0);
        let hi = self.ln_hi.exp().clamp(lo, 22_000.0);
        if self.law_mix <= 0.0 {
            return sweep_hz(t, lo, hi);
        }
        let linear = sweep_hz_at(SweepLaw::Linear, t, lo, hi);
        if self.law_mix >= 1.0 {
            return linear;
        }
        let log = sweep_hz(t, lo, hi).ln();
        (log + (linear.ln() - log) * self.law_mix).exp()
    }
}

/// Decibels to a linear multiplier, with the trim's own floor: the slew
/// passing through exact zero would invert phase for a sample on its way
/// down, which is a click with extra steps.
fn db_to_gain(db: f32) -> f32 {
    10.0f32.powf(db.max(-144.0) / 20.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: f32 = 48_000.0;

    /// The board as it ships: the four-section tap, the switch open, a frozen
    /// sweep for the tone probes, the summer's own depth and mix, no trim of
    /// the player's.
    fn stock() -> Controls {
        Controls {
            speed: 0.0,
            ..Controls::default()
        }
    }

    /// A position named by what the player selects — how many sections the
    /// output is summed after, and where the feedback switch stands — rather
    /// than by an index into a table that no longer exists. The mechanism
    /// tests therefore survive whatever the selector's order and labels end up
    /// being, which is the reason they were written against the table before.
    fn position(stages: usize, feedback: bool) -> Controls {
        Controls {
            mode: STAGES
                .iter()
                .position(|one| *one == stages)
                .unwrap_or_else(|| {
                    panic!("{stages} sections is not a position the selector offers")
                }) as f32,
            feedback,
            ..stock()
        }
    }

    /// The mid-rail stage frequency: what a frozen sweep runs at `t = 0.5`, and
    /// the frequency every notch ratio below is measured against.
    fn mid_fc() -> f32 {
        sweep_hz(0.5, SWEEP_LO_HZ, SWEEP_HI_HZ)
    }

    /// Run the phaser over `seconds` of a signal, returning the whole
    /// output — the tests settle by discarding a prefix, the way a
    /// listener does.
    fn run(controls: &Controls, seconds: f32, mut signal: impl FnMut(usize) -> f32) -> Vec<f32> {
        let mut phaser = Phase::new(RATE, controls);
        let total = (RATE * seconds) as usize;
        let mut out = vec![0.0; total];
        let mut block_in = [0.0; BLOCK];
        let mut block_out = [0.0; BLOCK];
        let mut start = 0;
        while start < total {
            let n = BLOCK.min(total - start);
            for (i, sample) in block_in[..n].iter_mut().enumerate() {
                *sample = signal(start + i);
            }
            phaser.process_mono(controls, &block_in[..n], &mut block_out[..n]);
            out[start..start + n].copy_from_slice(&block_out[..n]);
            start += n;
        }
        out
    }

    /// The amplitude of `probe_hz` in a window of samples, one bin of a
    /// DFT. The whole test suite asks one question of the phaser — how
    /// loud does a pure tone come out — and this is that question made
    /// exact.
    fn amplitude(x: &[f32], probe_hz: f32) -> f32 {
        let w = 2.0 * std::f32::consts::PI * probe_hz / RATE;
        let cw = 2.0 * w.cos();
        let (mut s1, mut s2) = (0.0f32, 0.0f32);
        for &sample in x {
            let s0 = sample + cw * s1 - s2;
            s2 = s1;
            s1 = s0;
        }
        let n = x.len() as f32;
        // A window of a whole number of periods leaves the cross terms at
        // zero and the estimate exact; off-integer, the leakage is bounded
        // by the Dirichlet kernel, which at these probe-over-rate ratios is
        // far below every tolerance below.
        let real = s1 - s2 * w.cos();
        let imag = s2 * w.sin();
        2.0 * real.hypot(imag) / n
    }

    /// The frozen-sweep gain at a frequency: with `speed = 0` there is
    /// nothing to settle except the slews and the coefficient blend, and
    /// a half second is a dozen lifetimes of both.
    fn gain_at(controls: &Controls, probe_hz: f32) -> f32 {
        let signal = run(controls, 0.5, |i| {
            (2.0 * std::f32::consts::PI * probe_hz * i as f32 / RATE).sin()
        });
        amplitude(&signal[(RATE as usize / 4)..], probe_hz)
    }

    #[test]
    fn the_sweep_is_exponential_between_its_ends() {
        let (lo, hi) = (100.0, 6_400.0);
        assert!((sweep_hz(0.0, lo, hi) - lo).abs() < 1e-3);
        assert!((sweep_hz(1.0, lo, hi) - hi).abs() < 1e-2);
        let middle = sweep_hz(0.5, lo, hi);
        // The geometric mean, because the scale is the ratio, not the step.
        assert!((middle - (lo * hi).sqrt()).abs() < 0.1);
        // Off the ends the sine simply stops: automation beyond the
        // parameter range moves nothing.
        assert!((sweep_hz(-2.0, lo, hi) - lo).abs() < 1e-3);
        assert!((sweep_hz(9.0, lo, hi) - hi).abs() < 1e-2);
        // And the guard rail: a bottom above the top parks at the bottom.
        assert!((sweep_hz(0.62, 2_000.0, 500.0) - 2_000.0).abs() < 1e-3);
    }

    #[test]
    fn the_positions_are_two_four_six_and_ten_sections_and_the_default_is_four() {
        // The selector's whole promise in one line, because the panel's
        // captions, the filter's tap and these tests' `position` helper all
        // read this one list. Every count even — which is what makes the
        // labelled angle a whole number of degrees and the notch count exact —
        // and none past the chain the filter actually runs.
        assert_eq!(STAGES, [2, 4, 6, 10]);
        for stages in STAGES {
            assert_eq!(stages % 2, 0, "{stages} sections is not an even chain");
            assert!(stages <= MAX_STAGES, "{stages} exceeds the chain");
            assert!(notch_count(stages) <= MAX_NOTCHES);
        }
        assert_eq!(stages_of(DEFAULT_STAGE_INDEX as f32), 4);
        assert_eq!(Controls::default().mode, DEFAULT_STAGE_INDEX as f32);
        assert!(!Controls::default().feedback, "the switch ships open");
        // The two numbers the panel prints beside each other.
        assert_eq!(STAGES.map(angle_deg), [45, 90, 135, 225]);
    }

    #[test]
    fn the_selector_names_a_position_for_anything_a_host_can_send() {
        // `stage_index` is total because a host's cursor is: automation can
        // hand any f32, including the absurd, and the answer must be a real
        // position rather than a panic or an unwrap.
        assert_eq!(stage_index(-7.0), 0);
        assert_eq!(stage_index(99.0), STAGES.len() - 1);
        assert_eq!(stages_of(-7.0), 2);
        assert_eq!(stages_of(99.0), 10);
        // A NaN loses both comparisons in the clamp, survives it, and lands on
        // the first position through `as usize` — the promise `DECISIONS.md` §7
        // made of the old selector, kept by the new one.
        assert_eq!(stage_index(f32::NAN), 0);
        assert_eq!(stages_of(f32::NAN), 2);
        // Rounding, not truncating: 1.6 is the third position, not the second.
        assert_eq!(stages_of(1.6), 6);
        assert_eq!(stages_of(1.4), 4);
        // And every position the parameter can carry is reachable.
        for (index, stages) in STAGES.iter().enumerate() {
            assert_eq!(stages_of(index as f32), *stages);
        }
    }

    #[test]
    fn the_labelled_angle_is_not_the_physical_one() {
        // The panel prints [`angle_deg`], and this is the line that keeps the
        // label from being mistaken for a measurement. The label is 45° per
        // notch — 45°, 90°, 135°, 225° — while the phase one section actually
        // reaches at its chain's first cancellation is 180°/`n`, which falls as
        // sections are added. Both are asserted here so that whoever reads the
        // number beside the notch count can see they answer different
        // questions.
        for (stages, labelled) in STAGES.iter().zip([45, 90, 135, 225]) {
            assert_eq!(angle_deg(*stages), labelled);
            assert_eq!(angle_deg(*stages), 45 * notch_count(*stages) as u32);
            let physical = 180.0 / *stages as f32;
            assert!(
                (physical - angle_deg(*stages) as f32).abs() > 1.0,
                "{stages}: {physical}° and {}° must not be confused",
                angle_deg(*stages)
            );
        }
        // The physical angle falls monotonically while the label rises. One of
        // them is a name.
        let physical: Vec<f32> = STAGES.iter().map(|s| 180.0 / *s as f32).collect();
        assert_eq!(physical, vec![90.0, 45.0, 30.0, 18.0]);
    }

    #[test]
    fn every_position_cancels_exactly_where_the_arithmetic_says() {
        // One test for all four positions, where the crate used to need two:
        // `n` sections cover `n`·180° of chain phase and so hold `n`/2 holes,
        // each at tan((2k+1)·π/(2n)) of the stage frequency on the warped
        // scale. Every one is probed with a pure tone and found silent, with
        // the switch open — the wire would partly fill the holes it cannot
        // move, which is the next test's business.
        let fc = mid_fc();
        for stages in STAGES {
            let controls = position(stages, false);
            assert_eq!(notch_count(stages), stages / 2);
            for index in 0..notch_count(stages) {
                let notch = notch_hz(fc, index, stages, RATE);
                assert!(notch > 0.0, "{stages}: notch {index} has no frequency");
                let g = gain_at(&controls, notch);
                assert!(
                    g < 0.01,
                    "{stages} sections, notch {index} at {notch:.0} Hz: gain {g}"
                );
            }
            // And the notch the chain does not reach is reported absent — the
            // sentinel the editor's ticks are drawn from.
            let phaser = Phase::new(RATE, &controls);
            assert_eq!(phaser.notch_hz(notch_count(stages)), 0.0);
        }
    }

    #[test]
    fn the_notch_ratios_are_the_tangents_the_chain_promises() {
        // The same arithmetic checked on the warped scale itself rather than by
        // listening: divide each cancellation's warped frequency by the stage
        // frequency's and the answer is tan((2k+1)·π/(2n)) exactly — for four
        // sections the tan 22.5° ≈ 0.414 and tan 67.5° ≈ 2.414 the analog
        // analysis quotes, for ten the five ratios that bunch toward Nyquist.
        let fc = mid_fc();
        let tan_of = |f: f32| (std::f32::consts::PI * f / RATE).tan();
        for stages in STAGES {
            for index in 0..notch_count(stages) {
                let psi = (2 * index + 1) as f32 * std::f32::consts::PI / (2 * stages) as f32;
                let ratio = tan_of(notch_hz(fc, index, stages, RATE)) / tan_of(fc);
                assert!(
                    (ratio - psi.tan()).abs() < 1e-3,
                    "{stages} sections, notch {index}: ratio {ratio}, tan {psi} is {}",
                    psi.tan()
                );
            }
        }
    }

    #[test]
    fn every_position_walks_the_same_rail() {
        // `DECISIONS.md` §3's rule, now that the rail is a constant rather than
        // a column of a table: no position of this circuit gets its own sweep,
        // because the trimmer and pot are shared hardware whatever the tap. A
        // position that could move the rail would be inventing hardware.
        for stages in STAGES {
            for feedback in [false, true] {
                let phaser = Phase::new(RATE, &position(stages, feedback));
                assert!((phaser.center_at(0.0) - SWEEP_LO_HZ).abs() < 1e-3);
                assert!((phaser.center_at(1.0) - SWEEP_HI_HZ).abs() < 1e-2);
            }
        }
    }

    #[test]
    fn the_two_shapes_share_their_landmarks_and_differ_between_them() {
        // The shape switch is allowed to change how fast the rail is walked and
        // nothing else: both curves start mid-travel and climbing, crest a
        // quarter into the cycle and bottom three quarters in, so a frozen
        // sweep — and every closed form the suite measures on one — reads the
        // same whichever shape is chosen.
        let tau = std::f32::consts::TAU;
        let quarter = std::f32::consts::FRAC_PI_2;
        for shape in [LfoShape::Sine, LfoShape::Triangle] {
            assert!(
                (lfo_position(shape, 0.0) - 0.5).abs() < 1e-6,
                "{shape:?} does not start mid-travel"
            );
            assert!(
                (lfo_position(shape, quarter) - 1.0).abs() < 1e-6,
                "{shape:?} does not crest at a quarter"
            );
            assert!(
                lfo_position(shape, 3.0 * quarter).abs() < 1e-6,
                "{shape:?} does not bottom at three quarters"
            );
            // Periodic, and on the rail the whole way round.
            for step in 0..=256 {
                let phase = step as f32 * tau / 256.0;
                let here = lfo_position(shape, phase);
                let next = lfo_position(shape, phase + tau);
                assert!((0.0..=1.0).contains(&here), "{shape:?} at {phase}: {here}");
                assert!((here - next).abs() < 1e-5, "{shape:?} is not periodic");
            }
        }
        // Between the landmarks they are different machines, and that is the
        // switch's entire content: the sine leaves its midpoint at half a unit
        // per radian and arrives at each end stopped dead, while the triangle
        // leaves more slowly, holds one velocity all the way, and reverses at a
        // corner. Measured as a difference quotient, because neither curve is
        // differentiated anywhere else in the crate.
        let slope = |shape: LfoShape, at: f32| {
            let h = 1e-4;
            (lfo_position(shape, at + h) - lfo_position(shape, at - h)) / (2.0 * h)
        };
        let constant = 1.0 / std::f32::consts::PI;
        assert!((slope(LfoShape::Sine, 0.0) - 0.5).abs() < 1e-3);
        assert!((slope(LfoShape::Triangle, 0.0) - constant).abs() < 1e-3);
        assert!(
            slope(LfoShape::Sine, 0.0) > slope(LfoShape::Triangle, 0.0),
            "the sine leaves its midpoint faster"
        );
        assert!(
            slope(LfoShape::Triangle, quarter - 1e-3) > constant * 0.9,
            "the triangle is still climbing at its crest"
        );
        assert!(
            slope(LfoShape::Sine, quarter - 1e-3) < constant * 0.1,
            "the sine has already stopped at its crest"
        );
        // One eighth in, the two positions differ by more than a rounding:
        // 0.854 of the rail against exactly 0.75 of it.
        assert!(
            (lfo_position(LfoShape::Sine, quarter / 2.0) - 0.75).abs() > 0.05,
            "the shapes agree only where they must"
        );
        assert!((lfo_position(LfoShape::Triangle, quarter / 2.0) - 0.75).abs() < 1e-6);
    }

    #[test]
    fn the_two_laws_share_their_ends_and_differ_in_the_middle() {
        let (lo, hi) = (100.0f32, 1_600.0);
        for law in [SweepLaw::Log, SweepLaw::Linear] {
            assert!(
                (sweep_hz_at(law, 0.0, lo, hi) - lo).abs() < 1e-3,
                "{law:?} bottom"
            );
            assert!(
                (sweep_hz_at(law, 1.0, lo, hi) - hi).abs() < 1e-3,
                "{law:?} top"
            );
            // Off the ends the modulator simply stops, under either law:
            // automation beyond the parameter range moves nothing.
            assert!((sweep_hz_at(law, -3.0, lo, hi) - lo).abs() < 1e-3);
            assert!((sweep_hz_at(law, 4.0, lo, hi) - hi).abs() < 1e-3);
            // And the same guard rail the logarithmic arm has always had: a
            // bottom above the top parks at the bottom rather than inverting.
            assert!((sweep_hz_at(law, 0.62, 2_000.0, 500.0) - 2_000.0).abs() < 1e-3);
        }
        // The middle is where they part, and each middle is a named mean: the
        // geometric one for a law of ratios, the arithmetic one for a law of
        // steps — and the arithmetic mean is never below the geometric.
        let log_mid = sweep_hz_at(SweepLaw::Log, 0.5, lo, hi);
        let linear_mid = sweep_hz_at(SweepLaw::Linear, 0.5, lo, hi);
        assert!((log_mid - (lo * hi).sqrt()).abs() < 0.1, "geometric middle");
        assert!(
            (linear_mid - (lo + hi) * 0.5).abs() < 0.1,
            "arithmetic middle"
        );
        assert!(linear_mid > log_mid);
        for step in 0..=100 {
            let t = step as f32 / 100.0;
            assert!(
                sweep_hz_at(SweepLaw::Linear, t, lo, hi)
                    >= sweep_hz_at(SweepLaw::Log, t, lo, hi) - 1e-4,
                "the linear law dips below the log law at t {t}"
            );
        }
        // What that costs a listener: on a rail whose top is sixteen times its
        // bottom, the log law spends half its cycle above its own middle and
        // the linear law nearly four fifths. The bass is where the difference
        // lives, and this is the number the panel's tooltip speaks.
        let above = (hi - log_mid) / (hi - lo);
        assert!(
            above > 0.79 && above < 0.81,
            "linear law's share above: {above}"
        );
    }

    #[test]
    fn every_law_cancels_at_the_stage_frequency_it_actually_runs() {
        // The notch arithmetic does not care *how* the corner got where it is: it
        // says where a chain standing at `fc` cancels, and the law only chooses
        // `fc`. The claim is therefore checked against the frequency the filter
        // publishes, not the one the log rail would have handed it — which is
        // what makes this a test of the law rather than of the log law twice.
        for stages in STAGES {
            for law in [SweepLaw::Log, SweepLaw::Linear] {
                let controls = Controls {
                    law,
                    ..position(stages, false)
                };
                let fc = Phase::new(RATE, &controls).center_hz();
                assert!(fc > 0.0, "{law:?} parked the corner nowhere");
                for index in 0..notch_count(stages) {
                    let notch = notch_hz(fc, index, stages, RATE);
                    let g = gain_at(&controls, notch);
                    assert!(
                        g < 0.02,
                        "{stages} sections under {law:?}: notch {index} at {notch:.0} Hz left {g}"
                    );
                }
            }
        }
        // And the two laws do stand the corner in different places, or the loop
        // above would be one test wearing two hats. A frozen sweep under the
        // linear law sits on the arithmetic mean of the rail's ends.
        let log = Phase::new(
            RATE,
            &Controls {
                law: SweepLaw::Log,
                ..stock()
            },
        )
        .center_hz();
        let linear = Phase::new(
            RATE,
            &Controls {
                law: SweepLaw::Linear,
                ..stock()
            },
        )
        .center_hz();
        let middle = (SWEEP_LO_HZ + SWEEP_HI_HZ) * 0.5;
        assert!(
            (linear - middle).abs() < 1.0,
            "a frozen linear sweep runs the arithmetic mean: {linear} vs {middle}"
        );
        assert!(
            linear > log * 2.0,
            "the laws are not one choice: {linear} vs {log}"
        );
    }

    #[test]
    fn the_two_invariants_survive_both_curves() {
        // The suite's two promises that do not belong to the chain — DEPTH 0 is
        // the dry signal bit for bit, MIX 0 is flat and unity — are promises
        // about the mixer, so the shape of the modulator and the law of the rail
        // must not be able to touch them. All four combinations, under a moving
        // sweep, so the slews and the blends are actually running.
        for shape in [LfoShape::Sine, LfoShape::Triangle] {
            for law in [SweepLaw::Log, SweepLaw::Linear] {
                let base = Controls {
                    shape,
                    law,
                    ..stock()
                };
                let dry = Controls {
                    speed: 0.33,
                    depth: 0.0,
                    ..base
                };
                let input: Vec<f32> = (0..RATE as usize)
                    .map(|i| (i as f32 * 0.37).sin() * (i as f32 * 0.011).cos())
                    .collect();
                let output = run(&dry, 1.0, |i| input[i]);
                for (x, y) in input.iter().zip(&output) {
                    assert_eq!(
                        y, x,
                        "depth 0 must not touch a sample, {shape:?} on {law:?}"
                    );
                }
                for stages in STAGES {
                    let flat = Controls {
                        mix: 0.0,
                        shape,
                        law,
                        ..position(stages, false)
                    };
                    for probe in [120.0, 440.0, 1_200.0, 5_000.0] {
                        let g = gain_at(&flat, probe);
                        assert!(
                            (g - 1.0).abs() < 0.01,
                            "mix 0 at {probe}, {stages} sections, {shape:?} on {law:?}: {g}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn the_coefficient_always_lives_in_the_unit_circle() {
        // The chain's entire stability argument in one line of arithmetic:
        // for every frequency any position can name, at every sample rate a
        // host may activate at, the allpass coefficient stays strictly
        // inside the unit circle — and so does every blend of two of
        // them, which is the crossfade's whole worry.
        for &rate in &[8_000.0, 22_057.0, 44_100.0, 48_000.0, 96_000.0, 192_000.0] {
            for stages in STAGES {
                for i in 0..=64 {
                    let t = i as f32 / 64.0;
                    let fc = sweep_hz(t, SWEEP_LO_HZ, SWEEP_HI_HZ).min(rate * 0.49);
                    let a = allpass_a(fc, rate);
                    assert!(a.abs() < 1.0, "{stages} stages t {t} rate {rate}: a {a}");
                }
            }
        }
    }

    #[test]
    fn the_response_leaves_its_notches_and_stays_up_at_the_ends() {
        // An allpass chain cuts nothing: every hole is a rejoining, not a
        // filter, so outside the cancellations the band sails through at
        // unity whatever the tap. Both ends of the four-section response and
        // both sides of the two-section one's single hole — the latter sitting
        // exactly on the stage frequency, since ψ = π/4 makes tan ψ = 1.
        let four = position(4, false);
        assert!(gain_at(&four, 30.0) > 0.9, "below both notches");
        assert!(gain_at(&four, 8_000.0) > 0.9, "above both notches");
        let fc = mid_fc();
        let two = position(2, false);
        assert!(gain_at(&two, fc * 0.2) > 0.9, "below the single hole");
        assert!(gain_at(&two, fc * 5.0) > 0.9, "above the single hole");
    }

    #[test]
    fn the_notches_sit_where_the_angles_promise() {
        // The ratios the analog analysis promises — tan 22.5° and
        // tan 67.5° for four stages — measured on the very scale that
        // makes them exact, on a frozen sweep. A coarse scan finds each
        // hole, and the warped frequency of the hole found divided by
        // the stage frequency's must land on the promised ratio. This is
        // the suite's one acoustic measurement rather than a comparison of
        // one formula with another: `notch_hz` is not involved in finding
        // the hole at all.
        let controls = position(4, false);
        let fc = mid_fc();
        let scan = |from: f32, to: f32| -> f32 {
            let mut best = from;
            let mut best_gain = f32::MAX;
            let mut f = from;
            while f <= to {
                let g = gain_at(&controls, f);
                if g < best_gain {
                    best_gain = g;
                    best = f;
                }
                f *= 1.01;
            }
            assert!(best_gain < 0.02, "scan {from}..{to} missed its notch");
            best
        };
        let tan_of = |f: f32| (std::f32::consts::PI * f / RATE).tan();
        let low = scan(fc * 0.2, fc * 0.8);
        let high = scan(fc * 1.3, (fc * 6.0).min(RATE * 0.15));
        assert!(
            (tan_of(low) / tan_of(fc) - std::f32::consts::FRAC_PI_8.tan()).abs() < 0.03,
            "lower ratio {}",
            tan_of(low) / tan_of(fc)
        );
        assert!(
            (tan_of(high) / tan_of(fc) - (3.0 * std::f32::consts::FRAC_PI_8).tan()).abs() < 0.05,
            "upper ratio {}",
            tan_of(high) / tan_of(fc)
        );
    }

    #[test]
    fn depth_zero_is_the_dry_signal_bit_for_bit() {
        // With the switch closed as well as open: the wire sits inside the wet
        // path precisely so that this invariant survives it, which is the
        // reason `DECISIONS.md` §4 rejected the resistor's literal tap point.
        for feedback in [false, true] {
            let controls = Controls {
                speed: 0.33,
                depth: 0.0,
                mix: 1.0,
                feedback,
                ..stock()
            };
            let input: Vec<f32> = (0..RATE as usize)
                .map(|i| (i as f32 * 0.37).sin() * (i as f32 * 0.011).cos())
                .collect();
            let output = run(&controls, 1.0, |i| input[i]);
            for (x, y) in input.iter().zip(&output) {
                assert_eq!(y, x, "depth 0 must not touch a sample, feedback {feedback}");
            }
        }
    }

    #[test]
    fn mix_zero_is_flat_and_unity() {
        // The other invariant the feedback wire is not allowed to break, on
        // every tap: with the blend at dry the output is flat whatever the
        // chain and the switch are doing behind it.
        for stages in STAGES {
            for feedback in [false, true] {
                let controls = Controls {
                    mix: 0.0,
                    ..position(stages, feedback)
                };
                for probe in [120.0, 440.0, 1_200.0, 5_000.0] {
                    let g = gain_at(&controls, probe);
                    assert!(
                        (g - 1.0).abs() < 0.01,
                        "mix 0 at {probe}, {stages} stages, feedback {feedback}: {g}"
                    );
                }
            }
        }
    }

    #[test]
    fn the_sweep_walks_the_notches_both_ways() {
        // The same probe frequency must be a hole at one end of the
        // rail and open air at the other. The four-section chain's upper
        // notch rides at tan 67.5° of the stage frequency: at the sweep's
        // top it lands near 2.414·hi_hz warped, right where
        // the probe sits; at the bottom the whole notch pair has
        // collapsed below a few hundred hertz and the probe is open
        // air by more than an order of magnitude.
        let controls = Controls {
            speed: 0.25,
            ..position(4, false)
        };
        let probe = notch_hz(SWEEP_HI_HZ, 1, 4, RATE);
        // The sine starts mid-sweep and climbs, so at a quarter hertz
        // it crests at 1 s and 5 s and bottoms at 3 s and 7 s. The
        // windows straddle a crest and the bottom — ±50 ms, where the
        // stage frequency has moved a fraction of a percent.
        let out = run(&controls, 6.0, |i| {
            (2.0 * std::f32::consts::PI * probe * i as f32 / RATE).sin()
        });
        let window = |at: f32| -> f32 {
            let a = ((at - 0.05) * RATE) as usize;
            amplitude(&out[a..a + RATE as usize / 10], probe)
        };
        let at_bottom = window(3.0);
        let at_top = window(5.0);
        assert!(
            at_bottom > 0.9,
            "{probe:.0} Hz should sail through the bottom: {at_bottom}"
        );
        assert!(at_top < 0.15, "{probe:.0} Hz is the top's notch: {at_top}");
    }

    #[test]
    fn every_position_keeps_the_closed_form_at_its_stage_frequency() {
        // What the stage frequency itself *means* depends on the tap, and every
        // case has a closed form — this is the test the old five-row table hid,
        // because it only ever held two of them. At `fc` each section has turned
        // −90°, so an `n`-section chain arrives at −90·n°: a multiple of 360°
        // (n = 4 here) means the chain rejoins the dry in phase and passes `fc`
        // at exactly the trim, while an odd multiple of 180° (n = 2, 6, 10)
        // means `fc` *is* one of the chain's notches, dead zero with the switch
        // open. The closed wire then either blooms the in-phase case to
        // 0.5 + 0.5/(1−fb) or fills the cancelling one to 0.5·fb/(1+fb) — the
        // same two numbers the crate always quoted for the '90 and the '45,
        // now seen to be the `n mod 4` rule they were always an instance of.
        // The one-sample register the wire runs through costs each prediction a
        // few thousandths of its magnitude, well inside the tolerance. The
        // switch edits the answer, never its address.
        let fc = mid_fc();
        for stages in STAGES {
            for feedback in [false, true] {
                let g = gain_at(&position(stages, feedback), fc);
                let fb = feedback_ratio(feedback);
                let prediction = if stages % 4 == 0 {
                    if feedback {
                        0.5 + 0.5 / (1.0 - fb)
                    } else {
                        1.0
                    }
                } else if feedback {
                    0.5 * fb / (1.0 + fb)
                } else {
                    0.0
                };
                assert!(
                    (g - prediction).abs() < 0.02,
                    "{stages} sections, feedback {feedback}: gain at fc {g} vs the closed form {prediction}"
                );
            }
        }
    }

    #[test]
    fn the_ten_section_chain_holds_all_five_of_its_holes() {
        // The longest tap is the one nobody built, so it gets its own witness
        // rather than riding on the others: at mid-rail the ten sections cancel
        // at tan 9°, 27°, 45°, 63° and 81° of the stage frequency — the last of
        // them so near Nyquist that the warp, not the ratio, decides where it
        // lands. Every one is a real hole in the audio.
        let fc = mid_fc();
        let controls = position(10, false);
        let holes: Vec<f32> = (0..notch_count(10))
            .map(|index| notch_hz(fc, index, 10, RATE))
            .collect();
        assert!(
            holes.windows(2).all(|pair| pair[0] < pair[1]),
            "the five holes must climb: {holes:?}"
        );
        for hole in holes {
            let g = gain_at(&controls, hole);
            assert!(g < 0.02, "a ten-section hole at {hole:.0} Hz left {g}");
        }
    }

    #[test]
    fn feedback_fills_the_holes_it_cannot_move() {
        // The switch, in sound: the same four sections at the same sweep, one
        // position with the wire open and one with it closed. The cancellations
        // keep their exact frequencies — the allpasses still decide where the
        // phase says odd multiples of −180°, and a loop cannot renegotiate an
        // angle — but the wire partly fills those holes and blooms the band
        // around the stage frequency above unity. The fill and the bloom
        // together are the "whoosh" every review of a block-era board reaches
        // for; the ratio that produces them is a taste, recorded as one.
        let fc = mid_fc();
        let notch = notch_hz(fc, 1, 4, RATE);
        let open = gain_at(&position(4, false), notch);
        let ring = gain_at(&position(4, true), notch);
        assert!(open < 0.01, "the open chain still cancels: {open}");
        assert!(
            ring > open * 3.0,
            "the wire must fill the hole it cannot move: {ring}"
        );
        assert!(ring < 0.35, "and fill it only partway: {ring}");
        // The band around the stage frequency blooms past unity — the whoosh's
        // loud half — while the open chain stands at exactly unity one test
        // above.
        assert!(
            gain_at(&position(4, true), fc) > 1.04,
            "feedback must ring, not merely exist"
        );
    }

    #[test]
    fn a_move_between_positions_arrives_without_a_click() {
        // The crossfade's contract with the speaker, on the widest move the
        // panel offers: four sections with the switch open to ten with it
        // closed, under a settled 200 Hz tone, the tap and the wire moving
        // together the way a hand moves them.
        //
        // Three floors belong apart, and the old version of this test quoted
        // one number for all of them. The tone itself steps `step` per sample.
        // The walk adds a floor of its own, because the tap and the ratio are
        // re-derived once a block: a boundary moves the crossfade by `slew` of
        // the distance left, which is the price of a block-rate slew and the
        // reason this test measures a settled run beside the moving one rather
        // than guess at it. And the third floor is the one being watched for —
        // a tap that snapped instead of walked jumps between two allpass
        // outputs that differ in phase, not merely in level, which prints a
        // step of the order of the signal itself.
        let tone = 200.0;
        let step = 2.0 * std::f32::consts::PI * tone / RATE;
        let blocks = (2.0 * RATE) as usize / BLOCK;
        let flip = RATE as usize; // one second in, where the move happens
        let worst_step = |start: Controls, end: Option<Controls>| -> f32 {
            let mut phaser = Phase::new(RATE, &start);
            let mut block_in = [0.0; BLOCK];
            let mut block_out = [0.0; BLOCK];
            let mut previous_out = 0.0f32;
            let mut worst = 0.0f32;
            for block in 0..blocks {
                let controls = match end {
                    Some(to) if block * BLOCK >= flip => to,
                    _ => start,
                };
                for (i, sample) in block_in[..BLOCK].iter_mut().enumerate() {
                    *sample = ((block * BLOCK + i) as f32 * step).sin();
                }
                phaser.process_mono(&controls, &block_in, &mut block_out);
                for &y in &block_out {
                    worst = worst.max((y - previous_out).abs());
                    previous_out = y;
                }
            }
            worst
        };
        let settled = worst_step(position(10, true), None);
        let walked = worst_step(position(4, false), Some(position(10, true)));
        // Settled, the filter is a phase network and a resistor: the tone moves
        // no faster than the tone.
        assert!(
            settled < step,
            "settled at ten sections the tone steps {settled}, its own step is {step}"
        );
        // And the walk adds nothing worth hearing. A tap and a wire that
        // stepped once a block instead of interpolating across it print 0.125
        // here — five times the tone's own step, and the reason these two lines
        // are the regression rather than a margin around one number.
        assert!(
            walked < settled + 0.01,
            "walking six positions and closing the wire steps {walked}, settled it steps {settled}"
        );
        assert!(
            walked < step * 1.5,
            "worst sample step while walking: {walked}, the tone's own {step}"
        );
        // The two curve switches ride the same duty, and they are the harder
        // case: a shape flip moves the position a given phase names and a law
        // flip moves that position's mapping onto the rail, so both push the
        // corner along — the law's whole journey at that — where the tap above
        // only moves a crossfade between unity-gain outputs. Measured the same
        // way, against a settled run at the same speed rather than against the
        // tone, because a running sweep has a step of its own to account for.
        let speed = Controls {
            speed: 0.5,
            ..position(4, false)
        };
        let curves = [
            (
                "shape",
                Controls {
                    shape: LfoShape::Triangle,
                    ..speed
                },
            ),
            (
                "law",
                Controls {
                    law: SweepLaw::Linear,
                    ..speed
                },
            ),
        ];
        let settled_running = worst_step(speed, None);
        for (name, flipped) in curves {
            let walked = worst_step(speed, Some(flipped));
            assert!(
                walked < settled_running + 0.01,
                "flipping the {name} steps {walked}, settled at the same speed it steps {settled_running}"
            );
            assert!(
                walked < step * 1.5,
                "worst sample step flipping the {name}: {walked}, the tone's own {step}"
            );
        }
    }

    #[test]
    fn every_notch_cell_answers_even_when_there_is_no_such_notch() {
        // The publisher's exact query — all [`MAX_NOTCHES`] cells, every block —
        // on every settled position. A two-section chain has one notch and a
        // six-section one three, so the cells past a chain's own reach answer
        // the documented `0.0`: not a debug assertion, and not a garbage
        // frequency. The standalone publishes through this method, so a settled
        // two-section position once crashed the debug build on the audio thread,
        // and the crash is the reason this test asks every index rather than the
        // two the editor used to draw.
        for stages in STAGES {
            let controls = position(stages, false);
            let phaser = Phase::new(RATE, &controls);
            let answered: Vec<f32> = (0..MAX_NOTCHES)
                .map(|index| phaser.notch_hz(index))
                .collect();
            let owned = notch_count(stages);
            for (index, hz) in answered.iter().enumerate() {
                if index < owned {
                    assert!(
                        hz > &0.0,
                        "{stages}: notch {index} should be real, said {hz}"
                    );
                    if index > 0 {
                        assert!(
                            hz > &answered[index - 1],
                            "{stages}: notch {index} must sit above the last"
                        );
                    }
                } else {
                    assert_eq!(
                        *hz, 0.0,
                        "{stages} sections has no notch {index}, and must say so"
                    );
                }
            }
            assert_eq!(
                answered.iter().filter(|hz| **hz > 0.0).count(),
                owned,
                "{stages} sections owns {owned} notches"
            );
        }
    }

    #[test]
    fn silence_leaves_no_trace() {
        let controls = stock();
        let out = run(&controls, 1.0, |_| 0.0);
        assert!(out.iter().all(|&y| y == 0.0));
    }
}
