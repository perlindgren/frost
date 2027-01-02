//! Standalone frost rack GUI and safe main-thread audio controller.
//!
//! ## The signal domain: full scale is a level, not a wall
//!
//! Nothing on the path between two cards clamps audio. The graph carries
//! plain `f32`, and the only operations the engine performs on samples are
//! the wire trims — pure gain, ±[`TRIM_DB`] dB — the mixers' sums, and the
//! cuts that write silence; a `4.0` that leaves a boost arrives at the
//! next card as `4.0`. The first ceiling the audio meets is wherever it
//! leaves the rack: the device's converter, or the host that quantises
//! it. A true-peak reading above 0 dBFS on an internal wire is therefore
//! a measurement, not a fault, and feeding one is allowed.
//!
//! It is also a feature. The family's modeled boxes document headroom
//! above full scale on purpose: a wah's input buffer, coil and output
//! stage distort *musically* when the signal crosses their knees, and the
//! boost-into-the-filter idiom — a gain stage in front driving the box —
//! is how players have always made those boxes sing. Inside this rack the
//! gain stage can be as little as a trim on the wire into the card, and a
//! trim is gain staging, which the rack saves: every one rides in the
//! file's [`SavedPlugin`] record and in the host's state blob, so a patch
//! that leans on deliberate clipping comes back leaning the same way —
//! which is what a boost sitting in the host's next slot cannot promise.
//!
//! What the meters do about over-full levels keeps pace with that domain by
//! asking the operator, one meter at a time: double-clicking a wire's meter
//! puts it in one of two modes. A plain meter keeps the family's law — over
//! full scale is a report, held red until somebody clicks it away. A hot
//! meter keeps its column and its size and reads −48…+24 dBFS in it, folded
//! at full scale: −48…0 in the column's bottom half, 0…+24 in its top, so
//! the old 0 dBFS line stands on the centre line, marked like any other six.
//! Its marks above full scale go red; the ones at and below it keep the plain
//! colour and width. Its bar reads on past that line: the part of it above full
//! scale, and the peak marker standing there, are drawn red where a plain meter's
//! column stops — a red drawn live, walking back down the column with the drive
//! that made it, because drive written into a modeled box's knee is content
//! somebody chose. The ground the column stands on is the one face that keeps its
//! rest colour through that overshoot. What the mode moves up to its ceiling is
//! the *report*: past +24 dB the bar, peak line, stub, number and ground go red
//! together, and stay red until a click, because only what passes the budget is
//! news that owes one. The mode itself is marked by those red marks on the track;
//! a folded stub — all the meter there is — always wears a red frame, as does the
//! corner readout whenever a hot meter draws one, while an open meter marks the
//! mode with red on the stub's own edges beside the column. It is a meter
//! property the rack keeps alongside the trim and the phase, so a resumed rack
//! reads the way its operator left it.
//! Latching plain stays the law of any meter nobody has switched — including
//! the one at the `OUT` jack, the meter that faces the converter.
#![deny(unsafe_code)]

pub use nice_rack_engine as routing;
use serde::{Deserialize, Serialize};

/// Local device configuration, rack instances, native states and editor windows.
pub type Settings = nice_common::Settings<RackPreferences>;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RackPreferences {
    pub plugins: Vec<SavedPlugin>,
    /// The level, in dBFS, a wire's meter has to reach before its stub — the
    /// small box on the wire, what the meter looks like when nobody has it
    /// open — leaves the colour of the wire it sits on and takes the green a
    /// level is drawn in. Below the gate the stub only says "a meter is
    /// watching this wire"; at it, the stub says "and something is coming
    /// through loud enough to matter". Over full scale outranks both: a stub
    /// in the red is red whatever the gate says, and how long it stays red is
    /// its meter's reading mode, not the gate.
    ///
    /// The field carries no `#[serde(default)]` of its own because the
    /// attribute on this struct does reach in here, unlike on [`SavedPlugin`]
    /// where each field had to ask for itself: a missing gate comes from
    /// [`Default`], and the hand-written impl below is what answers for it. So
    /// a rack saved before the gate existed opens at
    /// [`METER_GATE_DEFAULT_DB`] — the colour that rack was already showing,
    /// since every stub used to rest.
    pub meter_gate_db: f32,
    /// The trim on the master output wire in dB — the gain the OUT jack applies
    /// to whatever the mixers have summed before the signal leaves the rack.
    /// A rack with parallel branches sums at unity, so this is the trim that
    /// keeps a loud mix off the DAC. Stored the way a card's wire trims are,
    /// and a file written before the output stage existed names none, which
    /// is 0 dB — the gain such a rack was already running.
    pub output_gain_db: f32,
    /// The trim on the input jack wire in dB — the gain the IN card applies
    /// to the captured signal before any card in the rack sees it. This is
    /// the stage that sets what the rack is fed, so the input meter reads the
    /// signal after it. Stored the way the output trim is, and a file written
    /// before the input stage existed names none, which is 0 dB — the gain
    /// such a rack was already running.
    pub input_gain_db: f32,
    /// Whether the OUT jack's meter leaves its inversion thrown — the sign
    /// the master trim carries out of the rack. An operation, not a level:
    /// it belongs to the jack that performs it, and a file written before
    /// meters could invert names none, which is the wire as written.
    pub output_invert: bool,
    /// Whether the IN jack's meter inverts the capture before any card sees
    /// it. Stored the way the output inversion is.
    pub input_invert: bool,
    /// Whether the OUT jack's meter runs hot — reading its +24 dB ceiling
    /// inside the same column as the plain scale, and turning red and
    /// holding a report only past that ceiling. A reading decision about
    /// deliberate drive, so it rides the file for the inversion's own
    /// reason, and a file written before meters could run hot says nothing,
    /// which is the plain law every meter has always read by.
    pub output_hot: bool,
    /// Whether the IN jack's meter runs hot. Stored the way the output's is.
    pub input_hot: bool,
    /// The preset this rack last wore, by name. `None` is a rack that is its
    /// own work — never saved, or steered by undo past anything saved.
    ///
    /// The name rides with the record for the family's reason: it is the one
    /// fact about a preset that no plugin parameter and no card holds, so
    /// wherever this rack's record goes — the settings file today, a host's
    /// state blob tomorrow — the name goes with it. And the family's rule
    /// applies to it: the name changes at a save or a load, and at nothing
    /// else. An edit does not rename the rack, and neither does an undo;
    /// the rack keeps wearing the name of the preset it was last told to
    /// wear until it is told to wear another.
    pub current_preset: Option<String>,
    /// What the IN jack is fed and what the OUT jack hands back, as this rack's
    /// settings ask for them. These are the two halves of the settings page the
    /// two endpoint cards open: on a rack that opens devices, those halves offer
    /// devices and routes and answer with what the device settled on; on a rack
    /// whose caller is a host there is no device to choose, so those halves offer
    /// widths, and the caller hands what it hands ([`Width`]).
    ///
    /// They live in the settings rather than beside a card, for the family's
    /// reason: wherever this rack's record goes — the standalone's file today, a
    /// host's state blob tomorrow, an outer rack's card the day after — the two
    /// ends go with it, so a rack that asks for two channels in is a rack that
    /// asks for two channels in wherever it ends up playing. A rack that opens
    /// devices ignores both, because there the ends are an answer rather than a
    /// wish; and a choice nobody made is `None`, so no file written before the
    /// cards could ask rewires a rack that has been running for years.
    pub input_width: Option<Width>,
    pub output_width: Option<Width>,
}

/// One of the rack's two ends, as its settings ask for it. `Mono` is one
/// channel, `Stereo` two.
///
/// The width is a wish, not a contract, and the caller's frames are the fact: a
/// rack that asked for two channels and is handed one takes the left in and makes
/// both hands of the engine from it, which is the same thing a one-channel route
/// has always done on the way in. A rack that asked for one and is handed two
/// takes the left and leaves the rest, as it takes one capture channel out of a
/// device that offers eight. Nothing is refused and nothing has to be converted
/// at the jack, because the jack is a selection; the width still matters, because
/// it is what the chain inside is wired for and what the cards say.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Width {
    Mono,
    Stereo,
}

impl Width {
    /// This width as the engine counts it.
    pub fn channels(self) -> crate::routing::Channels {
        match self {
            Self::Mono => crate::routing::Channels::Mono,
            Self::Stereo => crate::routing::Channels::Stereo,
        }
    }
}

impl RackPreferences {
    /// The widths the two ends ask for, in the order the signal meets them. A
    /// document that never chose asks for one channel each way: as a plugin the
    /// rack opens at the width a rack can always be wired at — mono in, mono out,
    /// the first of its declared layouts, so a host that selects nothing lands on
    /// the same shape the cog shows — and the operator widens either hand from the
    /// settings when the sound asks for it. The two fields can still be `None` so
    /// that no file written before the cards could ask has to say the old racks
    /// were mono; what changed is only what a silence answers today, and a rack
    /// whose caller hands more than it asked for is answered by the same jack
    /// selection as ever.
    pub fn ends(&self) -> (Width, Width) {
        (
            self.input_width.unwrap_or(Width::Mono),
            self.output_width.unwrap_or(Width::Mono),
        )
    }
}

/// The name a rack answers to on the plugin wire, written once because two
/// readers have to spell it the same way: `ClapPlugin` answers with it when a
/// host asks the rack what it is, and an outer rack reads it off a card's class
/// to know that the card it is holding is a rack too — which is the only thing
/// that makes a card worth asking for published widths at all.
pub const CLASS_ID: &str = "com.frost.nice-rack";

/// The names a hosted rack publishes under, and the only three words it ever says
/// to whoever is holding it.
///
/// The two widths are the operator's `IN` and `OUT` rows, said where a holder can
/// hear them without opening the rack's document — `0` for one channel, `1` for
/// two, the parameter's plain position which the wire answers untouched, so a
/// `LiveSession::parameter` query reads the width back whole. The third is a number
/// that moves whenever the document moves, which is how an outer rack learns that
/// the bytes it kept for a nested one have gone stale. All three are hidden and
/// non-automatable: a rack's automation lane would be a lane over a rack, and a
/// generic parameter view should not have to tidy up after a nested one's
/// bookkeeping. A host that knows these names can read them with an ordinary
/// parameter query; the outer rack does exactly that, which is why the names are
/// here in the open rather than a string in each of two files.
pub const PUBLISHED_IN_WIDTH: &str = "Input width";
/// See [`PUBLISHED_IN_WIDTH`].
pub const PUBLISHED_OUT_WIDTH: &str = "Output width";
/// See [`PUBLISHED_IN_WIDTH`].
pub const PUBLISHED_REVISION: &str = "Document revision";
/// What a hosted plugin says when its DSP solves for a living: the two
/// hidden numbers Nice Dist's Face model publishes for its Newton solver —
/// steps per tick smoothed, and the worst tick lately — on the same
/// hidden-and-named footing as a nested rack's widths. Any plugin may wear
/// these names; the rack's ledger asks every card for them and shows the
/// answer only where one answers.
pub const PUBLISHED_SOLVER_LOAD: &str = "Solver load";
/// See [`PUBLISHED_SOLVER_LOAD`].
pub const PUBLISHED_SOLVER_PEAK: &str = "Solver peak";
/// The pass cap those two numbers are normalized against: a FloatParam
/// answers its query normalized, so the ledger multiplies by the same cap
/// the solver itself enforces. Nice Dist calls the same number
/// `dsp::MAX_PASSES`; the two must travel together — a rack and a Nice
/// Dist that disagree on it read the peak off by their ratio — which is
/// why this one is a published constant rather than a factor inside one
/// `mul` somewhere.
pub const SOLVER_PASS_CAP: f64 = 2048.0;

/// Written by hand rather than derived, so the one preference that does not
/// start at zero has one place that says what it starts at. `Default` is also
/// what `#[serde(default)]` above falls back to for a field an older file
/// never named, which is why the gate's default lives here and not on a
/// per-field attribute.
impl Default for RackPreferences {
    fn default() -> Self {
        Self {
            plugins: Vec::new(),
            meter_gate_db: METER_GATE_DEFAULT_DB,
            output_gain_db: 0.0,
            input_gain_db: 0.0,
            output_invert: false,
            input_invert: false,
            output_hot: false,
            input_hot: false,
            current_preset: None,
            input_width: None,
            output_width: None,
        }
    }
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedPlugin {
    /// Structural routing stored once on the first entry; absent imports legacy lanes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routing: Option<layout::Flow>,
    pub id: u64,
    pub stage: u64,
    /// Which branch of its stage this card chains onto, keyed by the branch's
    /// first card; `None` is a branch of one. Like `stage`, it is a grouping
    /// label, not an audio fact. `#[serde(default)]` on its own, so a file
    /// written before chains existed still loads and every card lands in a
    /// branch of its own — the wiring that file's racks have always had.
    #[serde(default)]
    pub branch: Option<u64>,
    /// The columns of its stage this card's lane runs across, as a
    /// half-open `(start, end)` pair — the same value on every card of the
    /// lane. A lane may start after the stage's split and end before its
    /// merge, which is how a local fork around one column is remembered;
    /// `None` is the whole stage, the shape every lane had before local
    /// forks existed. `#[serde(default)]` on its own, so a file written
    /// before spans existed still loads and lays out exactly as it did.
    #[serde(default)]
    pub span: Option<(u64, u64)>,
    /// The width, in channels, this card's main input carried when the rack
    /// was saved. `None` is the card wearing the plugin's own default bus —
    /// every card in a file written before the rack asked plugins for a
    /// narrower bus, and every card dropped without an aim at a wire. A
    /// plugin that offers more than one bus shape and took the width the
    /// wire it was aimed at was carrying comes back wearing it, and the
    /// chain is built around the same width it ran at. Unlike `stage`,
    /// `branch` and `span`, this one is an audio fact: it is the shape of
    /// the signal the card's wires carry, which is why a card that cannot
    /// come back at its saved width stops the restore rather than quietly
    /// rewiring the rack around a different one. `#[serde(default)]` on its
    /// own, so a file written before widths were kept still loads.
    #[serde(default)]
    pub width: Option<u8>,
    pub path: std::path::PathBuf,
    pub class: String,
    pub name: String,
    pub state: Option<Vec<u8>>,
    pub editor: Option<EditorGeometry>,
    /// Gain trim, in dB, the rack applies on this instance's input wire and on
    /// its output wire. Gain staging is part of how a rack was left, so it is
    /// saved with the rack and resumed on start. Both fields are
    /// `#[serde(default)]` on their own — the attribute on
    /// [`RackPreferences`] does not reach in here — so a file written before
    /// trims existed still loads, and a trim the file does not name reads
    /// unity, which is the gain that rack was running.
    ///
    /// What the meters *read* is deliberately absent. A meter measures the
    /// signal in front of it and holds a clip until somebody clicks it away;
    /// a clip is a report about audio that has already gone past, so carrying
    /// one into a resumed rack would paint the master and half the wires red
    /// over silence, and would destroy the one thing the latched red is for —
    /// the upstream-most red names the first stage that clipped. So the
    /// record holds the trims and not the meters, a resumed rack's meters
    /// start green (`PeakMeter::latching` is born unlatched, and nothing here
    /// asks it to remember more), and every red is earned again from the
    /// first block.
    #[serde(default)]
    pub gain_in: f32,
    #[serde(default)]
    pub gain_out: f32,
    /// Whether the operator left this instance's input wire or output wire
    /// broken — an open circuit, which passes nothing.
    ///
    /// A break belongs in the file for the reason the trims do and the meters
    /// do not: it is a switch the operator left thrown, a decision about how the
    /// rack is wired, and a resumed rack that closed it would be rewiring the
    /// rack behind their back. Both fields are `#[serde(default)]` on their own,
    /// so a file written before wires could break still loads, and a wire the
    /// file does not name reads closed — the state every cable has always
    /// started in.
    #[serde(default)]
    pub open_in: bool,
    #[serde(default)]
    pub open_out: bool,
    /// Whether the operator left this instance's input meter or output meter
    /// inverted — the operation the meter performs on its terminal, the sign
    /// the trim's multiplier carries. It rides the file for the break's own
    /// reason: a deliberate choice about how the rack runs, and a resumed
    /// rack that dropped it would be un-inverting a lane behind their back.
    /// Saved the way the breaks are — `#[serde(default)]`, so a file written
    /// before meters could invert reads as passing on as written.
    #[serde(default)]
    pub invert_in: bool,
    #[serde(default)]
    pub invert_out: bool,
    /// Whether the operator left this instance's input meter or output
    /// meter running hot — the reading the meter gives a wire the trim
    /// beside it is deliberately driving: the same column reading a scale
    /// past 0 dBFS to the overshoot the ±[`TRIM_DB`] can ask for, a wider
    /// tick at the old 0 dBFS line, and red that turns and holds only
    /// above the ceiling. It rides the file for the inversion's own reason:
    /// a choice about how the rack is read, and a resumed rack whose meters
    /// went plain would report chosen drive as errors nobody committed.
    /// Saved the way the inversions are — `#[serde(default)]`, so a file
    /// written before meters could run hot reads as the plain law throughout.
    #[serde(default)]
    pub hot_in: bool,
    #[serde(default)]
    pub hot_out: bool,
    /// Unity dry route around this card, with its trims temporarily disabled.
    #[serde(default)]
    pub bypassed: bool,
    #[serde(default)]
    pub paused: bool,
}
/// Half the range a wire's gain trim spans, in dB: the track is drawn across
/// ±24 dB, the drag clamps to it, a typed number is answered at it, the
/// restored value is clamped back to it, and the engine's own ceiling of ×16
/// linear sits just outside, so a trim can never be shown at a gain the audio
/// path would not apply.
pub const TRIM_DB: f32 = 24.0;
/// The gate a rack that was never told otherwise starts with, in dBFS, and the
/// row the settings page calls its default. Quiet enough that a wire carrying
/// anything worth hearing lights its stub, loud enough that the noise floor of
/// a wire nobody is playing — and the silence a meter drains to when a chain
/// stops — stays in the wire's own colour.
pub const METER_GATE_DEFAULT_DB: f32 = -60.0;
/// The gates the settings page offers, quietest first. Every one sits above the
/// meters' silence floor ([`nice_common::meter::SILENCE_DB`], -120 dBFS), so a
/// gate is always a level a meter can be either side of rather than a word for
/// "always"; the loudest row asks for a hot signal, which in practice is how an
/// operator keeps the stubs resting without switching the reading off.
pub const METER_GATES: [f32; 10] = [
    -90.0, -72.0, -60.0, -48.0, -40.0, -32.0, -24.0, -16.0, -12.0, -6.0,
];
/// How a gate is written in the settings file and in the settings page's
/// dropdown: a whole-number decibel string, the same words in both places, so
/// the value a dropdown row carries is also a number a hand-edited file can
/// hold. The unit is not in it — the row that offers these says "(dB)".
pub fn meter_gate_text(db: f32) -> String {
    format!("{db:.0}")
}
/// The word a width is written with, on the settings page's row and in a file
/// edited by hand: the same two words in both places, so the value a dropdown
/// carries is one a person can write into a rack's document and get back.
///
/// Only a spoken width has a word. An end nobody chose has none — the row's
/// default entry, and the state [`RackPreferences::ends`] answers for with what
/// every rack has been wired since before the choice existed.
pub fn width_text(width: Width) -> &'static str {
    match width {
        Width::Mono => "Mono",
        Width::Stereo => "Stereo",
    }
}
/// The other direction: the words [`width_text`] writes, and nothing else. A page
/// picks the default entry without saying a value at all, so an empty or unknown
/// word is not a width — which is also the honest answer for a word this rack has
/// never used, rather than a guess at a channel count.
pub fn width_of(text: &str) -> Option<Width> {
    match text {
        "Mono" => Some(Width::Mono),
        "Stereo" => Some(Width::Stereo),
        _ => None,
    }
}
/// Physical screen position and logical editor content size. Optional position
/// accommodates platforms which do not expose top-level placement (Wayland).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct EditorGeometry {
    pub position: Option<[i32; 2]>,
    pub size: [u32; 2],
}
impl nice_common::Preferences for RackPreferences {
    const FILE_NAME: &'static str = "nice-rack-settings.ron";
    const APP_NAME: &'static str = "nice-rack";
    fn is_blank(&self) -> bool {
        self.plugins.is_empty()
    }
}

mod body;
mod editors;
#[cfg_attr(target_os = "macos", path = "frames_macos.rs")]
mod frames;
mod gui;
mod history;
mod persistence;
pub mod runtime;
/// The ward: surg mode's lens, its plan, and its result table. Public
/// because `Runtime` lends the ward to the GUI to arm, read and lower.
pub mod surg;
pub use gui::run;

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub mod layout;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_hot_wires_ceiling_and_the_family_rail_top_are_one_number() {
        // The rack's hot wire columns read to TRIM_DB and the effect rails
        // draw to nice_common::meter::RAIL_TOP_DB: one agreement about the
        // overshoot the family shows, so disagreeing becomes a test failure
        // rather than a panel disagreement.
        assert_eq!(TRIM_DB, nice_common::meter::RAIL_TOP_DB);
    }
    #[test]
    fn instance_states_and_editor_geometry_round_trip_independently() {
        let path = frost::scratch::claim("rack-settings").join("rack.ron");
        let mut settings = Settings::default();
        for (id, state, x, open_out) in
            [(1, vec![0, 255, 1], 20, true), (3, vec![42, 8], 840, false)]
        {
            settings.preferences.plugins.push(SavedPlugin {
                routing: None,
                id,
                stage: 1,
                // One card carries a chain key and one does not, so the file
                // is read for both shapes and the key survives as written.
                branch: (id == 1).then_some(1),
                span: None,
                // One card was saved wearing a mono bus and one at whatever
                // the plugin's own default is; both answers ride into the
                // file and back out again, because the width is the shape
                // of the wires the chain was built around.
                width: (id == 1).then_some(1),
                path: "/plugins/tuner.clap".into(),
                class: "same-class".into(),
                name: "Tuner".into(),
                state: Some(state),
                editor: Some(EditorGeometry {
                    position: Some([x, 40]),
                    size: [640, 400],
                }),
                gain_in: -6.0,
                gain_out: 2.5,
                // One card left with a cable broken and one without, so the
                // file is read for both answers and not just the interesting
                // one: a saved rack that says nothing is broken has to say so
                // in as many words as one that says something is.
                open_in: false,
                open_out,
                // And the phase: one card saved inverted and one not, so
                // the file is asked the same two questions about the
                // operation as it is about the switch beside it.
                invert_in: false,
                invert_out: id == 1,
                // And the reading mode, asked of the file the same two ways.
                hot_in: false,
                hot_out: id == 3,
                bypassed: id == 1,
                paused: id == 3,
            });
        }
        settings.preferences.plugins[0].routing = Some(layout::Flow::parallel(vec![
            layout::Flow::plugin(1),
            // One card asks for the wire feeding it to be folded, so both shapes
            // of a plugin record ride this trip: the two fields every file has
            // always written, and the third that only a card wearing a fold
            // writes. The geometry rewrite below reaches the same record as a
            // generic value, which is the reader that disagrees with the strict
            // one about option clothes.
            layout::Flow::Plugin { id: 3, fold: true },
        ]));
        settings.save_to(&path).unwrap();
        let (loaded, warning) = Settings::load_from(&path);
        assert_eq!(warning, None);
        assert_eq!(loaded, settings);
        Settings::save_window_to(
            &path,
            nice_common::WindowGeom {
                x: None,
                y: None,
                width: 1000.0,
                height: 600.0,
            },
        )
        .unwrap();
        assert_eq!(
            Settings::load_from(&path).0.preferences,
            settings.preferences
        );
    }

    #[test]
    fn a_preset_document_survives_the_trip_through_the_text() {
        // A rack's preset is this same record written out as one text slot
        // of the family's shared collection — the autosave's format and the
        // preset's picture are one thing on purpose, so the trip through
        // the text must be lossless: byte-states, routing keys, the
        // switches left thrown, and the name the rack wears included.
        let picture = RackPreferences {
            plugins: vec![SavedPlugin {
                routing: None,
                id: 3,
                stage: 1,
                branch: Some(1),
                span: Some((0, 2)),
                width: Some(1),
                path: std::path::PathBuf::from("echo.clap"),
                class: "audio-effect".into(),
                name: "Echo".into(),
                state: Some(vec![7, 6, 5]),
                editor: None,
                gain_in: -1.5,
                gain_out: 2.0,
                open_in: false,
                open_out: true,
                invert_in: true,
                invert_out: false,
                hot_in: false,
                hot_out: true,
                bypassed: true,
                paused: false,
            }],
            meter_gate_db: -48.0,
            output_gain_db: -3.0,
            input_gain_db: 1.5,
            // The jacks' operations ride too: one inverted and one not,
            // so the text is asked both answers and the equality below is
            // a proof about the true as much as about the false.
            output_invert: true,
            input_invert: false,
            output_hot: true,
            input_hot: false,
            current_preset: Some("warm".into()),
            input_width: Some(Width::Stereo),
            output_width: Some(Width::Mono),
        };
        let text = ron::to_string(&picture).expect("the document can be written");
        let back: RackPreferences = ron::from_str(&text).expect("the document can be read");
        assert_eq!(picture, back);
        assert_eq!(
            back.ends(),
            (Width::Stereo, Width::Mono),
            "and a document that chose its ends is still asking for them after the trip"
        );
    }

    #[test]
    fn a_routing_document_reads_straight_from_the_text() {
        // The settings file arrives through a generic `ron::Value`, whose
        // reader is lenient about options; a preset's document is parsed
        // straight from its text, and that reader is not. `Flow`'s record
        // writes its plugin ID bare (`id:1`) and reads it back optionally —
        // fine through the lenient path, an `Expected option` error
        // straight from the text, as a user's first preset load found. The
        // document a preset holds must read under either reader, so this
        // walks the strict one with the shape that broke: a routing
        // expression over two plugins, byte-states, an editor's geometry,
        // and the name the rack wears.
        let path = std::path::PathBuf::from("echo.clap");
        let routing = layout::Flow::series(vec![
            layout::Flow::plugin(1),
            // The second card wears a fold, because the shape that broke the
            // strict reader the first time was a plugin record whose optional
            // field was written bare, and a fold is that shape with a word in it.
            layout::Flow::Plugin { id: 2, fold: true },
        ]);
        let picture = RackPreferences {
            plugins: vec![
                SavedPlugin {
                    routing: Some(routing),
                    id: 1,
                    stage: 0,
                    branch: None,
                    span: None,
                    width: Some(2),
                    path: path.clone(),
                    class: "audio-effect".into(),
                    name: "Echo".into(),
                    state: Some(vec![0; 64]),
                    editor: None,
                    gain_in: 0.0,
                    gain_out: 0.0,
                    open_in: false,
                    open_out: false,
                    invert_in: false,
                    invert_out: false,
                    hot_in: false,
                    hot_out: false,
                    bypassed: false,
                    paused: false,
                },
                SavedPlugin {
                    routing: None,
                    id: 2,
                    stage: 1,
                    branch: None,
                    span: None,
                    width: Some(2),
                    path,
                    class: "audio-effect".into(),
                    name: "Tuner".into(),
                    state: Some(vec![0; 64]),
                    editor: Some(EditorGeometry {
                        position: Some([100, 200]),
                        size: [400, 300],
                    }),
                    gain_in: 0.0,
                    gain_out: 0.0,
                    open_in: false,
                    open_out: false,
                    invert_in: false,
                    invert_out: false,
                    hot_in: false,
                    hot_out: false,
                    bypassed: false,
                    paused: false,
                },
            ],
            meter_gate_db: -60.0,
            output_gain_db: 0.0,
            input_gain_db: 0.0,
            output_invert: false,
            input_invert: false,
            output_hot: false,
            input_hot: false,
            current_preset: Some("warm".into()),
            // Ends this document never chose — the shape of every file written
            // before the cards could ask, and of every rack that means to take
            // what its caller hands. Silence has to read back as the same
            // silence it was written as, because `ends` is what answers for it.
            input_width: None,
            output_width: None,
        };
        let text = ron::to_string(&picture).unwrap();
        let back: RackPreferences = ron::from_str(&text).unwrap();
        assert_eq!(picture, back);
        assert_eq!(
            back.ends(),
            (Width::Mono, Width::Mono),
            "a document that named no widths asks for the pair a rack opens at: one channel each way"
        );
        // Both shapes of the ID, read straight from text: the bare number
        // the serializer has always written, and an option around it for
        // whatever hand wrote one that way.
        assert_eq!(
            ron::from_str::<layout::Flow>(r#"(kind:"plugin",id:7)"#).unwrap(),
            layout::Flow::plugin(7)
        );
        assert_eq!(
            ron::from_str::<layout::Flow>(r#"(kind:"plugin",id:Some(7))"#).unwrap(),
            layout::Flow::plugin(7)
        );
    }

    #[test]
    fn a_settings_file_from_before_the_meter_gate_opens_at_sixty_below() {
        // Same trick as the file above: the interesting part is the line that
        // is not there. A rack saved before stubs had a gate has to open
        // showing what it showed then — every stub resting, which is what a
        // gate nobody chose means — and not come back as a file the rack
        // refuses to read.
        let path = frost::scratch::claim("rack-settings-gate-legacy").join("rack.ron");
        std::fs::write(
            &path,
            r#"(
    plugins: [
        (
            id: 2,
            stage: 1,
            path: "/plugins/tuner.clap",
            class: "same-class",
            name: "Tuner",
            state: None,
            editor: None,
            gain_in: -3.0,
            gain_out: 0.0,
        ),
    ],
)"#,
        )
        .unwrap();
        let (loaded, warning) = Settings::load_from(&path);
        assert_eq!(warning, None, "a legacy file is not a damaged one");
        assert_eq!(loaded.preferences.meter_gate_db, METER_GATE_DEFAULT_DB);
        // The same argument a feature later, for the OUT jack's trim: a file
        // that predates the output stage says nothing, and nothing is 0 dB —
        // the gain that rack was already running.
        assert_eq!(loaded.preferences.output_gain_db, 0.0);
        // And the gate joins the file on the next save rather than replacing
        // the trims the file did write.
        assert_eq!(loaded.preferences.plugins[0].gain_in, -3.0);
        assert_eq!(loaded.preferences.plugins[0].gain_out, 0.0);
        // The same argument one feature later, for the fields this file also
        // predates: a rack saved before a wire could be broken is a rack with
        // nothing broken, which is the answer `#[serde(default)]` gives, and
        // not a file the rack refuses to open.
        assert!(
            !loaded.preferences.plugins[0].open_in && !loaded.preferences.plugins[0].open_out,
            "a file that predates breaks opens with every cable closed"
        );
        // And one feature later still, for the meters' operation: a file
        // written before a meter could invert is a rack whose every meter
        // passes on as written — the truth `#[serde(default)]` answers, on
        // the cards and on the two jacks alike.
        assert!(
            !loaded.preferences.plugins[0].invert_in
                && !loaded.preferences.plugins[0].invert_out
                && !loaded.preferences.output_invert
                && !loaded.preferences.input_invert,
            "a file that predates inversion opens with every meter as written"
        );
        // One feature later again, for the meters' reading mode: a file
        // written before a meter could run hot is a rack whose every meter
        // reads the plain law — the answer `#[serde(default)]` gives on the
        // cards and on the two jacks alike.
        assert!(
            !loaded.preferences.plugins[0].hot_in
                && !loaded.preferences.plugins[0].hot_out
                && !loaded.preferences.output_hot
                && !loaded.preferences.input_hot,
            "a file that predates the hot meter opens with every meter plain"
        );
        assert_eq!(
            loaded.preferences.plugins[0].width, None,
            "and a file that predates bus widths means the plugin's own default"
        );
    }

    #[test]
    fn every_offered_meter_gate_survives_a_trip_through_the_settings_file() {
        // The page hands the rack a number as text, the rack keeps a number and
        // writes the file, and the next start reads the file back. All three
        // have to name the same gate, or a chosen threshold is gone by the
        // second start and the stubs quietly go back to resting.
        let path = frost::scratch::claim("rack-settings-gate").join("rack.ron");
        let mut settings = Settings::default();
        assert_eq!(
            settings.preferences.meter_gate_db, METER_GATE_DEFAULT_DB,
            "and the default the page offers is the default a new rack holds"
        );
        assert!(
            METER_GATES.contains(&METER_GATE_DEFAULT_DB),
            "otherwise the row the page calls the default is one nobody can pick back"
        );
        for gate in METER_GATES {
            settings.preferences.meter_gate_db = gate;
            settings.save_to(&path).unwrap();
            let (loaded, warning) = Settings::load_from(&path);
            assert_eq!(warning, None);
            assert_eq!(loaded, settings, "the whole file, not just the gate");
            assert_eq!(
                meter_gate_text(gate).parse::<f32>(),
                Ok(gate),
                "the dropdown's own words for {gate} come back as {gate}"
            );
        }
    }

    #[test]
    fn a_settings_file_from_before_trims_still_loads_at_unity() {
        // The point of this file is what it does not say. A rack saved before
        // wires had trims carries no gain for them, and the whole reason the
        // two fields default per field instead of the record requiring them is
        // that such a rack still has to open — at unity, the gain it was
        // actually running, not at whatever `Default` happened to invent.
        let path = frost::scratch::claim("rack-settings-legacy").join("rack.ron");
        std::fs::write(
            &path,
            r#"(
    plugins: [
        (
            id: 2,
            stage: 1,
            path: "/plugins/tuner.clap",
            class: "same-class",
            name: "Tuner",
            state: Some([0, 255, 1]),
            editor: Some((
                position: Some([20, 40]),
                size: (640, 400),
            )),
        ),
    ],
)"#,
        )
        .unwrap();
        let (loaded, warning) = Settings::load_from(&path);
        assert_eq!(warning, None, "a legacy file is not a damaged one");
        assert_eq!(loaded.preferences.plugins[0].gain_in, 0.0);
        assert_eq!(loaded.preferences.plugins[0].gain_out, 0.0);
        // And what it loads is what gets written back: the trim joins the
        // record on the next save rather than replacing the file's own words.
        assert_eq!(loaded.preferences.plugins[0].name, "Tuner");
        assert_eq!(loaded.preferences.plugins[0].state, Some(vec![0, 255, 1]));
    }
}
