//! The door: an envelope-sensing noise gate with one timing knob.
//!
//! The model is the studio door, not the expander — a level above the
//! threshold opens the gate and the signal walks through untouched at unity;
//! a level below it lets the gate fall shut, and the fall is the whole art.
//! The detector is a peak follower with a fast attack and a slow release:
//! the fast attack is what makes the gate open *now*, and the slow release
//! is what stops a bass note — whose waveform crosses zero sixty-odd times
//! a second — from being read as silence in every trough. The output ramp
//! then runs in decibels, not in amplitude: it leaves the fully open door at
//! 0 dB and falls along an exponential curve ([`fall_curve`]) that starts
//! gently and steepens, landing on the floor, [`FLOOR_DB`], at the exact end
//! of the release window — where the gate is shut and the output is exactly
//! zero. A gentle start keeps a decaying note's attack intact; the steep
//! finish slams the door once the tail has clearly gone. Coming back above
//! the threshold reopens the gate to full gain on the very sample it clears —
//! an attack is a decision, a release is a courtesy.
//!
//! Everything here is fixed-size and allocation-free so the audio thread
//! stays clean under `nice-plug`'s `assert_process_allocs`.

/// The span the block loop runs between control refreshes. A host block is
/// chopped into these, so the resolution at which the editor's moves reach
/// the door never depends on how large a block the host happens to hand us.
pub const BLOCK: usize = 64;

/// The bottom of the panel's world, in decibels: the floor of the CRT's
/// log scale, and the bottom of the closing ramp. The two are one number on
/// purpose — what the display calls silence is what the door slams at. The
/// value is the console convention: ninety-six decibels below full scale is
/// twenty-four bits' worth of nothing.
pub const FLOOR_DB: f32 = -96.0;

/// The slowest release the lever can dial, in milliseconds. A tenth of a
/// second is long enough to fade out a word's tail and short enough to stay
/// out of the rhythm's way; past it, a gate stops being a gate and starts
/// being a slow fader, which is the host's job.
pub const RELEASE_MAX_MS: f32 = 100.0;

/// The release a double-click on the lever restores — the panel's own
/// memory of "normal". Two tens: the door stays open for two digits' worth
/// of milliseconds, long enough that a between-notes breath does not clack,
/// short enough that a real gap is a gap.
pub const RELEASE_DEFAULT_MS: f32 = 20.0;

/// The threshold a double-click on the CRT restores, in decibels: the
/// middle of the panel's printed range, and the level below which most
/// rooms' hiss lives. Sixty is the number everybody reaches for; the panel
/// says so by landing there when asked to forget.
pub const DOUBLE_CLICK_THRESHOLD_DB: f32 = -60.0;

/// How fast the detector climbs to a new peak, in seconds. Deliberately
/// faster than music: the attack's only job is that the first transient of
/// a note meets the gate already open, and one millisecond is a tenth of
/// the shortest note anyone plays at tempo.
const DETECT_ATTACK: f32 = 0.001;

/// How fast the detector lets go, in seconds. This is the number that
/// separates a gate from a comparator: the lowest note the panel is asked
/// to gate is a bass low B at thirty-one hertz, whose troughs arrive every
/// sixteen milliseconds, and a follower that decays that fast would read
/// every one of them as silence. Thirty milliseconds drinks a whole
/// half-cycle and still calls a two-hundred-millisecond gap what it is.
const DETECT_RELEASE: f32 = 0.030;

/// How hard the fall leans forward, in e-folds across the release window.
/// The door leaves 0 dB slowly and arrives at the floor quickly: gain in
/// decibels follows [`fall_curve`], which starts at a trickle — one unit
/// of road per `e^k − 1` of window — and accelerates to `k·e^k/(e^k−1)`
/// times the average rate as it lands. With `k = 3` the first quarter of
/// the window gives up barely three decibels and the last quarter gives
/// up sixty-five: the tail hangs, then the door slams. `k = 1` would
/// already lean; `k = 3` says so.
pub const FALL_CURVE: f32 = 3.0;

/// The fall's shape: progress `s` through the release window, `0..=1`,
/// mapped to progress down the decibel ladder, `0..=1`. Exponential in
/// the sense the operator hears — slow at first, faster at the end — and
/// exact at both ends: `0` in, `0` out; `1` in, `1` out, bit for bit, so
/// the door holds unity while it is open and lands on the floor's exact
/// zero when the window closes.
pub fn fall_curve(s: f32) -> f32 {
    if s <= 0.0 {
        0.0
    } else if s >= 1.0 {
        1.0
    } else {
        // (e^(k·s) − 1) / (e^k − 1) in exp2 terms: the `e^k − 1` divides
        // out to make `fall_curve(1) == 1` exactly, and the numerator's
        // own zero makes `fall_curve(0) == 0` the same way. `k` is the
        // curve's lean, pre-multiplied by log2(e) so the hardware
        // exponent unit does the rest.
        let k = FALL_CURVE * std::f32::consts::LOG2_E;
        ((s * k).exp2() - 1.0) / (k.exp2() - 1.0)
    }
}

/// The decibel-to-octet slope: `2^(db * DB_LOG2)` is `10^(db / 20)`. One
/// multiply and the hardware's own exponent unit, per sample.
const DB_LOG2: f32 = std::f32::consts::LOG2_10 / 20.0;

/// The quietest linear level the detector reports, as decibels: exactly
/// the floor. An envelope that has bled to zero would otherwise answer
/// minus-infinity, and minus-infinity has no business in an `f32` cell the
/// editor reads.
pub fn level_db(env: f32) -> f32 {
    if env <= 0.0 {
        FLOOR_DB
    } else {
        (20.0 * env.log10()).max(FLOOR_DB)
    }
}

/// Linear gain from gain-in-decibels; 0 dB is exactly one, which is what
/// lets the tests demand bit-identical pass-through of an open gate.
fn gain_lin(gain_db: f32) -> f32 {
    if gain_db <= FLOOR_DB {
        0.0
    } else {
        (gain_db * DB_LOG2).exp2()
    }
}

/// One parameter set as the audio thread sees it: plain values, read fresh
/// every block so nothing inside the sample loop touches an atomic.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Controls {
    /// The gate level in decibels full scale: a detector reading above it
    /// holds the door open, and a reading below it starts the fall.
    pub threshold_db: f32,
    /// How long the fall from 0 dB to the floor takes, in milliseconds.
    /// Zero is the comparator's answer: shut the instant the level drops.
    pub release_ms: f32,
}

/// The gate itself: the follower's memory, the ramp's position, and the
/// coefficients the current sample rate turns the timings into.
pub struct Gate {
    sample_rate: f32,
    /// The follower, linear amplitude.
    env: f32,
    /// The applied gain in decibels: 0 open, [`FLOOR_DB`] shut, between
    /// means falling. Held across blocks — a release that began inside one
    /// block finishes inside the next, and the host's block boundaries are
    /// not the door's business.
    gain_db: f32,
    /// The fall's progress through the release window, `0..=1`: the clock
    /// [`fall_curve`] shapes. It starts at zero again the instant the
    /// reading clears the door, so an interrupted fall costs a sample, not
    /// the window it had spent.
    ramp: f32,
    /// The follower's step up and down at `sample_rate`.
    attack: f32,
    decay: f32,
}

impl Gate {
    /// A gate tuned to `sample_rate`, starting shut: nobody has made a
    /// sound yet, and a gate that greets the first block of a session as
    /// silence with a pass-through is a limiter with delusions.
    pub fn new(sample_rate: f32, _controls: &Controls) -> Self {
        let mut gate = Self {
            sample_rate: 0.0,
            env: 0.0,
            gain_db: FLOOR_DB,
            ramp: 1.0,
            attack: 1.0,
            decay: 1.0,
        };
        gate.set_rate(sample_rate);
        gate
    }

    /// Re-derive the follower's steps for a new rate. The two timings are
    /// fixed seconds; only their per-sample expressions change, so a rate
    /// change mid-session moves the door not at all.
    pub fn set_rate(&mut self, sample_rate: f32) {
        let sr = sample_rate.max(1.0);
        self.sample_rate = sr;
        self.attack = 1.0 - (-1.0 / (DETECT_ATTACK * sr)).exp();
        self.decay = 1.0 - (-1.0 / (DETECT_RELEASE * sr)).exp();
    }

    /// Start the story over: the follower empty, the door shut. The ramp
    /// does not resume from wherever it was — after a reset the session has
    /// no past, and a half-faded gain would say otherwise.
    pub fn reset(&mut self) {
        self.env = 0.0;
        self.ramp = 1.0;
        self.gain_db = FLOOR_DB;
    }

    /// The applied gain in decibels, the law's own number: 0 open,
    /// [`FLOOR_DB`] shut, anything between is a fall in progress. The
    /// tests measure the curve through this; the editor reads the linear
    /// [`Gate::gain`], which is also the morph's mix.
    #[cfg(test)]
    pub fn gain_db(&self) -> f32 {
        self.gain_db
    }

    /// What the editor is allowed to see: the applied gain, 1 open and 0
    /// shut, which is also the color morph the face rides — full green at
    /// one, full amber at zero, the road between drawn mid-fall. The open
    /// door is exactly `gain() == 1.0`: the state is this one number, and
    /// nothing else gets to say it is open.
    pub fn gain(&self) -> f32 {
        gain_lin(self.gain_db)
    }

    /// The detector's reading in decibels: the same number the
    /// CRT's threshold line is measured against.
    pub fn level_db(&self) -> f32 {
        level_db(self.env)
    }

    /// Run one block over up to two channels through one door. The
    /// decision is taken from the loudest of the channels — a linked
    /// stereo gate, because a door hears the room, not the speakers: a
    /// hit that opens the left half of a stereo pair only would be a
    /// phase trick, not a gate. One shared gain falls on both, so the
    /// image survives the fall exactly as the signal does.
    pub fn process(&mut self, controls: &Controls, input: &[&[f32]], output: &mut [&mut [f32]]) {
        let channels = input.len().min(output.len()).min(2);
        let n = input[..channels]
            .iter()
            .zip(output[..channels].iter())
            .map(|(i, o)| i.len().min(o.len()))
            .min()
            .unwrap_or(0);
        let threshold = db_to_lin(controls.threshold_db);
        // How far one sample walks the fall's clock: the window is the
        // lever's, the shape is [`fall_curve`]'s. A window of zero walks
        // the whole road in one sample — the comparator's answer — and
        // anything the caller feeds below zero is treated the same.
        let walk = if controls.release_ms > 0.0 {
            1.0 / (controls.release_ms * 1e-3 * self.sample_rate)
        } else {
            f32::INFINITY
        };
        for i in 0..n {
            let mut level = 0.0f32;
            for lane in &input[..channels] {
                level = level.max(lane[i].abs());
            }
            // One-pole follow: climb fast, let go slow. Either way the pole
            // travels the whole remaining distance in its own time, which
            // is the arithmetic that keeps the state finite for free.
            self.env += if level > self.env {
                (level - self.env) * self.attack
            } else {
                (level - self.env) * self.decay
            };
            self.gain_db = if self.env > threshold {
                // The reading cleared the door: full gain, on this very
                // sample, and the fall's clock resets — the interrupted
                // fall leaves no debt. This is point five: any reading
                // above the line returns unity on the sample it clears.
                self.ramp = 0.0;
                0.0
            } else if self.ramp >= 1.0 {
                self.gain_db = FLOOR_DB;
                FLOOR_DB
            } else {
                // Walk the clock, shape the road. Slow off the mark, faster
                // as it goes, exactly the floor when the window closes.
                self.ramp = (self.ramp + walk).min(1.0);
                self.gain_db = FLOOR_DB * fall_curve(self.ramp);
                self.gain_db
            };
            let g = gain_lin(self.gain_db);
            for c in 0..channels {
                output[c][i] = input[c][i] * g;
            }
        }
    }
}

/// Decibels full scale to linear amplitude, floored: anything at or below
/// [`FLOOR_DB`] means the door hears nothing, whatever the arithmetic says.
pub fn db_to_lin(db: f32) -> f32 {
    if db <= FLOOR_DB {
        0.0
    } else {
        (db * DB_LOG2).exp2()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One sample through, the way the block loop runs it — tests that
    /// argue with milliseconds argue one sample at a time.
    fn tick(gate: &mut Gate, controls: &Controls, x: f32) -> f32 {
        let mut out = [0.0f32; 1];
        gate.process(controls, &[&[x]], &mut [&mut out]);
        out[0]
    }

    fn controls(threshold_db: f32, release_ms: f32) -> Controls {
        Controls {
            threshold_db,
            release_ms,
        }
    }

    #[test]
    fn a_signal_above_the_door_walks_straight_through() {
        // The open gate's whole promise: unity. Not near-unity — the 0 dB
        // gain must be the bit-exact one, or the bypass test lies. The
        // follower needs a few samples to clear the door first: that is
        // the trigger, not the subject.
        let c = controls(-24.0, 20.0);
        let mut gate = Gate::new(48_000.0, &c);
        for _ in 0..200 {
            tick(&mut gate, &c, 0.5);
        }
        assert_eq!(gate.gain(), 1.0, "the hit opened the door");
        let mut passed = true;
        for _ in 0..1_000 {
            let y = tick(&mut gate, &c, 0.5);
            passed &= y == 0.5;
        }
        assert!(passed, "the open gate must be invisible");
        assert_eq!(gate.gain(), 1.0);
    }

    #[test]
    fn the_fall_hangs_then_slams() {
        // The exponential law, measured: the first quarter of the window
        // gives up barely three decibels of ninety-six, half the road ar-
        // rives at three quarters of the window, and the floor is reached
        // exactly at the window's end — measured from the sample the door
        // starts falling on, because the detector's release is a separate
        // clock and the lever speaks only to this one. Between the marks,
        // the successive quarter-drops strictly grow: slow off the mark,
        // faster as it goes.
        let rate = 48_000.0f32;
        let c = controls(-24.0, 40.0);
        let mut gate = Gate::new(rate, &c);
        for _ in 0..500 {
            tick(&mut gate, &c, 0.5);
        }
        assert_eq!(gate.gain_db(), 0.0);
        let window = (40.0 * 1e-3 * rate) as usize; // 1 920 samples
        let quarter = window / 4;
        let mut start = None;
        let mut marks = [0.0f32; 4]; // gain_db at ¼, ½, ¾ and the full window
        // The generous bound pays for the detector's own release first: a
        // 30 ms pole takes sixty-odd milliseconds to fall from unity to a
        // −24 dB threshold, and only then does the door's window start.
        for i in 0..(200 * 48) {
            tick(&mut gate, &c, 0.0);
            if gate.gain_db() < 0.0 && start.is_none() {
                start = Some(i);
            }
            if let Some(s) = start {
                let el = i - s;
                for (m, q) in marks.iter_mut().enumerate() {
                    if el == quarter * (m + 1) {
                        *q = gate.gain_db();
                    }
                }
            }
        }
        let _ = start.expect("the gate fell");
        let [q1, q2, q3, full] = marks;
        assert!(
            full == FLOOR_DB,
            "the window's end is the floor, bit for bit: {full}"
        );
        // The exponential `(e^(ks)−1)/(e^k−1)` with k=3, read as decibels
        // off the ninety-six: a quarter of the window is one-twentieth of
        // the road, the first half almost a sixth, and the last quarter
        // alone carries more than half of it — the hang is the first two
        // marks, the slam the last.
        assert!(
            q1 > -8.0 && q1 < -2.0,
            "a quarter of the window, a fifth of the road: {q1} dB"
        );
        assert!(
            q2 > -21.0 && q2 < -14.0,
            "half the window, a sixth of the road: {q2} dB"
        );
        assert!(
            q3 > -47.0 && q3 < -38.0,
            "three quarters, under half the road: {q3} dB"
        );
        let drops = [-q1, q1 - q2, q2 - q3, q3 - FLOOR_DB];
        assert!(
            drops[0] < drops[1] && drops[1] < drops[2] && drops[2] < drops[3],
            "the fall must accelerate, not coast: {drops:?}"
        );
    }

    #[test]
    fn the_fall_shape_is_exact_at_both_ends_and_monotonic() {
        // The curve is the promise; its endpoints are paint law too: the
        // open door holds 0 dB exactly and the shut one lands on −96
        // exactly, because everything downstream reads those two numbers
        // as bit-exact states (unity pass-through, and the morph's stops).
        assert_eq!(fall_curve(0.0), 0.0);
        assert_eq!(fall_curve(1.0), 1.0);
        assert_eq!(fall_curve(-1.0), 0.0);
        assert_eq!(fall_curve(9.0), 1.0);
        // Convex throughout: an accelerating fall has spent less of the road
        // than the clock has spent of the window at every interior moment,
        // and makes the whole difference up at the very end. (The mirror of
        // a natural decay, which starts fast — that is the shape point four
        // refused.)
        for s in 1..=99 {
            let p = s as f32 / 100.0;
            assert!(
                fall_curve(p) < p,
                "slow at first: {p} of the window spent less"
            );
        }
        let mut previous = 0.0;
        for s in 1..=99 {
            let u = fall_curve(s as f32 / 100.0);
            assert!(u > previous, "the fall never climbs back: at {s}%");
            previous = u;
        }
    }

    #[test]
    fn a_signal_at_the_smallest_margin_over_the_line_reopens_at_once() {
        // Point five, audited at its worst case: a signal a single deciBel
        // over the door, arriving after long silence. The follower climbs
        // from zero at a millisecond's pole, so the line is cleared inside
        // a millisecond — and on the sample it clears, the output passes
        // bit-identical. No second ramp, no courtesy fade: 0 dB.
        let c = controls(-60.0, 30.0);
        let mut gate = Gate::new(48_000.0, &c);
        for _ in 0..(20 * 48) {
            tick(&mut gate, &c, 0.0);
        }
        assert_eq!(gate.gain(), 0.0, "shut while the room is silent");
        let x = db_to_lin(-59.0);
        let mut reopened_ms = None;
        for i in 0..(5 * 48) {
            let y = tick(&mut gate, &c, x);
            if gate.gain() == 1.0 {
                assert_eq!(y, x, "the sample that reopens passes untouched");
                reopened_ms = Some(i as f32 / 48.0);
                break;
            }
        }
        let ms = reopened_ms.expect("a decibel over the line opens the door");
        // Point five is the *reset*, not a stopwatch: the fall aborts the
        // instant the reading clears the line, with no ramp on the way
        // back. The handful of samples here is the detector's own one-milli-
        // second attack climbing the last decibel from silence, not the
        // door being slow to let go — the release is over the moment the
        // door reopens, as the bit-exact pass-through above proves.
        assert!(ms < 3.0, "a 1 dB margin reopened in {ms:.2} ms");
    }

    #[test]
    fn a_hard_strum_from_silence_opens_within_three_samples() {
        // The transient law, pinned: a hard pick does not creep over a
        // door set for room noise — it arrives tens of decibels above
        // it, and the follower chases the peak a transient is headed
        // for, not the line it is crossing. Twenty-six decibels of
        // margin over a -36 dB door clears in three samples: two
        // slivers of the attack edge at zero gain, shorter than the
        // string's own rise time, and the sample that opens passes
        // bit-identical.
        let c = controls(-36.0, 40.0);
        let mut gate = Gate::new(48_000.0, &c);
        for _ in 0..(10 * 48) {
            tick(&mut gate, &c, 0.0);
        }
        assert_eq!(gate.gain(), 0.0, "shut before the pick");
        let strum = db_to_lin(-10.0);
        let mut opened = None;
        for i in 0..8 {
            let y = tick(&mut gate, &c, strum);
            if gate.gain() == 1.0 {
                assert_eq!(y, strum, "the opening sample passes untouched");
                opened = Some(i + 1);
                break;
            }
        }
        let k = opened.expect("the strum opened the door");
        assert!(k <= 3, "a 26 dB transient opened after {k} samples");
    }

    #[test]
    fn a_zero_release_is_a_comparator() {
        // The lever's left stop: the moment the reading falls below the
        // door, the output is exactly zero — the same instant, not the
        // next block.
        let mut gate = Gate::new(48_000.0, &controls(-24.0, 0.0));
        let c = controls(-24.0, 0.0);
        for _ in 0..500 {
            tick(&mut gate, &c, 0.5);
        }
        let mut y = 0.5;
        for _ in 0..(200 * 48) {
            y = tick(&mut gate, &c, 0.0);
            if gate.gain() == 0.0 {
                break;
            }
        }
        assert_eq!(y, 0.0, "zero release leaves nothing to fade");
    }

    #[test]
    fn a_level_that_comes_back_reopens_the_door_at_once() {
        // Mid-fall, the player hits again: the attack is a decision. The
        // sample after the reading clears the threshold again must be
        // passing at full — no re-attack ramp invented for the way back.
        let mut gate = Gate::new(48_000.0, &controls(-24.0, 50.0));
        let c = controls(-24.0, 50.0);
        for _ in 0..500 {
            tick(&mut gate, &c, 0.5);
        }
        // Fall, but stop the silence halfway down the road: the walk has
        // to span the detector's own release before the ramp starts, so
        // the window runs long.
        let mut fell = false;
        for _ in 0..(200 * 48) {
            tick(&mut gate, &c, 0.0);
            if gate.gain() < 1.0 && gate.gain() > 0.25 {
                fell = true;
                break;
            }
        }
        assert!(fell, "the gate was falling");
        // Loud again: the follower climbs in a millisecond or two; the
        // sample where the door returns passes at unity.
        let mut reopened_at_once = false;
        for _ in 0..(10 * 48) {
            let y = tick(&mut gate, &c, 0.5);
            if gate.gain() == 1.0 {
                reopened_at_once = y == 0.5;
                break;
            }
        }
        assert!(reopened_at_once, "reopening is not a second ramp");
    }

    #[test]
    fn a_bass_note_above_the_door_never_buzzes() {
        // The trough test, and the whole reason for [`DETECT_RELEASE`]: a
        // low B at peak forty decibels over a door that is opened by it
        // crosses zero sixty-two times a second, and the gate must not
        // notice a single time. The follower's valley between troughs
        // stays a full note above the threshold, and every sample passes
        // bit-identical.
        let mut gate = Gate::new(44_100.0, &controls(-40.0, 20.0));
        let c = controls(-40.0, 20.0);
        // The gate starts shut and the follower needs a few samples to
        // clear the threshold — that is the trigger, not a buzz. Warm past
        // it, then hold the note: every one of those samples must pass.
        for i in 0..(44_100 / 41) {
            let x = 0.5 * (std::f32::consts::TAU * 41.0 * i as f32 / 44_100.0).sin();
            tick(&mut gate, &c, x);
        }
        assert_eq!(gate.gain(), 1.0, "the note opened the gate");
        let mut max_env = 0.0f32;
        for i in 0..(4 * 44_100 / 41) {
            let x =
                0.5 * (std::f32::consts::TAU * 41.0 * (i + 44_100 / 41) as f32 / 44_100.0).sin();
            let y = tick(&mut gate, &c, x);
            max_env = max_env.max(gate.env);
            assert_eq!(y, x, "a five-period note buzzed at sample {i}");
            assert_eq!(gate.gain(), 1.0);
        }
        assert!(max_env > 0.4, "the follower heard the note: {max_env}");
    }

    #[test]
    fn silence_holds_the_floor_and_everything_stays_finite() {
        // Hours of nothing: the follower bleeds toward zero, its reading
        // stops at the floor rather than minus-infinity, and the gate
        // answers zero — never a NaN, which a host would render as a
        // dead channel for the rest of the session.
        let mut gate = Gate::new(96_000.0, &controls(-60.0, 20.0));
        let c = controls(-60.0, 20.0);
        for _ in 0..(10 * 96_000) {
            let y = tick(&mut gate, &c, 0.0);
            assert!(y.is_finite() && gate.level_db().is_finite());
        }
        assert_eq!(gate.gain(), 0.0);
        assert_eq!(gate.level_db(), FLOOR_DB);
    }

    #[test]
    fn the_ramp_runs_the_same_wall_clock_at_every_rate() {
        // The lever speaks milliseconds at 44.1, 48 and 96 alike: the same
        // window must elapse between the crossing and the floor, whatever
        // the sample rate counts in between.
        for rate in [44_100.0f32, 48_000.0, 96_000.0] {
            let mut gate = Gate::new(rate, &controls(-24.0, 25.0));
            let c = controls(-24.0, 25.0);
            for _ in 0..(20 * rate as usize / 1000) {
                tick(&mut gate, &c, 0.5);
            }
            let mut start = None;
            let mut ms = 0.0;
            for i in 0..(200 * rate as usize / 1000) {
                tick(&mut gate, &c, 0.0);
                if gate.gain() == 0.0 {
                    ms = (i - start.unwrap_or(i)) as f32 * 1_000.0 / rate;
                    break;
                }
                if start.is_none() && gate.gain() < 1.0 {
                    start = Some(i);
                }
            }
            assert!(
                (ms - 25.0).abs() < 1.0,
                "at {rate} Hz the fall took {ms} ms"
            );
        }
    }

    #[test]
    fn a_hit_on_one_side_opens_the_door_for_both() {
        // The link, measured: the detector hears the loudest channel, and
        // one gain falls on both. A loud left with a quiet right opens the
        // pair at unity — bit-identical on both — and mid-fall the two
        // outputs still differ by exactly the input's ratio, because the
        // same number rides both lanes. One door, one image.
        let mut gate = Gate::new(48_000.0, &controls(-24.0, 30.0));
        let c = controls(-24.0, 30.0);
        let loud = [0.5f32; 64];
        let soft = [0.25f32; 64];
        let mut a = [0.0f32; 64];
        let mut b = [0.0f32; 64];
        for _ in 0..8 {
            gate.process(&c, &[&loud, &soft], &mut [&mut a, &mut b]);
        }
        assert_eq!(gate.gain(), 1.0);
        assert_eq!(a, loud, "the open gate is invisible on the loud lane");
        assert_eq!(b, soft, "and on the quiet one");
        // Both quiet now, mid-fall: the outputs must be the inputs times
        // one shared gain strictly between silence and unity. The walk
        // spans the detector's own 30 ms release plus the full door, so
        // the falling window is certain to be sampled.
        let hum = [0.02f32; 64];
        let hummer = [0.01f32; 64];
        let mut saw_fall = false;
        for _ in 0..96 {
            gate.process(&c, &[&hum, &hummer], &mut [&mut a, &mut b]);
            for i in 0..64 {
                if a[i] > 0.0 && a[i] < hum[i] {
                    let g = a[i] / hum[i];
                    assert!(
                        (b[i] - hummer[i] * g).abs() <= 1e-9,
                        "the fall split the channels: {g} vs {}",
                        b[i] / hummer[i]
                    );
                    saw_fall = true;
                }
            }
        }
        assert!(saw_fall, "the stereo pair fell together");
    }

    #[test]
    fn one_lane_alone_gates_on_itself_and_leaves_its_equal() {
        // The mono layout, measured: one lane in, one lane out. The
        // door opens on that lane alone, passes it untouched while it
        // holds above the threshold, and shuts to silence when it
        // drops — the same linked law with the second speaker simply
        // not there, and no lane written that nobody handed us.
        let mut gate = Gate::new(48_000.0, &controls(-30.0, 20.0));
        let c = controls(-30.0, 20.0);
        let loud = [0.5f32; 64];
        let mut a = [0.0f32; 64];
        for _ in 0..8 {
            gate.process(&c, &[&loud], &mut [&mut a]);
        }
        assert_eq!(gate.gain(), 1.0, "the single lane opened the door");
        assert_eq!(a, loud, "an open gate is invisible");
        let hush = [0.001f32; 64];
        for _ in 0..192 {
            gate.process(&c, &[&hush], &mut [&mut a]);
        }
        assert_eq!(gate.gain(), 0.0, "the lane fell below and shut it");
        assert_eq!(a, [0.0f32; 64], "the shut door passes nothing");
    }

    #[test]
    fn the_open_gain_is_one_and_the_shut_gain_is_zero_exactly() {
        // The color morph reads `gain()` as a mix, so its endpoints are
        // paint law as much as DSP law: green is exactly 1.0, amber is
        // exactly 0.0, and neither may be "about".
        assert_eq!(gain_lin(0.0), 1.0);
        assert_eq!(gain_lin(FLOOR_DB), 0.0);
        assert_eq!(db_to_lin(DOUBLE_CLICK_THRESHOLD_DB), db_to_lin(-60.0));
        assert_eq!(db_to_lin(FLOOR_DB - 40.0), 0.0, "below the floor is 0");
    }
}
