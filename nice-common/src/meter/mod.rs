//! Input-meter ballistics, as pure state over (rms, peak, clock).
//!
//! Kept free of GPU/threading so every rule the user specified is nailed
//! down by unit tests instead of by eye:
//!
//! * the bar chases RMS with a fast attack and a moderate release;
//! * the peak marker jumps to any input exceeding the CURRENTLY SHOWN
//!   marker and re-arms the 1 s stick — that is the only arming condition;
//! * after 1 s without an exceedance the marker falls at 24 dB/s (real
//!   wall-clock dt, frame-rate proof), floored at the bar so it can never
//!   display below the level it is measuring;
//! * the whole meter goes red while the shown marker is above 0 dBFS, which
//!   is the one thing the -48..0 scale cannot show by position
//!   ([`PeakMeter::clipping`]); a rail drawn past full scale
//!   ([`PeakMeter::draw_rail`]) additionally marks everything above the
//!   report line with a clip's background, permanently — there, position
//!   can say it;
//! * a meter built by [`PeakMeter::latching`] holds that red after the marker
//!   has fallen back, until someone acknowledges it with
//!   [`PeakMeter::clear_clip`] — the rack's rule, not a plugin's;
//! * a meter built by [`PeakMeter::latching_over`] moves its reporting line
//!   to a higher ceiling: it reads past full scale, and an overshoot that
//!   stays inside the budget is nobody's report — while only what crosses
//!   the ceiling turns the meter red, holds for a click, or both;
//! * silence drains both layers to -120 dBFS.
//!
//! Both levels are expected to be true peak in dBTP — what
//! [`crate::true_peak`] reports — not the largest sample, which is a
//! different and always lower number.
//!
//! The thread-crossing half — the cells an audio thread publishes through and
//! the live-or-silent conversion a panel ticks with — lives in [`feed`],
//! gated like the drawing below, so these rules stay nailed down by unit
//! tests here and get travelled once everywhere.

#[cfg(feature = "widgets")]
pub mod feed;

/// The house drop of the scale's numerals under the bar, in fit units: the
/// close row nice-echo's drum panel proved and nice-dist's corners adopted,
/// where a digit's top stands just clear of the tick it names. A caller
/// whose geometry hangs on a looser row says so through
/// [`PeakMeter::draw_at`] — the tuner's bottom margin is measured *through*
/// the drop, which is why that panel states its twenty-six outright.
pub const NUMERALS_BELOW: f32 = 16.0;

#[cfg(feature = "widgets")]
/// The colour of the meter that watches what arrives. Every panel in the
/// family speaks the same sign language: incoming green, outgoing amber
/// ([`OUTGOING`]), so the pair of rails at a panel's foot reads the same in
/// any of them.
pub const INCOMING: frost::Color = crate::style::GREEN;
#[cfg(feature = "widgets")]
/// The colour of the meter that watches what leaves; see [`INCOMING`].
pub const OUTGOING: frost::Color = crate::style::AMBER;

/// Peak-hold level meter. All inputs are dBFS.
#[derive(Clone, Copy, Debug)]
pub struct PeakMeter {
    level_db: f32,
    peak_db: f32,
    stick_until_ms: u64,
    last_ms: u64,
    /// Whether a clip is remembered rather than allowed to fade away.
    latch: bool,
    /// The meter's own red line: the level [`Self::clipping`] is measured
    /// against, the level a held red remembers, and the level an
    /// acknowledgement retires the marker down to. [`CLIP_DB`] for every
    /// meter the family has ever drawn, and the overshoot ceiling for one
    /// built by [`Self::latching_over`].
    latch_over_db: f32,
    /// A clip seen while `latch` was on, held until [`Self::clear_clip`].
    latched_clip: bool,
}

/// Hold time after the marker was last beaten by the input.
pub const STICK_MS: u64 = 1000;
/// Marker fall rate, dB per second.
pub const FALL_DB_PER_S: f32 = 24.0;
/// Value treated as digital silence.
pub const SILENCE_DB: f32 = -120.0;
/// The top of the scale, and the line above which the meter goes red. It is
/// the top of the drawn range too, so a true peak over it has nowhere to be
/// plotted — colour is the only channel left to say "beyond full scale".
pub const CLIP_DB: f32 = 0.0;
/// The top effect panels draw their IN and OUT rails to: full scale plus
/// the same 24 dB of overshoot the rack's hot wires agreed to read
/// (`nice_rack::TRIM_DB` — a test on the rack's side holds the two numbers
/// together). A box that runs past full scale — a fuzz pinned at its
/// plateau, the RAT's square — stands on the rail where it reads instead
/// of pinning at zero. Only the scale moves: the meter's own law, the red
/// that begins at full scale, the stick and the fall all stay exactly where
/// [`CLIP_DB`] puts them, because that law is peak metering and this is
/// drawing.
pub const RAIL_TOP_DB: f32 = 24.0;

impl PeakMeter {
    pub fn new(now_ms: u64) -> Self {
        Self {
            level_db: SILENCE_DB,
            peak_db: SILENCE_DB,
            stick_until_ms: 0,
            last_ms: now_ms,
            latch: false,
            latch_over_db: CLIP_DB,
            latched_clip: false,
        }
    }

    /// A meter that remembers its clips until they are acknowledged with
    /// [`Self::clear_clip`]. For a meter whose red state outlives the frame
    /// that caused it, because someone has to be the one to say "yes, I saw
    /// it" — the rack, where a clip two plugins upstream is worth keeping
    /// until the operator has read it. A plain [`Self::new`] forgets on its
    /// own, which is what a plugin's own meter wants.
    pub fn latching(now_ms: u64) -> Self {
        let mut meter = Self::new(now_ms);
        meter.latch = true;
        meter
    }

    /// [`Self::latching`], but with the meter's whole red line moved to
    /// `over_db`: the meter reads past full scale, and what sits between
    /// full scale and the ceiling passes in the level's own colour — never
    /// red, never held. Only what crosses the ceiling [clips](Self::clipping):
    /// red while the marker stands there, and a held report after it falls.
    /// This is the law of a meter whose operator chose the overshoot: a rack
    /// wire driven into a modeled box crosses full scale as content, and only
    /// what goes past the agreed budget is news somebody owes a click.
    /// `over_db` above [`CLIP_DB`] is what makes a meter hot; at [`CLIP_DB`]
    /// it is exactly [`Self::latching`].
    pub fn latching_over(now_ms: u64, over_db: f32) -> Self {
        let mut meter = Self::latching(now_ms);
        meter.latch_over_db = over_db.max(CLIP_DB);
        meter
    }

    /// Advance one frame. `rms_db` is this frame's RMS level (SILENCE_DB if
    /// no audio), `true_peak_db` this frame's true peak in dBTP — from
    /// [`crate::true_peak`], not the largest sample (SILENCE_DB if none) — and
    /// `now_ms` the wall clock.
    pub fn tick(&mut self, rms_db: f32, true_peak_db: f32, now_ms: u64) {
        let dt = now_ms.saturating_sub(self.last_ms).min(200) as f32 / 1000.0;
        self.last_ms = now_ms;

        // Bar: RMS with fast attack / moderate release.
        let k = if rms_db > self.level_db { 0.5 } else { 0.08 };
        self.level_db += (rms_db - self.level_db) * k;

        // Marker: exceedance of the SHOWN value sticks it; else, after the
        // stick lapses, a constant-rate fall floored at the bar.
        if true_peak_db > self.peak_db {
            self.peak_db = true_peak_db;
            self.stick_until_ms = now_ms + STICK_MS;
        } else if now_ms >= self.stick_until_ms {
            self.peak_db = (self.peak_db - FALL_DB_PER_S * dt).max(self.level_db);
        }

        // Latching is the only way this bit is ever set, so a meter built with
        // `new` sees it stay false forever and keeps the self-clearing rule.
        // What crosses the latch line is a policy (`CLIP_DB`, or the ceiling
        // of a hot meter); the red a caller draws is always full scale.
        if self.latch && self.peak_db > self.latch_over_db {
            self.latched_clip = true;
        }
    }

    pub fn level_db(&self) -> f32 {
        self.level_db
    }

    /// The level the held red is measured against: [`CLIP_DB`] for a plain
    /// meter, the overshoot ceiling for one built by [`Self::latching_over`].
    pub fn latch_over_db(&self) -> f32 {
        self.latch_over_db
    }

    /// Move the latch line without disturbing the meter's readings: the red
    /// that holds, and the marker an acknowledgement retires down to, are
    /// measured against the new line from the next [`Self::tick`]. This is
    /// the meter's own mode switch: a marker between full scale and a new,
    /// higher line stops being a held report and becomes hot content the
    /// next tick reads; a marker above a lowered line is a report again. A
    /// report already held is owed an acknowledgement whatever the line
    /// moves to — the click answers for it, not a mode change.
    pub fn set_latch_over(&mut self, over_db: f32) {
        self.latch_over_db = over_db.max(CLIP_DB);
    }

    pub fn peak_db(&self) -> f32 {
        self.peak_db
    }

    /// Whether the meter is reporting: a true peak above its line, or a
    /// report still held from one that has fallen back.
    ///
    /// The line is full scale for a plain meter and the overshoot ceiling
    /// for one built by [`Self::latching_over`] — a hot meter's red channel
    /// *is* its report channel, so a reading between full scale and the
    /// ceiling, which its operator asked for, reports nothing at all;
    /// whether a reader still draws that content red is the reader's own
    /// business, and the rack does.
    ///
    /// Read off the *shown* marker rather than the last frame's input, which
    /// is what makes the red state behave like the marker it colours instead
    /// of like a second, faster meter: a peak over the line lights the whole
    /// meter, holds for `STICK_MS`, then goes out on its own as the marker
    /// falls at `FALL_DB_PER_S` — no extra state, no reset to remember, and no
    /// way for the red to be lit while the marker it explains sits lower than
    /// the line it crossed.
    ///
    /// Strictly greater, so a signal that reaches the line exactly without
    /// passing it reads as full measure and not as clipped.
    ///
    /// A meter built by [`Self::latching`] answers something narrower than
    /// "is it over the line right now": it answers "has it gone over, and has
    /// nobody said so yet". Once it has been over, this stays true after the
    /// marker has long fallen back under the line, and only
    /// [`Self::clear_clip`] ends it. The colour still comes from here, so a
    /// latched meter is a red meter: the marker's own fade takes the red with
    /// it on an unlatched one and leaves it standing on a latched one.
    pub fn clipping(&self) -> bool {
        self.latched_clip || self.peak_db > self.latch_over_db
    }

    /// Forget a clip, ending the red that [`Self::latching`] would otherwise
    /// hold.
    ///
    /// The shown marker is brought back to the line the red reads from with
    /// it. Without that, acknowledging a clip three dB over would leave the
    /// meter red for another second while the marker fell, which reads as a
    /// click that did nothing: the red is the channel for *beyond the line*,
    /// so an acknowledgement retires exactly that much of the marker. On a
    /// meter built by [`Self::latching_over`] the line is its ceiling, not
    /// full scale — a marker parked between full scale and the ceiling is
    /// content the operator asked for and no report, so the click
    /// answers for the held report and leaves the content standing.
    /// Anything the audio is putting over the line *now* is re-read and
    /// re-latched by the next [`Self::tick`] — an ongoing clip cannot be
    /// clicked away, only a past one.
    pub fn clear_clip(&mut self) {
        self.latched_clip = false;
        self.peak_db = self.peak_db.min(self.latch_over_db);
    }
}

#[cfg(feature = "widgets")]
/// Every colour [`PeakMeter::draw`] puts on screen, chosen in one place so
/// the decision is a value a test can read instead of a frame a human has to
/// look at.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MeterColors {
    /// The rail the bar runs in.
    pub track: frost::Color,
    /// The nine scale ticks.
    pub tick: frost::Color,
    /// The dBFS numerals under them.
    pub numeral: frost::Color,
    /// The bar itself — the caller's amber→green `main`, or red.
    pub bar: frost::Color,
    /// The held peak marker.
    pub marker: frost::Color,
}

#[cfg(feature = "widgets")]
impl PeakMeter {
    /// The colours this meter will be drawn in: the house neutrals plus the
    /// caller's `main`, or red through and through while [`Self::clipping`].
    ///
    /// Red means the *whole* meter and not a lamp beside it, for the reason
    /// the caller cannot fix locally: every consumer draws the bar, marker,
    /// ticks and numerals from here, so one decision here is eight meters
    /// behaving the same way, and a red track with red numerals cannot be
    /// mistaken for the amber of a held peak.
    pub fn colors(&self, main: frost::Color) -> MeterColors {
        use frost::Color;
        if self.clipping() {
            MeterColors {
                track: Self::clip_track(),
                tick: Color { a: 0.6, ..CLIP },
                numeral: CLIP,
                bar: CLIP,
                marker: Color {
                    a: 0.95,
                    ..CLIP_MARKER
                },
            }
        } else {
            MeterColors {
                track: Color { a: 0.5, ..TRACK },
                tick: Color { a: 0.6, ..DIM },
                numeral: DIM,
                bar: main,
                marker: Color { a: 0.9, ..FG },
            }
        }
    }

    /// The background of a clip: what a clipping meter puts under the whole
    /// rail, and what an extended rail puts under its overshoot band always
    /// ([`PeakMeter::draw_rail`]). One constant, so a crossing fills the rail
    /// seamlessly and the standing band is never a near-miss of the
    /// reporting colour.
    fn clip_track() -> frost::Color {
        frost::Color {
            a: 0.5,
            ..CLIP_TRACK
        }
    }

    /// Draw the input RMS bar, peak hold and -48..0 dBFS scale, the scale's
    /// numerals on the house row ([`NUMERALS_BELOW`]). Returns whether the
    /// pointer is over the bar or its scale, for a caller's gate control.
    pub fn draw(
        &self,
        ctx: &mut frost::Context,
        font: &std::sync::Arc<[u8]>,
        center: [f32; 2],
        half_width: f32,
        fit: f32,
        main: frost::Color,
    ) -> bool {
        self.draw_at(ctx, font, center, half_width, fit, main, NUMERALS_BELOW)
    }

    /// [`Self::draw`] with the scale's numeral row placed `numerals_below`
    /// fit-units under the bar instead of the house [`NUMERALS_BELOW`]. A
    /// caller whose strip hangs on the digits' line — a bottom margin
    /// measured through the drop, say — keeps its own row without moving
    /// either widget; the bar, ticks and marker stay exactly where
    /// [`Self::draw`] puts them.
    #[allow(clippy::too_many_arguments)] // immediate-mode draw call, as in `knob::draw`
    pub fn draw_at(
        &self,
        ctx: &mut frost::Context,
        font: &std::sync::Arc<[u8]>,
        center: [f32; 2],
        half_width: f32,
        fit: f32,
        main: frost::Color,
        numerals_below: f32,
    ) -> bool {
        self.draw_rail_at(
            ctx,
            font,
            center,
            half_width,
            fit,
            main,
            numerals_below,
            CLIP_DB,
        )
    }

    /// [`Self::draw`] on a rail whose scale runs past full scale, up to
    /// `top_db`: the family's effect panels, reading to [`RAIL_TOP_DB`].
    /// The scale stretches at the right end — full scale keeps its colour
    /// rule and its red, and gains room above it to stand in; every tick,
    /// digit and pixel of the -48..0 part keeps its meaning, only its
    /// position within a wider rail. The rail's background speaks where
    /// the digits now stand: everything above the report line wears
    /// [`Self::clip_track`] permanently, the rule the rack's hot columns
    /// were built with, so the band itself says where reporting begins.
    /// Where the thirteen digits would collide, they thin to every 12 or
    /// 24 dB — measured against the font's own widest digit, never a
    /// guess — while the ticks keep counting every 6. This is the
    /// drawing half only: [`Self::clipping`], the stick and the fall
    /// answer to [`CLIP_DB`] exactly as they always did.
    #[allow(clippy::too_many_arguments)] // immediate-mode draw call, as in `knob::draw`
    pub fn draw_rail(
        &self,
        ctx: &mut frost::Context,
        font: &std::sync::Arc<[u8]>,
        center: [f32; 2],
        half_width: f32,
        fit: f32,
        main: frost::Color,
        top_db: f32,
    ) -> bool {
        self.draw_rail_at(
            ctx,
            font,
            center,
            half_width,
            fit,
            main,
            NUMERALS_BELOW,
            top_db,
        )
    }

    /// [`Self::draw_rail`] with the numeral row placed by the caller, as in
    /// [`Self::draw_at`].
    #[allow(clippy::too_many_arguments)] // immediate-mode draw call, as in `knob::draw`
    pub fn draw_rail_at(
        &self,
        ctx: &mut frost::Context,
        font: &std::sync::Arc<[u8]>,
        center: [f32; 2],
        half_width: f32,
        fit: f32,
        main: frost::Color,
        numerals_below: f32,
        top_db: f32,
    ) -> bool {
        let c = self.colors(main);
        let [cx, y] = center;
        let half = half_width;
        let top = top_db.max(CLIP_DB);
        // The rail in two backgrounds: the report line's left is the normal
        // track, and everything above full scale — the overshoot band —
        // always wears a clip's red, the rule the rack's hot columns have
        // lived by since they were built. The band says by position where
        // news stops and reporting begins, in the same red a clipping meter
        // puts on its track ([`Self::clip_track`]). At `top` of full scale
        // the band has no pixels and the left half is exactly the single
        // rectangle the rail has always drawn, pixel for pixel — which is
        // how the rack cannot notice any of this.
        let zero = Self::rail_pos(CLIP_DB, half, top);
        ctx.rectangle(
            cx + (-half + zero) / 2.0,
            y,
            (zero + half) / 2.0,
            2.5 * fit,
            c.track,
            0.05,
        );
        if zero < half {
            ctx.rectangle(
                cx + (zero + half) / 2.0,
                y,
                (half - zero) / 2.0,
                2.5 * fit,
                Self::clip_track(),
                0.05,
            );
        }
        // dBFS scale: `top` at the right end, -48 at the left, every
        // 6 dB. Short ticks (±4) with numerals well below — digit tops must
        // not crowd the ticks.
        let ticks = ((top + 48.0) / 6.0).round() as u32 + 1;
        // Digits thin before they collide. The plain rails keep the nine
        // digits' density they have always drawn, unthinned and pixel
        // for pixel; the extended thirteen want a seat per digit, and a
        // narrow rail — the Dist's corner bars — cannot seat "-48" every
        // 6 dB. Measure the widest digit in this font at this size, and
        // print every second or fourth one until they sit with room.
        // Ticks stay every 6 dB: a hairline never crowds, and the marks
        // keep counting dB whatever the digits choose to say.
        let every = if top > CLIP_DB {
            let pitch = 2.0 * half / (ticks - 1) as f32;
            let widest = ctx.text_width(font, &Self::rail_label(-48), 16.0 * fit, 550.0);
            Self::label_every(pitch, widest + 2.0 * fit)
        } else {
            1
        };
        for i in 0..ticks {
            let xv = cx + half - i as f32 * (2.0 * half / (ticks - 1) as f32);
            ctx.rectangle(xv, y, 1.0 * fit, 4.0 * fit, c.tick, 0.06);
            if i % every == 0 || i + 1 == ticks {
                ctx.text(
                    xv,
                    y - numerals_below * fit,
                    font,
                    Self::rail_label((top - 6.0 * i as f32) as i32),
                    16.0 * fit,
                    550.0,
                    c.numeral,
                    0.06,
                );
            }
        }
        // Bar: current level.
        let m = self.level_db().clamp(-48.0, top);
        let xv = Self::rail_pos(m, half, top);
        if xv > -half + 0.5 {
            ctx.rectangle(
                cx + (-half + xv) / 2.0,
                y,
                (xv + half) / 2.0,
                2.5 * fit,
                // Same amber→green state as note and needle (main lerps),
                // overridden by red the moment the peak is over full scale.
                c.bar,
                0.07,
            );
        }
        // Peak marker: a thin bright line at the held peak, above the
        // bar in z; sits at the bar while rising, sticks after it falls.
        let p = self.peak_db().clamp(-48.0, top);
        let px = Self::rail_pos(p, half, top);
        if p > -47.5 {
            ctx.rectangle(cx + px, y, 1.5 * fit, 6.0 * fit, c.marker, 0.08);
        }

        Self::over_scale(ctx.mouse_position(), cx, y, half, numerals_below, fit)
    }

    /// Where a dBFS reading stands on a rail running -48..`top_db`, in
    /// pixels right of the centre: -`half` at the floor, +`half` at the
    /// top. At `top_db` of zero this is the form the family has always
    /// drawn, bit for bit (`half * (1.0 + db / 24.0)`), which is what lets
    /// one function carry both the plain rails and the rails extended to
    /// [`RAIL_TOP_DB`].
    fn rail_pos(db: f32, half: f32, top_db: f32) -> f32 {
        half * (1.0 + (db - top_db) * 2.0 / (top_db + 48.0))
    }

    /// A scale digit, printed as a bare signed number: a player asked for
    /// the plus back out of the positive row — the ticks and full scale's
    /// third-of-the-rail seat say "overshoot" well enough, and the digits
    /// read cleaner without it.
    fn rail_label(db: i32) -> String {
        format!("{db}")
    }

    /// The digit-thinning step: the smallest multiple of the 6 dB tick
    /// pitch whose pixels seat the widest digit plus its air (`need`).
    /// 1 prints every digit, 2 every 12 dB, 4 every 24 — and since the
    /// rails run from -48 to a multiple of 24, every step keeps both the
    /// floor and the top named: `24 0 -24 -48` at the thinnest.
    fn label_every(pitch: f32, need: f32) -> u32 {
        [1u32, 2, 4]
            .into_iter()
            .find(|k| pitch * *k as f32 >= need)
            .unwrap_or(4)
    }

    /// Whether a point is over the bar or the numerals hanging
    /// `numerals_below` under it: a band centred between the two lines and
    /// reaching a little past each, so a meter acknowledges its clip (or
    /// gates its control) wherever its scale is read from — whatever drop
    /// that scale hangs at.
    fn over_scale(
        mouse: Option<[f32; 2]>,
        cx: f32,
        y: f32,
        half: f32,
        numerals_below: f32,
        fit: f32,
    ) -> bool {
        let mid = y - numerals_below / 2.0 * fit;
        let span = (numerals_below / 2.0 + 4.0) * fit;
        mouse.is_some_and(|[mx, my]| (mx - cx).abs() <= half && (my - mid).abs() <= span)
    }
}
// The meter's draw palette is palette roles now: the rail under the bar is a
// `BORE`, its scale ink is the machine's `WIRE`, its held marker is `TEXT`
// carried at a translucent alpha by the drawing code.
#[cfg(feature = "widgets")]
const TRACK: frost::Color = crate::style::BORE;
#[cfg(feature = "widgets")]
const DIM: frost::Color = crate::style::WIRE;
#[cfg(feature = "widgets")]
const FG: frost::Color = crate::style::TEXT;
/// The house red, so a meter that is over full scale is the same red as
/// anything else in the family that says so.
#[cfg(feature = "widgets")]
const CLIP: frost::Color = crate::style::RED;
/// `TRACK` turned red: the rail still has to sit under the bar, and a bright
/// track would leave the bar nothing to be darker than.
#[cfg(feature = "widgets")]
const CLIP_TRACK: frost::Color = crate::style::CLIP_TRACK;
/// `FG` turned hot: the marker is the one element carrying the number, so it
/// keeps its brightness and takes only the hue.
#[cfg(feature = "widgets")]
const CLIP_MARKER: frost::Color = crate::style::CLIP_MARKER;

/// Energy and inter-sample peak of a bounded planar block. Channel order and
/// estimator history are preserved across calls; RMS normalization is the
/// caller's policy. Shared by the mono/stereo plugin processing adapters.
pub fn block_stats<const N: usize>(
    scratch: &[[f32; N]; 2],
    channels: usize,
    n: usize,
    tp: &mut [crate::true_peak::TruePeak; 2],
) -> (f64, f32) {
    let mut energy = 0.0f64;
    let mut peak = 0.0f32;
    for (channel, meter) in scratch[..channels].iter().zip(&mut tp[..channels]) {
        meter.process(&channel[..n]);
        peak = peak.max(meter.take());
        energy += channel[..n]
            .iter()
            .map(|&x| f64::from(x).powi(2))
            .sum::<f64>();
    }
    (energy, peak)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Drive `n` frames of `step_ms` apart at constant levels.
    fn hold(m: &mut PeakMeter, rms: f32, peak: f32, n: u32, step_ms: u64, t: &mut u64) {
        for _ in 0..n {
            *t += step_ms;
            m.tick(rms, peak, *t);
        }
    }

    #[test]
    fn first_exceedance_jumps_and_sticks() {
        let mut t = 0u64;
        let mut m = PeakMeter::new(t);
        hold(&mut m, -30.0, -12.0, 1, 16, &mut t);
        assert_eq!(m.peak_db(), -12.0, "instant rise");
        hold(&mut m, -30.0, -40.0, 30, 16, &mut t); // ~480 ms of quieter input
        assert_eq!(m.peak_db(), -12.0, "sticks through the whole second");
    }

    #[test]
    fn falls_after_exactly_one_second_of_no_exceedance() {
        let mut m = PeakMeter::new(0);
        let t = 16u64;
        m.tick(-30.0, -12.0, t);
        // Still within the stick: frozen.
        for dt_ms in [300, 600, 900] {
            m.tick(-30.0, -40.0, 16 + dt_ms);
            assert_eq!(m.peak_db(), -12.0, "frozen at {dt_ms} ms");
        }
        // Past the stick: falling.
        m.tick(-30.0, -40.0, 16 + 1100);
        assert!(m.peak_db() < -12.0, "must have started falling");
    }

    #[test]
    fn fall_rate_is_24_db_per_second_and_floors_at_bar() {
        let mut t = 0u64;
        let mut m = PeakMeter::new(t);
        // Loud strum (peak -12) over a quiet sustain (RMS -50, so the bar
        // floor cannot truncate the one-second fall measurement).
        m.tick(-50.0, -12.0, 16);
        assert_eq!(m.peak_db(), -12.0);
        // Let the bar settle to the sustain level while the stick holds.
        hold(&mut m, -50.0, -80.0, 40, 16, &mut t); // 640 ms < stick
        assert_eq!(m.peak_db(), -12.0, "still stuck during settle");
        // Past the stick, fall for ~1 s in small steps: 24 dB. The stick
        // expires at t = 1016 ms; frames 63..=125 (t 1024..2016) fall for
        // 1008 ms ⇒ 24.2 dB. (Settle ran 40 frames, so 85 more.)
        hold(&mut m, -50.0, -80.0, 85, 16, &mut t);
        let drop = -12.0 - m.peak_db();
        assert!(
            (drop - FALL_DB_PER_S).abs() < 0.6,
            "one second should drop ~24 dB, dropped {drop}"
        );
        // Keep falling: pinned at the bar, never below.
        hold(&mut m, -50.0, -80.0, 400, 16, &mut t);
        assert!(
            (m.peak_db() - m.level_db()).abs() < 0.5,
            "marker floors at the bar: peak {}, level {}",
            m.peak_db(),
            m.level_db()
        );
    }

    #[test]
    fn exceedance_mid_fall_jumps_and_rearms() {
        let mut t = 0u64;
        let mut m = PeakMeter::new(t);
        m.tick(-40.0, -10.0, 16);
        hold(&mut m, -40.0, -70.0, 130, 16, &mut t); // past stick: falling
        let shown = m.peak_db();
        assert!(shown < -10.0, "should be mid-fall, got {shown}");
        // A strum BELOW the original peak but ABOVE the shown marker.
        t += 16;
        m.tick(-30.0, -18.0, t);
        assert_eq!(m.peak_db(), -18.0, "jumps to the new, lower max");
        // Fresh stick: frozen a full second...
        m.tick(-30.0, -70.0, t + 900);
        assert_eq!(m.peak_db(), -18.0, "re-armed: still frozen at +900 ms");
        // ...then falling again.
        m.tick(-30.0, -70.0, t + 1100);
        assert!(m.peak_db() < -18.0, "falling again after the fresh second");
    }

    #[test]
    fn red_means_the_marker_is_past_the_top_of_the_scale() {
        let mut m = PeakMeter::new(0);
        m.tick(-20.0, CLIP_DB, 16);
        assert!(
            !m.clipping(),
            "exactly 0 dBTP reaches full scale, it does not pass it"
        );
        m.tick(-20.0, CLIP_DB + 0.2, 32);
        assert!(m.clipping(), "0.2 dB over has nowhere left to be plotted");
    }

    #[test]
    fn the_red_holds_with_the_marker_and_clears_itself() {
        let mut t = 0u64;
        let mut m = PeakMeter::new(t);
        hold(&mut m, -30.0, CLIP_DB + 1.6, 1, 16, &mut t);
        assert!(m.clipping(), "a 1.6 dBTP crest lights it at once");
        // 960 ms of quiet input: inside the stick, so still red...
        hold(&mut m, -30.0, -30.0, 60, 16, &mut t);
        assert!(m.clipping(), "the stick holds the red with the marker");
        // ...and gone once the marker has fallen back under the top, with no
        // reset anywhere: the ballistics are the whole clear path.
        hold(&mut m, -30.0, -30.0, 200, 16, &mut t);
        assert!(
            !m.clipping(),
            "the meter cleared itself; marker still at {}",
            m.peak_db()
        );
        assert!(m.peak_db() <= CLIP_DB);
    }

    #[test]
    fn silence_drains_to_the_floor() {
        let mut t = 0u64;
        let mut m = PeakMeter::new(t);
        m.tick(-20.0, -6.0, 16);
        hold(&mut m, SILENCE_DB, SILENCE_DB, 400, 16, &mut t);
        assert!(m.level_db() < -100.0, "bar drains, got {}", m.level_db());
        assert!(m.peak_db() < -100.0, "marker drains, got {}", m.peak_db());
    }

    // --- the latch, which is the rack's rule and nobody else's ------------

    /// The same clip fed to a plain meter and a latching one, one shared
    /// clock, so the only difference between them is the latch itself.
    fn clip_into(plain: &mut PeakMeter, latched: &mut PeakMeter, t: &mut u64) {
        for i in 0..251 {
            *t += 16;
            let peak = if i == 0 { CLIP_DB + 1.6 } else { -30.0 };
            plain.tick(-30.0, peak, *t);
            latched.tick(-30.0, peak, *t);
        }
    }

    #[test]
    fn a_latched_meter_holds_the_red_the_other_one_drops() {
        let mut t = 0u64;
        let mut plain = PeakMeter::new(t);
        let mut latched = PeakMeter::latching(t);
        clip_into(&mut plain, &mut latched, &mut t);

        assert!(
            latched.peak_db() < CLIP_DB,
            "the marker fell back under the top on its own, as always"
        );
        assert!(
            (plain.peak_db() - latched.peak_db()).abs() < 1e-5,
            "latching changed the ballistics: {} vs {}",
            plain.peak_db(),
            latched.peak_db()
        );
        assert!(!plain.clipping(), "the plain one cleared itself");
        assert!(
            latched.clipping(),
            "the latched one still says over full scale, marker at {}",
            latched.peak_db()
        );
    }

    #[test]
    fn a_latch_survives_the_meter_falling_to_silence() {
        let mut t = 0u64;
        let mut m = PeakMeter::latching(t);
        hold(&mut m, -30.0, CLIP_DB + 0.4, 1, 16, &mut t);
        hold(&mut m, SILENCE_DB, SILENCE_DB, 600, 16, &mut t);
        assert!(
            m.clipping(),
            "the clip happened, whatever the meter is showing now"
        );
        m.clear_clip();
        assert!(!m.clipping(), "and the click is what ends it");
    }

    #[test]
    fn acknowledging_returns_the_colour_at_once() {
        let mut t = 0u64;
        let mut m = PeakMeter::latching(t);
        hold(&mut m, -30.0, CLIP_DB + 3.0, 1, 16, &mut t);
        assert!(m.clipping());
        // Inside the stick, so the marker itself is still 3 dB over.
        hold(&mut m, -30.0, -30.0, 10, 16, &mut t);
        m.clear_clip();
        assert!(
            !m.clipping(),
            "a click that left the meter red for another second would read \
             as a click that did nothing"
        );
        assert_eq!(
            m.peak_db(),
            CLIP_DB,
            "the marker keeps the top, loses the overhang"
        );
    }

    #[test]
    fn a_clip_that_is_still_happening_cannot_be_clicked_away() {
        let mut t = 0u64;
        let mut m = PeakMeter::latching(t);
        hold(&mut m, -20.0, CLIP_DB + 2.0, 2, 16, &mut t);
        m.clear_clip();
        hold(&mut m, -20.0, CLIP_DB + 2.0, 1, 16, &mut t);
        assert!(
            m.clipping(),
            "the next frame re-reads the same overage and re-latches it"
        );
    }

    #[test]
    fn nothing_is_remembered_that_was_never_asked_for() {
        // A plain meter acknowledges nothing because it never held anything:
        // `clear_clip` is a no-op on it, not a way to silence a live clip.
        let mut m = PeakMeter::new(0);
        m.tick(-20.0, CLIP_DB + 1.0, 16);
        m.clear_clip();
        assert!(m.peak_db() <= CLIP_DB);
        m.tick(-20.0, CLIP_DB + 1.0, 32);
        assert!(m.clipping(), "still live, so still red");
    }

    // --- the ceiling, which is the rack's hot mode and nobody else's ------

    /// A hot meter reads an overshoot and reports nothing at all: between
    /// full scale and the ceiling the reading is content, carried in the
    /// level's own colours, while a plain meter handed the same marker is
    /// red the moment it crosses. The two share one clock and one input, so
    /// the ceiling is the only variable.
    #[test]
    fn a_hot_meter_reads_past_full_scale_and_reports_nothing() {
        let ceiling = CLIP_DB + 24.0;
        let mut t = 0u64;
        let mut hot = PeakMeter::latching_over(t, ceiling);
        let mut plain = PeakMeter::latching(t);
        // One crest at +12: past full scale, well under the ceiling.
        for meter in [&mut hot, &mut plain] {
            t += 16;
            meter.tick(-18.0, 12.0, t);
        }
        assert!(
            !hot.clipping(),
            "an overshoot inside the budget is content, and content is no report"
        );
        assert!(
            plain.clipping(),
            "the plain meter reads the same crest over the top"
        );
        // Silence for the stick's whole second plus 700 ms: the marker falls
        // back through full scale on both meters.
        for meter in [&mut hot, &mut plain] {
            hold(meter, -60.0, -60.0, 110, 16, &mut t);
        }
        assert!(!hot.clipping(), "nothing was latched, so nothing stays red");
        assert!(
            plain.clipping(),
            "and the plain meter holds until somebody clicks"
        );
        plain.clear_clip();
        assert!(!plain.clipping(), "the click is what answers for it");
    }

    /// What passes the ceiling is not content: a hot meter turns red there,
    /// holds the report after the marker falls, and the acknowledgement
    /// retires the marker only down to the ceiling — content the meter is
    /// still reading stands through the click, no longer red.
    #[test]
    fn a_hot_meter_still_holds_what_passes_the_ceiling() {
        let ceiling = CLIP_DB + 24.0;
        let mut t = 0u64;
        let mut hot = PeakMeter::latching_over(t, ceiling);
        t += 16;
        hot.tick(-18.0, ceiling + 6.0, t);
        assert!(hot.clipping(), "past the budget is red at once");
        // Well past the stick and the whole marker's fall.
        hold(&mut hot, -60.0, -60.0, 200, 16, &mut t);
        assert!(
            hot.clipping(),
            "past the budget is a report, and it stands until clicked"
        );
        hot.clear_clip();
        assert!(!hot.clipping());
        assert!(
            hot.peak_db() < CLIP_DB,
            "the marker had already fallen under full scale on its own: {} dB",
            hot.peak_db()
        );
        // And a click that lands while the marker is still riding under the
        // ceiling answers for the held report only: the marker keeps its
        // height, and under this law it is not red while it does — the
        // report was all the red there was.
        let mut t = 0u64;
        let mut hot = PeakMeter::latching_over(t, ceiling);
        t += 16;
        hot.tick(-18.0, ceiling + 6.0, t); // over the ceiling: held
        // The stick's whole second plus 18 dB of fall: the marker parks
        // around +12, under the ceiling and still over full scale.
        hold(&mut hot, -60.0, -60.0, 110, 16, &mut t);
        assert!(
            hot.clipping(),
            "the held report keeps it red even under the ceiling"
        );
        hot.clear_clip();
        assert!(
            hot.peak_db() > CLIP_DB && hot.peak_db() < ceiling,
            "the click retires the report, not the marker: {} dB stands",
            hot.peak_db()
        );
        assert!(
            !hot.clipping(),
            "content under the ceiling is not red: the report was the red"
        );
    }

    /// A ceiling of full scale is not a hot meter: it is [`PeakMeter::latching`]
    /// by another spelling, so the rack can hand every meter one constructor.
    #[test]
    fn a_ceiling_at_full_scale_is_the_plain_law() {
        let mut t = 0u64;
        let mut m = PeakMeter::latching_over(t, CLIP_DB);
        t += 16;
        m.tick(-18.0, 1.0, t);
        hold(&mut m, -60.0, -60.0, 3, 16, &mut t);
        assert!(m.clipping(), "+1 dB is a clip at this ceiling");
        m.clear_clip();
        assert_eq!(m.peak_db(), CLIP_DB, "and it retires down to full scale");
        assert!(!m.clipping());
    }

    /// The rack's double-click: the same meter, the line moved under it.
    /// A plain meter handed a hot marker re-latches it on the next tick —
    /// a +12 dB reading under a strict line is a report again; and a report
    /// the meter was already holding is owed its click whatever the line
    /// moves to, the acknowledgement landing at the new ceiling.
    #[test]
    fn moving_the_line_moves_the_law_and_not_the_meter() {
        let ceiling = CLIP_DB + 24.0;
        let mut t = 0u64;
        let mut m = PeakMeter::latching_over(t, ceiling);
        t += 16;
        m.tick(-18.0, 12.0, t);
        m.set_latch_over(CLIP_DB); // run it plain
        t += 16;
        m.tick(-60.0, -60.0, t);
        assert!(m.clipping(), "a plain meter holds a +12 dB marker");
        m.clear_clip();
        assert!(!m.clipping());
        // And the other way: a report held under the strict line survives
        // going hot — it is still a report nobody has answered for.
        let mut t = 0u64;
        let mut m = PeakMeter::latching(t);
        t += 16;
        m.tick(-18.0, 12.0, t);
        hold(&mut m, -60.0, -60.0, 110, 16, &mut t); // marker under 0; red holds
        assert!(m.clipping(), "the plain law holds the report");
        m.set_latch_over(ceiling); // run it hot
        t += 16;
        m.tick(-60.0, -60.0, t);
        assert!(m.clipping(), "the held report stands until the click");
        m.clear_clip();
        assert!(!m.clipping(), "and the click answers it at the new ceiling");
    }
}

/// The colour choice is the user's rule, so it is tested rather than looked
/// at. Gated on `widgets` because the palette needs the GPU colour type.
#[cfg(all(test, feature = "widgets"))]
mod colour {
    use super::*;

    #[test]
    fn a_meter_with_headroom_keeps_the_house_neutrals() {
        let m = PeakMeter::new(0);
        let c = m.colors(crate::knob::GREEN);
        assert_eq!(c.bar, crate::knob::GREEN, "the caller's main is the bar");
        assert_eq!(c.numeral, DIM);
        assert_eq!(c.tick, frost::Color { a: 0.6, ..DIM });
        assert_eq!(c.track, frost::Color { a: 0.5, ..TRACK });
        assert_eq!(c.marker, frost::Color { a: 0.9, ..FG });
    }

    #[test]
    fn past_full_scale_every_element_turns_red() {
        let mut m = PeakMeter::new(0);
        m.tick(-20.0, CLIP_DB + 0.5, 16);
        let c = m.colors(crate::knob::GREEN);
        assert_eq!(c.bar, CLIP, "bar");
        assert_eq!(c.numeral, CLIP, "numerals");
        assert_eq!(c.tick, frost::Color { a: 0.6, ..CLIP }, "ticks");
        assert_eq!(
            c.track,
            frost::Color {
                a: 0.5,
                ..CLIP_TRACK
            },
            "track"
        );
        assert_eq!(
            c.marker,
            frost::Color {
                a: 0.95,
                ..CLIP_MARKER
            },
            "marker"
        );
        // The whole meter, not a lamp beside it: nothing of the resting
        // palette survives the crossing, whatever colour the caller passed.
        assert_ne!(c, PeakMeter::new(0).colors(crate::knob::GREEN));
        assert_ne!(c, PeakMeter::new(0).colors(crate::knob::AMBER));
        // And it is the house red, which is not the amber of a held peak.
        assert_eq!(CLIP, crate::knob::RED);
        assert_ne!(CLIP, crate::knob::AMBER);
    }

    #[test]
    fn a_latch_keeps_the_meter_red_after_the_marker_falls() {
        // The rack's whole point: the marker is back inside the scale and the
        // meter still says "this went over", because nobody acknowledged it.
        let mut t = 0u64;
        let mut m = PeakMeter::latching(t);
        m.tick(-20.0, CLIP_DB + 2.0, 16);
        for _ in 0..250 {
            t += 16;
            m.tick(-20.0, -60.0, t);
        }
        assert!(m.peak_db() < CLIP_DB, "marker back in the scale");

        let mut live = PeakMeter::new(0);
        live.tick(-20.0, CLIP_DB + 0.5, 16);
        assert_eq!(
            m.colors(crate::knob::GREEN),
            live.colors(crate::knob::GREEN),
            "a remembered clip and a live one look identical, which is the \
             point of remembering"
        );

        m.clear_clip();
        assert_eq!(
            m.colors(crate::knob::GREEN),
            PeakMeter::new(0).colors(crate::knob::GREEN),
            "and the click puts the resting palette back"
        );
    }

    #[test]
    fn the_colour_follows_the_state_and_nothing_else() {
        // Same crossing reached two ways — straight over, or up to it after a
        // louder hit fell back — must look the same, because both are red.
        let mut direct = PeakMeter::new(0);
        direct.tick(-20.0, 0.5, 16);
        let mut rearmed = PeakMeter::new(0);
        rearmed.tick(-20.0, 6.0, 16);
        // Fall back under 0 with 16 ms steps — `tick` caps dt at 200 ms, so a
        // single far-future tick would fall one cap's worth, not the whole way.
        for t in (1_032..=1_400).step_by(16) {
            rearmed.tick(-20.0, -60.0, t);
        }
        assert!(rearmed.peak_db() < 0.0, "must be back under full scale");
        // A smaller crest, still over the top, beats the shown marker.
        rearmed.tick(-20.0, 0.5, 1_416);
        assert!(direct.clipping() && rearmed.clipping());
        assert_eq!(direct.peak_db(), rearmed.peak_db());
        assert_eq!(
            direct.colors(crate::knob::GREEN),
            rearmed.colors(crate::knob::GREEN)
        );
    }
}

/// The house row and the family's sign language, tested rather than looked
/// at: the colours name their direction, the close row is what `draw`
/// answers with, and a meter's click band spans bar and numerals whatever
/// drop the caller hangs its scale at — the rack acknowledges a clip by
/// pointing where the scale is read, so the band must follow the digits.
#[cfg(all(test, feature = "widgets"))]
mod house_row {
    use super::*;

    #[test]
    fn incoming_is_green_and_outgoing_is_amber() {
        assert_eq!(INCOMING, crate::style::GREEN);
        assert_eq!(OUTGOING, crate::style::AMBER);
        assert_ne!(INCOMING, OUTGOING, "the pair must read as a pair");
    }

    #[test]
    fn the_house_row_is_the_close_one() {
        // The looser row the older panels hung printed the numerals far
        // under the ticks; the house row sits tight against them. The
        // tuner's twenty-six is that: an exception, stated in its own
        // panel, where the bottom margin is measured through the drop.
        let legacy = std::hint::black_box(26.0f32);
        assert!(NUMERALS_BELOW < legacy, "the house row drifted loose");
    }

    #[test]
    fn the_click_band_spans_whatever_row_the_scale_hangs_at() {
        for (drop, fit) in [
            (NUMERALS_BELOW, 1.0f32),
            (26.0, 1.0),
            (34.0, 2.0),
            (16.0, 0.45),
        ] {
            // On the bar line and on the numerals' baseline: both answer.
            for touch in [0.0, -drop * fit] {
                assert!(
                    PeakMeter::over_scale(Some([0.0, touch]), 0.0, 0.0, 100.0, drop, fit),
                    "a meter at drop {drop} x {fit} does not answer on its line {touch}"
                );
            }
            // And a hand's width under the digits is nobody's meter.
            assert!(
                !PeakMeter::over_scale(
                    Some([0.0, -(drop + 10.0) * fit]),
                    0.0,
                    0.0,
                    100.0,
                    drop,
                    fit
                ),
                "the band overshoots the numerals at drop {drop} x {fit}"
            );
        }
    }
}

/// The rail's two tops, tested: the plain one draws the scale it always
/// drew, bit for bit, so the rack cannot notice the parameter that let the
/// effect rails extend; the extended one keeps the floor, raises the roof,
/// and leaves the reporting line — the whole of peak metering — exactly
/// where [`CLIP_DB`] puts it.
#[cfg(all(test, feature = "widgets"))]
mod scale {
    use super::*;

    #[test]
    fn a_top_of_full_scale_draws_the_scale_it_always_drew() {
        // `draw_at` now delegates with `CLIP_DB`; the rack's meters come
        // through here and must land on the old pixels exactly.
        for db in [-60.0f32, -48.0, -37.5, -24.0, -0.001, 0.0, 6.0] {
            let m = db.clamp(-48.0, 0.0);
            assert_eq!(
                PeakMeter::rail_pos(m, 137.0, CLIP_DB),
                137.0 * (1.0 + m / 24.0),
                "the plain rail moved a pixel"
            );
        }
        assert_eq!(PeakMeter::rail_label(-48), "-48");
        assert_eq!(PeakMeter::rail_label(-6), "-6");
        assert_eq!(PeakMeter::rail_label(0), "0");
    }

    #[test]
    fn the_extended_rail_keeps_the_floor_and_raises_the_roof() {
        let half = 100.0;
        assert_eq!(PeakMeter::rail_pos(-48.0, half, RAIL_TOP_DB), -half);
        assert_eq!(PeakMeter::rail_pos(RAIL_TOP_DB, half, RAIL_TOP_DB), half);
        let zero = PeakMeter::rail_pos(0.0, half, RAIL_TOP_DB);
        assert!(
            (zero - half / 3.0).abs() < 1e-4,
            "full scale should stand a third from the right end, got {zero}"
        );
        assert!(PeakMeter::rail_pos(6.0, half, RAIL_TOP_DB) > zero);
        assert!(PeakMeter::rail_pos(-6.0, half, RAIL_TOP_DB) < zero);
        assert_eq!(PeakMeter::rail_label(6), "6");
        assert_eq!(PeakMeter::rail_label(24), "24");
    }

    #[test]
    fn the_reporting_line_ignores_the_drawn_top() {
        // Peak metering untouched by the wider rail: a crest a fifth of a
        // decibel over full scale is a report on a +24 rail the same as on
        // a plain one, and below it the rail just stands where it reads.
        let mut m = PeakMeter::new(0);
        m.tick(-20.0, CLIP_DB + 0.2, 16);
        assert!(m.clipping(), "the red still begins at full scale");
        let mut quiet = PeakMeter::new(0);
        quiet.tick(-20.0, CLIP_DB - 0.2, 16);
        assert!(
            !quiet.clipping(),
            "under it, past-zero reading is position only"
        );
    }

    #[test]
    fn the_digits_thin_to_the_pitch_the_rail_actually_has() {
        // The pitch decides, measured against the widest digit: the Eq's
        // rails seat `-48` every 6 dB and print the full thirteen; the
        // Dist's corner bars cannot and print every 12 dB; a bar half
        // again as tight prints every 24.
        let widest = 29.0; // "−48" in the house font at 16 * fit, near enough
        assert_eq!(PeakMeter::label_every(31.9, widest + 2.0), 1);
        assert_eq!(PeakMeter::label_every(23.96, widest + 2.0), 2);
        assert_eq!(PeakMeter::label_every(12.0, widest + 2.0), 4);
        // And the thinned row still names both its ends: the thirteen
        // ticks of a -48..+24 rail divide by every step thinning may pick,
        // so -48 is never the digit that gets dropped.
        for every in [1u32, 2, 4] {
            assert_eq!((13 - 1) % every, 0, "step {every} would skip the floor");
        }
    }

    #[test]
    fn the_overshoot_band_alone_marks_the_reporting_half_of_a_rail() {
        let half = 100.0;
        // A plain rail's band has no pixels: the report line is its right
        // end, so `draw_rail_at` still draws exactly the one track
        // rectangle it always drew — the rack cannot notice the band.
        assert_eq!(PeakMeter::rail_pos(CLIP_DB, half, CLIP_DB), half);
        // The extended rail's band covers exactly the part above the line:
        // its left edge stands on full scale — the family's +24 rail puts
        // that a third of the half-width right of centre — and its right
        // edge is the rail's own end, with nothing of the -48..0 part
        // painted over.
        let zero = PeakMeter::rail_pos(CLIP_DB, half, RAIL_TOP_DB);
        assert!((zero - half / 3.0).abs() < 1e-4);
        let centre = (zero + half) / 2.0;
        let band = (half - zero) / 2.0;
        assert!(
            (centre - band - zero).abs() < 1e-4,
            "the band starts below full scale"
        );
        assert!(
            (centre + band - half).abs() < 1e-4,
            "the band stops short of the rail end"
        );
        // And it is one constant with the red a clipping meter's track
        // wears: a crossing fills the whole rail in one colour, no seam.
        let mut m = PeakMeter::new(0);
        m.tick(-20.0, CLIP_DB + 0.5, 16);
        assert_eq!(
            m.colors(crate::knob::GREEN).track,
            PeakMeter::clip_track(),
            "the standing band and the reporting red are different colours"
        );
    }
}
