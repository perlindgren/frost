//! The filter, the follower, and the sweep between them.
//!
//! The signal path is one resonant tank whose corner frequency follows the
//! treadle along a log scale, exactly where the hardware put the ear's work.
//! Four circuits run on that spine, as [`Circuit`] — the models a player
//! picks between, each with the sweep ends, the resonance, the buffers and
//! the nonlinear stages its real box is known for:
//!
//! * [`Circuit::Vintage`] is the organ-pedal archetype: a bulb-damped tank
//!   whose resonance rides high and *loud* at the heel — the peak stands
//!   some seven decibels over unity low in the sweep and eases to unity at
//!   the toe, the bump every player hears and no normalised model has;
//! * [`Circuit::Modern`] is the honest flat one: unity peak, constant Q,
//!   generous headroom — the model this plugin shipped as, kept as a choice
//!   rather than the only truth;
//! * [`Circuit::Hotwire`] is the custom shop: a taller bump, Q that climbs
//!   most steeply up the sweep, and a buffer stage that is deliberately
//!   biased to clip when the guitar is swung at it;
//! * [`Circuit::Peo`] abandons the bandpass entirely: Vox's phase-elimination
//!   circuit, a resonant trap pulling a travelling notch out of an otherwise
//!   level-flat path — the wah that never bumps because it never boosts.
//!
//! The saturating stages — the lopsided buffer limits and the tank's own
//! field collapse — are why [`nice_common::oversample`] is wired in: the
//! player says how finely to compute, from one sample per hertz to eight,
//! and any of the four circuits can be run hard enough to alias.
//!
//! [`Voice`] records a sweep's two ends, its resonance, its taper, its trim
//! and the circuit it is wound on; four well-known ones ship as data,
//! [`VOICES`] below — presets in the honest sense, a handful of numbers the
//! host can automate as freely as it automates the treadle itself.
//!
//! An envelope follower may add to the pedal position: hit it hard and the
//! vowel moves up on its own, which is the auto-wah half of the plugin.
//! Everything here is fixed-size and allocation-free so the audio thread
//! stays clean under `nice-plug`'s `assert_process_allocs`.

use nice_common::oversample::{Oversampling, Resampler, TAPS, fir};

/// The span the filter coefficients are recomputed over. A host block is
/// chopped into these, so the coefficient refresh rate — and with it the
/// resolution of both automation and the follower — never depends on how
/// large a block the host happens to hand us.
pub const BLOCK: usize = 64;

/// How fast the follower climbs towards a new peak, in seconds. Deliberately
/// faster than any musical attack the input can present: a wah played with
/// the fingers wants the filter to meet the note, not chase it.
const ATTACK: f32 = 0.002;

/// How fast the follower lets go, in seconds. Long enough that a sustained
/// note holds the filter open rather than flickering at its amplitude
/// variation, short enough that a gap in the playing closes the vowel.
const RELEASE: f32 = 0.30;

/// How fast the swept frequency follows its target, in seconds. The
/// follower output and the pedal both arrive smoothed through this, which
/// is what keeps a stepped automation lane or a yanked parameter from
/// zipper-noising the output; a twentieth of a second is below how fast a
/// foot moves and far above one audio block.
const SLEW: f32 = 0.020;

/// How fast the output trim follows its target, in seconds. Quicker than
/// the sweep: a gain that lags the dry signal by tens of milliseconds is
/// its own audible artifact.
const GAIN_SLEW: f32 = 0.010;

/// The quietest level the follower still reports, in decibels, as the bottom
/// of the scale. The mapping to 0..1 is in decibels so a whisper and a shout
/// get equal say, and anything at or below this floor reads zero.
const FLOOR_DB: f32 = -60.0;

/// One voice's fingerprint: everything but the treadle and the envelope that
/// says *which* wah this is — including which circuit it is wound on,
/// because a sweep is only half of a pedal. A plain value, published to the
/// editor so a preset button can write the parameters it stands for through
/// the host's own parameter API — automation records a voice change exactly
/// like any other move of the knobs it moves.
#[derive(Clone, Copy, Debug)]
pub struct Voice {
    pub name: &'static str,
    /// The circuit the sweep rides on: what the tank is, and how hard its
    /// buffers are biased. See [`Circuit`].
    pub circuit: Circuit,
    /// The corner frequency with the treadle at the heel.
    pub heel_hz: f32,
    /// ...and at the toe.
    pub toe_hz: f32,
    /// The height of the resonance, Q as an engineer writes it.
    pub q: f32,
    /// Where the treadle's resolution lives: −1 the toe crawls, +1 the
    /// heel does, 0 equal travel per octave. See [`sweep_hz`].
    pub taper: f32,
    /// The voice's own output trim: some circuits hit the amp harder than
    /// others, and the plugins that imitate them owe the level too.
    pub trim_db: f32,
}

/// The voices, in the order the editor will list them. The numbers are the
/// well-documented consensus of each circuit, not manufacturer figures —
/// none of the four ever printed a sweep table. The names are theirs, not
/// anybody else's: a voice is a handful of parameter values, and a set of
/// values earns no protection from the pedal it was measured off. The TOX
/// is the Shakespeare inductor's small, dark world, self-damped to a hill
/// of a resonance, with most of its travel below the first kilohertz — the
/// vintage circuit, bump and all. The SKY BABY is the wide modern sweep,
/// tall and even per octave, loud the way the buffer makes it loud, and
/// honest about its level whatever the corner is doing. The CLASH is the
/// hot-wound custom under a gain stage: raised off the mud, the toe's
/// resolution parked on the singing band, a trim up for the amp, and a
/// circuit that asks to be clipped. The BUCKET is the phase-elimination
/// box: the heel's grey honk, the toe's nasal quack, a notch travelling up
/// the spectrum instead of a peak, and a level that never bumps because
/// the circuit never boosts.
///
/// The CUSTOM row is ours rather than anybody's: the CLASH a shade
/// further along, and by intent the panel's starting point for hands-on
/// work. It names what the field wears and what a double-clicked dial
/// returns to, like every voice here: the field keeps the voice the
/// player last picked while they move the dials off it, and each voice
/// is the set of homes those dials return to under the double-click.
pub const VOICES: [Voice; 5] = [
    Voice {
        name: "TOX '70",
        circuit: Circuit::Vintage,
        heel_hz: 350.0,
        toe_hz: 2_200.0,
        q: 2.2,
        taper: 0.6,
        trim_db: -4.0,
    },
    Voice {
        name: "SKY BABY",
        circuit: Circuit::Modern,
        heel_hz: 90.0,
        toe_hz: 4_000.0,
        q: 4.0,
        taper: 0.0,
        trim_db: 0.0,
    },
    Voice {
        name: "CLASH",
        circuit: Circuit::Hotwire,
        heel_hz: 350.0,
        toe_hz: 4_500.0,
        q: 3.5,
        taper: -0.4,
        trim_db: 3.0,
    },
    Voice {
        name: "BUCKET '67",
        circuit: Circuit::Peo,
        heel_hz: 380.0,
        toe_hz: 3_000.0,
        q: 1.5,
        taper: 0.35,
        trim_db: -1.0,
    },
    Voice {
        name: "CUSTOM",
        circuit: Circuit::Hotwire,
        heel_hz: 400.0,
        toe_hz: 5_000.0,
        q: 4.0,
        taper: -0.5,
        trim_db: 4.5,
    },
];

/// The voice a fresh instance is born wearing: the wide modern sweep every
/// parameter's compiled default comes from, and the name the pedal-type
/// field shows before a player picks another.
pub const DEFAULT_VOICE: usize = 1;

/// The filter corner frequency at a treadle position. The exponential is
/// what makes the treadle feel linear — equal travel covers equal intervals,
/// not equal hertz — and the taper bends the exponent: `t^(2^taper)` walks
/// the position from linear, through equal octaves, to either end crawling.
/// A heel set above the toe is a silent guard rail: the sweep just stops
/// moving and parks at the heel.
pub fn sweep_hz(t: f32, heel_hz: f32, toe_hz: f32, taper: f32) -> f32 {
    let heel = heel_hz.clamp(10.0, 20_000.0);
    let toe = toe_hz.clamp(heel, 22_000.0);
    let t = t.clamp(0.0, 1.0);
    let warp = t.powf(2.0f32.powf(taper.clamp(-1.0, 1.0)));
    heel * (toe / heel).powf(warp)
}

/// One parameter set as the audio thread sees it: plain values, read fresh
/// from the [`nice_plug::prelude::Params`] every block. A struct, so the
/// filter asks for its whole control state at the top of each block and
/// nothing inside the sample loop touches an atomic.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Controls {
    /// The treadle, 0 heel .. 1 toe.
    pub position: f32,
    /// How far the envelope may push past the treadle, 0..1.
    pub env_amount: f32,
    /// The voice's sweep ends, resonance and taper — see [`Voice`].
    pub heel_hz: f32,
    pub toe_hz: f32,
    pub q: f32,
    pub taper: f32,
    /// The output trim in decibels.
    pub gain_db: f32,
    /// Which box the sweep rides in — see [`Circuit`].
    pub circuit: Circuit,
    /// How finely to compute: the saturating stages print aliases at one
    /// sample per hertz, and this says how many the player pays for.
    pub oversampling: Oversampling,
}

impl Default for Controls {
    fn default() -> Self {
        let voice = VOICES[1]; // the archetype on the pedalboard
        Self {
            position: 0.5,
            env_amount: 0.5,
            heel_hz: voice.heel_hz,
            toe_hz: voice.toe_hz,
            q: voice.q,
            taper: voice.taper,
            gain_db: voice.trim_db,
            circuit: voice.circuit,
            oversampling: Oversampling::X8,
        }
    }
}

impl From<Voice> for Controls {
    /// The controls a voice button writes: the voice everywhere it is
    /// allowed to go — its circuit included — the treadle and the
    /// envelope exactly as they stand.
    fn from(voice: Voice) -> Self {
        Self {
            heel_hz: voice.heel_hz,
            toe_hz: voice.toe_hz,
            q: voice.q,
            taper: voice.taper,
            gain_db: voice.trim_db,
            circuit: voice.circuit,
            ..Self::default()
        }
    }
}

/// Which circuit the pedal is. Four positions, four boxes: each carries a
/// sweep personality in [`Voice`] and a topology here — the two halves of
/// what a real pedal is, kept apart so a custom sweep keeps the circuit it
/// was wound with however far the knobs travel from home.
///
/// The three bandpass circuits differ in what the resonance does to the
/// level and how hard the buffers are biased; the phase-elimination circuit
/// changes the question: a resonant trap pulls a notch out of a path that
/// is unity everywhere else, so the sweep is a hole travelling up the
/// spectrum and the level never moves. The constants are consensus, not
/// measurements — no box here came with a curve sheet.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Circuit {
    /// The organ-pedal archetype: a bulb-damped tank with a loud bump at
    /// the heel, Q that climbs as the corner does, and soft lopsided
    /// buffers.
    Vintage,
    /// The flat modern one: unity peak, constant Q, generous headroom —
    /// what this plugin shipped as, kept as a choice.
    #[default]
    Modern,
    /// The hot-wired custom: the tallest bump, the steepest Q, and a
    /// output stage that clips when the guitar is swung at it.
    Hotwire,
    /// Vox's phase-elimination topology: a travelling notch in a level-flat
    /// path, its trap's coil damped like the bandpass tanks but heard as
    /// the absence of a band rather than a peak.
    Peo,
}

impl Circuit {
    pub const ALL: [Circuit; 4] = [
        Circuit::Vintage,
        Circuit::Modern,
        Circuit::Hotwire,
        Circuit::Peo,
    ];

    /// Stable host parameter order — the `circuit` parameter's positions.
    pub fn from_index(index: i32) -> Circuit {
        match index {
            0 => Circuit::Vintage,
            1 => Circuit::Modern,
            2 => Circuit::Hotwire,
            _ => Circuit::Peo,
        }
    }

    pub const fn index(self) -> i32 {
        match self {
            Circuit::Vintage => 0,
            Circuit::Modern => 1,
            Circuit::Hotwire => 2,
            Circuit::Peo => 3,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Circuit::Vintage => "VINTAGE",
            Circuit::Modern => "MODERN",
            Circuit::Hotwire => "HOTWIRE",
            Circuit::Peo => "PHASEL",
        }
    }

    /// How far the resonance stands over unity at the heel, in decibels,
    /// easing linearly to zero at the toe. The vintage box measures its
    /// wail with real level behind it — the bulb's damping is weakest with
    /// the coil wound for the bottom of the sweep — and this is that bump;
    /// the modern circuit measured none, and the trap never boosts at all.
    pub fn bump_db(self, t: f32) -> f32 {
        let t = t.clamp(0.0, 1.0);
        match self {
            Circuit::Vintage => 7.5 * (1.0 - t),
            Circuit::Modern => 0.0,
            Circuit::Hotwire => 10.0 * (1.0 - t),
            Circuit::Peo => 0.0,
        }
    }

    /// How steeply the resonance climbs with the corner: the effective Q is
    /// `q · (fc / heel) ^ k`, because a fixed coil and capacitor damped by
    /// one bias measure far narrower at the top of the sweep than at the
    /// bottom. The modern box's buffering hides this; the trap's shallow
    /// notch feels it only faintly.
    pub fn qk(self) -> f32 {
        match self {
            Circuit::Vintage => 0.35,
            Circuit::Modern => 0.0,
            Circuit::Hotwire => 0.5,
            Circuit::Peo => 0.2,
        }
    }

    /// The input buffer's knee, in full scales: below it the stage is
    /// linear, above it soft. The hot box is biased to find its limit at
    /// a swing; the modern one has headroom for days, which is why it
    /// sounds like nothing until it really isn't.
    fn in_soft(self) -> f64 {
        match self {
            Circuit::Vintage => 1.1,
            Circuit::Modern => 2.6,
            Circuit::Hotwire => 0.7,
            Circuit::Peo => 1.0,
        }
    }

    /// How lopsided the input stage's limit is: the half-cycle the bias
    /// favours saturates first, and the difference is the box's even
    /// harmonics. The modern stage is matched and nearly flat with it.
    fn in_lean(self) -> f64 {
        match self {
            Circuit::Vintage => 0.18,
            Circuit::Modern => 0.0,
            Circuit::Hotwire => 0.25,
            Circuit::Peo => 0.12,
        }
    }

    /// The coil field's collapse, as the band current where the loop's
    /// coupling starts to give: drive a real inductor and its core
    /// shrinks the tank's corner toward the swing before the level ever
    /// reaches a buffer's knee — the squelch of a box pushed past its
    /// transformer, and the reason the vintage voice's heel growls where
    /// the modern one just gets louder. A knee no buffer clip
    /// reproduces, because it happens inside the feedback path. The
    /// modern box's emulator never lets the coil see enough to care.
    fn tank_soft(self) -> f64 {
        match self {
            Circuit::Vintage => 2.5,
            Circuit::Modern => 0.0,
            Circuit::Hotwire => 1.8,
            Circuit::Peo => 3.0,
        }
    }

    /// The output stage's knee. Every box clips *somewhere*, and the four
    /// of these differ in where more than in whether.
    fn out_soft(self) -> f64 {
        match self {
            Circuit::Vintage => 1.2,
            Circuit::Modern => 2.6,
            Circuit::Hotwire => 0.9,
            Circuit::Peo => 1.0,
        }
    }

    /// How much of the level the trap leaves standing at the corner, as
    /// a fraction: a tenth is a twenty-decibel hole, the grey of a Vox
    /// heel position. A perfect elimination would need a coil with no
    /// resistance; no box in the ledger has one, and neither has this.
    /// Only the phase-elimination circuit asks.
    fn notch(self) -> f64 {
        match self {
            Circuit::Peo => 0.1,
            _ => 0.0,
        }
    }
}

/// One soft, lopsided buffer limit. Below the knee the stage passes at
/// exact unity — the trim's number is the level's number, and a signal
/// that never asks for headroom leaves the box exactly as the white line
/// drew it. Past the knee the gain folds smoothly onto twice the knee:
/// the bend matches the linear branch's slope and curvature at the knee
/// itself, so a sine crossing the boundary adds no click, no thump and no
/// tone of its own at the crossing. The favour `lean` gives one
/// half-cycle — the asymmetry every discrete stage has and every linear
/// model lacks — is where the box's even harmonics come from.
fn buffer(x: f64, soft: f64, lean: f64) -> f64 {
    if soft <= 0.0 {
        return x;
    }
    let knee = soft * if x >= 0.0 { 1.0 + lean } else { 1.0 - lean };
    let a = (x / knee).abs();
    if a <= 1.0 {
        return x;
    }
    // `u` measures the overdrive past the knee, and the bend carries the
    // curve from slope one at the knee to rest at twice it: at the knee
    // the two branches meet with equal value, slope and curvature, and
    // the farther side flattens the way a supply rail flattens a stage.
    let u = a - 1.0;
    x / a * (1.0 + u * (1.0 + u) / (1.0 + u + u * u))
}

/// The tank: a resonant bandpass in its physical form — the current
/// through the coil and the voltage across the cap, one pair of coupled
/// one-sample integrators, Chamberlin's loop — so the saturation stage
/// has a coil current to saturate, and so the phase-elimination circuit
/// has the loop's own band voltage to subtract from the input. The
/// subtraction is exact because the loop owes an identity: its band,
/// read one sample back, stands at exactly `q_eff` and exactly in phase
/// with the input at the prewarped corner, at every corner and every
/// resonance the loop can hold. `in − dq·z⁻¹·band` therefore answers
/// nothing at the corner by construction — the trap only decides how
/// much of the nothing to leave. Coefficients are not constants here;
/// they are the block's corner and resonance, prewarped exactly
/// (`f = 2·sin(π·fc/rate)` puts the peak at `fc` for free).
///
/// The loop is stable while `f² + 2f/q` stays under four; [`Stage`]
/// carries the clamp, which is what the 1× oversampling of a tall
/// resonance near Nyquist asks for and why the oversampling switch
/// exists.
#[derive(Clone, Copy, Default)]
struct Tank {
    low: f64,
    band: f64,
    /// The band one sample back — the state both taps read. The delay is
    /// not a detail: the loop's band arrives at the corner a corner-angle
    /// early, and one sample back is exactly what brings it in phase with
    /// the input, at the host rate and at every oversampled one. That is
    /// what makes `in − dq·z⁻¹·band` stand at nothing at the corner — the
    /// humbucking box's own output, to the last decimal — and what makes
    /// the bump's answer arrive at the same instant whichever ratio the
    /// engine runs at.
    banded: f64,
}

/// One sample's worth of the whole filter, as the block left it: the
/// coupling and damping, the coil's saturation constant, both buffer
/// knees, and the mix constant that turns the band voltage into the
/// pedal's output — the bump's height for a bandpass, the trap's depth
/// for a phase-elimination box.
#[derive(Clone, Copy, Default)]
struct Stage {
    f: f64,
    dq: f64,
    /// One over the coil knee's square; zero for a tank that never
    /// saturates, which makes its saturation the exact identity.
    coil_inv2: f64,
    in_soft: f64,
    in_lean: f64,
    out_soft: f64,
    core: f64,
    notch: bool,
}

impl Tank {
    fn tick(&mut self, x: f64, s: &Stage) -> f64 {
        let x = buffer(x, s.in_soft, s.in_lean);
        // One saturation law feeds both arms of the loop — the cap's
        // charge and the damping — because that is what a collapsing
        // field does to the circuit it lives in: it scales the loop's
        // whole coupling. A driven tank therefore leans its corner down
        // toward the swing — the squelch every player knows from a box
        // pushed past its transformer — while staying, term for term,
        // the same loop the small-signal identity was proved on, the
        // same stability clamp, the same numbers the white line draws.
        let damped = self.band / (1.0 + self.band * self.band * s.coil_inv2).sqrt();
        self.low += s.f * damped;
        let high = x - self.low - damped * s.dq;
        self.band += s.f * high;
        let shaped = if s.notch {
            // The humbucking box: the input minus the trap's share of the
            // band one sample back — in phase with the input at the
            // corner, where the band stands at exactly `1 / dq` by the
            // loop's own identity. A core of a full `dq` would cancel
            // the corner outright; the trap's core falls short by the
            // fraction it leaves standing, so the hole is as deep as
            // the circuit says at every corner and every Q, and the
            // level is flat everywhere the band has fallen away.
            x - s.core * self.banded
        } else {
            // The bump taps the same delayed band — the magnitude is the
            // band's own, one sample on is `|z⁻¹|` of one, but the phase
            // is the point: the delayed band stands at zero phase at the
            // corner whatever the rate the loop runs at, so the one-
            // sample path and the oversampled one crossfade aligned
            // rather than a sample apart, and the tap reads exactly the
            // transfer the white line draws.
            s.core * self.banded
        };
        self.banded = self.band;
        buffer(shaped, s.out_soft, 0.0)
    }

    fn reset(&mut self) {
        *self = Tank::default();
    }
}

/// The coupling the loop can hold at a given resonance: the root of
/// `f² + 2f/q = 3.8`, the Jury condition on the loop's denominator spent
/// a tenth of. Beyond it the poles step off the circle, and no sound is
/// worth finding out what that sounds like at full stage volume.
fn stable_f(q: f64) -> f64 {
    let dq = 1.0 / q.max(0.5);
    (dq * dq + 3.8).sqrt() - dq
}

/// The band the tank embodies, one sample late —
/// `f·z⁻¹(1 − z⁻¹) / (1 + a₁z⁻¹ + a₂z⁻²)` with `a₁ = f² − 2 + f·dq` and
/// `a₂ = 1 − f·dq` — as the complex pair. This is the linearisation of
/// the loop above, read on the unit circle instead of on samples: the
/// bandpass circuits tap the band itself, and `|z⁻¹|` is one, so this
/// is the magnitude the ear hears; it is also, exactly, what the trap's
/// subtraction runs on. Either way the strip's white line and the sound
/// read one transfer and cannot disagree about where the peak stands,
/// how deep the hole is, or how flat the road between them runs. At the
/// prewarped corner this delayed band is worth exactly `q` at zero
/// phase — the loop's identity, and the trap's licence.
fn tank_bp(f: f64, q: f64, w: f64) -> (f64, f64) {
    let (sin_w, cos_w) = w.sin_cos();
    let (sin_2w, cos_2w) = (2.0 * w).sin_cos();
    let q = q.max(0.5);
    let a1 = f * f - 2.0 + f / q;
    let a2 = 1.0 - f / q;
    let n_re = f * (cos_w - cos_2w);
    let n_im = f * (sin_2w - sin_w);
    let d_re = 1.0 + a1 * cos_w + a2 * (2.0 * cos_w * cos_w - 1.0);
    let d_im = -(a1 * sin_w + a2 * 2.0 * sin_w * cos_w);
    let mag2 = d_re * d_re + d_im * d_im;
    if mag2 <= f64::EPSILON {
        return (0.0, 0.0);
    }
    (
        (n_re * d_re + n_im * d_im) / mag2,
        (n_im * d_re - n_re * d_im) / mag2,
    )
}

/// The coupling for a commanded corner, clamped to what the loop can
/// hold: `2·sin(π·fc/rate)` is the prewarp that lands the resonance on
/// `fc` exactly; the stability root is the ceiling a tall resonance at
/// 1× reaches and the oversampling switch lifts.
fn stage_f(fc: f64, rate: f64, q: f64) -> f64 {
    let (sin_w, _) = (std::f64::consts::PI * fc / rate).sin_cos();
    (2.0 * sin_w).min(stable_f(q))
}

/// The bandpass's own magnitude at its own resonance — the tank's peak
/// is not unity, it is `q` dressed in the prewarp. A bandpass circuit
/// multiplies the band by the height of its bump divided by this peak,
/// so the corner stands at the bump exactly; a trap measures its depth
/// against the loop's own elimination instead and needs no reading here.
fn tank_tune(f: f64, q: f64) -> f64 {
    let w = (f / 2.0).asin() * 2.0;
    let (re, im) = tank_bp(f, q, w);
    re.hypot(im)
}

/// The whole filter tuned to one instant: the [`Stage`] the sample loop
/// runs on, at the rate it runs there. One door for the audio thread's
/// block head and for [`response_db`] both, so the strip's white line and
/// the sound are literally the same arithmetic — which corner, which Q,
/// which bump height, which trap depth. The corner is the swept one; the
/// Q is the commanded one dressed in the circuit's climb; the core is
/// the bump's height over the tank's own peak for a bandpass box, or
/// the damping's own fraction left to subtract for a trap — where a
/// core of `dq` would cancel the corner entirely, so the core is what
/// falls short of it, `(1 − left) · dq`, and the hole stands exactly as
/// deep as the circuit says whatever the corner and whatever the Q.
fn tune(circuit: Circuit, t: f32, fc: f32, heel_hz: f32, q: f32, rate: f64) -> Stage {
    let heel = f64::from(heel_hz.clamp(10.0, 20_000.0));
    let q_eff =
        (f64::from(q) * (f64::from(fc) / heel).powf(f64::from(circuit.qk()))).clamp(0.5, 60.0);
    let f = stage_f(f64::from(fc), rate, q_eff);
    let dq = 1.0 / q_eff;
    let core = if circuit == Circuit::Peo {
        (1.0 - circuit.notch()) * dq
    } else {
        10f64.powf(f64::from(circuit.bump_db(t)) / 20.0) / tank_tune(f, q_eff).max(f64::EPSILON)
    };
    Stage {
        f,
        dq,
        coil_inv2: if circuit.tank_soft() > 0.0 {
            1.0 / circuit.tank_soft().powi(2)
        } else {
            0.0
        },
        in_soft: circuit.in_soft(),
        in_lean: circuit.in_lean(),
        out_soft: circuit.out_soft(),
        core,
        notch: circuit == Circuit::Peo,
    }
}

/// The filter's own answer at one frequency, in decibels over full
/// scale — the number the strip's white line is drawn from. The same
/// transfer the audio thread runs, evaluated on the unit circle: the
/// tank's bandpass scaled by its core for the bump circuits, the trap's
/// complex subtraction for the phase-elimination one, the trim riding on
/// the result so the line says what the pedal does to a tone at that
/// frequency *as the player has the knobs set*. A small-signal reading:
/// the saturating stages are not folded in, because what they do depends
/// on how hard the guitar is swinging, and the line says what the
/// circuit is, not what the player is.
#[allow(clippy::too_many_arguments)] // one argument per knob, plus the frequency the line is read at
pub fn response_db(
    circuit: Circuit,
    pos: f32,
    fc: f32,
    heel_hz: f32,
    q: f32,
    gain_db: f32,
    rate: f32,
    hz: f32,
) -> f32 {
    if !(fc.is_finite()
        && fc > 0.0
        && rate.is_finite()
        && rate > 0.0
        && hz.is_finite()
        && hz > 0.0
        && q.is_finite()
        && q > 0.0)
    {
        return -144.0;
    }
    let rate = f64::from(rate);
    let s = tune(circuit, pos, fc, heel_hz, q, rate);
    let (re, im) = tank_bp(
        s.f,
        1.0 / s.dq,
        std::f64::consts::TAU * f64::from(hz) / rate,
    );
    let (out_re, out_im) = if s.notch {
        (1.0 - s.core * re, -s.core * im)
    } else {
        (s.core * re, s.core * im)
    };
    (20.0 * out_re.hypot(out_im).max(f64::EPSILON).log10() + f64::from(gain_db)).max(-144.0) as f32
}

/// Latency every path carries, in host samples: the resampler's own
/// group delay at 2× through 8× is exactly this, and the 1× path stands
/// in it too — see `off_delay` — so the number the host is told never
/// moves under a switch, and the crossfade between two rates always has
/// two in-phase paths to blend.
const LATENCY: usize = 32;

/// The wah itself: one tank, one shared follower, and the smoothed state
/// that carries between blocks — plus the resampler the saturating
/// stages are computed through and the crossfade that walks a circuit or
/// rate switch through silence instead of through a click. One pedal,
/// one foot: this is the only voice the machine has.
pub struct Wah {
    rate: f32,
    /// The follower, linear amplitude, and the normalised reading of it the
    /// sweep and the editor both see.
    env: f32,
    env_norm: f32,
    /// The swept position as it stands, mid-slew toward this block's target.
    t: f32,
    /// The resonance, likewise smoothed: a jumped Q is a ring you hear.
    q: f32,
    /// The trim, in decibels, mid-slew.
    gain_db: f32,
    /// The last block's controls, kept for the one question `set_rate` has
    /// to answer without being handed the block again.
    held: Controls,
    /// The circuit and rate being run —
    circuit: Circuit,
    mode: Oversampling,
    /// — and what the parameters now ask for. While the two disagree the
    /// output walks to silence; at silence the new engine is built and the
    /// walk reverses. nice-dist's law, for the same reason: a box does
    /// not change its guts mid-note.
    requested: (Circuit, Oversampling),
    fade: f64,
    /// The stage as the last block left it — the blend's start.
    previous: Stage,
    /// The linear gain the last block ended on, blended to likewise.
    previous_gain: f32,
    filter: Tank,
    resampler: Resampler,
    taps: [f64; TAPS],
    /// The 1× path's parity delay, so a switch to or from oversampling
    /// lands two aligned engines in the crossfade.
    off_delay: [f64; LATENCY],
    cursor: usize,
}

impl Wah {
    /// A filter ready for `rate`, parked at the controls it is handed so
    /// that activation — or a sample-rate change — begins silent and open
    /// where the pedal says, not with a slew from wherever the defaults sat.
    pub fn new(rate: f32, controls: &Controls) -> Self {
        let mut wah = Self {
            rate: rate.max(1.0),
            env: 0.0,
            env_norm: 0.0,
            t: controls.position.clamp(0.0, 1.0),
            q: controls.q,
            gain_db: controls.gain_db,
            held: *controls,
            circuit: controls.circuit,
            mode: controls.oversampling,
            requested: (controls.circuit, controls.oversampling),
            fade: 1.0,
            previous: Stage::default(),
            previous_gain: 1.0,
            filter: Tank::default(),
            resampler: Resampler::new(),
            taps: fir(controls.oversampling),
            off_delay: [0.0; LATENCY],
            cursor: 0,
        };
        // Which stage, and at what gain, is `set_rate`'s question.
        wah.set_rate(rate);
        wah
    }

    /// The rate the engine actually computes at: the host's, times the
    /// ratio the player pays for.
    fn engine_rate(&self) -> f64 {
        f64::from(self.rate.max(1.0)) * self.mode.factor() as f64
    }

    /// Where the stage stands at this instant: the sweep's corner and the
    /// slewed resonance, tuned through the circuit's own law.
    fn stage_now(&self) -> Stage {
        let held = self.held;
        tune(
            self.circuit,
            self.t,
            sweep_hz(self.t, held.heel_hz, held.toe_hz, held.taper),
            held.heel_hz,
            self.q,
            self.engine_rate(),
        )
    }

    /// Re-derive every sample-rate-dependent constant. The stage is
    /// recomputed from where the slew already stands, so a rate change
    /// that happens live crossfades through the blend like any other
    /// recalculation.
    pub fn set_rate(&mut self, rate: f32) {
        self.rate = rate.max(1.0);
        self.previous = self.stage_now();
        self.previous_gain = db_to_gain(self.gain_db);
    }

    /// Silence's memory: the stored samples and the follower, but not the
    /// slew — a reset should still settle to the pedal rather than sweep
    /// to it from wherever the last take left the filter.
    pub fn reset(&mut self) {
        self.filter.reset();
        self.resampler = Resampler::new();
        self.off_delay = [0.0; LATENCY];
        self.cursor = 0;
        self.env = 0.0;
        self.env_norm = 0.0;
    }

    /// The sweep position the last block ran at, treadle plus envelope,
    /// before the taper bent it. What the editor draws on the pedal.
    pub fn effective_position(&self) -> f32 {
        self.t
    }

    /// What the host is told at activation, whatever the switch says:
    /// see [`LATENCY`].
    pub fn latency(&self) -> u32 {
        LATENCY as u32
    }

    /// The normalised reading of a follower level: decibels from the floor,
    /// so the treadle's travel matches what the ear hears the note doing.
    fn normalise(env: f32) -> f32 {
        if env <= 1e-9 {
            0.0
        } else {
            let db = 20.0 * env.log10();
            ((db - FLOOR_DB) / -FLOOR_DB).clamp(0.0, 1.0)
        }
    }

    /// Run one block — up to [`BLOCK`] samples, in and out separate buffers;
    /// the caller copies through if the host asked for in-place.
    pub fn process_mono(&mut self, controls: &Controls, input: &[f32], output: &mut [f32]) {
        let n = input.len().min(output.len()).min(BLOCK);
        self.requested = (controls.circuit, controls.oversampling);
        let mut switching = self.requested != (self.circuit, self.mode);
        let mut target = self.begin_block(controls, n);
        let mut previous = self.previous;
        let mut gain_target = db_to_gain(self.gain_db);
        let mut gain_from = self.previous_gain;
        for (i, out) in output[..n].iter_mut().enumerate() {
            self.env_follow(input[i].abs());
            // The walk between engines: sixty-four host samples each way,
            // stepped per sample at the host rate whatever the engine
            // rate — a fade is a control's act, not a signal one, and it
            // has to fit in a block or two so a switch feels like a click.
            // At silence the new box is built whole — tanks emptied,
            // filters re-cut, tunings rejoined so the blend has a
            // same-circuit start — and the walk reverses from there, in
            // this same block if the block is long enough to hold it.
            if switching {
                self.fade = (self.fade - 1.0 / 64.0).max(0.0);
                if self.fade == 0.0 {
                    self.circuit = self.requested.0;
                    self.mode = self.requested.1;
                    self.filter.reset();
                    self.resampler = Resampler::new();
                    self.taps = fir(self.mode);
                    self.off_delay = [0.0; LATENCY];
                    self.cursor = 0;
                    self.previous = self.stage_now();
                    self.previous_gain = db_to_gain(self.gain_db);
                    target = self.stage_now();
                    previous = self.previous;
                    gain_target = db_to_gain(self.gain_db);
                    gain_from = self.previous_gain;
                    switching = false;
                }
            } else {
                self.fade = (self.fade + 1.0 / 64.0).min(1.0);
            }
            let fade = self.fade;
            let u = (i as f32 + 1.0) / n as f32;
            let s = blend_stage(previous, target, u);
            let x = if input[i].is_finite() {
                f64::from(input[i])
            } else {
                0.0
            };
            let g = f64::from(gain_from + (gain_target - gain_from) * u);
            // Both paths carry [`LATENCY`] samples of delay: the FIRs' by
            // construction, the bare tick by standing in the parity
            // buffer — so a switch crossfades two aligned signals.
            let y = if self.mode == Oversampling::Off {
                let Wah {
                    ref mut filter,
                    ref mut off_delay,
                    cursor,
                    ..
                } = *self;
                let y = filter.tick(x, &s) * g;
                let delayed = off_delay[cursor];
                off_delay[cursor] = y;
                delayed
            } else {
                let Wah {
                    ref mut resampler,
                    ref mut filter,
                    ref taps,
                    mode,
                    ..
                } = *self;
                resampler.tick(x, &taps[..mode.taps()], mode.factor(), |x| {
                    filter.tick(x, &s)
                }) * g
            };
            self.cursor = (self.cursor + 1) % LATENCY;
            *out = (y * fade) as f32;
        }
        self.end_block(target, gain_target);
    }

    /// One sample of the follower: climb fast to a new peak, let go slow.
    fn env_follow(&mut self, magnitude: f32) {
        let coefficient = if magnitude > self.env {
            self.time_constant(ATTACK)
        } else {
            self.time_constant(RELEASE)
        };
        self.env += (magnitude - self.env) * coefficient;
        self.env_norm = Self::normalise(self.env);
    }

    /// The one-pole step for a time constant across `n` samples of a block:
    /// the follower and the slews advance by wall-clock, not by block count,
    /// so the feel is the same at 64-sample and 2048-sample blocks.
    fn time_constant(&self, seconds: f32) -> f32 {
        1.0 - (-1.0 / (self.rate.max(1.0) * seconds)).exp()
    }

    /// The block's shared advance — the slew targets, the held controls for
    /// the rate handler, and the stage the blend will arrive at. The
    /// follower reads ahead by a block rather than per sample; sixty-four
    /// samples at any rate a DAW runs is below the grain of what the effect
    /// is meant to sound like anyway.
    fn begin_block(&mut self, controls: &Controls, n: usize) -> Stage {
        self.held = *controls;
        let n = (n.max(1)) as f32;
        let target = (controls.position + controls.env_amount * self.env_norm).clamp(0.0, 1.0);
        let slew = 1.0 - (-n / (self.rate.max(1.0) * SLEW)).exp();
        self.t += (target - self.t) * slew;
        self.q += (controls.q - self.q) * slew;
        let gain_slew = 1.0 - (-n / (self.rate.max(1.0) * GAIN_SLEW)).exp();
        self.gain_db += (controls.gain_db - self.gain_db) * gain_slew;
        self.stage_now()
    }

    fn end_block(&mut self, target: Stage, gain: f32) {
        self.previous = target;
        self.previous_gain = gain;
    }
}

/// The per-sample crossfade between two tunings: every number the loop
/// multiplies by blends linearly across the block, the law the biquad's
/// coefficients used to ride and the reason the tank's coefficients are
/// safe to move every block. `notch` rides on the target's word — the
/// two stages only ever disagree about topology across a circuit switch,
/// and a switch happens in the fade's silence, never inside a blend.
fn blend_stage(a: Stage, b: Stage, t: f32) -> Stage {
    let t = f64::from(t);
    let at = 1.0 - t;
    Stage {
        f: a.f * at + b.f * t,
        dq: a.dq * at + b.dq * t,
        coil_inv2: a.coil_inv2 * at + b.coil_inv2 * t,
        in_soft: a.in_soft * at + b.in_soft * t,
        in_lean: a.in_lean * at + b.in_lean * t,
        out_soft: a.out_soft * at + b.out_soft * t,
        core: a.core * at + b.core * t,
        notch: b.notch,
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

    /// The white line's own law, read on the flat circuit that owns it:
    /// the answer at the corner is the trim — whatever the resonance,
    /// because the modern peak is normalised — a decade off the corner of
    /// a tall band is far under it, the line never climbs over its trim
    /// anywhere, and a machine with no sample rate answers the floor.
    #[test]
    fn the_response_line_peaks_at_the_trim_and_falls_off_either_side() {
        let modern = |pos: f32, fc: f32, q: f32, gain: f32, rate: f32, hz: f32| {
            response_db(Circuit::Modern, pos, fc, 250.0, q, gain, rate, hz)
        };
        for q in [0.7f32, 4.0, 12.0] {
            let at = modern(0.5, 1_000.0, q, 3.0, RATE, 1_000.0);
            assert!((at - 3.0).abs() < 0.1, "Q {q}: the corner reads {at}");
        }
        assert!(
            modern(0.5, 1_000.0, 6.0, 0.0, RATE, 100.0) < -20.0,
            "the skirt under the corner stood up"
        );
        assert!(
            modern(0.5, 1_000.0, 6.0, 0.0, RATE, 10_000.0) < -20.0,
            "the skirt over the corner stood up"
        );
        for hz in [50.0, 200.0, 500.0, 2_000.0, 8_000.0, 20_000.0] {
            assert!(
                modern(0.5, 1_000.0, 6.0, -12.0, RATE, hz) <= -12.0 + 0.01,
                "the line climbed over its trim at {hz} Hz"
            );
        }
        assert!(modern(0.5, 1_000.0, 6.0, 0.0, 0.0, 1_000.0) <= -100.0);
    }

    /// The generic-sane control set the filter tests start from: the
    /// classic wide sweep on the flat circuit, a tall enough resonance for
    /// the assertions to have room, the envelope wired out unless a test
    /// says otherwise, and the engine at one sample per hertz — these
    /// tests interrogate the filter, not the resampler.
    fn classic() -> Controls {
        Controls {
            position: 0.5,
            env_amount: 0.0,
            heel_hz: 250.0,
            toe_hz: 3_500.0,
            q: 6.0,
            taper: 0.0,
            gain_db: 0.0,
            circuit: Circuit::Modern,
            oversampling: Oversampling::Off,
        }
    }

    /// Run the filter over `seconds` of a signal, returning the whole output
    /// — the tests settle by discarding a prefix, the way a listener does.
    fn run(controls: &Controls, seconds: f32, mut signal: impl FnMut(usize) -> f32) -> Vec<f32> {
        let mut wah = Wah::new(RATE, controls);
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
            wah.process_mono(controls, &block_in[..n], &mut block_out[..n]);
            out[start..start + n].copy_from_slice(&block_out[..n]);
            start += n;
        }
        out
    }

    /// The amplitude of `probe_hz` in a window of samples, one bin of a
    /// DFT. The whole test suite asks one question of the filter — how loud
    /// does a pure tone come out — and this is that question made exact.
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

    /// The steady gain at a frequency: a tone at full amplitude after the
    /// slews and the follower have settled, over a half-second window.
    fn gain_at(controls: &Controls, probe_hz: f32) -> f32 {
        gain_at_level(controls, probe_hz, 1.0)
    }

    /// The same question at a chosen level, for the assertions the
    /// saturating stages only answer honestly when nobody is clipping.
    fn gain_at_level(controls: &Controls, probe_hz: f32, level: f32) -> f32 {
        let signal = run(controls, 1.5, |i| {
            level * (2.0 * std::f32::consts::PI * probe_hz * i as f32 / RATE).sin()
        });
        let tail = &signal[(RATE as usize / 2)..];
        amplitude(tail, probe_hz) / level
    }

    #[test]
    fn the_sweep_is_exponential_between_its_ends() {
        let (heel, toe) = (100.0, 6_400.0);
        assert!((sweep_hz(0.0, heel, toe, 0.0) - heel).abs() < 1e-3);
        assert!((sweep_hz(1.0, heel, toe, 0.0) - toe).abs() < 1e-2);
        let middle = sweep_hz(0.5, heel, toe, 0.0);
        // The geometric mean, because the scale is the ratio, not the step.
        assert!((middle - (heel * toe).sqrt()).abs() < 0.1);
        // Off the ends the treadle simply stops: automation beyond the
        // parameter range moves nothing.
        assert!((sweep_hz(-2.0, heel, toe, 0.0) - heel).abs() < 1e-3);
        assert!((sweep_hz(9.0, heel, toe, 0.0) - toe).abs() < 1e-2);
        // And the guard rail: a heel above its toe parks at the heel.
        assert!((sweep_hz(0.62, 2_000.0, 500.0, 0.0) - 2_000.0).abs() < 1e-3);
    }

    #[test]
    fn the_taper_moves_the_travel_from_one_end_of_the_pedal_to_the_other() {
        let (heel, toe) = (100.0, 6_400.0);
        let middle = sweep_hz(0.5, heel, toe, 0.0);
        // A heel-weighted taper is two-thirds down the octave scale at the
        // midpoint of the treadle; toe-weighted, two-thirds up it.
        let heel_weight = sweep_hz(0.5, heel, toe, 1.0);
        let toe_weight = sweep_hz(0.5, heel, toe, -1.0);
        assert!(heel_weight < middle * 0.6, "heel weight {}", heel_weight);
        assert!(toe_weight > middle * 1.6, "toe weight {}", toe_weight);
        // The ends are the ends whatever the taper: the hardware never lost
        // its stop at either side, and neither does this.
        assert!((sweep_hz(0.0, heel, toe, -1.0) - heel).abs() < 1e-3);
        assert!((sweep_hz(1.0, heel, toe, 1.0) - toe).abs() < 1e-2);
        // And the taper is a bias, not a shuffle: each taper stays strictly
        // up the scale as the treadle travels.
        for &taper in &[-1.0, -0.4, 0.0, 0.6, 1.0] {
            let mut previous = sweep_hz(0.0, heel, toe, taper);
            for i in 1..=32 {
                let t = i as f32 / 32.0;
                let next = sweep_hz(t, heel, toe, taper);
                assert!(next > previous, "t {t} taper {taper} went backwards");
                previous = next;
            }
        }
    }

    #[test]
    fn the_poles_stay_inside_the_circle_across_the_whole_sweep() {
        // The tank's loop is stable while `f² + 2f/q` stays under four —
        // the clamp spends a tenth of that — so: for every position,
        // voice, Q and oversampled rate the parameters offer, the
        // denominator the loop actually runs keeps its roots in the unit
        // circle (Jury's conditions, degree two).
        for &t in &[0.0, 0.1, 0.25, 0.5, 0.75, 0.9, 1.0] {
            for voice in VOICES {
                for &q in &[0.7, 1.0, 2.0, 6.0, 12.0] {
                    for mode in Oversampling::ALL {
                        let rate = RATE as f64 * mode.factor() as f64;
                        let fc = sweep_hz(t, voice.heel_hz, voice.toe_hz, voice.taper);
                        let s = tune(voice.circuit, t, fc, voice.heel_hz, q, rate);
                        let a1 = s.f * s.f - 2.0 + s.f * s.dq;
                        let a2 = 1.0 - s.f * s.dq;
                        assert!(
                            a2.abs() < 1.0,
                            "voice {} t {t} q {q} {mode:?}: a2 {a2}",
                            voice.name
                        );
                        assert!(
                            a1.abs() < 1.0 + a2,
                            "voice {} t {t} q {q} {mode:?}: a1 {a1}",
                            voice.name
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn the_filter_passes_its_corner_and_nothing_like_it_elsewhere() {
        let controls = classic();
        let corner = sweep_hz(0.5, controls.heel_hz, controls.toe_hz, controls.taper);
        let at_corner = gain_at(&controls, corner);
        assert!((at_corner - 1.0).abs() < 0.02, "peak gain {}", at_corner);
        // An octave down the skirt is falling; six Q is a wall, not a hill.
        let below = gain_at(&controls, corner / 2.0);
        let above = gain_at(&controls, corner * 2.0);
        assert!(below < 0.6, "octave below: {}", below);
        assert!(above < 0.6, "octave above: {}", above);
    }

    #[test]
    fn the_treadle_walks_the_passband_up_the_spectrum() {
        // The sweep's whole idea in one assertion pair: a tone the heel
        // keeps out, the toe lets through — and one the other way round.
        // Six Q, so a Q-wide miss of the passband is worth tens of
        // decibels and the margins below are never in doubt.
        let low = Controls {
            position: 0.0,
            ..classic()
        };
        let high = Controls {
            position: 1.0,
            ..classic()
        };
        let heel_3000 = gain_at(&low, 3_000.0);
        let toe_3000 = gain_at(&high, 3_000.0);
        assert!(heel_3000 < 0.03, "heel at 3 kHz: {}", heel_3000);
        assert!(toe_3000 > 0.4, "toe at 3 kHz: {}", toe_3000);
        let heel_400 = gain_at(&low, 400.0);
        let toe_400 = gain_at(&high, 400.0);
        assert!(heel_400 > 0.1, "heel at 400 Hz: {}", heel_400);
        assert!(
            heel_400 > toe_400 * 5.0,
            "heel {} toe {}",
            heel_400,
            toe_400
        );
    }

    #[test]
    fn playing_harder_opens_the_vowel_when_the_envelope_is_asked_to() {
        // The same tone, the same pedal at the heel, two decades of level
        // apart. With the follower wired out, level changes the sound not
        // at all; wired in, the loud one drags the corner frequency up to
        // the probe and the quiet one leaves it down at the heel.
        let quiet = 0.01f32; // −40 dB: a third of the scale, and far below loud.
        let loud = 0.9f32;
        let probe = 3_000.0;
        // Two Q: wide enough that the loud note's corner, one-third of an
        // octave above the probe, still reads near unity there.
        let off = Controls {
            q: 2.0,
            ..classic()
        };
        let on = Controls {
            position: 0.0,
            env_amount: 1.0,
            ..off
        };
        let measure = |controls: &Controls, level: f32| {
            let out = run(controls, 1.5, |i| {
                level * (2.0 * std::f32::consts::PI * probe * i as f32 / RATE).sin()
            });
            amplitude(&out[(RATE as usize / 2)..], probe) / level
        };
        // Without the follower the filter never hears how loud the note is:
        // both levels ride it with the same gain.
        let (quiet_off, loud_off) = (measure(&off, quiet), measure(&off, loud));
        assert!(
            (quiet_off - loud_off).abs() < 0.02,
            "linear without the follower"
        );
        // With it, the loud note has opened the filter onto the probe and
        // the quiet one — a third of the scale up at −40 dB — has not.
        let (quiet_on, loud_on) = (measure(&on, quiet), measure(&on, loud));
        assert!(loud_on > 0.7, "loud at the probe: {}", loud_on);
        assert!(
            loud_on > quiet_on + 0.3,
            "quiet {} loud {}",
            quiet_on,
            loud_on
        );
    }

    #[test]
    fn the_trim_trims() {
        let flat = Controls {
            q: 2.0,
            ..classic()
        };
        let lifted = Controls {
            gain_db: 6.0,
            ..flat
        };
        let corner = sweep_hz(0.5, flat.heel_hz, flat.toe_hz, flat.taper);
        let ratio = gain_at(&lifted, corner) / gain_at(&flat, corner);
        assert!((ratio - 2.0).abs() < 0.05, "+6 dB is a factor of {}", ratio);
    }

    #[test]
    fn silence_is_the_one_signal_it_cannot_colour() {
        let controls = Controls::default();
        let out = run(&controls, 0.5, |_| 0.0);
        assert!(out.iter().all(|sample| *sample == 0.0));
        assert_eq!(Wah::new(RATE, &controls).env_norm, 0.0);
    }

    #[test]
    fn a_quiet_input_never_moves_the_filter() {
        // The follower floor at work: −70 dB of nothing with the envelope
        // wired all the way up should still sit at the heel.
        let controls = Controls {
            position: 0.0,
            env_amount: 1.0,
            ..classic()
        };
        let level = 0.0003f32; // −70 dB: under the scale's floor entirely.
        let out = run(&controls, 1.0, |i| {
            level * (2.0 * std::f32::consts::PI * 3_000.0 * i as f32 / RATE).sin()
        });
        let tail = &out[(RATE as usize / 2)..];
        let gain = amplitude(tail, 3_000.0) / level;
        assert!(gain < 0.05, "floor lifted the heel: gain {}", gain);
    }

    #[test]
    fn every_shipped_voice_is_a_circuit_and_not_a_fault() {
        // Four boxes, four identities: each voice at both sweep ends, at
        // a level none of the buffers finds, answers its corner exactly
        // as its own white line says it will — which for the modern one
        // is unity, for the bump circuits the bump, and for the trap a
        // hole. And nobody's resonance runs out of the range the Q
        // parameter promises.
        for voice in VOICES {
            for position in [0.0, 1.0] {
                let controls = Controls {
                    position,
                    env_amount: 0.0,
                    heel_hz: voice.heel_hz,
                    toe_hz: voice.toe_hz,
                    q: voice.q,
                    taper: voice.taper,
                    gain_db: 0.0,
                    circuit: voice.circuit,
                    oversampling: Oversampling::Off,
                };
                let corner = sweep_hz(position, voice.heel_hz, voice.toe_hz, voice.taper);
                let measured = gain_at_level(&controls, corner, 0.05);
                let line = response_db(
                    voice.circuit,
                    position,
                    corner,
                    voice.heel_hz,
                    voice.q,
                    0.0,
                    RATE,
                    corner,
                );
                let predicted = 10f32.powf(line / 20.0);
                assert!(
                    (measured / predicted - 1.0).abs() < 0.06,
                    "{} at {}: engine {measured}, line {predicted}",
                    voice.name,
                    position
                );
            }
            assert!(
                (0.7..=12.0).contains(&voice.q),
                "{} q out of range",
                voice.name
            );
        }
    }

    #[test]
    fn the_line_says_what_the_engine_does_on_every_circuit() {
        // The strip's white line and the sound are one arithmetic, so on
        // every circuit, every sweep end and a probe between them, a
        // small signal through the engine comes back within a decibel of
        // what the line draws for it.
        for circuit in Circuit::ALL {
            let base = Controls {
                circuit,
                oversampling: Oversampling::Off,
                ..classic()
            };
            for (pos, probe) in [(0.0f32, 150.0f32), (0.5, 600.0), (1.0, 2_500.0)] {
                let controls = Controls {
                    position: pos,
                    q: 2.0,
                    ..base
                };
                let fc = sweep_hz(pos, controls.heel_hz, controls.toe_hz, controls.taper);
                let measured = 20.0 * gain_at_level(&controls, probe, 0.05).max(1e-6).log10();
                let line = response_db(circuit, pos, fc, controls.heel_hz, 2.0, 0.0, RATE, probe);
                assert!(
                    (measured - line).abs() < 1.0,
                    "{circuit:?} t {pos} probe {probe}: engine {measured}, line {line}"
                );
            }
        }
    }

    #[test]
    fn the_bump_stands_where_the_players_hear_it() {
        // The vintage box's heel wails: its corner stands seven and a
        // half decibels over the trim there and eases to the trim at the
        // toe. The hot one stands ten over. The modern measured none at
        // either end — the flat model is a choice, not a law.
        let heel = response_db(Circuit::Vintage, 0.0, 400.0, 400.0, 3.0, 0.0, RATE, 400.0);
        assert!((heel - 7.5).abs() < 0.1, "the vintage heel reads {heel}");
        let toe = response_db(
            Circuit::Vintage,
            1.0,
            2_200.0,
            400.0,
            3.0,
            0.0,
            RATE,
            2_200.0,
        );
        assert!(toe.abs() < 0.1, "the vintage toe reads {toe}");
        let hot = response_db(Circuit::Hotwire, 0.0, 400.0, 400.0, 3.0, 0.0, RATE, 400.0);
        assert!((hot - 10.0).abs() < 0.1, "the hotwire heel reads {hot}");
        for t in [0.0, 0.5, 1.0] {
            let flat = response_db(Circuit::Modern, t, 900.0, 400.0, 3.0, 0.0, RATE, 900.0);
            assert!(flat.abs() < 0.1, "the modern corner moved at t {t}: {flat}");
        }
        // And the engine, at a level its buffers find linear.
        let controls = Controls {
            position: 0.0,
            circuit: Circuit::Vintage,
            q: 2.0,
            ..classic()
        };
        let gain = gain_at_level(&controls, controls.heel_hz, 0.05);
        assert!(
            (gain - 10f32.powf(7.5 / 20.0)).abs() < 0.15,
            "the engine's heel stands at {gain}"
        );
    }

    #[test]
    fn the_skirts_climb_steeper_with_the_sweep_on_the_aging_circuits() {
        // A fixed coil damped by one bias measures far narrower at the
        // top of its travel than at the bottom: the drop a fifth above
        // the corner, read against the corner's own answer so the bump
        // cancels, must grow as the corner climbs on the two circuits
        // that say so — and stand still on the buffered one.
        for circuit in [Circuit::Vintage, Circuit::Hotwire] {
            let fifth_drop = |t: f32| {
                let fc = sweep_hz(t, 350.0, 2_200.0, 0.0);
                let q = if circuit == Circuit::Vintage {
                    2.2
                } else {
                    3.5
                };
                response_db(circuit, t, fc, 350.0, q, 0.0, RATE, fc)
                    - response_db(circuit, t, fc, 350.0, q, 0.0, RATE, fc * 1.15)
            };
            let (low, high) = (fifth_drop(0.0), fifth_drop(1.0));
            assert!(
                high > low + 1.0,
                "{circuit:?}: heel {low} dB, toe {high} dB"
            );
        }
        // And the buffered box holds its shape over the travel — read at
        // the rate its engine actually runs at, which the ratio switch
        // now decides. At 8× the same fifth above the corner falls the
        // same few decibels at either end of the sweep: that is what
        // "the buffering hides the coil" costs and buys.
        let flat_drop = |t: f32, rate: f32| {
            let fc = sweep_hz(t, 350.0, 2_200.0, 0.0);
            response_db(Circuit::Modern, t, fc, 350.0, 2.2, 0.0, rate, fc)
                - response_db(Circuit::Modern, t, fc, 350.0, 2.2, 0.0, rate, fc * 1.15)
        };
        let (heel, toe) = (flat_drop(0.0, RATE * 8.0), flat_drop(1.0, RATE * 8.0));
        assert!(
            (heel - toe).abs() < 0.15,
            "the modern shape travelled at 8×: heel {heel} dB, toe {toe} dB"
        );
        // And the same shape at 1× gives up part of its skirt over the
        // travel — a wide band up high simply cannot ring the way the
        // maths says at one sample per hertz, and the missing steepness
        // is aliased, not absent. That is the other half of the reason
        // the family ships 8×.
        assert!(
            flat_drop(1.0, RATE) < flat_drop(0.0, RATE) - 0.3,
            "the cheap rate kept the shape it should lose: heel {}, toe {}",
            flat_drop(0.0, RATE),
            flat_drop(1.0, RATE)
        );
    }

    #[test]
    fn the_trap_hollows_and_the_path_elsewhere_stands_at_the_trim() {
        // The phase-elimination box carries a hole, not a peak: at the
        // corner a twenty-decibel absence, and everywhere away from it
        // the level the trim says — a wah that never bumps because it
        // never boosts.
        for (fc, heel, q) in [(400.0f32, 400.0f32, 1.5f32), (2_000.0, 400.0, 3.0)] {
            let hole = response_db(Circuit::Peo, 0.5, fc, heel, q, 0.0, RATE, fc);
            assert!(hole < -18.0, "the hole at {fc} Hz is only {hole} dB deep");
            for hz in [fc / 8.0, fc / 3.0, fc * 3.0, fc * 8.0] {
                let far = response_db(Circuit::Peo, 0.5, fc, heel, q, 0.0, RATE, hz);
                assert!(far.abs() < 1.0, "the level at {hz} Hz wandered to {far} dB");
            }
        }
        for hz in [60.0, 200.0, 900.0, 5_000.0, 12_000.0] {
            assert!(
                response_db(Circuit::Peo, 0.5, 400.0, 400.0, 1.5, 0.0, RATE, hz) < 0.2,
                "the trap boosted at {hz} Hz"
            );
        }
    }

    #[test]
    fn loud_playing_meets_the_buffers_and_stays_inside_the_box() {
        // The hot box asks to be clipped: a shout at its corner comes
        // back compressed against its own small-signal answer, bounded
        // far inside the level that was swung at it. The modern box,
        // biased for headroom, is still the linear filter the player set
        // at a level that already finds the hot box's knees.
        let hot = Controls {
            position: 0.0,
            circuit: Circuit::Hotwire,
            q: 2.0,
            ..classic()
        };
        let corner = hot.heel_hz;
        let quiet = gain_at_level(&hot, corner, 0.05);
        let loud = gain_at_level(&hot, corner, 3.0);
        assert!(
            loud < quiet * 0.7,
            "the hot buffer passed the shout untouched: {loud} vs {quiet}"
        );
        let shout = run(&hot, 0.5, |i| {
            3.0 * (2.0 * std::f32::consts::PI * corner * i as f32 / RATE).sin()
        });
        let peak = shout.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(
            peak < 2.0,
            "the stage passed {peak} of a three-full-scale shout"
        );
        let modern = Controls {
            position: 0.0,
            circuit: Circuit::Modern,
            q: 2.0,
            ..classic()
        };
        let (m_quiet, m_loud) = (
            gain_at_level(&modern, corner, 0.05),
            gain_at_level(&modern, corner, 0.5),
        );
        assert!(
            (m_loud - m_quiet).abs() < 0.03,
            "the modern box coloured a half-scale note: {m_quiet} vs {m_loud}"
        );
    }

    #[test]
    fn every_path_carries_the_same_latency() {
        // The number the host is told, and both roads actually paid: an
        // impulse answers nothing at all until the thirty-second sample
        // whatever ratio the player is running.
        assert_eq!(Wah::new(RATE, &classic()).latency(), 32);
        for mode in Oversampling::ALL {
            let controls = Controls {
                oversampling: mode,
                ..classic()
            };
            let out = run(&controls, 0.02, |i| if i == 400 { 1.0 } else { 0.0 });
            assert!(
                out[..LATENCY].iter().all(|s| *s == 0.0),
                "{mode:?} spoke early"
            );
        }
    }

    #[test]
    fn every_ratio_reaches_the_engine_under_its_own_fade() {
        // The switch is honest: whatever ratio is asked for, the engine
        // ends up running there, and it gets there through the walk to
        // silence rather than through a click.
        let start = Controls {
            oversampling: Oversampling::Off,
            ..classic()
        };
        let mut wah = Wah::new(RATE, &start);
        let block = [0.0; BLOCK];
        let mut out = [0.0; BLOCK];
        for mode in Oversampling::ALL {
            let controls = Controls {
                oversampling: mode,
                ..classic()
            };
            // The walk spends sixty-four samples each way; four blocks
            // is its whole budget with room to spare.
            for _ in 0..4 {
                wah.process_mono(&controls, &block, &mut out);
            }
            assert_eq!(wah.mode, mode, "{mode:?} never reached the engine");
            assert_eq!(wah.fade, 1.0, "{mode:?} is still mid-walk");
        }
    }

    #[test]
    fn walking_from_one_box_to_another_settles_at_the_new_boxes_answer() {
        // The circuit switch under a held note: a quarter second of the
        // bump box, then the trap — and after the walk, the same note
        // rides the trap's answer at the corner. The hole, not the bump.
        // The note is a whisper on purpose: the line is the small-signal
        // truth, and a driven coil leans the trap's corner down (the
        // squelch), so a shouted probe would rightly disagree with it.
        let vintage = Controls {
            circuit: Circuit::Vintage,
            ..classic()
        };
        let peo = Controls {
            circuit: Circuit::Peo,
            ..classic()
        };
        let probe = sweep_hz(0.5, vintage.heel_hz, vintage.toe_hz, vintage.taper);
        let mut wah = Wah::new(RATE, &vintage);
        let total = RATE as usize;
        let mut out = vec![0.0; total];
        let mut block_in = [0.0; BLOCK];
        let mut block_out = [0.0; BLOCK];
        let mut start = 0;
        while start < total {
            let n = BLOCK.min(total - start);
            for (i, sample) in block_in[..n].iter_mut().enumerate() {
                *sample =
                    0.05 * (2.0 * std::f32::consts::PI * probe * (start + i) as f32 / RATE).sin();
            }
            let controls = if start < RATE as usize / 4 {
                &vintage
            } else {
                &peo
            };
            wah.process_mono(controls, &block_in[..n], &mut block_out[..n]);
            out[start..start + n].copy_from_slice(&block_out[..n]);
            start += n;
        }
        let tail = &out[(RATE as usize * 3 / 4)..];
        let gain = amplitude(tail, probe) / 0.05;
        let line = response_db(
            Circuit::Peo,
            0.5,
            probe,
            peo.heel_hz,
            peo.q,
            0.0,
            RATE,
            probe,
        );
        let predicted = 10f32.powf(line / 20.0);
        assert!(
            (gain - predicted).abs() < 0.03,
            "settled at {gain}, the line says {predicted}"
        );
        // And nothing in the walk ran away: the crossfade's whole trick
        // is that nobody hears it. A whisper in, a whisper out — the
        // bound is the box's ceiling for this level, not a shout.
        assert!(out.iter().all(|s| s.abs() < 0.5));
    }

    #[test]
    fn oversampling_is_transparent_when_the_box_is_linear_and_matters_when_it_is_not() {
        // The switch's two-sided promise, told by the two boxes that
        // embody it, both with the heel up at 3 kHz where a clipped
        // note's own harmonics reach past Nyquist by the ninth — where
        // a digging player puts a clipping wah and where folding is
        // what the ear loses. The buffered box, whose buffers pass a
        // half-scale note at exact unity and whose coil never saturates,
        // answers the same at either ratio: linear filters and honest
        // FIRs commute, and the extra computation buys nothing the ear
        // can hear. The hot box at the same corner and a shout of its
        // own answers differently at each ratio — that difference is
        // the aliasing the switch exists to remove. Had the two answers
        // agreed, the cheap path would have been the truthful one and
        // the switch a lie.
        let drive = |circuit: Circuit, mode: Oversampling, level: f32| -> Vec<f32> {
            let controls = Controls {
                position: 0.0,
                q: 2.0,
                heel_hz: 3_000.0,
                toe_hz: 3_000.0,
                circuit,
                oversampling: mode,
                ..classic()
            };
            run(&controls, 0.5, |i| {
                level * (2.0 * std::f32::consts::PI * controls.heel_hz * i as f32 / RATE).sin()
            })
        };
        let rms = |x: &[f32]| (x.iter().map(|s| s * s).sum::<f32>() / x.len() as f32).sqrt();
        fn tail(x: &[f32]) -> &[f32] {
            &x[(RATE as usize / 4)..]
        }
        let differ = |a: &[f32], b: &[f32]| {
            rms(a
                .iter()
                .zip(b)
                .map(|(x, y)| x - y)
                .collect::<Vec<_>>()
                .as_slice())
        };
        let (bare, over) = (
            drive(Circuit::Modern, Oversampling::Off, 0.5),
            drive(Circuit::Modern, Oversampling::X8, 0.5),
        );
        let loudness = rms(tail(&bare)).max(1e-6);
        let diff = differ(tail(&bare), tail(&over));
        assert!(
            diff < loudness * 0.01,
            "the resampler coloured the linear box: {diff} against {loudness}"
        );
        let (bare, over) = (
            drive(Circuit::Hotwire, Oversampling::Off, 2.5),
            drive(Circuit::Hotwire, Oversampling::X8, 2.5),
        );
        let loudness = rms(tail(&bare));
        let diff = differ(tail(&bare), tail(&over));
        assert!(
            diff > loudness * 0.05,
            "clipping at 1× and 8× answered the same: the switch is idle ({diff} of {loudness})"
        );
    }
}
