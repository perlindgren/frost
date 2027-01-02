use crate::controls::{Build, Pad, Variant};
use crate::{DistParams, DistSharedState};
use crossbeam::atomic::AtomicCell;
use frost::{Color, Context, Process, Scene, SceneNode, Shape};
use nice_common::chord::Chords;
use nice_common::dropdown::{FIELD_HALF_HEIGHT, Placement, draw_dropdown, draw_field};
use nice_common::history::buttons::{Ink, Pair};
use nice_common::history::{Command, Direction, History};
use nice_common::knob;
use nice_common::meter::{INCOMING, NUMERALS_BELOW, OUTGOING, PeakMeter, RAIL_TOP_DB};
use nice_common::oversample::Oversampling;
use nice_plug::context::gui::GuiContext;
use nice_plugin::controls;
use std::sync::Arc;
use std::sync::atomic::Ordering;

#[cfg(feature = "standalone")]
use crate::settings::{DistPreferences, Settings};
#[cfg(feature = "standalone")]
use nice_common::ui::{AudioPanel, Event};

const TEXT_WEIGHT: f32 = 700.0;

const KNOB_TRAVEL: f32 = knob::TRAVEL;
const KNOB_TRAVEL_FINE: f32 = knob::TRAVEL_FINE;

/// The ids the host sees the three pills under. The same strings name them
/// in a saved preset's picture, so a preset's `variant` and the plugin
/// state's `variant` can only ever mean one thing — and all three spell the
/// index the parameter carries, the host's own word for a position.
const VARIANT_ID: &str = "variant";
const OVERSAMPLING_ID: &str = "oversampling";
const PAD_ID: &str = "pad";
const BUILD_ID: &str = "build";

// The palette collects the colours now: the panel's ground is the family's
// `STAGE`, and the meters and ink are the roles every other panel draws with.
const BG: Color = nice_common::style::STAGE;
const TEXT: Color = nice_common::style::TEXT;
const MUTED: Color = nice_common::style::MUTED;

/// The wordmark and the size the design canvas prints it at.
const TITLE: &str = "NICE DIST";
const TITLE_SIZE: f32 = 25.0;

/// The sizes the fields print their values at, unscaled. One place each, so
/// a field's measured width and the drawing of its text cannot disagree
/// about how big that field's words are — nice-echo's `field_text_size`,
/// spelled as two constants because this panel has one field per size. The
/// settings page prints its picker at sixteen, where the header prints the
/// model at fourteen.
const MODEL_FIELD_SIZE: f32 = 14.0;
const SETTINGS_FIELD_SIZE: f32 = 16.0;
const OVER_FIELD_SIZE: f32 = 13.0;
const PAD_FIELD_SIZE: f32 = 13.0;
const BUILD_FIELD_SIZE: f32 = 13.0;
/// This panel's chrome rides the family's icons tighter than the law's
/// 28-on-42: half the air between glyphs, fourteen becomes seven. The
/// compaction happens left of the redo — the cog owns its corner and the
/// redo's box keeps its house distance from the cog's target — so the
/// corner's group simply takes less of the header line, which is where
/// the fourth field's slot came from.
const ICON_PITCH: f32 = 35.0;

/// The panel's design canvas: the size every constant below is spelled in,
/// the default window, the resize hint's locked ratio, and the size a
/// measured word is measured at (nice-eq's arrangement — proportions live
/// in one place so a layout change moves the window with the drawing
/// instead of letterboxing it).
pub(crate) const DESIGN_W: f32 = 1_032.0;
pub(crate) const DESIGN_H: f32 = 440.0;
/// The smallest `fit` this panel draws at: `MIN_SIZE`'s readability floor
/// on the design canvas — the equaliser's derivation, the same 0.85.
const FIT_MIN: f32 = crate::MIN_SIZE.width / DESIGN_W;
/// The band the meter row takes along the bottom edge: the digits print the
/// shared widget's house row (`NUMERALS_BELOW`, the close drop nice-echo's
/// drum panel proved) under the bar, and their baseline then stands twelve
/// of fit clear of the edge — nice-eq's border distance, kept to the pixel
/// while the bar itself sits close above its numerals.
const METER_BAND: f32 = 12.0 + NUMERALS_BELOW;
/// The knobs' spacing, which is also what caps their size: two neighbouring
/// sweep rings and the air a pointer needs between them must fit inside it.
/// The close meter band leaves the row a radius of just over one hundred and
/// two of fit on the design canvas, and a cap the row would hit there would
/// park the freed air back under the credit — so the pitch is what lets the
/// room keep its authority on the locked ratio, while in a window dragged
/// taller than its ratio it is still the cap, and two rings keep six of fit
/// between them.
const KNOB_PITCH: f32 = 260.0;

/// How the corner's chrome — the two arrows, the two preset icons they
/// carry, and the cog — scales at a given `fit`. The tuner's toolbar law:
/// the family's constants, a 28 px glyph on a 42 px pitch, are the
/// *minimum* window's size, and past the minimum the corner grows with the
/// window like every fit-scaled number on the panel. Floored at 1.0: a
/// panel that somehow finds itself under the minimum keeps the family size
/// rather than shrinking below it.
fn icon_scale(fit: f32) -> f32 {
    (fit / FIT_MIN).max(1.0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Knob {
    Drive,
    Tone,
    Output,
}
impl Knob {
    const ALL: [Self; 3] = [Self::Drive, Self::Tone, Self::Output];
    fn label(self, model: Variant) -> &'static str {
        if model == Variant::Clone {
            return match self {
                Self::Drive => "GAIN",
                Self::Tone => "TREBLE",
                Self::Output => "OUTPUT",
            };
        }
        if model == Variant::Cat {
            return match self {
                Self::Drive => "DISTORTION",
                Self::Tone => "FILTER",
                Self::Output => "VOLUME",
            };
        }
        if model == Variant::Face {
            return match self {
                Self::Drive => "FUZZ",
                Self::Tone => "TONE",
                Self::Output => "VOLUME",
            };
        }
        if model == Variant::Fz1 {
            // The pedal's own two names for its two controls. The middle
            // caption exists only to complete the table: the row leaves
            // that dial off outright, because the production box never
            // had one and the witness insists on nothing
            // (`the_tone_knob_moves_nothing_the_pedal_never_had`) — see
            // `Knob::active`.
            return match self {
                Self::Drive => "FUZZ",
                Self::Tone => "TONE",
                Self::Output => "VOLUME",
            };
        }
        if model == Variant::Muff {
            return match self {
                Self::Drive => "SUSTAIN",
                Self::Tone => "TONE",
                Self::Output => "VOLUME",
            };
        }
        match self {
            Self::Drive => "DRIVE",
            Self::Tone => "TONE",
            Self::Output => "LEVEL",
        }
    }
    fn param(self, params: &DistParams) -> &nice_plug::prelude::FloatParam {
        match self {
            Self::Drive => &params.drive,
            Self::Tone => &params.tone,
            Self::Output => &params.output,
        }
    }
    fn cell(self, shared: &DistSharedState) -> &AtomicCell<f32> {
        match self {
            Self::Drive => &shared.drive,
            Self::Tone => &shared.tone,
            Self::Output => &shared.output,
        }
    }
    fn readout(self, value: f32) -> String {
        format!("{:.0}%", value * 100.0)
    }
    /// The knob's place in the row, which is the number the history folds a run
    /// of writes on. Looked up in `ALL` rather than counted out again, so the
    /// number cannot drift from the control it names.
    fn column(self) -> u64 {
        Self::ALL.iter().position(|one| *one == self).unwrap_or(0) as u64
    }
    /// The word a step calls this control by. The caption a knob wears changes
    /// with the model — the same pot is TONE on a BS808 and FILTER on a CAT —
    /// so a step says which of the three it is in the words the TS models wear,
    /// which are the parameter's own names and stand whatever model is current
    /// when the step is walked. A step has no business reaching into the
    /// machine to ask which model that is.
    fn word(self) -> &'static str {
        self.label(Variant::Bs808)
    }
    /// The id the host sees this knob under — and so does a saved
    /// preset, which spells its picture the way an automation lane
    /// spells its moves. `Output` spells `level`, the way the parameter
    /// has always been called.
    fn id(self) -> &'static str {
        match self {
            Self::Drive => "drive",
            Self::Tone => "tone",
            Self::Output => "level",
        }
    }
    /// Whether this model wires the dial to anything at all. Three models
    /// have a knob in their row that their circuit never reads: the OD-1
    /// revision's low-pass is fixed in the schematic and "Tone has no
    /// effect in OD-1 mode" is the README's own sentence; the FZ1-A never
    /// had a tone control — `fz1` reads the control and moves nothing
    /// (`the_tone_knob_moves_nothing_the_pedal_never_had`); and the Face's
    /// TONE knob carries the output-capacitance mod, which the silicon
    /// reprint ships as stock — `the_silicon_build_ships_where_the_germanium_
    /// tone_knob_ends` says its expression has no range left. Those dials
    /// used to stand in the row with a caption and nothing behind them; a
    /// dial wired to nothing is a decoy, so the row leaves it off outright.
    /// The parameter itself is unchanged — the host still sees it, presets
    /// still carry it, and history can still be walked back through a turn
    /// of it — and the circuit goes on ignoring it exactly as long and as
    /// honestly as before.
    fn active(self, model: Variant, build: Build) -> bool {
        self != Self::Tone
            || !matches!(
                (model, build),
                (Variant::Oh1, _) | (Variant::Fz1, _) | (Variant::Face, Build::Silicon)
            )
    }
    /// The sentence the tooltip speaks for this dial on this model: what
    /// the pot actually does in this circuit, in the panel's own words.
    /// The dead dials speak too — they are merely never drawn now — so a
    /// witness can hold every cell of the table honest at once.
    fn hint(self, model: Variant) -> &'static str {
        match (self, model) {
            (Self::Drive, Variant::Face) => {
                "starves the second transistor until it clips; this box has no diodes"
            }
            (Self::Tone, Variant::Face) => {
                "the classic mod as a knob: extra capacitance across the output coupling"
            }
            (Self::Drive, Variant::Fz1) => {
                "the wiper loads the last stage; full is the gate slamming on the cell's sag"
            }
            (Self::Tone, Variant::Fz1) => {
                "the FZ1-A had no tone control, and neither does this circuit"
            }
            (Self::Tone, Variant::Oh1) => {
                "the OD-1 revision fixes its low-pass in the schematic; this dial wires to nothing"
            }
            (Self::Drive, Variant::Muff) => {
                "gain through the middle of the box — the sustain, and then the fuzz"
            }
            (Self::Tone, Variant::Muff) => {
                "three RC poles between the clipping stages — the mid-range scoop"
            }
            (Self::Drive, Variant::Cat) => {
                "gain around the op-amp — how far it runs into the clipping diodes"
            }
            (Self::Tone, Variant::Cat) => {
                "the capacitor riding across the diodes, from a raw edge to a smooth one"
            }
            (Self::Drive, Variant::Clone) => {
                "how hard the clipper is driven; its diodes are declared germanium parts"
            }
            (Self::Tone, Variant::Clone) => {
                "top-end trim after the clipping, before the output trimmer"
            }
            (Self::Output, Variant::Clone) => {
                "output trim after the clipped core and its clean feed-forward paths"
            }
            (Self::Drive, _) => {
                "how hard the clipping pair is driven — the amount of fuzz, not its loudness"
            }
            (Self::Tone, _) => {
                "the tone pot between clipper and output — rolls the top off the clipped edge"
            }
            (Self::Output, Variant::Fz1) => {
                "the VOLUME pot — trim ahead of the box's built-in cable"
            }
            (Self::Output, Variant::Face) => "output trim, the last pot before the cable",
            (Self::Output, Variant::Muff) => "the output trim, after the tone stack",
            (Self::Output, Variant::Cat) => "output trim on the wiper, after the filtering",
            (Self::Output, _) => "output trim after the clipping — loudness, not dirt",
        }
    }
}

/// The sentence the INPUT field speaks on every box: the physical
/// divider and what it does to this particular circuit — which is not
/// the same sentence twice, because one fuzz loads the pad almost not
/// at all and the other loads it for half its dimming — and the clean
/// shares, which in front of a buffered jack are the whole attenuator
/// there can honestly be. All of it witnessed numbers, not figures of
/// speech: about a ninth into the Fuzz-Tone's megohm, near
/// twenty-seven into the Face's low input, the exact fraction at every
/// buffered one.
fn pad_hint(model: Variant, pad: Pad) -> &'static str {
    match (model, pad) {
        (Variant::Face, Pad::Guitar) => "the pickup arrives at the input capacitor direct",
        (Variant::Face, Pad::Pad) => {
            "8k2/1k pad in front of C1: near twenty-sevenfold, half of it the box loading the pad"
        }
        (Variant::Face, Pad::Cut19) => {
            "a clean ninth ahead of C1 at zero ohms: the pad's bare divider, none of its resistance"
        }
        (Variant::Face, Pad::Cut29) => {
            "a clean twenty-seventh at zero ohms: the pad's mid-band dim, none of its resistance"
        }
        (Variant::Fz1, Pad::Guitar) => "the pickup arrives at the input capacitor direct",
        (Variant::Fz1, Pad::Pad) => {
            "8k2/1k pad in front of C1: about a ninth of the level; the megohm barely loads it"
        }
        (Variant::Fz1, Pad::Cut19) => {
            "a clean ninth at zero ohms: the megohm barely loads the pad, so cut and pad land alike"
        }
        (Variant::Fz1, Pad::Cut29) => {
            "a clean twenty-seventh at zero ohms: deeper than this box's pad, none of its resistance"
        }
        // The buffered seven: a buffered jack gives a resistor nothing
        // to load, so the shares arrive as pure dimming — exact, and
        // witnessed exact, at every frequency.
        (_, Pad::Guitar) => "your track arrives at the jack at recorded level, as it always did",
        (_, Pad::Cut19) => {
            "one ninth at zero ohms: a full-scale transient lands like a humbucker's hardest attack"
        }
        (_, Pad::Cut23) => {
            "one fourteen at zero ohms: a full-scale transient lands like a single coil's attacks"
        }
        // Unreachable while the field follows `Pad::positions`, but true
        // of the buffered jack that would be asked to load a pad.
        (_, Pad::Pad) => "a buffered jack gives the pad's resistors nothing to load",
        (_, Pad::Cut29) => "this box's dropdown stops at the fourteen a buffered jack deserves",
    }
}

/// The sentence the TRANSISTOR field speaks on the one box with two
/// documented tables: which parts the box wears, in the numbers the Face
/// module and the fuzz-faces doc carry. Both halves are witnessed — the
/// silicon table is held to the same bias and asymmetry witnesses as the
/// germanium one, and the harder square it is said to make is the published
/// high-β output pairing doing the silicon junction's work.
fn build_hint(build: Build) -> &'static str {
    match build {
        Build::Germanium => {
            "the first release's teardown: leaky junctions, 470-ohm tap, 10 nF output cap"
        }
        Build::Silicon => {
            "the published reprint: 330-ohm tap, silicon junctions at a hot output beta, squares harder"
        }
    }
}

/// One thing the operator did to one control, in the two values that describe
/// it: what the control held before, and what it holds now.
///
/// Both are carried, and neither is looked up at replay time, because the world
/// the step returns to may have moved on: a step can be walked a hundred frames
/// later, after automation has touched the same parameter, or after the model
/// has been changed under it, and a step that had to ask what used to be there
/// would find out too late that nothing remembers. This is the rule
/// [`nice_common::history`] is built on; what lives here is only this panel's
/// vocabulary and the one difference between its two kinds of act.
///
/// A knob is a continuous thing — a drag is one act however many frames the
/// pointer took, and so is a run of wheel notches — so a [`Step::Turn`] names
/// the act it belongs to and the stack folds the frames of one act into one
/// step to take back. The four pills have positions
/// and no travel: every click is an act of its own, and every step back walks
/// one position, which is why the other variants name nothing.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Step {
    Turn { knob: Knob, from: f32, to: f32 },
    Model { from: i32, to: i32 },
    Quality { from: i32, to: i32 },
    Pad { from: i32, to: i32 },
    Build { from: i32, to: i32 },
}

impl Command for Step {
    fn label(&self) -> String {
        match self {
            Step::Turn { knob, to, .. } => format!("{} {}", knob.word(), knob.readout(*to)),
            // The two pills print their own words: the caption and the value in
            // the model's case, one string in the oversampling's.
            Step::Model { to, .. } => format!("MODEL {}", Variant::from_index(*to).label()),
            Step::Quality { to, .. } => format!("OS {}", Oversampling::from_index(*to).label()),
            // The pad's two positions are already whole words; the box
            // prints one and the step says it back the same way. So the
            // build's two — which table the Face wears is the whole act.
            Step::Pad { to, .. } => Pad::from_index(*to).label().to_owned(),
            Step::Build { to, .. } => Build::from_index(*to).label().to_owned(),
        }
    }

    fn gesture(&self) -> Option<(u8, u64, u64)> {
        match self {
            Step::Turn { knob, .. } => Some((0, knob.column(), 0)),
            Step::Model { .. } | Step::Quality { .. } | Step::Pad { .. } | Step::Build { .. } => {
                None
            }
        }
    }

    fn fold(&mut self, later: &Self) {
        match (self, later) {
            (Step::Turn { to, .. }, Step::Turn { to: last, .. }) => *to = *last,
            (Step::Model { to, .. }, Step::Model { to: last, .. }) => *to = *last,
            (Step::Quality { to, .. }, Step::Quality { to: last, .. }) => *to = *last,
            (Step::Pad { to, .. }, Step::Pad { to: last, .. }) => *to = *last,
            (Step::Build { to, .. }, Step::Build { to: last, .. }) => *to = *last,
            _ => {}
        }
    }

    fn is_void(&self) -> bool {
        match self {
            Step::Turn { from, to, .. } => from == to,
            Step::Model { from, to }
            | Step::Quality { from, to }
            | Step::Pad { from, to }
            | Step::Build { from, to } => from == to,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Hover {
    Knob(Knob),
    Cog,
    Variant,
    Oversampling,
    Pad,
    Build,
}

#[derive(Clone, Copy)]
enum Drag {
    Knob(Knob),
}

pub struct DistUi {
    shared: Arc<DistSharedState>,
    font: Arc<[u8]>,
    icon_font: Arc<[u8]>,
    params: Option<Arc<DistParams>>,
    context: Option<GuiContext>,
    input_meter: PeakMeter,
    output_meter: PeakMeter,
    was_down: bool,
    replay_pointer: nice_common::chord::ReplayPointer,
    drag: Option<Drag>,
    drag_anchor: f32,
    drag_start: f32,
    armed: Option<Hover>,
    variant_open: bool,
    variant_scroll: f32,
    variant_dragging: bool,
    over_open: bool,
    over_scroll: f32,
    over_dragging: bool,
    pad_open: bool,
    pad_scroll: f32,
    pad_dragging: bool,
    build_open: bool,
    build_scroll: f32,
    build_dragging: bool,
    settings_page: bool,
    /// What this window can take back. The stack belongs to the window and not
    /// to the plugin, because it is the hand at this window's controls that is
    /// being undone: two instances of this panel on the same parameters each
    /// undo their own work, and neither is surprised by the other.
    history: History<Step>,
    /// The chord this panel's window heard, parked there by the event thread.
    /// Shared with the window, so a panel rebuilt after a lost device starts
    /// listening on the box its operator has already been pressing.
    chords: Arc<Chords>,
    /// Whether what is being written right now came out of the history rather
    /// than out of the operator's hand. Recording is off while it is set, which
    /// is the whole of what keeps an undo from recording itself and then
    /// offering the undo of the undo as a step.
    replaying: bool,
    /// The two preset icons, their lists and the name field. The whole
    /// behaviour is the shared module's (see nice-common's presets docs),
    /// and this panel only hands it the picture and, on a save, its
    /// emptied undo stack.
    saver: nice_common::presets::Saver,
    save_hot: bool,
    load_hot: bool,
    /// A/B against the picture the panel last kept: Space walks out to it
    /// and home, Escape and Enter belong to the away leg — nice-common's
    /// presets docs own the whole behaviour.
    compare: nice_common::presets::Compare,
    was_space: bool,
    /// The preset flow's news for the caption — `Saved preset X` and its
    /// two siblings. The standalone's amber line hears the same words
    /// through [`Self::set_status`]; a hosted build speaks them through the
    /// window's caption instead.
    status: Option<String>,
    #[cfg(feature = "standalone")]
    message: String,
    #[cfg(feature = "standalone")]
    pressed: bool,
    #[cfg(feature = "standalone")]
    applied: Settings,
    #[cfg(feature = "standalone")]
    panel: Option<AudioPanel<DistPreferences>>,
}

impl DistUi {
    pub fn new(shared: Arc<DistSharedState>, font: Arc<[u8]>) -> Self {
        Self {
            shared,
            icon_font: nice_common::fonts::icon_font(),
            font,
            params: None,
            context: None,
            input_meter: PeakMeter::new(nice_common::timing::now_ms()),
            output_meter: PeakMeter::new(nice_common::timing::now_ms()),
            was_down: false,
            replay_pointer: Default::default(),
            drag: None,
            drag_anchor: 0.0,
            drag_start: 0.0,
            armed: None,
            variant_open: false,
            variant_scroll: 0.0,
            variant_dragging: false,
            over_open: false,
            over_scroll: 0.0,
            over_dragging: false,
            pad_open: false,
            pad_scroll: 0.0,
            pad_dragging: false,
            build_open: false,
            build_scroll: 0.0,
            build_dragging: false,
            settings_page: false,
            history: Default::default(),
            chords: Arc::new(Chords::new()),
            replaying: false,
            saver: nice_common::presets::Saver::new("nice-dist-presets.ron"),
            save_hot: false,
            load_hot: false,
            compare: nice_common::presets::Compare::default(),
            was_space: false,
            status: None,
            #[cfg(feature = "standalone")]
            message: String::new(),
            #[cfg(feature = "standalone")]
            pressed: false,
            #[cfg(feature = "standalone")]
            applied: Settings::load().0,
            #[cfg(feature = "standalone")]
            panel: None,
        }
    }

    pub fn set_params(&mut self, params: Arc<DistParams>) {
        self.params = Some(params);
    }

    pub fn set_gui_context(&mut self, context: GuiContext) {
        self.context = Some(context);
    }

    /// Receives the box the window parks its `Ctrl-Z` in. The panel cannot hear
    /// the chord itself — the events come to the window, and this end only ever
    /// sees a frame — so the window hands over the mailbox and the panel reads
    /// it once a frame, at the top.
    pub fn set_chords(&mut self, chords: Arc<Chords>) {
        self.chords = chords;
    }

    fn text(&self, ctx: &mut Context, x: f32, y: f32, text: String, size: f32, color: Color) {
        ctx.text(x, y, &self.font, text, size, TEXT_WEIGHT, color, 0.5);
    }

    fn knob_value(&self, params: &DistParams, knob: Knob) -> f32 {
        controls::value(
            knob.param(params),
            crate::STANDALONE_MODE.load(Ordering::Relaxed),
            || knob.cell(&self.shared).load(),
        )
    }

    fn variant(&self, params: &DistParams) -> Variant {
        Variant::from_index(controls::value(
            &params.variant,
            crate::STANDALONE_MODE.load(Ordering::Relaxed),
            || self.shared.variant.load(),
        ))
    }

    fn oversampling(&self, params: &DistParams) -> Oversampling {
        Oversampling::from_index(controls::value(
            &params.oversampling,
            crate::STANDALONE_MODE.load(Ordering::Relaxed),
            || self.shared.oversampling.load(),
        ))
    }

    fn pad(&self, params: &DistParams) -> Pad {
        Pad::from_index(controls::value(
            &params.pad,
            crate::STANDALONE_MODE.load(Ordering::Relaxed),
            || self.shared.pad.load(),
        ))
    }

    fn build(&self, params: &DistParams) -> Build {
        Build::from_index(controls::value(
            &params.build,
            crate::STANDALONE_MODE.load(Ordering::Relaxed),
            || self.shared.build.load(),
        ))
    }
    /// The oversampling write, which the selector's pick and the history both
    /// come through: the value the circuit runs and the value the step carries
    /// are then one value, and one door is the only place a step can be
    /// written down without one kind of write going unrecorded.
    fn set_oversampling(&mut self, params: &DistParams, mode: Oversampling) {
        self.maybe_depart(params);
        let from = self.oversampling(params).index();
        let to = mode.index();
        controls::set(self.context.as_ref(), &params.oversampling, to, |_| {});
        self.shared.oversampling.store(to);
        self.record(Step::Quality { from, to });
        self.save_preferences();
    }
    fn set_variant(&mut self, params: &DistParams, mode: Variant) {
        self.maybe_depart(params);
        let from = self.variant(params).index();
        let to = mode.index();
        controls::set(self.context.as_ref(), &params.variant, to, |_| {});
        self.shared.variant.store(to);
        self.record(Step::Model { from, to });
        self.save_preferences();
    }
    fn set_pad(&mut self, params: &DistParams, mode: Pad) {
        self.maybe_depart(params);
        let from = self.pad(params).index();
        let to = mode.index();
        controls::set(self.context.as_ref(), &params.pad, to, |_| {});
        self.shared.pad.store(to);
        self.record(Step::Pad { from, to });
        self.save_preferences();
    }

    /// The build's own door, the pad's shape: the pick is one click, so
    /// one step, and the value the circuit runs and the value the step
    /// carries come out of the same door.
    fn set_build(&mut self, params: &DistParams, mode: Build) {
        self.maybe_depart(params);
        let from = self.build(params).index();
        let to = mode.index();
        controls::set(self.context.as_ref(), &params.build, to, |_| {});
        self.shared.build.store(to);
        self.record(Step::Build { from, to });
        self.save_preferences();
    }

    /// Write a step down, unless it was the history that moved the value: a step
    /// that recorded itself would leave the operator undoing an undo, and the
    /// step back they asked for would be the thing that got taken back.
    fn record(&mut self, step: Step) {
        if !self.replaying {
            self.history.record_control(step, self.drag.is_some());
        }
    }

    /// Close the active automation gesture before replay and require release
    /// before another pointer edit can start.
    fn cancel_drag(&mut self, params: &DistParams) {
        if let Some(drag) = self.drag.take()
            && let Some(context) = &self.context
        {
            match drag {
                Drag::Knob(kind) => controls::end(Some(context), kind.param(params)),
            }
        }
        self.armed = None;
        self.replay_pointer.cancel();
        self.history.break_gesture();
    }

    /// Walk one step of the history, whichever way was asked for.
    ///
    /// The tip is read, run, and only then is the stack told to move: a step the
    /// panel refused has not happened, and a stack that moved anyway would leave
    /// the operator standing one step away from the picture in front of them.
    /// Running it means the same doors the operator's own hand uses, with
    /// recording off for the duration, so a host hears a write as a write and
    /// the walk does not write itself down.
    fn apply_history(&mut self, params: &DistParams, direction: Direction) {
        let had_drag = self.drag.is_some();
        self.cancel_drag(params);
        let Some(step) = match direction {
            Direction::Undo => self.history.undo(),
            Direction::Redo => self.history.redo(),
        }
        .copied() else {
            // Nothing that way, and this panel has no status line to say so
            // with: the arrow for an empty half of the stack is dim, and the
            // chord answers nothing at all.
            if had_drag {
                self.save_preferences();
            }
            return;
        };
        self.replaying = true;
        match (step, direction) {
            (Step::Turn { knob, from, .. }, Direction::Undo) => self.set_knob(params, knob, from),
            (Step::Turn { knob, to, .. }, Direction::Redo) => self.set_knob(params, knob, to),
            (Step::Model { from, .. }, Direction::Undo) => {
                self.set_variant(params, Variant::from_index(from))
            }
            (Step::Model { to, .. }, Direction::Redo) => {
                self.set_variant(params, Variant::from_index(to))
            }
            (Step::Quality { from, .. }, Direction::Undo) => {
                self.set_oversampling(params, Oversampling::from_index(from))
            }
            (Step::Quality { to, .. }, Direction::Redo) => {
                self.set_oversampling(params, Oversampling::from_index(to))
            }
            (Step::Pad { from, .. }, Direction::Undo) => {
                self.set_pad(params, Pad::from_index(from))
            }
            (Step::Pad { to, .. }, Direction::Redo) => self.set_pad(params, Pad::from_index(to)),
            (Step::Build { from, .. }, Direction::Undo) => {
                self.set_build(params, Build::from_index(from))
            }
            (Step::Build { to, .. }, Direction::Redo) => {
                self.set_build(params, Build::from_index(to))
            }
        }
        self.replaying = false;
        self.history.commit(direction);
    }

    fn save_preferences(&mut self) {
        #[cfg(feature = "standalone")]
        if crate::STANDALONE_MODE.load(Ordering::Relaxed) {
            let shared = &self.shared;
            let mut settings = Settings::load().0;
            settings.drive = Some(shared.drive.load());
            settings.tone = Some(shared.tone.load());
            settings.output = Some(shared.output.load());
            settings.oversampling =
                Some(Oversampling::from_index(shared.oversampling.load()).factor() as u32);
            settings.variant = Some(Variant::from_index(shared.variant.load()).number());
            settings.pad = Some(Pad::from_index(shared.pad.load()).index() as u32);
            settings.build = Some(Build::from_index(shared.build.load()).index() as u32);
            if let Some(params) = self.params.as_ref() {
                settings.current_preset = self.stored_preset(params);
            }
            if let Err(error) = settings.save() {
                self.message = error;
            }
        }
    }

    /// Device-independent settings are available inside a plugin host too.
    fn draw_plugin_settings(&mut self, ctx: &mut Context) {
        let Some(params) = self.params.clone() else {
            return;
        };
        let (w, h) = ctx.size();
        let fit = (w / DESIGN_W).min(h / DESIGN_H).max(0.45);
        let mouse = ctx.mouse_position();
        let down = ctx.mouse_button_down(frost::MouseButton::Left);
        let pressed = down && !self.was_down;
        self.was_down = down;
        let was_open = self.variant_open;
        let at = [60.0 * fit, 25.0 * fit];
        // The same law as the header's fields: the widest model name at
        // the size this page prints it, plus the caret's padding.
        let mut measure = |text: &str, size: f32| self.fit_width(ctx, text, size / fit, fit);
        let words: Vec<(&str, f32)> = Variant::ALL
            .iter()
            .map(|v| (v.label(), SETTINGS_FIELD_SIZE * fit))
            .collect();
        let half = [
            nice_common::dropdown::field_half_width(&mut measure, &words, fit),
            16.0 * fit,
        ];
        let inside = |at: [f32; 2], half: [f32; 2]| {
            mouse
                .is_some_and(|p| (p[0] - at[0]).abs() <= half[0] && (p[1] - at[1]).abs() <= half[1])
        };
        self.text(
            ctx,
            0.0,
            h / 2.0 - 45.0 * fit,
            "NICE DIST SETTINGS".into(),
            23.0 * fit,
            TEXT,
        );
        self.text(ctx, -100.0 * fit, at[1], "Model".into(), 14.0 * fit, MUTED);
        draw_field(
            ctx,
            &self.font,
            at,
            half,
            fit,
            0.48,
            self.variant(&params).label().into(),
            SETTINGS_FIELD_SIZE * fit,
        );
        self.text(
            ctx,
            0.0,
            -30.0 * fit,
            "BS808 / BS9 / OH-1 / SH-1 / CAT / Clone / Shit Face / Small Bluff / Fizz Tune — oversampled circuit models.".into(),
            12.0 * fit,
            MUTED,
        );
        let back = [0.0, -h / 2.0 + 40.0 * fit];
        ctx.rectangle(back[0], back[1], 55.0 * fit, 16.0 * fit, knob::PANEL, 0.48);
        self.text(ctx, back[0], back[1], "BACK".into(), 14.0 * fit, TEXT);
        if pressed && !was_open {
            if inside(at, half) {
                self.variant_open = true;
            }
            if inside(back, [55.0 * fit, 16.0 * fit]) {
                self.settings_page = false;
            }
        }
        if self.variant_open {
            let items: Vec<_> = Variant::ALL
                .iter()
                .map(|mode| (mode.label().to_owned(), mode.index().to_string()))
                .collect();
            let response = draw_dropdown(
                ctx,
                &self.font,
                [w, h],
                fit,
                Placement::Row(at, half),
                0.9,
                pressed && was_open,
                &items,
                Variant::ALL
                    .iter()
                    .position(|v| *v == self.variant(&params))
                    .unwrap_or(0),
                "",
                "Model",
                false,
                &mut self.variant_scroll,
                &mut self.variant_dragging,
            );
            if let Some(index) = response.picked {
                self.set_variant(&params, Variant::ALL[index]);
                self.variant_open = false;
            } else if pressed && was_open && !response.consumed {
                self.variant_open = false;
            }
        }
        if ctx.key_down(frost::KeyCode::Escape) {
            if was_open {
                self.variant_open = false;
            } else {
                self.settings_page = false;
            }
        }
    }

    #[cfg(feature = "standalone")]
    fn draw_settings_page(&mut self, ctx: &mut Context) {
        let down = ctx.mouse_button_down(frost::MouseButton::Left);
        let clicked = down && !self.pressed;
        self.pressed = down;
        let mut panel = self.panel.take().unwrap_or_else(|| {
            let saved = Settings::load().0;
            let mut panel = AudioPanel::new(
                saved.clone(),
                self.applied.clone(),
                saved,
                !Settings::exists(),
            )
            // This app opens its device through `audio_io::open`, which is
            // where the fixed cushion's road forks: the panel may ask.
            .cushioned();
            panel.refresh();
            panel.note = (!self.message.is_empty()).then(|| self.message.clone());
            panel
        });
        panel.live_frames = Some(self.shared.buffer_frames.load(Ordering::Relaxed));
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
            Vec::new(),
            window,
            crate::standalone::control::available(),
            crate::standalone::control::request,
        );
        self.applied = panel.applied.clone();
        if matches!(event, Some(Event::Back | Event::Applied)) {
            self.settings_page = false;
            self.message.clear();
        }
        self.panel = Some(panel);
    }
}

pub fn static_scene() -> Scene {
    Scene {
        root: SceneNode {
            shape: Some(Shape::Background { color: BG }),
            ..Default::default()
        },
        ..Default::default()
    }
}

impl DistUi {
    /// A knob write: ride the host's automation door when there is one, and
    /// always leave the shared cell saying the same thing — in a host the next
    /// block's mirror confirms it, in standalone the cell *is* the sound. It
    /// answers with the value that was actually written, because that is the
    /// value a step has to be written down as: the one the pointer asked for may
    /// never have existed on the parameter, and a step holding it would move the
    /// knob somewhere the control cannot go.
    fn write_knob(&mut self, params: &DistParams, kind: Knob, value: f32) -> f32 {
        self.maybe_depart(params);
        controls::write(self.context.as_ref(), kind.param(params), value, |value| {
            kind.cell(&self.shared).store(value)
        })
    }

    /// The door the history walks a knob through: the same write, with the
    /// gesture opened and closed around it as a hand's press and release would,
    /// and the step written down — unless the walk itself is what is writing.
    fn set_knob(&mut self, params: &DistParams, kind: Knob, value: f32) {
        self.maybe_depart(params);
        let from = self.knob_value(params, kind);
        let to = controls::set(self.context.as_ref(), kind.param(params), value, |value| {
            kind.cell(&self.shared).store(value)
        });
        self.record(Step::Turn {
            knob: kind,
            from,
            to,
        });
        self.save_preferences();
    }

    /// The panel's whole picture, in the vocabulary a preset is written
    /// in: every knob at its plain value and both pills at their position,
    /// each under the id the host sees — and `apply_picture` below is the
    /// same vocabulary read back. The pills spell the index the parameter
    /// carries, which is the host's own word for a position; the settings
    /// file keeps spelling its older numbers, because those files predate
    /// this module and must keep reading.
    fn capture_picture(&self, params: &DistParams) -> nice_common::presets::Values {
        let mut values: nice_common::presets::Values = Knob::ALL
            .iter()
            .map(|knob| (knob.id().to_owned(), self.knob_value(params, *knob) as f64))
            .collect();
        values.push((VARIANT_ID.to_owned(), self.variant(params).index() as f64));
        values.push((
            OVERSAMPLING_ID.to_owned(),
            self.oversampling(params).index() as f64,
        ));
        values.push((PAD_ID.to_owned(), self.pad(params).index() as f64));
        values.push((BUILD_ID.to_owned(), self.build(params).index() as f64));
        values
    }

    /// What the load list's `Default` row means on this face: every
    /// control at the place it starts from — the same half-turn of every
    /// knob and the circuit the box is built around. The presets module
    /// docs' rule, this panel's numbers.
    fn default_picture() -> nice_common::presets::Values {
        let born = DistParams::default();
        Knob::ALL
            .iter()
            .map(|knob| (knob.id().to_owned(), knob.param(&born).value() as f64))
            .chain([
                (VARIANT_ID.to_owned(), born.variant.value() as f64),
                (OVERSAMPLING_ID.to_owned(), born.oversampling.value() as f64),
                (PAD_ID.to_owned(), born.pad.value() as f64),
                (BUILD_ID.to_owned(), born.build.value() as f64),
            ])
            .collect()
    }

    fn load_default(&mut self, params: &DistParams) {
        let picture = Self::default_picture();
        self.apply_picture(params, &picture);
    }

    /// What the `Default` row is worth to the player, in the few words a
    /// news line has room for. On this face the defaults are exactly how
    /// the machine was built, which is the honest thing to answer a reset
    /// with.
    fn default_tidings(&self) -> String {
        "As this machine was built".to_owned()
    }

    /// Write a whole picture in one go — a load, or either leg of the A/B
    /// comparison. Every control travels the same door an operator edit
    /// uses, so the host hears each parameter move; the panel records no
    /// undo steps for a jump across the whole board and saves its
    /// preferences once, at the end. Ids it does not own it leaves alone,
    /// and a position a pill does not have is clamped by the parameter on
    /// the way in, never trusted.
    fn apply_picture(&mut self, params: &DistParams, values: &nice_common::presets::Values) {
        self.replaying = true;
        for (id, value) in values {
            if let Some(knob) = Knob::ALL.iter().find(|knob| knob.id() == id) {
                controls::set(
                    self.context.as_ref(),
                    knob.param(params),
                    *value as f32,
                    |value| knob.cell(&self.shared).store(value),
                );
            } else if id == VARIANT_ID {
                controls::set(
                    self.context.as_ref(),
                    &params.variant,
                    *value as i32,
                    |value| self.shared.variant.store(value),
                );
            } else if id == OVERSAMPLING_ID {
                controls::set(
                    self.context.as_ref(),
                    &params.oversampling,
                    *value as i32,
                    |value| self.shared.oversampling.store(value),
                );
            } else if id == PAD_ID {
                controls::set(self.context.as_ref(), &params.pad, *value as i32, |value| {
                    self.shared.pad.store(value)
                });
            } else if id == BUILD_ID {
                controls::set(
                    self.context.as_ref(),
                    &params.build,
                    *value as i32,
                    |value| self.shared.build.store(value),
                );
            }
        }
        self.replaying = false;
        self.save_preferences();
    }

    /// The comparison's memory is the picture the panel gave up, and an
    /// edit is one of the two ways a panel gives one up: the first touch
    /// after a settle writes down the untouched picture it is walking
    /// away from, before that touch lands. Later touches in the same
    /// excursion say nothing — the picture given up was the one the first
    /// touch left — and while a remembered picture is being shown an edit
    /// belongs to that picture, which the comparison keeps on its own
    /// side of the step.
    fn maybe_depart(&mut self, params: &DistParams) {
        if self.replaying || self.compare.anchored() {
            return;
        }
        let abandoned = self.stored_preset(params);
        let values = self.capture_picture(params);
        self.compare.replaced(abandoned, values);
    }

    /// The slot name the plugin's state carries: a DAW or the rack
    /// restored it with the session, the standalone seeded it from the
    /// settings file. `None` until the first save or load — the panel
    /// belongs to no slot.
    fn stored_preset(&self, params: &DistParams) -> Option<String> {
        match params.current_preset.read() {
            Ok(name) => name.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    /// Say which slot this picture is kept under, where the host can
    /// save it.
    fn store_preset(&self, params: &DistParams, name: Option<String>) {
        match params.current_preset.write() {
            Ok(mut slot) => *slot = name,
            Err(poisoned) => *poisoned.into_inner() = name,
        }
    }

    /// The preset flow's news: to the caption on every build, and to the
    /// standalone's amber line too.
    fn set_status(&mut self, news: Option<String>) {
        #[cfg(feature = "standalone")]
        {
            self.message = news.clone().unwrap_or_default();
        }
        self.status = news;
    }

    /// The caption this panel would like, preset first and news behind
    /// it: `Hot Hair`, or `Hot Hair - Saved preset Hot Hair`, with a
    /// picture belonging to no slot under the module's live word — the
    /// family rule nice-echo keeps. `nice-plugin` reads it back through
    /// the window state's `title_suffix` (see `editor.rs`), renames the
    /// standalone's window from it, and offers the same words to a host
    /// that owns the frame instead.
    fn caption(&self) -> String {
        let name = self
            .params
            .as_ref()
            .and_then(|params| self.stored_preset(params.as_ref()))
            .unwrap_or_else(|| nice_common::presets::LIVE.to_owned());
        match &self.status {
            None => name,
            Some(news) => {
                let news: String = news.chars().take(75).collect();
                format!("{name} - {news}")
            }
        }
    }

    /// Say this panel's caption out loud, by leaving it where the window
    /// layer reads it.
    fn state_caption(&self) {
        let suffix = self.caption();
        let mut title = self.shared.window_title.lock().unwrap();
        if title.as_deref() != Some(suffix.as_str()) {
            *title = Some(suffix);
        }
    }

    /// The width a word would have drawn at `base`, the size the design
    /// canvas spells it in, scaled to this window. Positions measured from
    /// text take this and never the engine's answer at the scaled size:
    /// the engine bakes every font at the whole physical pixel nearest the
    /// size asked for, so measured widths step where positions must flow —
    /// nice-eq's law, learned one dragged window at a time.
    fn fit_width(&self, ctx: &Context, text: &str, base: f32, fit: f32) -> f32 {
        ctx.text_width(&self.font, text, base, TEXT_WEIGHT) * fit
    }
}

impl Process for DistUi {
    fn process(&mut self, ctx: &mut Context, dt: f32) {
        #[cfg(feature = "standalone")]
        if let Some(error) = crate::standalone::control::take_error() {
            self.message = error;
            self.applied = Settings::default();
            self.panel = None;
        }
        if self.settings_page {
            // Either settings page owns the whole frame, the chord box with it.
            // An ask heard while the operator is choosing a device, or picking a
            // model off a menu, would walk the controls behind the page and
            // arrive as news when it closed, so it is emptied out and dropped.
            self.chords.clear();
            #[cfg(feature = "standalone")]
            if crate::STANDALONE_MODE.load(Ordering::Relaxed) {
                self.draw_settings_page(ctx);
                return;
            }
            self.draw_plugin_settings(ctx);
            return;
        }
        let Some(params) = self.params.clone() else {
            return;
        };
        // One step, if the operator asked for one — by the chord the window
        // heard on its event stream, or by a click on the arrows beside the
        // cog. A preset list, a name field or an A/B step owns the panel
        // outright: a chord spent there would spend a step of the stack the
        // excursion promised to leave untouched — and the name field owns
        // its keystrokes, chords included.
        // It runs here, above everything the frame reads, so the picture drawn
        // below is the picture after the walk. Requests are handled in event order.
        let ask = if self.saver.active() || self.compare.comparing() {
            self.chords.clear();
            None
        } else {
            self.chords.take()
        };
        let replayed = ask.is_some();
        if let Some(direction) = ask {
            self.apply_history(&params, direction);
        }
        let (w, h) = ctx.size();
        let fit = (w / DESIGN_W).min(h / DESIGN_H).max(0.45);
        let model = self.variant(&params);
        let cog_at = [w / 2.0 - 30.0 * fit, h / 2.0 - 30.0 * fit];
        // The header follows nice-echo's law: the wordmark stands at the
        // left margin on the top line, the fields ride that line
        // after it with their captions above — three always, a fourth on
        // the one model with a build to pick — and the line below belongs
        // to the credit for what inspired this machine - with the slot's
        // name at the right margin, under the icons. `edge` is the family's
        // margin, the same one the meters keep at the bottom of the panel.
        let edge = 22.0 * fit;
        let y_title = h / 2.0 - 44.0 * fit;
        let y_credit = y_title - 28.0 * fit;
        let title_w = self.fit_width(ctx, TITLE, TITLE_SIZE, fit);
        let title_at = [-w / 2.0 + edge + title_w / 2.0, y_title];
        // The fields are sized by the family's law (nice-common's
        // `field_half_width`): a box holds its widest option - every model
        // name, every oversampling ratio, both pad positions, both
        // transistor builds - at the size
        // that option prints, plus the padding the law reserves for the
        // caret at the box's edge, and wears the family's field height.
        // They used to be fixed plates with their caret glyphs printed
        // inline, which sized a field to nothing: `CAT` got the box `BS808`
        // needs, and the caret went wherever the string happened to end.
        let mut measure = |text: &str, size: f32| self.fit_width(ctx, text, size / fit, fit);
        let model_words: Vec<(&str, f32)> = Variant::ALL
            .iter()
            .map(|v| (v.label(), MODEL_FIELD_SIZE * fit))
            .collect();
        let over_words: Vec<(&str, f32)> = Oversampling::ALL
            .iter()
            .map(|o| (o.label(), OVER_FIELD_SIZE * fit))
            .collect();
        // The field stands on every box now, and its words come from the
        // family's widest table either way — the dropdowns list the met
        // box's rows just below, but the plate keeps one width across the
        // nine so the header's geometry does not jog when the model
        // changes. `−29 dB` is the family's widest position and stands
        // for both vocabularies.
        let pad_words: Vec<(&str, f32)> = Pad::ALL
            .iter()
            .map(|p| (p.label(), PAD_FIELD_SIZE * fit))
            .collect();
        let variant_half = [
            nice_common::dropdown::field_half_width(&mut measure, &model_words, fit),
            FIELD_HALF_HEIGHT * fit,
        ];
        let over_half = [
            nice_common::dropdown::field_half_width(&mut measure, &over_words, fit),
            FIELD_HALF_HEIGHT * fit,
        ];
        let pad_half = [
            nice_common::dropdown::field_half_width(&mut measure, &pad_words, fit),
            FIELD_HALF_HEIGHT * fit,
        ];
        let variant_at = [
            -w / 2.0 + edge + title_w + 26.0 * fit + variant_half[0],
            y_title,
        ];
        let over_at = [
            variant_at[0] + variant_half[0] + 16.0 * fit + over_half[0],
            y_title,
        ];
        let pad_at = [
            over_at[0] + over_half[0] + 16.0 * fit + pad_half[0],
            y_title,
        ];
        // The TRANSISTOR field stands at the end of the header chain,
        // where its siblings do. It could not when the corner rode the
        // family's 28-on-42 — the chain's right bound is what the corner
        // witness measures against the icons' group, and a GERMANIUM box
        // reached past the load's click box there — so this panel's chrome
        // tightened to 28-on-35 (`ICON_PITCH`), the cog going nowhere.
        // The field is shown on the one model with two transistor tables
        // to choose between; the caption rides above, as INPUT's does.
        let build_words: Vec<(&str, f32)> = Build::ALL
            .iter()
            .map(|b| (b.label(), BUILD_FIELD_SIZE * fit))
            .collect();
        let build_half = [
            nice_common::dropdown::field_half_width(&mut measure, &build_words, fit),
            FIELD_HALF_HEIGHT * fit,
        ];
        let build_at = [
            pad_at[0] + pad_half[0] + 16.0 * fit + build_half[0],
            y_title,
        ];
        // The meters take the bottom band now, so the knob row is what is
        // left between them and the credit's line — and the knobs are as
        // big as that room, which is how nice-eq sizes its rows: from the
        // height the panel actually has. The row wears forty-four of fit of
        // air under the credit and thirty-seven above the bars (half of what
        // this panel used to leave empty); a dial's sweep ring reaches 1.22
        // of its radius and its readout prints thirty of fit under the
        // dial's edge, so the radius solves out of the remainder. The pitch
        // has the last word, because a window dragged taller than its ratio
        // must not end with two rings over one another.
        let meter_y = -h / 2.0 + METER_BAND * fit;
        let room = (y_credit - meter_y - (44.0 + 37.0 + 30.0 + 1.0) * fit) / 2.22;
        let radius = room.min(KNOB_PITCH * fit / 2.5).max(30.0 * fit);
        let y = meter_y + (37.0 + 30.0) * fit + radius;
        // The row carries the dials this model's circuit actually wires,
        // centred the way three were: a dial wired to nothing is not
        // demoted to a gap in the row, it is left off the panel, and the
        // survivors keep their pitch and take the middle. Two dials at
        // half a pitch each side sit exactly as far apart as three did.
        // Which dials are wired depends on the table a Face wears, so the
        // build is read before the row is.
        let build = self.build(&params);
        let row: Vec<Knob> = Knob::ALL
            .iter()
            .copied()
            .filter(|kind| kind.active(model, build))
            .collect();
        let build_shown = model.shows_build();
        let x = |i: usize| (i as f32 - (row.len() as f32 - 1.0) / 2.0) * KNOB_PITCH * fit;
        // The corner chrome by the toolbar law, ridden to this panel's
        // tighter pitch: 28-on-42 is the family, 28-on-35 is here, half
        // the air between glyphs so the header line's right end opens up
        // the fourth field's slot. The corner grows from the minimum
        // window's size, so it keeps pace with the knobs and plates it
        // stands above. Load/Save inherit these dimensions from the pair.
        // The pair counts back from the cog's own target, so the five read
        // as one group of window tools at every size — the redo's box stops
        // four short of the cog's, which is the press the pair must not
        // steal, and the cog stays exactly where the law puts it.
        let icons = icon_scale(fit);
        let mut arrows = Pair::toolbar(
            [
                cog_at[0]
                    - 20.0 * fit
                    - 4.0
                    - nice_common::fonts::TOOLBAR_ICON_TOUCH * icons
                    - ICON_PITCH * icons,
                cog_at[1],
            ],
            Ink {
                // Where the chrome of this panel is drawn, so the arrows sit
                // with the cog and the captions rather than under the plates
                // behind them.
                z: 0.5,
                ..Default::default()
            },
        );
        arrows.pitch = ICON_PITCH * icons;
        arrows.size *= icons;
        arrows.touch *= icons;
        let menu_was_open = self.variant_open || self.over_open || self.pad_open || self.build_open;
        // The preset list and its name field hold the panel exactly as the
        // model menu holds it: nothing behind them answers a press. The
        // module reads the pointer itself from the context, so its own
        // flows keep running.
        let mouse = if self.saver.active() {
            None
        } else {
            ctx.mouse_position()
        };
        let down = self
            .replay_pointer
            .down(ctx.mouse_button_down(frost::MouseButton::Left));
        let pressed = down && !self.was_down;
        let released = !down && self.was_down;
        if pressed {
            self.history.break_gesture();
        }
        let fine =
            ctx.key_down(frost::KeyCode::ShiftLeft) || ctx.key_down(frost::KeyCode::ShiftRight);
        let mut hover = None;
        if let Some(at) = mouse
            && !menu_was_open
        {
            for (i, kind) in row.iter().enumerate() {
                if knob::contains([x(i), y], radius, at) {
                    hover = Some(Hover::Knob(*kind));
                }
            }
            if (at[0] - cog_at[0]).abs() < 20.0 * fit && (at[1] - cog_at[1]).abs() < 20.0 * fit {
                hover = Some(Hover::Cog);
            }
        }
        if !menu_was_open
            && mouse.is_some_and(|at| {
                (at[0] - variant_at[0]).abs() <= variant_half[0]
                    && (at[1] - variant_at[1]).abs() <= variant_half[1]
            })
        {
            hover = Some(Hover::Variant);
        }
        if !menu_was_open
            && mouse.is_some_and(|at| {
                (at[0] - over_at[0]).abs() <= over_half[0]
                    && (at[1] - over_at[1]).abs() <= over_half[1]
            })
        {
            hover = Some(Hover::Oversampling);
        }
        if !menu_was_open
            && mouse.is_some_and(|at| {
                (at[0] - pad_at[0]).abs() <= pad_half[0] && (at[1] - pad_at[1]).abs() <= pad_half[1]
            })
        {
            hover = Some(Hover::Pad);
        }
        if build_shown
            && !menu_was_open
            && mouse.is_some_and(|at| {
                (at[0] - build_at[0]).abs() <= build_half[0]
                    && (at[1] - build_at[1]).abs() <= build_half[1]
            })
        {
            hover = Some(Hover::Build);
        }
        // An arrow takes the pointer first: a press that meant the undo should
        // not have to be aimed past the control under the cursor, and the pair
        // stands clear of every other hit box on this panel — see
        // `the_arrows_stand_beside_the_cog_the_panel_has` — so the same press
        // arms nothing else. The model selector owns the pointer while its menu
        // is open, so the pair keeps quiet until the menu has closed.
        if pressed
            && !menu_was_open
            && let Some([mx, my]) = mouse
            && let Some(direction) = arrows.press(&self.history, [mx, my])
        {
            // Asked for, not done: the walk runs at the top of the next frame,
            // through the same door the chord uses.
            self.chords.note(direction);
        }

        // The icons answer next: the disk only while there is work to keep,
        // the folder always — there is always a picture to come back to. Both
        // open the module's list, and the module runs everything after that
        // — the naming, the file, the contract. The pointer is already
        // suppressed while a list is up, and the pair's own rule keeps them
        // quiet while the model menu has the pointer, so neither press can
        // fire into the thing that opened it.
        if pressed
            && !menu_was_open
            && self.history.can_undo()
            && let Some(at) = mouse
            && nice_common::presets::Saver::save_hit(&arrows, at)
        {
            self.saver.open();
        } else if pressed
            && !menu_was_open
            && let Some(at) = mouse
            && nice_common::presets::Saver::load_hit(&arrows, at)
        {
            self.saver.open_load();
        }

        // The A/B comparison. Space walks between the live picture and the
        // one the panel last kept — by a save, a load, or the first touch
        // after a settle; Escape, while away, returns to the live one; Enter
        // settles the shown one down as current, with a load's contract: the
        // undo stack goes with the road travelled. None of the three belongs
        // to the panel while a list, the model menu or a drag has the frame —
        // and a space typed into a half-named preset belongs to the name,
        // not to the comparison.
        let space = ctx.key_down(frost::KeyCode::Space);
        if !self.saver.active()
            && !self.variant_open
            && !self.over_open
            && !self.pad_open
            && !self.build_open
            && self.drag.is_none()
        {
            if space && !self.was_space {
                let live = self.capture_picture(&params);
                let name = self.stored_preset(&params);
                // The memory's payload can only be this panel's own tongue:
                // a snapshot written through this same door was numbers.
                if let Some(nice_common::presets::Payload::Values(values)) =
                    self.compare.toggle(name, live)
                {
                    self.apply_picture(&params, &values);
                }
            } else if ctx.key_down(frost::KeyCode::Enter) && self.compare.comparing() {
                // Enter on a remembered picture: it becomes the current one,
                // under its own name, and the comparison settles — the load's
                // contract, discharged the load's way.
                if let Some(name) = self.compare.commit() {
                    self.store_preset(&params, name.clone());
                    self.history = History::default();
                    self.set_status(name.as_ref().map(|name| format!("Selected preset {name}")));
                }
            } else if ctx.key_down(frost::KeyCode::Escape) && self.compare.comparing() {
                // Escape is a way back, not a way out: the current picture
                // goes on the controls and the memory stays for the next
                // step, carrying whatever was edited while it was shown.
                let live = self.capture_picture(&params);
                if let Some(nice_common::presets::Payload::Values(values)) =
                    self.compare.escape(live)
                {
                    self.apply_picture(&params, &values);
                }
            }
        }
        self.was_space = space;

        // The two icons hear the pointer too — the disk only while there is
        // work to keep, which is also the way it is painted.
        self.save_hot = self.history.can_undo()
            && !self.saver.active()
            && mouse.is_some_and(|at| nice_common::presets::Saver::save_hit(&arrows, at));
        self.load_hot = !self.saver.active()
            && mouse.is_some_and(|at| nice_common::presets::Saver::load_hit(&arrows, at));
        if pressed {
            self.armed = hover;
            if let (Some(Hover::Knob(kind)), Some([_, my])) = (hover, mouse) {
                controls::begin(self.context.as_ref(), kind.param(&params));
                self.drag = Some(Drag::Knob(kind));
                self.drag_anchor = my;
                self.drag_start = self.knob_value(&params, kind);
            }
        }
        if let (Some(Drag::Knob(kind)), Some([_, my])) = (self.drag, mouse) {
            let range = kind.param(&params).range();
            let travel = if fine { KNOB_TRAVEL_FINE } else { KNOB_TRAVEL };
            let t = (range.normalize(self.drag_start) + (my - self.drag_anchor) / travel)
                .clamp(0.0, 1.0);
            // The frame's write, and the step it is a frame of. `from` is the
            // value this frame found, not the one the press found: folding only
            // ever moves `to`, so the step the stack is left holding still runs
            // from where the hand grabbed — and the frame that walks the knob
            // back to that number arrives with two different values, folds, and
            // leaves a void tip for the stack to take out. Spelled from the
            // grab instead, that last frame would be void on arrival, be
            // dropped before it could fold, and leave behind a step for a drag
            // that had changed nothing.
            let from = self.knob_value(&params, kind);
            let to = self.write_knob(&params, kind, range.unnormalize(t));
            self.record(Step::Turn {
                knob: kind,
                from,
                to,
            });
        }
        if released {
            self.history.break_gesture();
            if let Some(Drag::Knob(kind)) = self.drag.take() {
                controls::end(self.context.as_ref(), kind.param(&params));
                self.save_preferences();
            }
            let clicked = self.armed.take().filter(|armed| Some(*armed) == hover);
            if clicked == Some(Hover::Oversampling) {
                self.over_open = true;
            }
            if clicked == Some(Hover::Variant) {
                self.variant_open = true;
            }
            if clicked == Some(Hover::Pad) {
                self.pad_open = true;
            }
            if clicked == Some(Hover::Build) {
                self.build_open = true;
            }
            if clicked == Some(Hover::Cog) {
                self.settings_page = true;
                self.variant_open = false;
                self.over_open = false;
                self.pad_open = false;
                self.build_open = false;
                #[cfg(feature = "standalone")]
                {
                    self.panel = None;
                    self.pressed = false;
                }
            }
            self.history.break_gesture();
        }
        let wheel = if replayed { 0.0 } else { ctx.mouse_wheel() };
        if self.drag.is_none()
            && wheel != 0.0
            && let Some(Hover::Knob(kind)) = hover
        {
            let param = kind.param(&params);
            let range = param.range();
            let from = self.knob_value(&params, kind);
            let t =
                (range.normalize(from) + wheel / if fine { 400.0 } else { 100.0 }).clamp(0.0, 1.0);
            controls::begin(self.context.as_ref(), param);
            let to = self.write_knob(&params, kind, range.unnormalize(t));
            controls::end(self.context.as_ref(), param);
            // A run of notches on one knob is one act, so each notch is written
            // down as a frame of it and the stack folds the frames; `from` is
            // the value this notch found, and a run that came back to it folds
            // into nothing.
            self.record(Step::Turn {
                knob: kind,
                from,
                to,
            });
            self.save_preferences();
        }
        self.was_down = down;
        self.text(
            ctx,
            title_at[0],
            title_at[1],
            TITLE.into(),
            TITLE_SIZE * fit,
            TEXT,
        );
        // The credit, upper left, on the line under the wordmark: what this
        // machine was built after, in the model's own words (the same the
        // tooltip speaks) and in the panel's uppercase. nice-echo's
        // arrangement, measured at the design size so the line flows with
        // the window instead of stepping against it.
        let credit = format!(
            "INSPIRED BY THE {}",
            self.variant(&params).inspiration().to_uppercase()
        );
        let credit_w = self.fit_width(ctx, &credit, 16.0, fit);
        self.text(
            ctx,
            -w / 2.0 + edge + credit_w / 2.0,
            y_credit,
            credit,
            16.0 * fit,
            MUTED,
        );
        // The slot this picture wears, riding the credit's baseline to the
        // right margin — under the corner's icons, on the line the credit
        // owns. While comparing, both names with the side not on the
        // controls dimmed, and whatever cannot fit between the credit and
        // the margin ends in dots (nice-common's `draw_name`).
        nice_common::presets::draw_name(
            ctx,
            &self.font,
            -w / 2.0 + edge + credit_w + 14.0 * fit,
            w / 2.0 - edge,
            y_credit,
            0.5,
            16.0 * fit,
            &self
                .stored_preset(&params)
                .unwrap_or_else(|| nice_common::presets::LIVE.to_owned()),
            self.compare.sides(),
            self.compare.showing_b(),
        );
        {
            ctx.text(
                cog_at[0],
                cog_at[1],
                &self.icon_font,
                "\u{f6aa}",
                nice_common::fonts::TOOLBAR_ICON_SIZE * icons,
                TEXT_WEIGHT,
                TEXT,
                0.5,
            );
        }
        // The two fields on the header line with their captions above, as
        // the echo's header fields wear theirs — and both wear the family's
        // box from the shared widget: a press on either opens a menu, the
        // model's variants and the oversampling table's ratios, so both
        // answer with `draw_field` and the caret it draws.
        self.text(
            ctx,
            variant_at[0],
            y_title + 22.0 * fit,
            "MODEL".into(),
            12.0 * fit,
            MUTED,
        );
        draw_field(
            ctx,
            &self.font,
            variant_at,
            variant_half,
            fit,
            0.48,
            self.variant(&params).label().into(),
            MODEL_FIELD_SIZE * fit,
        );
        self.text(
            ctx,
            over_at[0],
            y_title + 22.0 * fit,
            "OVERSAMPLING".into(),
            12.0 * fit,
            MUTED,
        );
        draw_field(
            ctx,
            &self.font,
            over_at,
            over_half,
            fit,
            0.48,
            self.oversampling(&params).label().into(),
            OVER_FIELD_SIZE * fit,
        );
        // The INPUT field stands on every box: the two germanium ones
        // wire the pad itself, and the buffered seven take the same
        // selector's clean share at their jacks. The chosen position is
        // not reset when the model changes — the parameter, the settings
        // and the preset picture all carry it through — and a number
        // the met box does not offer runs as its nearest delivered
        // neighbour (`Pad::for_variant`), so walking a saved PAD from a
        // fuzz to a screamer dims it by the ninth the fuzz tooltips
        // already promise.
        {
            self.text(
                ctx,
                pad_at[0],
                y_title + 22.0 * fit,
                "INPUT".into(),
                12.0 * fit,
                MUTED,
            );
            draw_field(
                ctx,
                &self.font,
                pad_at,
                pad_half,
                fit,
                0.48,
                self.pad(&params).for_variant(model).label().into(),
                PAD_FIELD_SIZE * fit,
            );
        }
        // The TRANSISTOR field, on the one box with two tables to choose
        // between, at the end of the header chain - see `ICON_PITCH` for
        // how the corner made room. Like the pad, the pick is not reset
        // when the field goes off with the model: the parameter carries it
        // through, and walking back to the Face brings back the build the
        // operator left there.
        if build_shown {
            self.text(
                ctx,
                build_at[0],
                y_title + 22.0 * fit,
                "TRANSISTOR".into(),
                12.0 * fit,
                MUTED,
            );
            draw_field(
                ctx,
                &self.font,
                build_at,
                build_half,
                fit,
                0.48,
                self.build(&params).label().into(),
                BUILD_FIELD_SIZE * fit,
            );
        }
        for (i, kind) in row.iter().enumerate() {
            let value = self.knob_value(&params, *kind);
            let touched = hover == Some(Hover::Knob(*kind))
                || matches!(self.drag, Some(Drag::Knob(k)) if k == *kind);
            knob::draw(
                ctx,
                &self.font,
                [x(i), y],
                radius,
                kind.param(&params).range().normalize(value),
                touched,
                kind.label(model),
                kind.readout(value),
                fit,
            );
        }
        // Meter values: the audio thread publishes linear readings and
        // stamps the frame it published one; a thread that has gone quiet
        // (a suspended host) drops the meters to silence rather than
        // freezing them lit — both rules live once in `nice_common::meter::feed`.
        let now = nice_common::timing::now_ms();
        self.shared
            .meters
            .tick(&mut self.input_meter, &mut self.output_meter, now);
        // The meters ride the two bottom corners by the house word law —
        // and now by the Eq's stride too: from each word's centre to the
        // ink of the rail it names stand twenty of fit, `meter_label_gap`
        // from nice-eq adopted here so both panels read the same rhythm
        // between word and meter. The end digits reach past the bar into
        // that air exactly as the Eq's do, and the window's twenty extra
        // percent is what pays for thirteen of them: their pitch at the
        // canvas is its own witness. The words live at the edges and
        // never between the rails. A window too narrow for the strip it
        // wants takes the difference out of both bars, never over the
        // edge — and leaves the middle air the inner digits lean into.
        let (in_label, out_label) = ("IN", "OUT");
        let scale = 12.0 * fit;
        let in_w = self.fit_width(ctx, in_label, 12.0, fit);
        let out_w = self.fit_width(ctx, out_label, 12.0, fit);
        let numeral = self.fit_width(ctx, "-48", 16.0, fit) / 2.0;
        let stride = 20.0 * fit; // nice-eq's `meter_label_gap`, made law
        // A quarter more rail than this row was built with, paid for by
        // the middle air the rails used to leave each other. The growth
        // stays under the row's own `available` clamp — the same law as
        // ever: what will not fit comes out of the bars, never over the
        // edge, and a maximised window wide enough to swallow the middle
        // takes the quarter back rather than let the rails collide. The
        // clamp still leaves two numerals' width of air between the
        // rails' inner ends, where `24` and `−48` lean out to meet.
        let wanted = w / 4.0 - 100.0 * fit;
        let available =
            (w - 2.0 * edge - 2.0 * stride - (in_w + out_w) / 2.0 - 2.0 * numeral) / 4.0;
        let half = (1.25 * wanted).min(available).max(0.0);
        let left = -w / 2.0 + edge;
        let right = w / 2.0 - edge;
        self.text(
            ctx,
            left + in_w / 2.0,
            meter_y,
            in_label.into(),
            scale,
            MUTED,
        );
        self.input_meter.draw_rail_at(
            ctx,
            &self.font,
            [left + in_w / 2.0 + stride + half, meter_y],
            half,
            fit,
            INCOMING,
            NUMERALS_BELOW,
            RAIL_TOP_DB,
        );
        self.text(
            ctx,
            right - out_w / 2.0,
            meter_y,
            out_label.into(),
            scale,
            MUTED,
        );
        self.output_meter.draw_rail_at(
            ctx,
            &self.font,
            [right - out_w / 2.0 - stride - half, meter_y],
            half,
            fit,
            OUTGOING,
            NUMERALS_BELOW,
            RAIL_TOP_DB,
        );
        if hover == Some(Hover::Variant) && !self.variant_open {
            nice_common::tooltip::draw(
                ctx,
                &self.font,
                &format!(
                    "{}: inspired by {}. Independent; no affiliation.",
                    model.label(),
                    model.inspiration()
                ),
                fit,
            );
        }
        // A dial answers a question with its tooltip: what this pot does
        // in this circuit, since the same pot means different things in
        // the different boxes and the panel says so by wearing different
        // names for it. The INPUT selector speaks the same way, and tells
        // what its pad does to this particular box — because it is not
        // the same sentence twice.
        if let Some(Hover::Knob(kind)) = hover {
            nice_common::tooltip::draw(
                ctx,
                &self.font,
                &format!("{}: {}", kind.label(model), kind.hint(model)),
                fit,
            );
        }
        if hover == Some(Hover::Pad) && !self.pad_open {
            let pad = self.pad(&params).for_variant(model);
            nice_common::tooltip::draw(
                ctx,
                &self.font,
                &format!("{}: {}", pad.label(), pad_hint(model, pad)),
                fit,
            );
        }
        if hover == Some(Hover::Build) && !self.build_open {
            let build = self.build(&params);
            nice_common::tooltip::draw(
                ctx,
                &self.font,
                &format!("{}: {}", build.label(), build_hint(build)),
                fit,
            );
        }
        // Shared selector draws over the panel and owns all pointer/wheel input
        // while open.
        if self.variant_open {
            let items: Vec<_> = Variant::ALL
                .iter()
                .map(|mode| (mode.label().to_owned(), mode.index().to_string()))
                .collect();
            let response = draw_dropdown(
                ctx,
                &self.font,
                [w, h],
                fit,
                Placement::Row(variant_at, variant_half),
                0.9,
                pressed,
                &items,
                Variant::ALL
                    .iter()
                    .position(|v| *v == self.variant(&params))
                    .unwrap_or(0),
                "",
                "Model",
                false,
                &mut self.variant_scroll,
                &mut self.variant_dragging,
            );
            if let Some(index) = response.picked {
                self.set_variant(&params, Variant::ALL[index]);
                self.variant_open = false;
            } else if (pressed && !response.consumed) || ctx.key_down(frost::KeyCode::Escape) {
                self.variant_open = false;
            }
        }
        // The oversampling table, opened the same way by the field's own
        // press: the shared selector with the same manners, hanging from the
        // box that opened it and writing through the same door the history
        // already knows. The menus are mutually exclusive because a press
        // arms nothing while any of them is open.
        if self.over_open {
            let items: Vec<_> = Oversampling::ALL
                .iter()
                .map(|mode| (mode.label().to_owned(), mode.index().to_string()))
                .collect();
            let response = draw_dropdown(
                ctx,
                &self.font,
                [w, h],
                fit,
                Placement::Row(over_at, over_half),
                0.9,
                pressed,
                &items,
                self.oversampling(&params).index().max(0) as usize,
                "",
                "Oversampling",
                false,
                &mut self.over_scroll,
                &mut self.over_dragging,
            );
            if let Some(index) = response.picked {
                self.set_oversampling(&params, Oversampling::ALL[index]);
                self.over_open = false;
            } else if (pressed && !response.consumed) || ctx.key_down(frost::KeyCode::Escape) {
                self.over_open = false;
            }
        }
        // The input selector, third of the header's fields on every box,
        // opened the same way as its neighbours: the met model's own
        // positions — four on the two germanium boxes, three clean shares
        // on the buffered seven — one door. The two menus it closes with
        // its pick are the same doors the oversampling selector and the
        // model selector answer to. One loose end is worth naming: the
        // chords answer while a menu is open, so an undo walked through a
        // model step can change the vocabulary under an open menu — and a
        // menu offering rows the field no longer speaks is neither chosen
        // nor choosable, so it closes with the vocabulary. Nobody picked
        // anything, and nothing was recorded.
        let positions = Pad::positions(model);
        if self.pad_open && !positions.iter().any(|p| *p == self.pad(&params)) {
            self.pad_open = false;
        }
        if self.pad_open {
            let items: Vec<_> = positions
                .iter()
                .map(|p| (p.label().to_owned(), p.index().to_string()))
                .collect();
            let response = draw_dropdown(
                ctx,
                &self.font,
                [w, h],
                fit,
                Placement::Row(pad_at, pad_half),
                0.9,
                pressed,
                &items,
                // The row the dropdown highlights is the position in
                // this box's table, not the number the parameter saves:
                // the pad keeps its historical 1 while the row it wears
                // is its place in the table.
                positions
                    .iter()
                    .position(|p| *p == self.pad(&params).for_variant(model))
                    .unwrap_or(0),
                "",
                "Input",
                false,
                &mut self.pad_scroll,
                &mut self.pad_dragging,
            );
            if let Some(index) = response.picked {
                self.set_pad(&params, positions[index]);
                self.pad_open = false;
            } else if (pressed && !response.consumed) || ctx.key_down(frost::KeyCode::Escape) {
                self.pad_open = false;
            }
        }
        // The build selector, opened the same way by its own press, with
        // the same loose end tied the same knot: an undo can walk the
        // model out from under an open menu, and a menu off a field that
        // is no longer drawn closes with it — nothing picked, nothing
        // recorded.
        if self.build_open && !build_shown {
            self.build_open = false;
        }
        if self.build_open {
            let items: Vec<_> = Build::ALL
                .iter()
                .map(|b| (b.label().to_owned(), b.index().to_string()))
                .collect();
            let response = draw_dropdown(
                ctx,
                &self.font,
                [w, h],
                fit,
                Placement::Row(build_at, build_half),
                0.9,
                pressed,
                &items,
                self.build(&params).index().max(0) as usize,
                "",
                "Transistor",
                false,
                &mut self.build_scroll,
                &mut self.build_dragging,
            );
            if let Some(index) = response.picked {
                self.set_build(&params, Build::ALL[index]);
                self.build_open = false;
            } else if (pressed && !response.consumed) || ctx.key_down(frost::KeyCode::Escape) {
                self.build_open = false;
            }
        }
        // The two arrows, last of everything so that neither a plate nor an open
        // menu comes over them: what the keyboard does with a chord, this panel
        // also offers to the pointer, so that a player who pushed the drive too
        // far has a thing to point at. While either menu is up the selector has
        // the pointer, so the pair is drawn unlit — a thing that would only
        // answer nothing is a message, not a button.
        arrows.draw(
            ctx,
            &self.icon_font,
            &self.history,
            if self.variant_open || self.over_open || self.pad_open || self.build_open {
                None
            } else {
                mouse
            },
        );

        // The save chrome, last of all so its list and its name field stand
        // over every control on the panel. The picture is read on the frames
        // the save is on offer; a save writes it away, and the panel then
        // discharges the module's contract itself: the kept picture ends the
        // road taken to it, so the undo stack goes with it and the icon
        // darkens with the emptied stack. The current slot lives in the
        // plugin's state — a DAW or the rack saves it with the parameters,
        // the standalone with the settings — and the lists read it back from
        // there, so a restored panel opens knowing its own name.
        self.saver.remember(self.stored_preset(&params));
        let picture = if self.saver.active() {
            self.capture_picture(&params)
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
            pressed,
            dt,
            move || nice_common::presets::Payload::Values(picture),
        );
        match outcome {
            Some(nice_common::presets::Outcome::Saved { name }) => {
                // The contract, discharged by the panel: the picture is
                // kept, the road to it is behind the player — and it is the
                // B side for the next spacebar.
                self.history = History::default();
                self.store_preset(&params, Some(name.clone()));
                // The picture just saved IS the current one: nothing was
                // given up, so there is nothing to remember — the panel
                // settles, and the first edit after this starts the memory.
                self.compare.settled();
                self.set_status(Some(format!("Saved preset {name}")));
            }
            Some(nice_common::presets::Outcome::Loaded { name, payload }) => {
                // A load is a save read backwards; the Default row carries
                // neither name nor numbers, and the panel's own default
                // picture answers — as it answers any picture this panel
                // cannot wear, a document among its numbers being the one
                // case. The picture this load displaces is the one the space
                // bar will recall: read it while the controls still hold it.
                let displaced_name = self.stored_preset(&params);
                let displaced = self.capture_picture(&params);
                let worn = match &payload {
                    nice_common::presets::Payload::Values(values) if !values.is_empty() => {
                        Some(values)
                    }
                    _ => None,
                };
                match worn {
                    Some(values) => self.apply_picture(&params, values),
                    None => self.load_default(&params),
                }
                self.history = History::default();
                let stored = name
                    .clone()
                    .filter(|_| worn.is_some())
                    .unwrap_or_else(|| nice_common::presets::DEFAULT.to_owned());
                self.store_preset(&params, Some(stored));
                self.compare.replaced(displaced_name, displaced);
                let news = match (worn, &name) {
                    (Some(_), Some(name)) => Some(format!("Loaded preset {name}")),
                    // The name row reads `Default` by then, so what the news
                    // adds is what that word turns out to mean here.
                    _ => Some(self.default_tidings()),
                };
                self.set_status(news);
            }
            None => {}
        }

        // The caption says this frame's slot and news; the window layer
        // renames the standalone from it and offers it to the host.
        self.state_caption();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Walk the stack the one way its own doc asks for: read the tip, run it —
    /// here, say nothing, since these tests are about the stack and not about
    /// the parameters — and move the tip only for a step there was.
    fn walk(history: &mut History<Step>, direction: Direction) -> Option<Step> {
        let step = match direction {
            Direction::Undo => history.undo(),
            Direction::Redo => history.redo(),
        }
        .copied();
        if step.is_some() {
            history.commit(direction);
        }
        step
    }

    /// A knob turn, spelled shortly, because these tests name a great many of them.
    fn turn(knob: Knob, from: f32, to: f32) -> Step {
        Step::Turn { knob, from, to }
    }

    /// A click on the model pill, spelled shortly too.
    fn model(from: i32, to: i32) -> Step {
        Step::Model { from, to }
    }

    /// A pick from the oversampling selector.
    fn quality(from: i32, to: i32) -> Step {
        Step::Quality { from, to }
    }

    #[test]
    fn undo_cancels_the_active_drag_until_the_pointer_is_released() {
        use super::*;
        let plugin = crate::DistPlugin::default();
        let mut ui = DistUi::new(plugin.shared.clone(), std::sync::Arc::from([]));
        ui.drag = Some(Drag::Knob(Knob::ALL[0]));
        ui.history.record(Step::Turn {
            knob: Knob::ALL[0],
            from: 0.2,
            to: 0.7,
        });
        ui.apply_history(&plugin.params, Direction::Undo);
        assert!(ui.drag.is_none());
        assert!(ui.armed.is_none());
        assert!(ui.history.can_redo());
        assert!(!ui.replay_pointer.down(true));
        assert!(!ui.replay_pointer.down(false));
        assert!(ui.replay_pointer.down(true));
    }

    #[test]
    fn one_drag_across_a_knob_is_one_step_back() {
        // The frames of one drag on the drive. The panel wrote the parameter on
        // every one of them, because that is what a continuous control means:
        // the value moved three times and the operator turned one knob once.
        let mut history = History::default();
        history.record(turn(Knob::Drive, 0.5, 0.62));
        history.record(turn(Knob::Drive, 0.62, 0.71));
        history.record(turn(Knob::Drive, 0.71, 0.88));
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(turn(Knob::Drive, 0.5, 0.88)),
            "one step back, to where the drag picked the knob up"
        );
        assert_eq!(
            walk(&mut history, Direction::Redo),
            Some(turn(Knob::Drive, 0.5, 0.88)),
            "and one step on puts it down where the drag left it"
        );

        // A slip: the pointer went down on the tone knob, wobbled, and came up
        // on the value it found. The panel cannot know that at the time, so it
        // writes the write; the stack is what knows it was nothing.
        history.record(turn(Knob::Tone, 0.4, 0.4));
        assert!(
            history.can_undo(),
            "and a slip does not eat the step before it"
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(turn(Knob::Drive, 0.5, 0.88)),
            "so Ctrl-Z still takes back the drag, not the wobble"
        );
    }

    #[test]
    fn a_run_of_writes_folds_onto_its_own_knob_and_a_click_stands_alone() {
        let mut history = History::default();
        // Three notches of the wheel on the level knob: one act.
        history.record(turn(Knob::Output, 0.5, 0.51));
        history.record(turn(Knob::Output, 0.51, 0.52));
        history.record(turn(Knob::Output, 0.52, 0.53));
        // A drag on the tone knob in between: a different control, so a
        // different act even though the numbers are the same shape.
        history.record(turn(Knob::Tone, 0.2, 0.25));
        // And back to the level. The run folded at the tip has ended, so this is
        // the operator's second act on that knob and takes back on its own.
        history.record(turn(Knob::Output, 0.53, 0.6));
        // Two clicks on the model pill, which has positions and no travel.
        history.record(model(0, 1));
        history.record(model(1, 2));

        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(model(1, 2)),
            "the second click first, and not folded into the first"
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(model(0, 1)),
            "the first click on its own as well"
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(turn(Knob::Output, 0.53, 0.6))
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(turn(Knob::Tone, 0.2, 0.25))
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(turn(Knob::Output, 0.5, 0.53)),
            "all three notches together, from the first of them"
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            None,
            "and no further back than that"
        );

        // A knob pushed up and pulled back down again: the frames were real, and
        // there is nothing there for Ctrl-Z to take back.
        let mut home = History::default();
        home.record(turn(Knob::Drive, 0.3, 0.7));
        home.record(turn(Knob::Drive, 0.7, 0.3));
        assert!(
            !home.can_undo(),
            "a knob walked out and back to itself leaves no step behind"
        );
    }

    #[test]
    fn every_click_on_a_pill_is_an_act_of_its_own() {
        let mut history = History::default();
        history.record(quality(3, 2));
        history.record(quality(2, 1));
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(quality(2, 1)),
            "the second notch back first, because a pill has no travel to fold"
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(quality(3, 2)),
            "and the first one is still a step of its own"
        );
    }

    #[test]
    fn a_step_names_the_control_and_where_it_left_it() {
        assert_eq!(turn(Knob::Drive, 0.5, 0.62).label(), "DRIVE 62%");
        assert_eq!(turn(Knob::Tone, 0.62, 0.0).label(), "TONE 0%");
        assert_eq!(turn(Knob::Output, 0.0, 1.0).label(), "LEVEL 100%");
        assert_eq!(model(0, 5).label(), "MODEL Clone");
        assert_eq!(quality(3, 2).label(), "OS 4×");
        // A position the pill does not have — from a settings file, say — is
        // still a step, and still names the control it belongs to. Which model it
        // names is the one a pointer would land on, because a position past the
        // end of the table is clamped before it is ever spoken.
        assert_eq!(model(0, 9).label(), "MODEL BS808");

        // The number the stack folds on is a knob's place in the row, and no
        // number at all for a click: not a borrowed number, not a number of its
        // own, because a step that folds with nothing has no act-group to name —
        // and a shared one would let a notch on a knob fold onto a pill, where
        // the fold matches nothing and still swallows the newer record.
        assert_eq!(
            turn(Knob::Drive, 0.0, 1.0).gesture().map(|(_, c, _)| c),
            Some(0)
        );
        assert_eq!(
            turn(Knob::Output, 0.0, 1.0).gesture().map(|(_, c, _)| c),
            Some(2)
        );
        assert_eq!(model(0, 1).gesture(), None);
        assert_eq!(quality(0, 1).gesture(), None);
        // The build's two positions are whole words, and a click on that
        // field is an act of its own, like the other pills'.
        assert_eq!(Step::Build { from: 0, to: 1 }.label(), "SILICON");
        assert_eq!(Step::Build { from: 1, to: 0 }.gesture(), None);
    }

    #[test]
    fn the_input_field_stands_on_every_box_with_that_boxs_own_words() {
        // The panel shows INPUT everywhere now: the two germanium boxes
        // because `Circuit::new` wires the pad into them, and the
        // buffered seven because the same selector's clean shares are
        // the entire honest attenuator a buffered jack can carry. What
        // differs is the vocabulary, and the dropdown's rows are
        // `Pad::positions`: four on the pad boxes, three clean shares
        // beside the jack's own level. The saved number rides the
        // families' crosswalk, never renumbered.
        for variant in Variant::ALL {
            let positions = Pad::positions(variant);
            if variant.wires_pad() {
                assert_eq!(
                    positions,
                    Pad::ALL,
                    "{variant:?} lost a row of the pad's own table"
                );
            } else {
                assert_eq!(
                    positions,
                    Pad::SCALAR,
                    "{variant:?} shows the pad's resistors to a buffered jack",
                );
            }
            // And every row of the met box's table runs the circuit —
            // no position hides behind a `wires_pad` gate any more.
            assert!(!positions.is_empty());
        }
        // Crosswalked numbers keep the dropdown honest: a saved PAD seen
        // by a screamer highlights the ninth, not the row it cannot
        // offer.
        assert_eq!(Pad::Pad.for_variant(Variant::Bs808), Pad::Cut19);
    }

    #[test]
    fn the_transistor_field_stands_only_on_the_box_with_two_tables() {
        // The panel shows TRANSISTOR exactly where the model has two
        // documented transistor tables — the Face's germanium teardown
        // and silicon reprint, both witnessed in `face` — and nowhere
        // else: every other model is one circuit with one table, so the
        // field would answer nothing on it. `the_build_choice_reaches_
        // only_the_face` holds the other half: that routing in `Circuit::
        // new` agrees.
        for variant in Variant::ALL {
            assert_eq!(
                variant.shows_build(),
                variant == Variant::Face,
                "{:?} shows or hides the TRANSISTOR field wrongly",
                variant
            );
        }
    }

    #[test]
    fn a_dial_the_model_wires_to_nothing_is_left_off_the_row() {
        // The row the panel draws, model by model and — since the Face
        // can wear either table — build by build. The dead TONE captions
        // leave the row rather than stand on it wired to nothing: the
        // OD-1 revision's fixed low-pass, the Fuzz-Tone's tone control
        // the patent never drew, and the Face on silicon, whose output
        // capacitor mod the reprint ships as stock
        // (`the_silicon_build_ships_where_the_germanium_tone_knob_ends`).
        // Every other model wears all three, and no model is ever left
        // with fewer than two dials.
        for variant in Variant::ALL {
            for build in Build::ALL {
                let row: Vec<Knob> = Knob::ALL
                    .iter()
                    .copied()
                    .filter(|kind| kind.active(variant, build))
                    .collect();
                let expected: Vec<Knob> = if matches!(variant, Variant::Oh1 | Variant::Fz1)
                    || (variant == Variant::Face && build == Build::Silicon)
                {
                    vec![Knob::Drive, Knob::Output]
                } else {
                    Knob::ALL.to_vec()
                };
                assert_eq!(
                    row, expected,
                    "{variant:?} on {build:?} wears the wrong row"
                );
            }
        }
    }

    #[test]
    fn every_control_the_panel_shows_has_something_to_say() {
        // The tooltips are the panel's only prose per model, so the whole
        // table is checked at once: every dial it draws speaks a sentence
        // about this circuit, and so does the INPUT field on every box
        // that shows it, in each of its positions. The sentence is the
        // tooltip's — it wears the control's own caption at the front,
        // which the tooltip formats, not the hint.
        for variant in Variant::ALL {
            for kind in Knob::ALL {
                assert!(
                    !kind.hint(variant).is_empty(),
                    "{kind:?} on {variant:?} says nothing"
                );
            }
            for pad in Pad::positions(variant) {
                let hint = pad_hint(variant, *pad);
                assert!(!hint.is_empty(), "{variant:?}'s {pad:?} says nothing");
            }
            if variant.shows_build() {
                for build in Build::ALL {
                    let hint = build_hint(build);
                    assert!(!hint.is_empty(), "{variant:?}'s {build:?} says nothing");
                }
            }
        }
    }

    /// The vertical face as the panel works it out: the credit's line, the
    /// bottom band, and the knobs sized by what lies between them.
    fn face(w: f32, h: f32) -> (f32, f32, f32, f32) {
        // (radius, dial centre, meter bar, credit baseline)
        let fit = (w / DESIGN_W).min(h / DESIGN_H).max(0.45);
        let y_credit = h / 2.0 - 44.0 * fit - 28.0 * fit;
        let meter_y = -h / 2.0 + METER_BAND * fit;
        let room = (y_credit - meter_y - (44.0 + 37.0 + 30.0 + 1.0) * fit) / 2.22;
        let radius = room.min(KNOB_PITCH * fit / 2.5).max(30.0 * fit);
        (
            radius,
            meter_y + (37.0 + 30.0) * fit + radius,
            meter_y,
            y_credit,
        )
    }

    /// The corner as the panel places it, so the test argues about the same
    /// numbers the drawing does.
    fn corner(w: f32, h: f32) -> ([f32; 2], Pair) {
        let fit = (w / DESIGN_W).min(h / DESIGN_H).max(0.45);
        let icons = icon_scale(fit);
        let cog = [w / 2.0 - 30.0 * fit, h / 2.0 - 30.0 * fit];
        let mut arrows = Pair::toolbar(
            [
                cog[0]
                    - 20.0 * fit
                    - 4.0
                    - nice_common::fonts::TOOLBAR_ICON_TOUCH * icons
                    - ICON_PITCH * icons,
                cog[1],
            ],
            Ink::default(),
        );
        arrows.pitch = ICON_PITCH * icons;
        arrows.size *= icons;
        arrows.touch *= icons;
        (cog, arrows)
    }

    /// Where the preset icons stand, as the shared module places them:
    /// Load two pitches left of Undo, Save one.
    fn load_icon(arrows: &Pair) -> [f32; 2] {
        [arrows.at[0] - 2.0 * arrows.pitch, arrows.at[1]]
    }

    #[test]
    fn the_arrows_stand_beside_the_cog_the_panel_has() {
        // Three windows on the locked diagonal: the floor, the canvas, and
        // a doubled one. The chrome scales with the window and so does
        // everything it must clear, so each distance below is argued once
        // in design units and holds at all three.
        let sizes = [
            (crate::MIN_SIZE.width, crate::MIN_SIZE.height),
            (DESIGN_W, DESIGN_H),
            (2.0 * DESIGN_W, 2.0 * DESIGN_H),
        ];
        for (w, h) in sizes {
            let fit = (w / DESIGN_W).min(h / DESIGN_H).max(0.45);
            let (cog, arrows) = corner(w, h);
            let load = load_icon(&arrows);
            // Inside the window, with click boxes and not just ink: a
            // target hanging off an edge is a target the pointer leaves.
            // Four icons now share the corner — Load and Save beside the
            // pair — so the leftmost joins the rightmost in the claim.
            assert!(
                arrows.redo()[0] + arrows.touch < w / 2.0,
                "the redo's box leaves the window at {w} x {h}: it ends at {}",
                arrows.redo()[0] + arrows.touch
            );
            assert!(
                load[0] - arrows.touch > -w / 2.0,
                "the load's box leaves the window at {w} x {h}: it begins at {}",
                load[0] - arrows.touch
            );
            assert!(
                arrows.at[1] + arrows.touch < h / 2.0,
                "the box hangs over the top edge at {w} x {h}: it tops out at {}",
                arrows.at[1] + arrows.touch
            );
            // Short of the cog's target, which is the press the pair must
            // not steal: the cog's plate answers within twenty of fit of
            // its own centre on this same line, and the pair's box stops
            // four short — the four is the placement formula's own term.
            assert!(
                arrows.redo()[0] + arrows.touch <= cog[0] - 20.0 * fit - 3.9,
                "the pair's box reaches the cog's target at {w} x {h}: it ends at \
                 {}, the target begins at {}",
                arrows.redo()[0] + arrows.touch,
                cog[0] - 20.0 * fit
            );
            // The header line is shared now — title, pills, icons — so the
            // claim on it is horizontal: the four icons' leftmost click box
            // stops clear of the rightmost pill's plate. The title's width
            // is bounded generously (eight pixels to a glyph where the
            // family metric says seven), because the panel places its pills
            // after a word it *measured* and this witness can only bound
            // it; a generous bound puts the pills further right than they
            // are, which is the direction that makes the claim harder. It
            // used to bound at ten, which over-bounded the header past the
            // truth: the chain grew a fourth field, and the corner tightened
            // to `ICON_PITCH` to open the slot — the real ink clears by
            // twice what this claim asks, and eight to the glyph still
            // leaves a pixel of slack in every word.
            let title_end = -w / 2.0 + 22.0 * fit + TITLE.len() as f32 * 8.0 * (25.0 / 12.0) * fit;
            // The fields are measured now, so the witness bounds the
            // measurement the same generous way: eleven glyphs is the
            // longest model name (`Small Bluff`), three the longest ratio,
            // six the longest pad position (`−29 dB`) and nine the longest
            // build (`GERMANIUM`), each on its own field's size, halved,
            // padded by the fifteen of fit nice-common's law reserves for
            // the caret's reach.
            let model_half = 11.0 * 8.0 * (MODEL_FIELD_SIZE / 12.0) * fit / 2.0 + 15.0 * fit;
            let over_half = 3.0 * 8.0 * (OVER_FIELD_SIZE / 12.0) * fit / 2.0 + 15.0 * fit;
            let pad_half = 6.0 * 8.0 * (PAD_FIELD_SIZE / 12.0) * fit / 2.0 + 15.0 * fit;
            let build_half = 9.0 * 8.0 * (BUILD_FIELD_SIZE / 12.0) * fit / 2.0 + 15.0 * fit;
            let pills_right = title_end
                + 26.0 * fit
                + 2.0 * model_half
                + 16.0 * fit
                + 2.0 * over_half
                + 16.0 * fit
                + 2.0 * pad_half
                + 16.0 * fit
                + 2.0 * build_half;
            assert!(
                pills_right + 8.0 * fit < load[0] - arrows.touch,
                "the four-icon corner stands on the pills at {w} x {h}: the pills \
                 end at {pills_right}, the load's box begins at {}",
                load[0] - arrows.touch
            );
            // And above the knobs' grab boxes, which are a knob's radius and
            // the four pixels of forgiveness a round target is given — and
            // the knobs are as big as the panel's height makes them, so the
            // claim asks `face` what size they ended up.
            let (radius, dial, _, _) = face(w, h);
            let knob_top = dial + radius + 4.0 * fit;
            assert!(
                arrows.at[1] - arrows.touch > knob_top,
                "the pair reaches down into the knobs at {w} x {h}: its floor is {}, \
                 the tallest knob ends at {}",
                arrows.at[1] - arrows.touch,
                knob_top,
            );
            // The credit has the line under the header to itself, and the
            // name rides it at the right margin — under these icons. So the
            // icons' floor must clear the credit's glyph tops: the longest
            // inspiration in the table (28 glyphs, bounded generously) must
            // not reach the margin the name ends at...
            let longest_credit = 28.0 * 10.0 * (16.0 / 12.0) * fit;
            assert!(
                -w / 2.0 + 22.0 * fit + longest_credit < w / 2.0 - 22.0 * fit,
                "the credit reaches the name's margin at {w} x {h}: it ends at {}",
                -w / 2.0 + 22.0 * fit + longest_credit
            );
            // ...and the icons, whose touched field reaches this far below
            // the header line, must stay clear of the same line's tops
            // (twelve of fit bounds a sixteen-point glyph generously).
            assert!(
                cog[1] - arrows.touch > h / 2.0 - 72.0 * fit + 12.0 * fit,
                "the icons stand on the credit's line at {w} x {h}: their floor is \
                 {}, the line tops out at {}",
                cog[1] - arrows.touch,
                h / 2.0 - 60.0 * fit
            );
        }
    }

    /// The meter row as the panel lays it — with the same generous bounds
    /// for its words as the corner witness uses. Bounds generous this way
    /// are conservative for the claim: a wider word leaves a shorter bar,
    /// and every claim proven for a shorter bar inside the same edges holds
    /// for the real one.
    fn meter_row(w: f32, h: f32) -> (f32, f32, f32, f32, f32) {
        // (in_bar, out_bar, half, numeral, meter_y)
        let fit = (w / DESIGN_W).min(h / DESIGN_H).max(0.45);
        let glyph = |size: f32| 10.0 * (size / 12.0) * fit;
        let (in_w, out_w) = (2.0 * glyph(12.0), 3.0 * glyph(12.0));
        let numeral = 3.0 * glyph(16.0) / 2.0;
        let stride = 20.0 * fit;
        let wanted = w / 4.0 - 100.0 * fit;
        let available =
            (w - 2.0 * 22.0 * fit - 2.0 * stride - (in_w + out_w) / 2.0 - 2.0 * numeral) / 4.0;
        let half = (1.25 * wanted).min(available).max(0.0);
        let left = -w / 2.0 + 22.0 * fit;
        let right = w / 2.0 - 22.0 * fit;
        (
            left + in_w / 2.0 + stride + half,
            right - out_w / 2.0 - stride - half,
            half,
            numeral,
            -h / 2.0 + METER_BAND * fit,
        )
    }

    #[test]
    fn the_meters_stand_in_the_two_corners() {
        // The floor, the canvas, a doubled window, and the trip wire a host
        // that ignores the resize negotiation altogether lands on. The row
        // law: the family margin at each edge, the bars between, and what
        // cannot fit taken out of the bars rather than the margin.
        let sizes = [
            (crate::MIN_SIZE.width, crate::MIN_SIZE.height),
            (DESIGN_W, DESIGN_H),
            (2.0 * DESIGN_W, 2.0 * DESIGN_H),
            (400.0, 300.0),
        ];
        for (w, h) in sizes {
            let fit = (w / DESIGN_W).min(h / DESIGN_H).max(0.45);
            let (in_bar, out_bar, half, numeral, meter_y) = meter_row(w, h);
            // Each bar whole inside its corner — and the end numeral the
            // widget paints reaches half a numeral past the bar, which is
            // why the row paid for it.
            assert!(
                in_bar - half - numeral > -w / 2.0,
                "the input's scale leaves the window at {w} x {h}: it begins at {}",
                in_bar - half - numeral
            );
            assert!(
                out_bar + half + numeral < w / 2.0,
                "the output's scale leaves the window at {w} x {h}: it ends at {}",
                out_bar + half + numeral
            );
            // And the two bars never meet: whatever is left of the middle
            // is margin, not overlap.
            assert!(
                in_bar + half < out_bar - half,
                "the two bars collide across the middle at {w} x {h}"
            );
            // The Eq's stride, pinned: the bar's ink stands exactly twenty
            // of fit off its word's centre, both sides, and the end digits
            // may reach into that air the way the Eq's own row does.
            let left = -w / 2.0 + 22.0 * fit;
            let right = w / 2.0 - 22.0 * fit;
            assert!(
                (in_bar - half - (left + 10.0 * fit + 20.0 * fit)).abs() < 1e-3,
                "the input bar broke the Eq's stride at {w} x {h}"
            );
            assert!(
                (out_bar + half - (right - 15.0 * fit - 20.0 * fit)).abs() < 1e-3,
                "the output bar broke the Eq's stride at {w} x {h}"
            );
            // The numerals print `NUMERALS_BELOW` of fit under the bar — the
            // close row the echo's drum panel hangs — and the band was
            // measured so that their baseline then stands twelve of fit clear
            // of the bottom edge: nice-eq's border distance, and not one
            // pixel of it left over.
            assert!(
                (meter_y - NUMERALS_BELOW * fit - (-h / 2.0 + 12.0 * fit)).abs() < 0.01 * fit,
                "the scale's numerals stand at {} of fit above the edge at {w} x {h}, \
                 not the twelve the band was measured for",
                meter_y - NUMERALS_BELOW * fit + h / 2.0
            );
            // A bar of nothing is a meter nobody reads: the row keeps a
            // length worth painting even at the trip wire.
            assert!(
                half >= 50.0 * fit,
                "the bars shrink to {half} at {w} x {h}, below what reads"
            );
        }
    }

    #[test]
    fn the_meter_rails_are_the_asked_quarter_over_their_row() {
        // The row was built with `w / 4 - 100` of fit for a rail; the
        // player asked for a quarter more, funded by the middle air.
        // At the design canvas that quarter fits inside `available`
        // unclamped — the rails print it — and on a maximised window
        // wide enough to eat the middle, the old clamp takes the quarter
        // back before the bars can meet.
        let (_, _, half, _, _) = meter_row(DESIGN_W, DESIGN_H);
        assert!(
            (half - 1.25 * (DESIGN_W / 4.0 - 100.0)).abs() < 1e-3,
            "the rails did not take the quarter: {half}"
        );
        let (_, _, wide, _, _) = meter_row(6_000.0, DESIGN_H);
        assert!(
            wide < 1.25 * (6_000.0 / 4.0 - 100.0),
            "the clamp let a maximised window grow the rails into the middle"
        );
    }

    #[test]
    fn every_six_decibels_seats_its_digit_at_the_canvas() {
        // The thirteen digits earned their room by widening the window,
        // not by thinning the row: at the design canvas the distance
        // between neighbouring digits is a sixth of a rail's half-width,
        // and the widest digit ("−48", some twenty of the fit the Eq
        // measures its own crowding by) must sit in it with room to
        // spare — the same bound nice-eq's layout test holds.
        let (_, _, half, _, _) = meter_row(DESIGN_W, DESIGN_H);
        let pitch = half / 6.0;
        assert!(
            pitch > 20.0 + 10.0,
            "digits sit {pitch} apart at the canvas, next to no air past the widest one"
        );
    }

    /// The two gaps the panel was redrawn to wear, and the room between two
    /// neighbouring dials. Pinned at the floor, the canvas and a doubled
    /// window: the knobs are sized from the height the window has, so the
    /// claim has to hold wherever the locked ratio takes them.
    #[test]
    fn the_face_keeps_the_gaps_it_was_measured_with() {
        let sizes = [
            (crate::MIN_SIZE.width, crate::MIN_SIZE.height),
            (DESIGN_W, DESIGN_H),
            (2.0 * DESIGN_W, 2.0 * DESIGN_H),
        ];
        for (w, h) in sizes {
            let fit = (w / DESIGN_W).min(h / DESIGN_H).max(0.45);
            let (radius, dial, meter_y, y_credit) = face(w, h);
            // Under the credit's line to the sweep ring's top: forty-four of
            // fit, half of what this panel used to leave empty. The ring
            // reaches 1.22 of a knob's radius, plus the half-width of the
            // two-point line it is drawn with.
            let ring_top = dial + 1.22 * radius + 1.0 * fit;
            assert!(
                (y_credit - ring_top - 44.0 * fit).abs() < 0.01 * fit,
                "the credit leaves {} of fit above the knobs at {w} x {h}, not \
                 forty-four",
                y_credit - ring_top
            );
            // And between the readout and the bars, thirty-seven of fit —
            // half again. The readout prints thirty of fit under the dial's
            // own edge, which is nice-common's knob saying so.
            let readout = dial - radius - 30.0 * fit;
            assert!(
                (readout - meter_y - 37.0 * fit).abs() < 0.01 * fit,
                "the readout leaves {} of fit above the meters at {w} x {h}, not \
                 thirty-seven",
                readout - meter_y
            );
            // The knobs grew into the room those halves left them, so the
            // claim that they still stand apart is worth stating outright:
            // two neighbouring sweep rings against the pitch.
            assert!(
                2.0 * 1.22 * radius <= KNOB_PITCH * fit,
                "neighbouring rings meet at {w} x {h}: a dial reaches {} of fit and \
                 the pitch is {}",
                1.22 * radius,
                KNOB_PITCH * fit
            );
            // And the outermost dial keeps its ring, ticks and all, inside
            // the window.
            assert!(
                KNOB_PITCH * fit + 1.3 * radius < w / 2.0,
                "the outer dial's ring leaves the window at {w} x {h}: it reaches {}",
                KNOB_PITCH * fit + 1.3 * radius
            );
        }
    }

    #[test]
    fn the_corner_chrome_is_the_family_size_at_the_minimum_window() {
        use nice_common::fonts::{TOOLBAR_ICON_PITCH, TOOLBAR_ICON_SIZE, TOOLBAR_ICON_TOUCH};
        // The tuner's law: today's fixed pixels are the floor's size, so at
        // `FIT_MIN` glyph, pitch and target are exactly the rack's — and the
        // hit box follows, since `Pair` answers clicks on the touched field.
        let at_min = icon_scale(FIT_MIN);
        assert_eq!(
            TOOLBAR_ICON_SIZE * at_min,
            TOOLBAR_ICON_SIZE,
            "the floor's glyph is the family's"
        );
        assert_eq!(TOOLBAR_ICON_PITCH * at_min, TOOLBAR_ICON_PITCH);
        assert_eq!(TOOLBAR_ICON_TOUCH * at_min, TOOLBAR_ICON_TOUCH);
        // Past the floor the chrome rides the window: the design canvas
        // grows the corner by the floor's own ratio, a doubled window
        // doubles it, and nothing shrinks it below the family — the same
        // trip wire as `fit`'s own floor.
        assert!((icon_scale(1.0) - 1.0 / FIT_MIN).abs() < 1e-5);
        assert!((icon_scale(2.0 * FIT_MIN) - 2.0).abs() < 1e-5);
        assert_eq!(
            icon_scale(0.5 * FIT_MIN),
            1.0,
            "below the floor it holds, not shrinks"
        );
    }

    #[test]
    fn the_host_state_carries_the_current_preset_name() {
        // The name in the title line must survive the only persistence a
        // DAW or the rack has: the plugin's own state, fields included.
        use nice_plug::prelude::Params;

        let plugin = crate::DistPlugin::default();
        let ui = DistUi::new(plugin.shared.clone(), Arc::from([]));
        assert_eq!(ui.stored_preset(&plugin.params), None);
        ui.store_preset(&plugin.params, Some("warm".into()));
        let fields = plugin.params.serialize_fields();
        assert_eq!(
            fields.get("current_preset").map(String::as_str),
            Some("\"warm\""),
            "the name must ride in the host's state"
        );

        // And a restored instance wakes knowing its own name, as the host
        // hands state back after deserialize_fields.
        let again = crate::DistPlugin::default();
        let mut restored = std::collections::BTreeMap::new();
        restored.insert(
            "current_preset".to_owned(),
            fields["current_preset"].clone(),
        );
        again.params.deserialize_fields(&restored);
        assert_eq!(
            again.params.current_preset.read().unwrap().as_deref(),
            Some("warm")
        );
    }

    #[test]
    fn an_applied_picture_moves_every_control_it_names() {
        let plugin = crate::DistPlugin::default();
        let mut ui = DistUi::new(plugin.shared.clone(), Arc::from([]));
        let picture: nice_common::presets::Values = vec![
            ("drive".to_owned(), 0.75),
            ("tone".to_owned(), 0.25),
            ("level".to_owned(), 0.9),
            ("variant".to_owned(), 4.0),
            ("oversampling".to_owned(), 9.0),
            ("no_such_control".to_owned(), 0.5),
        ];
        ui.apply_picture(&plugin.params, &picture);
        let shared = &plugin.shared;
        assert!((shared.drive.load() - 0.75).abs() < 1e-6);
        assert!((shared.tone.load() - 0.25).abs() < 1e-6);
        assert!((shared.output.load() - 0.9).abs() < 1e-6);
        assert_eq!(shared.variant.load(), 4);
        // A position the pill does not have is clamped by the parameter on
        // the way in, never trusted: the table runs to 3, and there it stops.
        assert_eq!(shared.oversampling.load(), 3);
        // Ids the panel does not own are left alone, not guessed at.
        let stray: nice_common::presets::Values = vec![("no_such_thing".to_owned(), 0.5)];
        ui.apply_picture(&plugin.params, &stray);
        assert!((shared.drive.load() - 0.75).abs() < 1e-6);
    }

    #[test]
    fn the_default_picture_is_the_way_the_machine_was_born() {
        let plugin = crate::DistPlugin::default();
        let ui = DistUi::new(plugin.shared.clone(), Arc::from([]));
        let born = DistUi::default_picture();
        // A fresh box and the reset offer are the same numbers: the knobs
        // where they start and the circuit the box is built around.
        assert_eq!(ui.capture_picture(&plugin.params), born);
        let at = |id: &str| {
            born.iter()
                .find(|(name, _)| name == id)
                .map(|(_, value)| *value)
                .expect("the born picture names every control")
        };
        assert_eq!(at("drive"), 0.5);
        assert_eq!(at("level"), 0.5);
        assert_eq!(
            at("variant"),
            crate::controls::Variant::Bs808.index() as f64
        );
    }

    #[test]
    fn the_first_touch_after_a_settle_remembers_the_picture_it_leaves() {
        let plugin = crate::DistPlugin::default();
        let mut ui = DistUi::new(plugin.shared.clone(), Arc::from([]));
        ui.store_preset(&plugin.params, Some("warm".into()));
        assert!(!ui.compare.anchored(), "a fresh panel has given up nothing");

        ui.set_knob(&plugin.params, Knob::Drive, 0.8);
        assert!(
            ui.compare.anchored(),
            "the first edit remembers the picture it walked away from"
        );

        // Later edits belong to the same excursion: a space steps onto the
        // untouched picture, the drive back where it was born.
        ui.set_knob(&plugin.params, Knob::Drive, 0.3);
        ui.set_variant(&plugin.params, crate::controls::Variant::Cat);
        let live = ui.capture_picture(&plugin.params);
        let back = ui
            .compare
            .toggle(Some("warm".into()), live)
            .expect("the untouched picture is remembered");
        let nice_common::presets::Payload::Values(back) = back else {
            panic!("the panel remembers its own tongue");
        };
        let drive = back
            .iter()
            .find(|(id, _)| id == "drive")
            .map(|(_, value)| *value)
            .expect("the picture names its knobs by id");
        assert_eq!(drive, 0.5);

        // Enter settles it: the shown picture is the current one and the
        // next touch starts a fresh memory.
        assert_eq!(ui.compare.commit(), Some(Some("warm".into())));
        assert!(!ui.compare.anchored());
    }
}
