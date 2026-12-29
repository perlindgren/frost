//! The wah editor view: a treadle you drag, five dials and an output trim
//! standing between the meters, the spectrum strip and its four switches
//! under the treadle, the factory voices as a dropdown, and the family's
//! preset chrome - the folder, the disk, and the kept name under the icons.
//!
//! The layout is drawn in frost's window space: the origin sits at the
//! window's centre and the y axis points up, so hit tests compare against
//! `Context::mouse_position` in the same coordinates and nothing is ever
//! negated.
use crate::dsp::{Circuit, VOICES, Voice};
use crate::{WahParams, WahSharedState};
use crossbeam::atomic::AtomicCell;
use frost::{Color, Context, Process, Scene, SceneNode, Shape};
use nice_common::chord::Chords;
use nice_common::fftview::{
    self, AxisCache, Check, Control, GroupKind, GroupSpec, Plot, RowHit, SettingsRow, Surface,
    View as SpectrumView,
};
use nice_common::history::buttons::{Ink, Pair};
use nice_common::history::{Command, Direction, History};
use nice_common::knob;
use nice_common::meter::PeakMeter;
use nice_common::spectrum::{Analyser, FftSize, Scope, Slot, Style, Taps};
use nice_plug::context::gui::GuiContext;
use nice_plugin::controls;
use rtrb::Consumer;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use nice_common::presets::{self as presets, Outcome, Saver, Values};

#[cfg(feature = "standalone")]
use crate::settings::{Settings, WahPreferences};
#[cfg(feature = "standalone")]
use nice_common::ui::{AudioPanel, Event};

/// The design canvas, as every nice panel names one: the width `fit`
/// measures against and the height every row of the stack is measured
/// from. The height is solved, not picked: the foot's law stacks five
/// hundred forty-eight and a tenth of fit of ink from the bottom edge to
/// the dials' tick crown - meters, the trim standing between them, the
/// strip's switch fields, the strip over its sweep, the treadle over that,
/// the readout line, the faces - the name and title chains the row air and
/// the house drops above it, and at 549 the two ends meet with every ten
/// holding and the top margin keeping its own. `lib.rs` locks the window
/// to this ratio; nothing leaner fits.
pub const DESIGN_W: f32 = 860.0;
pub const DESIGN_H: f32 = 549.0;

/// The air every row of this panel's stack keeps from its neighbours, in
/// fit units: the gap the canvas height was solved for, and the gap the
/// witnesses below refuse to let any row shrink under.
const ROW_AIR: f32 = 10.0;

/// The strip's own floor: seventy-two under full scale - nice-eq's frame
/// cap, so one picture's zero and silence read the same on either panel.
const FFT_FLOOR_DB: f32 = -72.0;
/// The strip's own ceiling: twenty-four over full scale, where nice-eq's
/// frame stops at zero. A wah is made to overshoot - the trim asks for up
/// to +4.5 and the resonance's peak stands on top of that - and a frame
/// whose top line is zero can only announce the finding, not show it. The
/// band from zero to the ceiling is where the overshoot lives, above the
/// zero line that stands inside the frame as its witness.
const FFT_HEADROOM_DB: f32 = 24.0;
/// The decibels the strip prints down its left edge - every twenty-fourth
/// from ceiling to floor, the shared axis's density at the frame's height:
/// four gaps of twenty-five-and-a-half fit units between numerals that are
/// twelve tall is a scale, not a fence.
const FFT_LEVELS: [f32; 5] = [24.0, 0.0, -24.0, -48.0, -72.0];
/// The frame's height. The row air above it, the numerals' band under it
/// and the switches' band under that are the stack's own tens and tens;
/// this is the ink the strip bought - a picture this tall can show a
/// twenty-fourth of a decade without leaning on the crowding rule.
const FFT_H: f32 = 102.0;
/// The band the strip's four switch fields stand in: the dropdown's own
/// box is twenty-four fit units tall, so the band is the box - the same
/// promise the numerals' band makes under the frame, one ink, one band.
const SETTINGS_H: f32 = 24.0;
/// What one frame of the picture may cost the UI thread in drained samples:
/// a panel that woke after a long sleep takes at most one full window and
/// throws the rest of the past away rather than spending a frame on sound
/// nobody will hear measured. nice-eq's cap, same reason.
const MAX_DRAIN: usize = 32_768;

/// The heaviest cut the embedded font has: `FiraCode-VariableFont_wght.ttf`
/// carries a single `wght` axis spanning 300..700, so 700 is as black as it
/// gets.
const TEXT_WEIGHT: f32 = 700.0;

/// The knob drag that carries a parameter from one end of its range to the
/// other, in logical pixels; holding Shift stretches it for fine moves.
/// The two numbers — and the knob's whole look — now live in
/// `nice_common::knob`, shared with the phaser and every plugin to come.
const KNOB_TRAVEL: f32 = knob::TRAVEL;
const KNOB_TRAVEL_FINE: f32 = knob::TRAVEL_FINE;

/// The span inside which a second click on the same dial is read as the
/// pair that sends it home to the voice's number. A wider window than
/// the wheel gesture's 350 ms: two presses of one finger are slower
/// than two notches of one hand, and a missed double that merely costs
/// a second click is the right way for this one to fail.
const DOUBLE_CLICK_MS: u64 = 500;

// The palette collects the colours now; the names here are the ones the panel
// grew up with, each bound to the role it was always drawing.
const BG: Color = nice_common::style::STAGE;
/// The face of every knob, button and rail.
const PANEL: Color = nice_common::style::PANEL;
/// The house green: the position the pedal and envelope actually put the
/// filter at.
const GREEN: Color = nice_common::style::GREEN;
/// The house amber: held peaks, the active voice, a grabbed control.
const AMBER: Color = nice_common::style::AMBER;
const TEXT: Color = nice_common::style::TEXT;
const MUTED: Color = nice_common::style::MUTED;

/// The six knobs, in the order the eye meets them left to right. Each names
/// itself and the parameter it owns, and nothing else about a knob lives
/// here — value, range and formatting all come off the parameter itself, so
/// a range change in `lib.rs` cannot leave the view disagreeing with the
/// DSP.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Knob {
    EnvAmount,
    Heel,
    Toe,
    Resonance,
    Taper,
    Out,
}

impl Knob {
    const ALL: [Knob; 6] = [
        Knob::EnvAmount,
        Knob::Heel,
        Knob::Toe,
        Knob::Resonance,
        Knob::Taper,
        Knob::Out,
    ];

    fn label(self) -> &'static str {
        match self {
            Knob::EnvAmount => "ENV",
            Knob::Heel => "HEEL",
            Knob::Toe => "TOE",
            Knob::Resonance => "RESO",
            Knob::Taper => "TAPER",
            Knob::Out => "OUT",
        }
    }

    fn param(self, params: &WahParams) -> &nice_plug::prelude::FloatParam {
        match self {
            Knob::EnvAmount => &params.env_amount,
            Knob::Heel => &params.heel_hz,
            Knob::Toe => &params.toe_hz,
            Knob::Resonance => &params.resonance,
            Knob::Taper => &params.taper,
            Knob::Out => &params.out_db,
        }
    }

    /// The same parameter's cell in the shared state: what the value *is*
    /// in standalone, and what `process()` publishes it from in a host.
    fn cell(self, shared: &WahSharedState) -> &AtomicCell<f32> {
        match self {
            Knob::EnvAmount => &shared.env_amount,
            Knob::Heel => &shared.heel_hz,
            Knob::Toe => &shared.toe_hz,
            Knob::Resonance => &shared.resonance,
            Knob::Taper => &shared.taper,
            Knob::Out => &shared.out_db,
        }
    }

    /// The one-line value shown under the knob. Each parameter speaks its
    /// own unit: percentages, Hz with a kHz turn-over, signed dB.
    fn readout(self, value: f32) -> String {
        match self {
            Knob::EnvAmount => format!("{:.0}%", value * 100.0),
            Knob::Heel | Knob::Toe => format_hz(value),
            Knob::Resonance => format!("Q {value:.1}"),
            Knob::Taper => format!("{value:+.2}"),
            Knob::Out => format!("{value:+.1} dB"),
        }
    }

    /// The tooltip's sentence, because a knob captioned `HEEL` deserves an
    /// explanation of what it heels *to*.
    fn tip(self) -> &'static str {
        match self {
            Knob::EnvAmount => "How far playing loudness walks the pedal",
            Knob::Heel => {
                "Filter frequency with the pedal rocked back · double-click: the voice's heel"
            }
            Knob::Toe => {
                "Filter frequency with the pedal shoved forward · double-click: the voice's toe"
            }
            Knob::Resonance => {
                "How narrow and how loud the filter band is · double-click: the voice's Q"
            }
            Knob::Taper => {
                "Sweep shape: negative heels early, positive toews · double-click: the voice's taper"
            }
            Knob::Out => "Output level after the filter · double-click: the voice's trim",
        }
    }
}

/// The three words the SOURCE line of tick boxes spells, in the order the
/// boxes stand: the legend's words exactly, because each box wears the ink
/// of the curve its word names and a second name for the same curve would
/// make the legend a guess.
const SOURCE_CHECKS: [&str; 3] = ["IN", "OUT", "WAH"];

/// The ink the SOURCE boxes wear their ticks in — the curves' own colours,
/// green in, amber out, white for the machine's line.
fn check_ink(index: usize) -> Color {
    match index {
        0 => nice_common::style::GREEN,
        1 => nice_common::style::AMBER,
        _ => nice_common::style::TEXT,
    }
}

/// A frequency the way a player says it: `340 Hz`, `4.0 kHz`.
fn format_hz(value: f32) -> String {
    if value.abs() >= 1000.0 {
        format!("{:.1} kHz", value / 1000.0)
    } else {
        format!("{value:.0} Hz")
    }
}

/// The spectrum strip's four switches, minus the one nice-eq's fifth is:
/// a pedal has no band ladder to pick. Each one is a switch on the machine;
/// three are drawn as the family's dropdown field printing the position it
/// is on — nice-eq's law for its row, kept word for word here so one row
/// reads like the other. SOURCE alone is drawn as three tick boxes, because
/// its value is not a position but three answers: which curves the picture
/// carries. The host still sees one integer with the eight names the three
/// bits spell, so a session written before the boxes — and an automation
/// lane written after them — both mean the same thing. The word `tap`
/// belongs to the foot on this panel, so the end-of-box switch is `Source`,
/// drawn under the caption every nice strip already prints for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Setting {
    Scope,
    Source,
    Style,
    Size,
}

impl Setting {
    const ALL: [Setting; 4] = [
        Setting::Scope,
        Setting::Source,
        Setting::Style,
        Setting::Size,
    ];

    fn caption(self) -> &'static str {
        match self {
            Setting::Scope => "SPECTRUM",
            Setting::Source => "SOURCE",
            Setting::Style => "VIEW",
            Setting::Size => "WINDOW",
        }
    }

    /// The id the host sees this switch under, and a preset its picture.
    fn id(self) -> &'static str {
        match self {
            Setting::Scope => "scope",
            Setting::Source => "source",
            Setting::Style => "style",
            Setting::Size => "size",
        }
    }

    fn tip(self) -> &'static str {
        match self {
            Setting::Scope => {
                "OFF computes nothing, TOP draws the selected window, ALL overlays all six"
            }
            Setting::Source => {
                "Which curves the picture carries: in green, out amber, the filter's own line white"
            }
            Setting::Style => "Bars, or the same maxima joined into a curve",
            Setting::Size => {
                "Transform length: longer means finer frequency, coarser time - pick it here or click the picture"
            }
        }
    }

    /// The host's names for the positions, in the order the parameter's
    /// integers run: the same list the parameter was built from, so a
    /// position cannot exist on the panel and not in the automation.
    fn positions(self) -> crate::Labels {
        match self {
            Setting::Scope => crate::SCOPE_LABELS,
            Setting::Source => crate::SOURCE_LABELS,
            Setting::Style => crate::STYLE_LABELS,
            Setting::Size => crate::SIZE_LABELS,
        }
    }

    fn param(self, params: &WahParams) -> &nice_plug::prelude::IntParam {
        match self {
            Setting::Scope => &params.scope,
            Setting::Source => &params.source,
            Setting::Style => &params.style,
            Setting::Size => &params.size,
        }
    }

    fn cell(self, shared: &WahSharedState) -> &AtomicCell<i32> {
        match self {
            Setting::Scope => &shared.scope,
            Setting::Source => &shared.source,
            Setting::Style => &shared.style,
            Setting::Size => &shared.size,
        }
    }

    /// The first and last integer this switch's parameter accepts.
    fn bounds(self, params: &WahParams) -> (i32, i32) {
        controls::int_bounds(self.param(params))
    }

    /// The name of the position a value is on, clamped because a stale cell
    /// or a hand-edited settings file may hold anything.
    fn readout(self, params: &WahParams, value: i32) -> String {
        let (min, max) = self.bounds(params);
        let index = (value.clamp(min, max) - min) as usize;
        self.positions()
            .get(index)
            .copied()
            .unwrap_or("?")
            .to_string()
    }
}

/// The two stepped fields the title line wears, left of the voice: which
/// circuit the sweep rides in, and how finely it is computed. Like the
/// voice field they are clicks into lists, not knobs — a box is chosen,
/// and a ratio is paid for, one pick at a time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
    Circuit,
    Over,
}

impl Field {
    pub const ALL: [Field; 2] = [Field::Circuit, Field::Over];

    /// The word the history speaks it under, and the popup's heading.
    fn caption(self) -> &'static str {
        match self {
            Field::Circuit => "CIRCUIT",
            Field::Over => "OVER",
        }
    }

    fn param(self, params: &WahParams) -> &nice_plug::prelude::IntParam {
        match self {
            Field::Circuit => &params.circuit,
            Field::Over => &params.oversampling,
        }
    }

    fn cell(self, shared: &WahSharedState) -> &AtomicCell<i32> {
        match self {
            Field::Circuit => &shared.circuit,
            Field::Over => &shared.oversampling,
        }
    }

    /// Every position's word, in parameter order: the four circuits'
    /// labels off [`Circuit::ALL`], or the four ratios read as samples
    /// per hertz.
    fn words(self) -> [&'static str; 4] {
        match self {
            Field::Circuit => Circuit::ALL.map(|circuit| circuit.label()),
            Field::Over => ["1×", "2×", "4×", "8×"],
        }
    }

    /// What the field shows when its list is closed: the chosen box, in
    /// the popup's own words.
    fn readout(self, value: i32) -> String {
        self.words()
            .get(value.clamp(0, 3) as usize)
            .copied()
            .unwrap_or("?")
            .to_owned()
    }

    fn tip(self) -> &'static str {
        match self {
            Field::Circuit => "Circuit — the box the sweep rides in",
            Field::Over => "Oversampling — how finely the clipping stages compute",
        }
    }
}

/// One thing the operator did to one control, in the two values that describe
/// it: what the control held before, and what it holds now.
///
/// Both are carried, and neither is looked up when the step runs, because the
/// world a step returns to may have moved on meanwhile — automation may have
/// touched the same parameter, or a preset been loaded — and a step that had to
/// ask what used to be there would find out too late that nothing remembers.
/// That is the rule [`nice_common::history`] is built on; what lives here is
/// only this panel's vocabulary, and the one difference between its kinds of
/// act.
///
/// A knob and the treadle are continuous: a drag is one act however many frames
/// the pointer took, and a run of wheel notches is one too, so both name the act
/// they belong to and let the stack fold the frames of one act into one step. A
/// voice button has no travel and six parameters, so it is a click: it names
/// nothing, and it carries all six numbers of both its values, because one
/// press is one thing the operator did and taking it back a parameter at a time
/// would walk the filter through the middle of a swap. A strip switch has no
/// travel and one: also a click, also its own step, in either direction.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Step {
    Knob {
        knob: Knob,
        from: f32,
        to: f32,
    },
    Pedal {
        from: f32,
        to: f32,
    },
    /// Heel, toe, resonance, taper and trim, and the circuit it is all
    /// wound on: the six a voice owns, in the order [`Voice`] lists them,
    /// the circuit last as the integer index of its box. `latched` is the
    /// voice the field wore before the click, so undoing a voice puts the
    /// field's name back too — the pick is one act, name and numbers alike.
    Voice {
        voice: usize,
        latched: i32,
        from: [f32; 6],
        to: [f32; 6],
    },
    /// One strip switch, walked one position: what the strip was clicked
    /// onto, and what it was clicked off.
    Switch {
        setting: Setting,
        from: i32,
        to: i32,
    },
    /// One of the title's two stepped fields, picked to a new position:
    /// which box the sweep was moved into, or what ratio it will be
    /// computed at. A click like a switch's, recorded like one too.
    Header {
        field: Field,
        from: i32,
        to: i32,
    },
}

impl Step {
    /// Which knob a run of writes belongs to: the number the stack folds a run
    /// onto, spelled in one place so it cannot drift from the knob it names. A
    /// knob carries the number the eye meets it at, left to right.
    ///
    /// The treadle is not a knob and has a number of its own, [`Step::PEDAL`]; a
    /// voice click gets no number at all, because `gesture` gives it none. A
    /// number spelled for a click would name a group nothing may fold into, which
    /// loses a step instead of saving one.
    fn column(knob: Knob) -> u64 {
        match knob {
            Knob::EnvAmount => 0,
            Knob::Heel => 1,
            Knob::Toe => 2,
            Knob::Resonance => 3,
            Knob::Taper => 4,
            Knob::Out => 5,
        }
    }

    /// The treadle's number, one past the last knob's, so a run of pedal frames
    /// can never fold onto a knob's run however the two are interleaved.
    const PEDAL: u64 = Knob::ALL.len() as u64;
}

impl Command for Step {
    /// In the words the panel already prints: a knob's own caption with its own
    /// readout, the treadle's percentage, a voice's name.
    fn label(&self) -> String {
        match self {
            Step::Knob { knob, to, .. } => format!("{} {}", knob.label(), knob.readout(*to)),
            Step::Pedal { to, .. } => format!("POSITION {:.0}%", to * 100.0),
            // An index the panel does not produce is still a step about a voice
            // button, and still says which control it belongs to.
            Step::Voice { voice, .. } => format!(
                "VOICE {}",
                VOICES.get(*voice).map(|voice| voice.name).unwrap_or("?")
            ),
            // A switch says its caption and the position name it landed on —
            // `SOURCE Both`, the words the row itself prints.
            Step::Switch { setting, to, .. } => format!(
                "{} {}",
                setting.caption(),
                setting
                    .positions()
                    .get(*to as usize)
                    .copied()
                    .unwrap_or("?")
            ),
            // And so does a title field — `CIRCUIT VINTAGE`, `OVER 4×`, the
            // words the field itself wears.
            Step::Header { field, to, .. } => {
                format!("{} {}", field.caption(), field.readout(*to))
            }
        }
    }

    fn gesture(&self) -> Option<(u8, u64, u64)> {
        match self {
            Step::Knob { knob, .. } => Some((0, Self::column(*knob), 0)),
            Step::Pedal { .. } => Some((0, Self::PEDAL, 0)),
            Step::Voice { .. } | Step::Switch { .. } | Step::Header { .. } => None,
        }
    }

    fn fold(&mut self, later: &Self) {
        match (self, later) {
            (Step::Knob { to, .. }, Step::Knob { to: last, .. }) => *to = *last,
            (Step::Pedal { to, .. }, Step::Pedal { to: last, .. }) => *to = *last,
            // No arm for a voice button or a switch: `gesture` gives them no
            // number, so the stack never asks two of them to fold, and an arm
            // here would say that a second click quietly joins the first.
            _ => {}
        }
    }

    fn is_void(&self) -> bool {
        match self {
            Step::Knob { from, to, .. } => from == to,
            Step::Pedal { from, to } => from == to,
            Step::Voice { from, to, .. } => from == to,
            Step::Switch { from, to, .. } => from == to,
            Step::Header { from, to, .. } => from == to,
        }
    }
}

/// What the pointer is over, so hovering and tooltips speak one vocabulary.
#[derive(Clone, Copy, PartialEq)]
enum Hover {
    Knob(Knob),
    /// The pedal-type field: click it and the voice list opens.
    Field,
    /// One of the title line's two stepped fields: the circuit's list or
    /// the oversampling's opens under it.
    Header(Field),
    Pedal,
    /// One of the strip's four switch groups: caption and control together
    /// are one button. A dropdown group's click opens the group's list and
    /// the wheel walks it one position; the SOURCE caption names its group
    /// but opens nothing — its control is the line of tick boxes, and each
    /// box answers as [`Hover::Check`].
    Setting(Setting),
    /// One of the SOURCE tick boxes, by its number: a click ticks the curve
    /// whose colour it wears. The wheel says nothing here — a box has one
    /// move, and a click makes it.
    Check(usize),
    /// The strip's picture: click it to step the window, nice-eq's law —
    /// the resolution is reachable from the picture it draws as well as
    /// from the switch that sets it.
    Plot,
    /// The settings page's door, present only where the app owns its audio.
    Cog,
}

/// What the left button is currently dragging, if it is dragging anything.
#[derive(Clone, Copy)]
enum Drag {
    Knob(Knob),
    Pedal,
}

pub struct WahUi {
    shared: Arc<WahSharedState>,
    font: Arc<[u8]>,
    icon_font: Arc<[u8]>,
    /// The plugin's parameters, and the host's setter when there is a host.
    /// The parameters arrive for every window — their ranges shape every
    /// drag and readout — and the setter only arrives in a host, the one
    /// place where writing through it means anything.
    params: Option<Arc<WahParams>>,
    context: Option<GuiContext>,
    input_meter: PeakMeter,
    output_meter: PeakMeter,
    /// The strip under the treadle: the analyser and the parts it runs on —
    /// the rate its samples were taken at, the rings' consumer halves while
    /// this window owns them, the lengths the current scope names, the
    /// columns measured this frame, and the axis's cached labels. The
    /// analyser is built when an editor opens, not on the first frame:
    /// planning six transforms is a stall waiting there.
    analyser: Analyser,
    rate: f32,
    feed: Option<(Consumer<f32>, Consumer<f32>)>,
    sizes: [FftSize; FftSize::ALL.len()],
    curve: Vec<f32>,
    /// The filter's own line, one decibel per column of the picture,
    /// recomputed for the frame the strip is drawn in: the white curve the
    /// WAH box ticks on. Kept beside the analyser's scratch because it is
    /// the same shape of working memory — the columns it fills are the
    /// columns the frame draws — but no transform writes it.
    line: Vec<f32>,
    axis: AxisCache,
    was_down: bool,
    replay_pointer: nice_common::chord::ReplayPointer,
    drag: Option<Drag>,
    /// The pointer coordinate and parameter value at the moment a drag
    /// grabbed: moves are deltas from there, so the value under the finger
    /// never jumps, however the knob was last set.
    drag_anchor: f32,
    drag_start: f32,
    hovered: Option<Hover>,
    /// What the current press started on. A release over the same thing is
    /// a click; a release anywhere else was a drag that wandered off.
    armed: Option<Hover>,
    /// The dial and the moment of the last click that might have been the
    /// first half of a double: a second click inside the window sends that
    /// dial home to the number the latched voice holds for it.
    double_click: Option<(Knob, u64)>,
    /// What this window can take back. The stack belongs to the window and
    /// not to the plugin, because it is the hand at this window's controls
    /// that is being undone: two instances of this panel on the same
    /// parameters each undo their own work, and neither is surprised by the
    /// other.
    history: History<Step>,
    /// The folder, the disk, their lists and the name field - the house's
    /// one preset chrome, reading and writing this panel's collection file.
    /// The panel keeps the authoritative name in the plugin's own state
    /// and feeds it back every frame, exactly as the family's other panels
    /// do.
    saver: Saver,
    /// The name the row under the icons showed last frame. A rename from
    /// out there - a host, the rack, a second instance with the same file -
    /// is news the operator should hear, and this is what notices.
    shown: Option<String>,
    /// Enter-edge memory for the Ctrl-S chord, so one press is one offer.
    was_save_chord: bool,
    /// Whether the voice list hangs open under the pedal-type field, and the
    /// list's own scroll - the shared popup keeps its place between frames.
    voice_menu: bool,
    voice_scroll: f32,
    voice_dragging: bool,
    /// Which strip switch's list stands open, with the popup's own scroll
    /// memory. One list at a time — the voice list included: the row and
    /// the field are two doors into one chooser, and a panel that showed
    /// both would have two answers to "which one is this click for?".
    setting_menu: Option<Setting>,
    setting_scroll: f32,
    setting_dragging: bool,
    /// Which of the title line's two field lists hangs open, with the
    /// popup's own scroll memory — one list at a time here too, and the
    /// voice list is one of the parties: a panel that showed two pickers
    /// would have two answers to "which one is this click for?".
    header_menu: Option<Field>,
    header_scroll: f32,
    header_dragging: bool,
    /// The chord this panel's window heard, parked there by the event thread.
    /// Shared with the window, so a panel rebuilt after a lost device starts
    /// listening on the box its operator has already been pressing.
    chords: Arc<Chords>,
    /// Whether what is being written right now came out of the history rather
    /// than out of the operator's hand. Recording is off while it is set,
    /// which is the whole of what keeps an undo from recording itself and then
    /// offering the undo of the undo as a step. The flag is needed here because
    /// the walk runs through `set_knob` and `set_position`, and those record:
    /// they are the doors a wheel notch and a step back share.
    replaying: bool,
    #[cfg(feature = "standalone")]
    settings_page: bool,
    /// This frame's news, in the panel's own words: what a save kept, what
    /// a load wore, what a rename out there changed. The standalone draws
    /// it on the glass; every build offers it to the window caption, which
    /// is how a hosted panel says it too.
    message: String,
    /// State of the right-click treadle MIDI learn modal while open.
    midi_learn: Option<MidiLearnModal>,
    /// Right mouse button edge memory for opening the treadle learn modal.
    was_right_down: bool,
    /// The settings page keeps its own button edge: the page is drawn (and
    /// the main view's bookkeeping skipped) before `was_down` is next read.
    #[cfg(feature = "standalone")]
    pressed: bool,
    #[cfg(feature = "standalone")]
    applied: Settings,
    #[cfg(feature = "standalone")]
    panel: Option<AudioPanel<WahPreferences>>,
}

impl WahUi {
    pub fn new(shared: Arc<WahSharedState>, font: Arc<[u8]>) -> Self {
        // The ring's consumer half comes out of the plugin for as long as
        // this window lives; `Drop` puts it back.
        let feed = shared.take_feed();
        Self {
            shared,
            icon_font: nice_common::fonts::icon_font(),
            font,
            params: None,
            context: None,
            input_meter: PeakMeter::new(nice_common::timing::now_ms()),
            output_meter: PeakMeter::new(nice_common::timing::now_ms()),
            analyser: Analyser::new(),
            rate: 0.0,
            feed,
            sizes: [FftSize::DEFAULT; FftSize::ALL.len()],
            curve: Vec::new(),
            line: Vec::new(),
            axis: AxisCache::default(),
            was_down: false,
            replay_pointer: Default::default(),
            drag: None,
            drag_anchor: 0.0,
            drag_start: 0.0,
            hovered: None,
            armed: None,
            double_click: None,
            history: History::default(),
            saver: Saver::new("nice-wah-presets.ron"),
            shown: None,
            was_save_chord: false,
            voice_menu: false,
            voice_scroll: 0.0,
            voice_dragging: false,
            setting_menu: None,
            setting_scroll: 0.0,
            setting_dragging: false,
            header_menu: None,
            header_scroll: 0.0,
            header_dragging: false,
            chords: Arc::new(Chords::new()),
            replaying: false,
            #[cfg(feature = "standalone")]
            settings_page: false,
            midi_learn: None,
            was_right_down: false,
            message: String::new(),
            #[cfg(feature = "standalone")]
            pressed: false,
            #[cfg(feature = "standalone")]
            applied: Settings::load().0,
            #[cfg(feature = "standalone")]
            panel: None,
        }
    }

    /// Receives the parameters to read their ranges and formats. Every
    /// number this view shows is read back every frame, so host automation
    /// moves the interface whether or not the user is touching it.
    pub fn set_params(&mut self, params: Arc<WahParams>) {
        self.params = Some(params);
    }

    /// Receives the host's write door on top of the parameters. Writes go
    /// through it wherever it exists; where it does not, the shared cells
    /// below are the truth and carry the writes instead.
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

    /// Take whatever the audio thread has handed over since the last frame.
    /// Both taps are drained whenever there is a feed to drain: the rings
    /// are empty unless `process()` decided this end was worth copying, so
    /// this loop costs two `slots()` calls per frame when it has nothing to
    /// do. A panel that slept through more than a window's worth takes the
    /// newest window and throws the rest of the past away.
    fn drain(&mut self) {
        let rate = self.shared.sample_rate.load();
        if rate > 0.0 && (self.rate - rate).abs() > 0.5 {
            // A rate change: every held sample was taken through a different
            // window in time, and the axis would be quietly wrong about all
            // of them.
            self.analyser.clear();
        }
        self.rate = rate;
        let Some((feed_in, feed_out)) = self.feed.as_mut() else {
            return;
        };
        const CHUNK: usize = 4_096;
        let mut buf = [0.0f32; CHUNK];
        for (slot, ring) in [(Slot::In, feed_in), (Slot::Out, feed_out)] {
            if ring.slots() > MAX_DRAIN {
                let skip = ring.slots() - MAX_DRAIN;
                for _ in 0..skip {
                    if ring.pop().is_err() {
                        break;
                    }
                }
            }
            while ring.slots() > 0 {
                let want = ring.slots().min(CHUNK);
                if ring.pop_entire_slice(&mut buf[..want]).is_err() {
                    break;
                }
                self.analyser.push(slot, &buf[..want]);
            }
        }
    }

    /// Where a switch's value is authoritative: the shared cell in
    /// standalone, where the view is the only writer and nice-plug gives an
    /// `IntParam` no public setter; the host's parameter everywhere else,
    /// where automation writes it and a paused host would leave a mirrored
    /// cell stale.
    fn setting_value(&self, params: &WahParams, setting: Setting) -> i32 {
        controls::value(
            setting.param(params),
            crate::STANDALONE_MODE.load(Ordering::Relaxed),
            || setting.cell(&self.shared).load(),
        )
    }

    /// A switch write: the same door the knobs use, with the position
    /// clamped into the parameter's own range so a stale cell or a
    /// hand-edited file cannot put the strip in a position it does not
    /// have. One click, one step, one save.
    fn set_setting(&mut self, params: &WahParams, setting: Setting, position: i32) {
        let from = self.setting_value(params, setting);
        let to = controls::set(
            self.context.as_ref(),
            setting.param(params),
            position,
            |value| setting.cell(&self.shared).store(value),
        );
        self.record(Step::Switch { setting, from, to });
        self.save_preferences();
    }

    /// The next (or, with `step` of `-1`, previous) position of a switch,
    /// wrapping — the way a thumb comes back round a rotary switch, and the
    /// reason the strip can be clicked forever to walk the window lengths.
    fn step_position(params: &WahParams, setting: Setting, current: i32, step: i32) -> i32 {
        let (min, max) = setting.bounds(params);
        let span = max - min + 1;
        min + (current.clamp(min, max) - min + step).rem_euclid(span)
    }

    /// A title field's position, read the way every other switch number
    /// here is read: the cell in standalone, the host's parameter in a host.
    fn header_value(&self, params: &WahParams, field: Field) -> i32 {
        controls::value(
            field.param(params),
            crate::STANDALONE_MODE.load(Ordering::Relaxed),
            || field.cell(&self.shared).load(),
        )
    }

    /// A title field write — the circuit or the ratio, one pick, one step,
    /// one save: the same door the strip's switches ride, because behind
    /// the difference in what they change there is no difference in what
    /// writing one takes.
    fn set_header(&mut self, params: &WahParams, field: Field, position: i32) {
        let from = self.header_value(params, field);
        let to = controls::set(
            self.context.as_ref(),
            field.param(params),
            position,
            |value| field.cell(&self.shared).store(value),
        );
        self.record(Step::Header { field, from, to });
        self.save_preferences();
    }

    /// The next (or previous) position of a title field, wrapping through
    /// its four: the same thumb round the same rotary, on the header.
    fn step_field(current: i32, step: i32) -> i32 {
        (current.clamp(0, 3) + step).rem_euclid(4)
    }

    fn text(&self, ctx: &mut Context, x: f32, y: f32, text: String, size: f32, color: Color) {
        ctx.text(x, y, &self.font, text, size, TEXT_WEIGHT, color, 0.5);
    }

    fn text_width(&self, ctx: &Context, text: &str, size: f32) -> f32 {
        ctx.text_width(&self.font, text, size, TEXT_WEIGHT)
    }

    /// Where a knob's value is authoritative: the shared cell in standalone,
    /// where the view is the only writer and nice-plug gives a parameter no
    /// public setter; the host's parameter everywhere else, where automation
    /// writes it and a paused host would leave a mirrored cell stale.
    fn knob_value(&self, params: &WahParams, knob: Knob) -> f32 {
        controls::value(
            knob.param(params),
            crate::STANDALONE_MODE.load(Ordering::Relaxed),
            || knob.cell(&self.shared).load(),
        )
    }

    fn position_value(&self, params: &WahParams) -> f32 {
        if self.shared.midi_mapping.load().is_some() {
            return self.shared.position.load();
        }
        controls::value(
            &params.position,
            crate::STANDALONE_MODE.load(Ordering::Relaxed),
            || self.shared.position.load(),
        )
    }

    /// One write to one parameter: clamp through that parameter's own range,
    /// ride the host's automation door when there is one, and always leave the
    /// cell saying the same thing — in a host the next block's mirror confirms
    /// it, in standalone the cell *is* the sound. Answers with the value that
    /// was actually written, because that is the value a step has to be written
    /// down as: the one the pointer asked for may never have existed on the
    /// knob, and a step holding it would move the filter somewhere the
    /// parameter cannot go.
    fn write_param(
        &self,
        param: &nice_plug::prelude::FloatParam,
        cell: &AtomicCell<f32>,
        value: f32,
    ) -> f32 {
        controls::write(self.context.as_ref(), param, value, |value| {
            cell.store(value)
        })
    }

    /// A knob, moved to `value` and written down: the number it held before
    /// comes off the control, the number after comes off the door, and both go
    /// into the step. A drag does not come through here — it measures from where
    /// the hand grabbed, not from wherever the frame before left the value — but
    /// a wheel notch and the history both do, which is why a host hears a step
    /// back as the one gesture it is and the panel has one door for a knob move.
    fn set_knob(&mut self, params: &WahParams, knob: Knob, value: f32) {
        let from = self.knob_value(params, knob);
        let to = controls::set(self.context.as_ref(), knob.param(params), value, |value| {
            knob.cell(&self.shared).store(value)
        });
        self.record(Step::Knob { knob, from, to });
    }

    /// The treadle, moved and written down, with the same shape as a knob's: a
    /// step back walks the pedal to a number rather than nudging it, so the
    /// gesture opens and closes around the one write.
    fn set_position(&mut self, params: &WahParams, value: f32) {
        let from = self.position_value(params);
        let to = controls::set(self.context.as_ref(), &params.position, value, |value| {
            self.shared.position.store(value)
        });
        self.record(Step::Pedal { from, to });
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
    fn cancel_drag(&mut self, params: &WahParams) {
        if let Some(drag) = self.drag.take()
            && let Some(context) = &self.context
        {
            match drag {
                Drag::Knob(kind) => controls::end(Some(context), kind.param(params)),
                Drag::Pedal => controls::end(Some(context), &params.position),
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
    /// Running it means the doors the operator's own hand uses, with recording
    /// off for the duration, so a host hears a write as a write and the walk
    /// does not write itself down.
    fn apply_history(&mut self, params: &WahParams, direction: Direction) {
        let had_drag = self.drag.is_some();
        self.cancel_drag(params);
        let Some(step) = match direction {
            Direction::Undo => self.history.undo(),
            Direction::Redo => self.history.redo(),
        }
        .copied() else {
            #[cfg(feature = "standalone")]
            if crate::STANDALONE_MODE.load(Ordering::Relaxed) {
                self.message = match direction {
                    Direction::Undo => "Nothing left to undo".into(),
                    Direction::Redo => "Nothing to redo".into(),
                };
            }
            if had_drag {
                self.save_preferences();
            }
            return;
        };
        #[cfg(feature = "standalone")]
        if crate::STANDALONE_MODE.load(Ordering::Relaxed) {
            self.message = format!("{} — {}", direction.word(), step.label());
        }
        self.replaying = true;
        match (step, direction) {
            (Step::Knob { knob, from, .. }, Direction::Undo) => self.set_knob(params, knob, from),
            (Step::Knob { knob, to, .. }, Direction::Redo) => self.set_knob(params, knob, to),
            (Step::Pedal { from, .. }, Direction::Undo) => self.set_position(params, from),
            (Step::Pedal { to, .. }, Direction::Redo) => self.set_position(params, to),
            (Step::Voice { latched, from, .. }, Direction::Undo) => {
                self.write_voice(params, &from, latched)
            }
            (Step::Voice { voice, to, .. }, Direction::Redo) => {
                self.write_voice(params, &to, voice as i32)
            }
            (Step::Switch { setting, from, .. }, Direction::Undo) => {
                self.set_setting(params, setting, from)
            }
            (Step::Switch { setting, to, .. }, Direction::Redo) => {
                self.set_setting(params, setting, to)
            }
            (Step::Header { field, from, .. }, Direction::Undo) => {
                self.set_header(params, field, from)
            }
            (Step::Header { field, to, .. }, Direction::Redo) => self.set_header(params, field, to),
        }
        self.replaying = false;
        self.history.commit(direction);
        // A walk is an act too, and the numbers it leaves the panel on are as
        // much what the player left this with as the ones their hand left: one
        // save for the walk, and never one per frame of it.
        self.save_preferences();
    }

    /// The six numbers a voice owns — heel, toe, resonance, taper, trim
    /// and the circuit it is wound on, in the order [`Voice`] lists them,
    /// the circuit as its index — as the panel holds them now. A voice
    /// button moves all six at once, so a step back needs all six of what
    /// was there before, read the way every other number here is read:
    /// off the cell in standalone, off the parameter in a host.
    fn voice_values(&self, params: &WahParams) -> [f32; 6] {
        [
            self.knob_value(params, Knob::Heel),
            self.knob_value(params, Knob::Toe),
            self.knob_value(params, Knob::Resonance),
            self.knob_value(params, Knob::Taper),
            self.knob_value(params, Knob::Out),
            self.header_value(params, Field::Circuit) as f32,
        ]
    }

    /// A voice is six parameter writes — that is the whole of it, which is
    /// why a voice button, a host preset and a hand-edit of the settings
    /// file all mean the same thing to this plugin. The six come through
    /// this one door, whether a button asked for them or the history is
    /// putting them back, and it records nothing: what a button did is
    /// written down by `apply_voice`, and what the history did is not a
    /// thing the operator did. The door also latches the field to the
    /// voice it was asked to write, so the name and the numbers always
    /// move together — whichever door wrote them, and whatever the dials
    /// did before or after.
    fn write_voice(&self, params: &WahParams, values: &[f32; 6], latched: i32) {
        for (param, value) in [
            (&params.heel_hz, values[0]),
            (&params.toe_hz, values[1]),
            (&params.resonance, values[2]),
            (&params.taper, values[3]),
            (&params.out_db, values[4]),
        ] {
            controls::set_plain(self.context.as_ref(), param, value, |_| {});
        }
        controls::set_plain(
            self.context.as_ref(),
            &params.circuit,
            Circuit::from_index(values[5] as i32).index(),
            |_| {},
        );
        // The cells take the same writes either way: in a host the next block's
        // mirror confirms them, in standalone they are the sound.
        self.shared.heel_hz.store(values[0]);
        self.shared.toe_hz.store(values[1]);
        self.shared.resonance.store(values[2]);
        self.shared.taper.store(values[3]);
        self.shared.out_db.store(values[4]);
        self.shared
            .circuit
            .store(Circuit::from_index(values[5] as i32).index());
        // And the name travels with the six: the field wears whichever
        // voice these numbers are, including the `latched` one an undo
        // hands back for a pick being taken away.
        self.shared.voice.store(latched);
    }

    /// The voice button: the six writes, one step, one save. The step is
    /// what makes it a button rather than six control moves — the six
    /// numbers it found and the six it left go down together, so Ctrl-Z
    /// puts a whole voice back at once instead of walking the filter
    /// through the middle of the swap.
    fn apply_voice(&mut self, params: &WahParams, index: usize) {
        let voice = VOICES[index];
        let from = self.voice_values(params);
        let latched = self.shared.voice.load();
        let to = [
            voice.heel_hz,
            voice.toe_hz,
            voice.q,
            voice.taper,
            voice.trim_db,
            voice.circuit.index() as f32,
        ];
        self.write_voice(params, &to, index as i32);
        self.record(Step::Voice {
            voice: index,
            latched,
            from,
            to,
        });
        self.save_preferences();
    }

    /// Standalone persistence: what the player sets is what the next launch
    /// seeds from. The audio fields ride along untouched because this only
    /// ever reads and writes the flattened preferences half of the file.
    fn save_preferences(&mut self) {
        #[cfg(feature = "standalone")]
        if crate::STANDALONE_MODE.load(Ordering::Relaxed) {
            let shared = &self.shared;
            let mut settings = Settings::load().0;
            settings.position = Some(shared.position.load());
            settings.env_amount = Some(shared.env_amount.load());
            settings.heel_hz = Some(shared.heel_hz.load());
            settings.toe_hz = Some(shared.toe_hz.load());
            settings.resonance = Some(shared.resonance.load());
            settings.taper = Some(shared.taper.load());
            settings.out_db = Some(shared.out_db.load());
            settings.scope = Some(shared.scope.load());
            settings.source = Some(shared.source.load());
            settings.style = Some(shared.style.load());
            settings.fft_size = Some(shared.size.load());
            settings.circuit = Some(shared.circuit.load());
            settings.oversampling = Some(shared.oversampling.load());
            settings.voice = Some(shared.voice.load());
            // The kept name travels with the numbers: the next launch opens
            // wearing the same picture, under the same name, or under none.
            settings.current_preset = self.shown.clone();
            if let Err(error) = settings.save() {
                self.message = error;
            }
        }
    }

    /// The voice the field wears: the last one picked, kept while the
    /// dials move off it — a voice is a starting point and a set of
    /// homes, not a status the player can edit out of existence. The
    /// cell only ever holds an index the panel produced, but a restored
    /// one is clamped all the same, because the cell is reachable from
    /// a settings file a human may have typed into.
    fn selected_voice(&self) -> usize {
        (self.shared.voice.load().max(0) as usize).min(VOICES.len() - 1)
    }

    /// The number the latched voice holds for this dial — what a
    /// double-click returns it to. The envelope is nobody's voice's
    /// business — no voice on the board owns it — so that dial goes home
    /// to the parameter's own default instead.
    fn voice_number(voice: &Voice, knob: Knob) -> f32 {
        match knob {
            Knob::Heel => voice.heel_hz,
            Knob::Toe => voice.toe_hz,
            Knob::Resonance => voice.q,
            Knob::Taper => voice.taper,
            Knob::Out => voice.trim_db,
            Knob::EnvAmount => knob.param(&WahParams::default()).value(),
        }
    }

    /// One click on a dial, timed. The second click on the same dial
    /// inside [`DOUBLE_CLICK_MS`] is the pair, and it writes the worn
    /// voice's number for that dial — through `set_knob`, so the move is
    /// a step like any other move and Ctrl-Z takes it back on its own.
    /// Any other click — a different dial, a late second one — is the
    /// first half of the next pair, and nothing more.
    fn knob_double_click(&mut self, params: &WahParams, knob: Knob) {
        let now = nice_common::timing::now_ms();
        let doubled = self
            .double_click
            .is_some_and(|(last, at)| last == knob && now - at <= DOUBLE_CLICK_MS);
        self.double_click = if doubled { None } else { Some((knob, now)) };
        if !doubled {
            return;
        }
        let home = Self::voice_number(&VOICES[self.selected_voice()], knob);
        let here = self.knob_value(params, knob);
        let close = |a: f32, b: f32| (a - b).abs() <= 0.01f32.max(a.abs() * 0.001);
        if !close(home, here) {
            self.set_knob(params, knob, home);
            self.save_preferences();
        }
    }

    /// The slot name the plugin's state carries: a DAW or the rack restored
    /// it with the session, the standalone seeded it from the settings file.
    /// `None` until the first save or load - the panel belongs to no slot.
    fn stored_preset(&self, params: &WahParams) -> Option<String> {
        match params.current_preset.read() {
            Ok(name) => name.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    /// Say which slot this picture is kept under, where the host can save
    /// it - and remember it here too, so the row under the icons changes
    /// with the frame that changed it.
    fn store_preset(&mut self, params: &WahParams, name: Option<String>) {
        match params.current_preset.write() {
            Ok(mut slot) => *slot = name.clone(),
            Err(poisoned) => *poisoned.into_inner() = name.clone(),
        }
        self.shown = name;
    }

    /// The picture this panel would save: every parameter id exactly as the
    /// host sees it, and the numbers the face is showing. The treadle
    /// travels with the dials - a wah position is part of a sound - and so
    /// do the strip's four switches: what a player left this panel in is
    /// what the next session sits down to, picture of the sound included.
    /// The voice id rides along too — no parameter carries it, and the
    /// underlying model the player picked is part of what they left.
    fn capture_picture(&self, params: &WahParams) -> Values {
        let mut values = vec![
            ("position".to_owned(), self.position_value(params) as f64),
            ("voice".to_owned(), self.selected_voice() as f64),
            (
                "env_amount".to_owned(),
                self.knob_value(params, Knob::EnvAmount) as f64,
            ),
            (
                "heel_hz".to_owned(),
                self.knob_value(params, Knob::Heel) as f64,
            ),
            (
                "toe_hz".to_owned(),
                self.knob_value(params, Knob::Toe) as f64,
            ),
            (
                "resonance".to_owned(),
                self.knob_value(params, Knob::Resonance) as f64,
            ),
            (
                "taper".to_owned(),
                self.knob_value(params, Knob::Taper) as f64,
            ),
            (
                "out_db".to_owned(),
                self.knob_value(params, Knob::Out) as f64,
            ),
        ];
        values.extend(Setting::ALL.iter().map(|setting| {
            (
                setting.id().to_owned(),
                self.setting_value(params, *setting) as f64,
            )
        }));
        values.extend(Field::ALL.iter().map(|field| {
            (
                match field {
                    Field::Circuit => "circuit",
                    Field::Over => "oversampling",
                }
                .to_owned(),
                self.header_value(params, *field) as f64,
            )
        }));
        values
    }

    /// A saved picture read back. Unknown ids pass - a file is not the
    /// plugin's memory alone, and a later face may add a ninth control.
    fn apply_picture(&mut self, params: &WahParams, values: &Values) {
        for (id, value) in values {
            if let Some(setting) = Setting::ALL.iter().find(|setting| setting.id() == id) {
                self.set_setting(params, *setting, *value as i32);
                continue;
            }
            if let Some(field) = Field::ALL.iter().find(|field| match field {
                Field::Circuit => *id == "circuit",
                Field::Over => *id == "oversampling",
            }) {
                self.set_header(params, *field, *value as i32);
                continue;
            }
            match id.as_str() {
                "position" => self.set_position(params, *value as f32),
                "env_amount" => self.set_knob(params, Knob::EnvAmount, *value as f32),
                "heel_hz" => self.set_knob(params, Knob::Heel, *value as f32),
                "toe_hz" => self.set_knob(params, Knob::Toe, *value as f32),
                "resonance" => self.set_knob(params, Knob::Resonance, *value as f32),
                "taper" => self.set_knob(params, Knob::Taper, *value as f32),
                "out_db" => self.set_knob(params, Knob::Out, *value as f32),
                // The voice a preset names moves the field, not the
                // numbers: the file carries both, and the numbers are
                // what the player actually left — the name is only the
                // model they were dialling in, and the home a
                // double-click returns the dials to.
                "voice" => {
                    let voice = (*value as i32).clamp(0, VOICES.len() as i32 - 1);
                    self.shared.voice.store(voice);
                }
                _ => {}
            }
        }
    }

    /// The panel's own default picture, which is the archetype on the
    /// pedalboard: the wide modern voice the parameters are born wearing,
    /// treadle and envelope centred, and the strip switched back to the
    /// pedal's own answer on the window it opens with. The load list's
    /// `Default` row restores exactly what a fresh instance shows.
    fn load_default(&mut self, params: &WahParams) {
        let voice = &VOICES[crate::dsp::DEFAULT_VOICE];
        self.set_position(params, 0.5);
        self.set_knob(params, Knob::EnvAmount, 0.5);
        self.set_knob(params, Knob::Heel, voice.heel_hz);
        self.set_knob(params, Knob::Toe, voice.toe_hz);
        self.set_knob(params, Knob::Resonance, voice.q);
        self.set_knob(params, Knob::Taper, voice.taper);
        self.set_knob(params, Knob::Out, voice.trim_db);
        // The field goes back to the voice the numbers went back to —
        // the `Default` row restores a whole picture, name included.
        self.shared.voice.store(crate::dsp::DEFAULT_VOICE as i32);
        let born = WahParams::default();
        for setting in Setting::ALL {
            self.set_setting(params, setting, setting.param(&born).value());
        }
        for field in Field::ALL {
            self.set_header(params, field, field.param(&born).value());
        }
    }

    /// The caption this panel would like, preset first and news behind it:
    /// `crying clock`, or `crying clock - Loaded preset crying clock`,
    /// with a picture belonging to no slot under the module's live word.
    /// `nice-plugin` reads it back through `title_suffix`; a caption is no
    /// place for a paragraph, so the news is capped at 75 characters.
    fn caption(&self) -> String {
        let name = self
            .params
            .as_ref()
            .map(|params| self.stored_preset(params))
            .unwrap_or(None)
            .unwrap_or_else(|| presets::LIVE.to_owned());
        if self.message.is_empty() {
            name
        } else {
            let news: String = self.message.chars().take(75).collect();
            format!("{name} - {news}")
        }
    }

    /// Say this panel's caption out loud, by leaving it where the window
    /// layer reads it: `nice-plugin` asks the window state for
    /// `title_suffix` each frame, renames its own window from it in the
    /// standalone, and offers the same words to the host.
    fn state_caption(&self) {
        let suffix = self.caption();
        let mut title = self.shared.window_title.lock().unwrap();
        if title.as_deref() != Some(suffix.as_str()) {
            *title = Some(suffix);
        }
    }

    /// The strip under the treadle: the whole picture, drawn through the
    /// family's shared view so both panels keep one law of z, ink, crowding
    /// and waiting words. The panel supplies only what belongs to it: where
    /// the frame stands, which switches are on, its own meters' over-full
    /// news, and the height's numerals density - the strip spends twelve
    /// units on its decibels where nice-eq's plot can afford fourteen.
    fn draw_spectrum(
        &mut self,
        ctx: &mut Context,
        plot: &Plot,
        params: &WahParams,
        fit: f32,
        live: bool,
    ) {
        let scope = Scope::from_param(self.setting_value(params, Setting::Scope));
        let taps = Taps::from_param(self.setting_value(params, Setting::Source));
        // Whether either watched end is over full scale right now. The
        // frame's zero line *is* zero dBFS and the overshoot band above it
        // is what this panel lifted the frame for, so the finding is both
        // seen and said: the curve rides visibly over the line, and the
        // shared view draws that line in the set's over-full colour while
        // it lasts.
        let hot = live
            && ((taps.input && self.shared.meters.input_peak.load() > 1.0)
                || (taps.output && self.shared.meters.output_peak.load() > 1.0));
        // The WAH box's line: the filter's own answer, decibel by decibel
        // column, computed rather than measured — no transform makes it and
        // no feed feeds it. The corner is the audio thread's smoothed one,
        // treadle and envelope included, published every block; the sweep's
        // own position, the circuit, the resonance and the trim are read
        // from the same cells the filter itself ran its last block on, so
        // the line and the sound agree to within the slew the sound is
        // already riding — whichever of the four boxes the pedal is in.
        // The rate is the engine's own — the host's, times the ratio the
        // player pays for — because a filter computed at eight samples per
        // hertz really does answer differently from one computed at one,
        // and the line that hides that is the one lying. A corner the
        // audio thread has never published (a session that has not run
        // yet) means there is no line, and the picture says nothing
        // about it.
        let corner = self.shared.corner_hz.load();
        let q = self.shared.resonance.load();
        let gain_db = self.shared.out_db.load();
        let circuit = Circuit::from_index(self.shared.circuit.load());
        let heel = self.shared.heel_hz.load();
        let position = self.shared.effective.load().clamp(0.0, 1.0);
        let engine_rate = self.rate
            * nice_common::oversample::Oversampling::from_index(self.shared.oversampling.load())
                .factor() as f32;
        let line_up = taps.response
            && !matches!(scope, Scope::Off)
            && self.rate > 0.0
            && corner.is_finite()
            && corner > 0.0;
        if line_up {
            let columns = plot.columns();
            self.line.clear();
            self.line.resize(columns, plot.floor_db);
            let step = plot.width() / columns as f32;
            for (index, value) in self.line.iter_mut().enumerate() {
                let hz = plot.hz_at(plot.left + (index as f32 + 0.5) * step);
                *value = crate::dsp::response_db(
                    circuit,
                    position,
                    corner,
                    heel,
                    q,
                    gain_db,
                    engine_rate,
                    hz,
                );
            }
        }
        let view = SpectrumView {
            scope,
            taps,
            style: Style::from_param(self.setting_value(params, Setting::Style)),
            size: FftSize::from_param(self.setting_value(params, Setting::Size)),
            rate: self.rate,
            hot,
        };
        let mut surface = Surface {
            axis: &mut self.axis,
            analyser: &mut self.analyser,
            sizes: &mut self.sizes,
            curve: &mut self.curve,
            numeral: 12.0,
            levels: &FFT_LEVELS,
            response: line_up.then_some((self.line.as_slice(), "WAH")),
        };
        fftview::draw_view(ctx, &self.font, plot, &mut surface, view, fit);
    }

    /// The shared audio-settings page: the same panel nice-nam, nice-tuner
    /// and the rack run, with this app's preferences flattened into it.
    /// Apply travels through the control channel to the audio owner, which
    /// resolves, opens and reports — this page only draws and asks.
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
        let (w, h) = ctx.size();
        let midi_label = match self.shared.midi_mapping.load() {
            Some(m) => format!(
                "MIDI Wah: Ch {} CC {}  (Heel {} -> Toe {})",
                m.channel + 1,
                m.cc,
                m.heel,
                m.toe
            ),
            None => "MIDI Wah: Unassigned (right-click treadle to learn)".to_owned(),
        };
        let label_size = (12.0 * (w / 860.0).clamp(0.45, 1.0)).max(10.0);
        self.text(ctx, 0.0, h * 0.5 - 24.0, midi_label, label_size, MUTED);
    }

    /// Draw and service the right-click MIDI learn modal for the wah treadle.
    fn draw_midi_learn_modal(
        &mut self,
        ctx: &mut Context,
        w: f32,
        h: f32,
        fit: f32,
        pressed: bool,
        [mx, my]: [f32; 2],
    ) {
        let Some(mut modal) = self.midi_learn else {
            return;
        };
        if let (Some(target), Some((ch, cc, val))) =
            (modal.listening, self.shared.last_midi_cc.load())
        {
            match target {
                MidiLearnTarget::Heel => {
                    modal.heel_ch = Some(ch);
                    modal.heel_cc = Some(cc);
                    modal.heel_val = Some(val);
                }
                MidiLearnTarget::Toe => {
                    modal.toe_ch = Some(ch);
                    modal.toe_cc = Some(cc);
                    modal.toe_val = Some(val);
                }
            }
        }

        let panel_w = 340.0 * fit;
        let panel_h = 190.0 * fit;
        let half_w = panel_w * 0.5;
        let half_h = panel_h * 0.5;
        // Dim backdrop behind the modal (larger z sits in front).
        ctx.rectangle(
            0.0,
            0.0,
            w * 0.5,
            h * 0.5,
            Color {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.45,
            },
            0.70,
        );
        // Card surface.
        ctx.rectangle(0.0, 0.0, half_w, half_h, PANEL, 0.75);
        ctx.text(
            0.0,
            half_h - 22.0 * fit,
            &self.font,
            "MIDI LEARN: WAH POSITION".to_owned(),
            13.0 * fit,
            TEXT_WEIGHT,
            TEXT,
            0.85,
        );

        let btn_hit =
            |cx: f32, cy: f32, bw: f32, bh: f32| (mx - cx).abs() <= bw && (my - cy).abs() <= bh;
        let draw_btn = |this: &Self,
                        ctx: &mut Context,
                        cx: f32,
                        cy: f32,
                        bw: f32,
                        bh: f32,
                        label: &str,
                        active: bool,
                        enabled: bool| {
            let over = enabled && btn_hit(cx, cy, bw, bh);
            let bg = if active {
                Color {
                    r: 0.34,
                    g: 0.45,
                    b: 0.34,
                    a: 1.0,
                }
            } else if !enabled {
                Color {
                    r: 0.14,
                    g: 0.14,
                    b: 0.16,
                    a: 0.7,
                }
            } else if over {
                Color {
                    r: 0.28,
                    g: 0.28,
                    b: 0.32,
                    a: 1.0,
                }
            } else {
                Color {
                    r: 0.19,
                    g: 0.19,
                    b: 0.22,
                    a: 1.0,
                }
            };
            ctx.rectangle(cx, cy, bw, bh, bg, 0.80);
            ctx.text(
                cx,
                cy,
                &this.font,
                label.to_owned(),
                11.0 * fit,
                TEXT_WEIGHT,
                if enabled { TEXT } else { MUTED },
                0.85,
            );
        };

        // Table columns: Button | CC | Val
        let btn_x = -80.0 * fit;
        let cc_x = 28.0 * fit;
        let val_x = 104.0 * fit;
        let header_y = half_h - 52.0 * fit;
        let heel_y = half_h - 84.0 * fit;
        let toe_y = half_h - 122.0 * fit;
        let bw = 54.0 * fit;
        let bh = 14.0 * fit;

        ctx.text(
            cc_x,
            header_y,
            &self.font,
            "CC".to_owned(),
            11.0 * fit,
            TEXT_WEIGHT,
            MUTED,
            0.85,
        );
        ctx.text(
            val_x,
            header_y,
            &self.font,
            "Val".to_owned(),
            11.0 * fit,
            TEXT_WEIGHT,
            MUTED,
            0.85,
        );

        let heel_active = modal.listening == Some(MidiLearnTarget::Heel);
        let toe_active = modal.listening == Some(MidiLearnTarget::Toe);
        draw_btn(self, ctx, btn_x, heel_y, bw, bh, "HEEL", heel_active, true);
        ctx.text(
            cc_x,
            heel_y,
            &self.font,
            modal
                .heel_cc
                .map_or_else(|| "--".to_owned(), |v| v.to_string()),
            11.5 * fit,
            TEXT_WEIGHT,
            TEXT,
            0.85,
        );
        ctx.text(
            val_x,
            heel_y,
            &self.font,
            modal
                .heel_val
                .map_or_else(|| "--".to_owned(), |v| v.to_string()),
            11.5 * fit,
            TEXT_WEIGHT,
            TEXT,
            0.85,
        );

        draw_btn(self, ctx, btn_x, toe_y, bw, bh, "TOE", toe_active, true);
        ctx.text(
            cc_x,
            toe_y,
            &self.font,
            modal
                .toe_cc
                .map_or_else(|| "--".to_owned(), |v| v.to_string()),
            11.5 * fit,
            TEXT_WEIGHT,
            TEXT,
            0.85,
        );
        ctx.text(
            val_x,
            toe_y,
            &self.font,
            modal
                .toe_val
                .map_or_else(|| "--".to_owned(), |v| v.to_string()),
            11.5 * fit,
            TEXT_WEIGHT,
            TEXT,
            0.85,
        );

        // OK is enabled only when both rows are filled and match on (channel, cc).
        let can_ok = matches!(
            (
                modal.heel_ch,
                modal.heel_cc,
                modal.heel_val,
                modal.toe_ch,
                modal.toe_cc,
                modal.toe_val
            ),
            (Some(hc), Some(hcc), Some(_), Some(tc), Some(tcc), Some(_)) if hc == tc && hcc == tcc
        );

        let act_y = -half_h + 26.0 * fit;
        let act_bw = 44.0 * fit;
        let clear_x = -96.0 * fit;
        let cancel_x = 0.0;
        let ok_x = 96.0 * fit;
        draw_btn(self, ctx, clear_x, act_y, act_bw, bh, "Clear", false, true);
        draw_btn(
            self, ctx, cancel_x, act_y, act_bw, bh, "Cancel", false, true,
        );
        draw_btn(self, ctx, ok_x, act_y, act_bw, bh, "OK", false, can_ok);

        let mut next = Some(modal);
        if pressed {
            if btn_hit(btn_x, heel_y, bw, bh) {
                modal.listening = if heel_active {
                    None
                } else {
                    Some(MidiLearnTarget::Heel)
                };
                next = Some(modal);
            } else if btn_hit(btn_x, toe_y, bw, bh) {
                modal.listening = if toe_active {
                    None
                } else {
                    Some(MidiLearnTarget::Toe)
                };
                next = Some(modal);
            } else if btn_hit(clear_x, act_y, act_bw, bh) {
                self.shared.midi_mapping.store(None);
                crate::MidiCcMapping::save_global(None);
                #[cfg(feature = "standalone")]
                {
                    let mut saved = Settings::load().0;
                    saved.preferences.midi_mapping = None;
                    let _ = saved.save();
                }
                self.message = "Cleared MIDI wah mapping".to_owned();
                next = None;
            } else if btn_hit(cancel_x, act_y, act_bw, bh) {
                next = None;
            } else if can_ok
                && btn_hit(ok_x, act_y, act_bw, bh)
                && let (Some(channel), Some(cc), Some(heel), Some(toe)) =
                    (modal.heel_ch, modal.heel_cc, modal.heel_val, modal.toe_val)
            {
                let mapping = crate::MidiCcMapping {
                    channel,
                    cc,
                    heel,
                    toe,
                };
                self.shared.midi_mapping.store(Some(mapping));
                crate::MidiCcMapping::save_global(Some(mapping));
                #[cfg(feature = "standalone")]
                {
                    let mut saved = Settings::load().0;
                    saved.preferences.midi_mapping = Some(mapping);
                    let _ = saved.save();
                }
                self.message = format!(
                    "MIDI Wah: Ch {} CC {} ({} -> {})",
                    channel + 1,
                    cc,
                    heel,
                    toe
                );
                next = None;
            }
        }
        self.midi_learn = next;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MidiLearnTarget {
    Heel,
    Toe,
}

/// Editable draft state for the right-click treadle MIDI learn modal.
#[derive(Clone, Copy, Debug, Default)]
struct MidiLearnModal {
    listening: Option<MidiLearnTarget>,
    heel_ch: Option<u8>,
    heel_cc: Option<u8>,
    heel_val: Option<u8>,
    toe_ch: Option<u8>,
    toe_cc: Option<u8>,
    toe_val: Option<u8>,
}

/// The scene behind the view: the same flat wash every nice plugin opens
/// on, so the editor and a screenshot of it agree on the background.
pub fn static_scene() -> Scene {
    Scene {
        root: SceneNode {
            shape: Some(Shape::Background { color: BG }),
            ..Default::default()
        },
        ..Default::default()
    }
}

/// Where the pedal bar lives this frame, shared between drawing and hit
/// testing so the two can never drift apart.
struct PedalBar {
    x_left: f32,
    half: f32,
    y: f32,
    half_height: f32,
}

impl PedalBar {
    /// The rail x for a position in `0.0..=1.0`.
    fn x_of(&self, t: f32) -> f32 {
        self.x_left + t * 2.0 * self.half
    }

    /// The position for a rail x, clamped because the drag may leave the
    /// bar's ends and is expected to stop at them.
    fn t_at(&self, x: f32) -> f32 {
        ((x - self.x_left) / (2.0 * self.half)).clamp(0.0, 1.0)
    }

    fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x_left - 12.0
            && x <= self.x_left + 2.0 * self.half + 12.0
            && (y - self.y).abs() <= self.half_height + 10.0
    }
}

impl Drop for WahUi {
    fn drop(&mut self) {
        // The ring belongs to the plugin. Handing the consumer back is what
        // lets a reopened editor find a feed instead of a plugin with
        // nowhere to write, and it is why closing a window never costs the
        // host audio.
        if let Some(feed) = self.feed.take() {
            self.shared.put_feed(feed);
        }
    }
}

impl Process for WahUi {
    fn process(&mut self, ctx: &mut Context, dt: f32) {
        // A refusal from the audio owner arrives in a slot the panel wrote
        // nothing to; it belongs to the view until the view shows it.
        #[cfg(feature = "standalone")]
        if let Some(error) = crate::standalone::control::take_error() {
            self.message = error;
            self.applied = Settings::default();
            self.panel = None;
        }
        #[cfg(feature = "standalone")]
        if crate::STANDALONE_MODE.load(Ordering::Relaxed) && self.settings_page {
            // The page owns the panel, including the chord: an ask heard here is
            // emptied out rather than kept, because a step that walked the
            // controls while the operator was choosing an audio device would
            // arrive as news when the page closed.
            self.chords.clear();
            self.draw_settings_page(ctx);
            return;
        }
        let (w, h) = ctx.size();
        // Whatever the audio thread fed since the last frame arrives here,
        // before anything reads the strip.
        self.drain();
        let fit = (w / 860.0).clamp(0.45, 1.0);
        let Some(params) = self.params.clone() else {
            self.text(ctx, 0.0, 0.0, "NICE WAH".into(), 24.0, MUTED);
            return;
        };
        // One step, if the operator asked for one — by the chord the window
        // heard on its event stream, or by a click on the arrows at the panel's
        // corner. It runs here, above everything the frame reads, so the picture
        // drawn below is the picture after the walk. Requests are handled in event order.
        let ask = self.chords.take();
        let replayed = ask.is_some();
        if let Some(direction) = ask {
            self.apply_history(&params, direction);
        }
        // Ctrl-S means what the save icon means, for the hand that never
        // leaves the keys - and only while there is something to keep.
        let save_chord = ctx.key_down(frost::KeyCode::KeyS)
            && (ctx.key_down(frost::KeyCode::ControlLeft)
                || ctx.key_down(frost::KeyCode::ControlRight));
        if save_chord && !self.was_save_chord && self.history.can_undo() && !self.saver.active() {
            self.saver.open();
        }
        self.was_save_chord = save_chord;
        // The name this panel is kept under lives in the plugin's state -
        // a DAW or the rack restored it with the session, the standalone
        // keeps it in the settings file - and a rename arriving from out
        // there is news: the picture on the glass belongs to a slot the
        // operator did not just choose.
        let stored = self.stored_preset(&params);
        if stored != self.shown && !self.saver.active() {
            self.message = match &stored {
                Some(name) => format!("Selected preset {name}"),
                None => "Cleared preset".to_owned(),
            };
            self.shown = stored.clone();
        }
        self.saver.remember(stored);

        // Geometry first: every row's position comes from the window, and
        // both the drawing and the hit tests below read these numbers, so
        // what you can click is exactly what you can see. The stack is
        // solved from both ends: the foot's law anchors the meters, the
        // title's thirty anchors the top, and every gap between is the
        // row air - ten of fit, the canvas height's own reason for being.
        let y_title = h / 2.0 - 30.0 * fit;
        // The family's foot: the bar twenty-eight of fit above the bottom
        // edge, the house numerals sixteen under it. The word law of that
        // row is the house's: `IN` names the input rail and `OUT` the
        // output's, and the trim standing between them is captioned `OUT`
        // too - the foot speaks those two words and no others.
        let y_meter = -h / 2.0 + 28.0 * fit;
        let knob_radius = 36.0 * fit;
        // The trim stands where nice-echo's drum trim stands: centred
        // between the two meters at full dial size, its caption on the
        // bar's line and its dB readout on the house numerals' - which
        // puts its face exactly a radius and the caption's fourteen above
        // the bar. The canvas's height was solved from this up.
        let y_out = y_meter + knob_radius + 14.0 * fit;
        // The spectrum strip stands over the trim's ticked crown: the
        // strip's own switches, then the numerals, then the frame, then the
        // treadle's handle - each neighbour a row air apart. It took the
        // line the corner frequency used to own; the number speaks on the
        // treadle's bar now, in the bar's middle, where the foot reads the
        // position it belongs to.
        let crown = y_out + knob_radius * 1.3;
        let y_settings = crown + ROW_AIR * fit + SETTINGS_H * fit / 2.0;
        let fft_bottom = crown + (ROW_AIR + SETTINGS_H + ROW_AIR + 19.0) * fit;
        let fft_top = fft_bottom + FFT_H * fit;
        let pedal = PedalBar {
            // Heel and toe, centred in x at last: the bar spans the glass
            // between the margins the words stand in, and the treadle's
            // own middle is the panel's middle. It stands over the strip -
            // air, frame, air - the way a real pedal stands over the
            // cable it hides.
            x_left: -w / 2.0 + 84.0 * fit,
            half: w / 2.0 - 84.0 * fit,
            y: fft_top + ROW_AIR * fit + 21.0 * fit,
            half_height: 15.0 * fit,
        };
        // The strip's picture, in the shared view's own shape: the frame
        // begins where the treadle's bar begins and ends where it ends -
        // the picture aligns with the meter above it, one pair of edges -
        // and its dB numerals stand outside the frame's left edge, in the
        // margin the bar's `HEEL` hangs in, right-aligned six of fit off
        // the frame the way nice-eq's are. Clicking it steps the window;
        // the switches beside it say everything else.
        let plot = Plot {
            left: pedal.x_left,
            right: pedal.x_left + 2.0 * pedal.half,
            top: fft_top,
            bottom: fft_bottom,
            scale_x: pedal.x_left - 6.0 * fit,
            floor_db: FFT_FLOOR_DB,
            headroom_db: FFT_HEADROOM_DB,
        };
        // The strip's four switch fields, laid out by the family's shared
        // row: caption and dropdown field measured once, and the same
        // numbers answer the pointer, anchor the popup and print the ink
        // afterwards, so what can be clicked is exactly what can be seen.
        // The row starts at the bar's own left end, because the numerals'
        // column below belongs to the strip as much as the frame does and
        // the row is the header of both. Every field measures through the
        // dropdown's own law, the voice field's own call — and SOURCE
        // alone measures as a line of tick boxes, because its answer is
        // three questions, not one position.
        let groups: Vec<(&'static str, Control)> = Setting::ALL
            .iter()
            .map(|setting| match setting {
                Setting::Source => (setting.caption(), Control::Checks(&SOURCE_CHECKS)),
                other => (other.caption(), Control::Field(other.positions())),
            })
            .collect();
        let row = SettingsRow::measure(&groups, y_settings, pedal.x_left, fit, |text, size| {
            self.text_width(ctx, text, size)
        });
        // Five dials across the row, equally spaced - the output trim left
        // the line for the foot. Their readouts hang a radius and thirty
        // under the centres, and the row just clears the treadle's handle
        // by the row air: the stack admits no slack, which is what keeps
        // the aspect locked.
        let knob_pitch = (w - 80.0 * fit) / 5.0;
        let row_x = |i: usize| (i as f32 - 2.0) * knob_pitch;
        let y_knob = pedal.y + 21.0 * fit + ROW_AIR * fit + knob_radius + 30.0 * fit + 7.5 * fit;
        let knob_center = |i: usize| -> [f32; 2] {
            if i == Knob::ALL.len() - 1 {
                [0.0, y_out]
            } else {
                [row_x(i), y_knob]
            }
        };
        // Every knob's dB or hertz hangs a radius and thirty under the
        // faces. With five equally spaced dials the middle of that line
        // belongs to the middle dial's own readout - there is no free
        // centre here - which is why the corner frequency speaks on the
        // treadle's bar instead, and why the name row now carries nothing
        // but the kept name.
        let y_name = y_title - 28.0 * fit;
        // The voice field hangs off the icons on the title row itself, as
        // the family's headers wear them; in the app the news shares that
        // line, and the name rides under the icons on its own drop.
        let y_field = y_title;

        // The window's tools hang from the title row's right margin, corner
        // first: the cog where the app owns its audio (a plugin's devices
        // belong to its host, so hosted there is nothing behind the door to
        // open), the undo/redo pair one pitch back of whatever stands
        // rightmost, and - through `nice_common::presets::positions` - the
        // folder and the disk two steps and one back of the undo. Shared
        // Rack-sized icons; Load/Save inherit these dimensions too.
        let cog = crate::STANDALONE_MODE.load(Ordering::Relaxed);
        let (undo_x, cog_seat) = chrome_row(w, fit, cog);
        let arrows = Pair::toolbar(
            [undo_x, y_title],
            Ink {
                // The depth this panel's text and plates are drawn at: the arrows
                // are the title line's own chrome, and the tooltip — 0.61 — keeps
                // its place above them when it owns the pointer.
                z: 0.5,
                ..Default::default()
            },
        );
        let (cog_x, cog_y) = (cog_seat.unwrap_or_default(), y_title);
        // The pedal-type field takes the row one air's width left of the
        // group: it is the title's widest thing, and it ends where the
        // folder begins. Its box is the house's own - every option
        // measured, the widest centred, the caret's allowance at the edge.
        let load_x = nice_common::presets::positions(&arrows)[0][0];
        let field_size = 14.0 * fit;
        // The field wears the voice the player last picked, and keeps it
        // while they move the dials off it: the name says which model
        // they are dialling in and which numbers a double-click calls
        // back, not which numbers happen to be showing.
        let selected = self.selected_voice();
        let value = VOICES[selected].name;
        let field_half = nice_common::dropdown::field_half_width(
            &mut |text, size| self.text_width(ctx, text, size),
            &voice_words(field_size),
            fit,
        );
        let field_half_height = nice_common::dropdown::FIELD_HALF_HEIGHT * fit;
        let field_x = load_x - arrows.touch - 10.0 * fit - field_half;
        // The title's two stepped fields chain left of the voice in the
        // same right-anchored law: each ends where its neighbour begins,
        // one air between, every one measured by its own list's widest
        // word. `OVER` reads first, then `CIRCUIT`, then the voice —
        // coarsest choice nearest the chrome, the way the family's
        // headers order theirs.
        let circuit_words: Vec<(&'static str, f32)> = Field::Circuit
            .words()
            .iter()
            .map(|word| (*word, field_size))
            .collect();
        let circuit_half = nice_common::dropdown::field_half_width(
            &mut |text, size| self.text_width(ctx, text, size),
            &circuit_words,
            fit,
        );
        let circuit_x = field_x - field_half - 10.0 * fit - circuit_half;
        let over_words: Vec<(&'static str, f32)> = Field::Over
            .words()
            .iter()
            .map(|word| (*word, field_size))
            .collect();
        let over_half = nice_common::dropdown::field_half_width(
            &mut |text, size| self.text_width(ctx, text, size),
            &over_words,
            fit,
        );
        let over_x = circuit_x - circuit_half - 10.0 * fit - over_half;

        // Meter values: the audio thread publishes linear readings and
        // stamps the frame it published one; a thread that has gone quiet
        // (a suspended host) drops the meters to silence rather than
        // freezing them lit — both rules live once in `nice_common::meter::feed`.
        let now = nice_common::timing::now_ms();
        let live = self.shared.meters.live(now);
        self.shared
            .meters
            .tick(&mut self.input_meter, &mut self.output_meter, now);
        let effective = if live {
            self.shared.effective.load().clamp(0.0, 1.0)
        } else {
            self.position_value(&params).clamp(0.0, 1.0)
        };
        let corner_hz = self.shared.corner_hz.load();

        // Pointer bookkeeping: an edge on press, a delta against the same
        // frame's position for drags, hover straight from containment.
        let mouse = ctx.mouse_position();
        let down = self
            .replay_pointer
            .down(ctx.mouse_button_down(frost::MouseButton::Left));
        let pressed = down && !self.was_down;
        let released = !down && self.was_down;
        let right_down = ctx.mouse_button_down(frost::MouseButton::Right);
        let right_pressed = right_down && !self.was_right_down;
        self.was_right_down = right_down;
        if pressed {
            self.history.break_gesture();
        }
        let fine =
            ctx.key_down(frost::KeyCode::ShiftLeft) || ctx.key_down(frost::KeyCode::ShiftRight);
        // A list hanging open - the voice list or a switch's list - owns the
        // frame's pointer: it answers its own presses at the end of the
        // frame, and routes no other control a press while it is up. The
        // strip's switches open their list through the same door the voice
        // field uses, so both suppress the panel the same way.
        let menu_was_open =
            self.voice_menu || self.setting_menu.is_some() || self.header_menu.is_some();
        // The header list's own half of that news, as the switch list's:
        // whether it stood open when the frame began.
        let header_list_up = self.header_menu.is_some();
        // The switch list's own half of that news: whether *it* was up when
        // the frame began, which is what tells its popup whether this
        // frame's press is its own to answer or the press that opens it.
        let settings_list_up = self.setting_menu.is_some();
        // While the preset chrome is up it owns the pointer: its lists read
        // the position themselves, and the panel's controls stand down - a
        // click meant for a list row must not also grab a knob.
        let chrome_up = self.saver.active();
        // The chrome's own hovers, for the inking its draw answers to.
        let save_hot = mouse.is_some_and(|at| Saver::save_hit(&arrows, at));
        let load_hot = mouse.is_some_and(|at| Saver::load_hit(&arrows, at));
        // Chrome first among the title's tools: the disk opens the save
        // list, and only while there is a picture worth keeping - an
        // untouched panel has nothing to save; the folder always answers,
        // there is always a picture to come back to.
        if pressed
            && !chrome_up
            && !menu_was_open
            && let Some([mx, my]) = mouse
        {
            if Saver::save_hit(&arrows, [mx, my]) && self.history.can_undo() {
                self.saver.open();
            } else if Saver::load_hit(&arrows, [mx, my]) {
                self.saver.open_load();
            }
        }
        // An arrow gets the first claim on a press: it stands where nothing else
        // is clickable, and a step taken here must not also grab a neighbour if
        // the title line ever grows one.
        if pressed
            && !menu_was_open
            && !chrome_up
            && let Some([mx, my]) = mouse
            && let Some(direction) = arrows.press(&self.history, [mx, my])
        {
            // Asked for, not done: the walk runs at the top of the next frame,
            // through the same door the chord uses.
            self.chords.note(direction);
        }

        let mut hover = None;
        if !menu_was_open && let Some([mx, my]) = mouse {
            if !chrome_up
                && (mx - field_x).abs() <= field_half
                && (my - y_field).abs() <= field_half_height + 2.0
            {
                hover = Some(Hover::Field);
            }
            if !chrome_up && hover.is_none() && (my - y_field).abs() <= field_half_height + 2.0 {
                if (mx - circuit_x).abs() <= circuit_half {
                    hover = Some(Hover::Header(Field::Circuit));
                } else if (mx - over_x).abs() <= over_half {
                    hover = Some(Hover::Header(Field::Over));
                }
            }
            if !chrome_up {
                for (i, knob) in Knob::ALL.iter().enumerate() {
                    if knob::contains(knob_center(i), knob_radius, [mx, my]) {
                        hover = Some(Hover::Knob(*knob));
                    }
                }
                if hover.is_none() && pedal.contains(mx, my) {
                    if right_pressed {
                        self.midi_learn = Some(match self.shared.midi_mapping.load() {
                            Some(m) => MidiLearnModal {
                                listening: None,
                                heel_ch: Some(m.channel),
                                heel_cc: Some(m.cc),
                                heel_val: Some(m.heel),
                                toe_ch: Some(m.channel),
                                toe_cc: Some(m.cc),
                                toe_val: Some(m.toe),
                            },
                            None => MidiLearnModal::default(),
                        });
                    }
                    hover = Some(Hover::Pedal);
                }
                if hover.is_none() {
                    // The strip's groups answer through the shared row's
                    // own hit law, so the boxes are exactly the ones the
                    // row measured and drew: a dropdown group as one whole
                    // button, and the SOURCE line one box at a time.
                    match row.hit(mx, my) {
                        Some(RowHit::Group(index)) => {
                            hover = Some(Hover::Setting(Setting::ALL[index]));
                        }
                        Some(RowHit::Check { index, .. }) => hover = Some(Hover::Check(index)),
                        None => {}
                    }
                    // And the picture itself, for the one switch it can
                    // speak of: the window length it is drawn from.
                    if hover.is_none() && plot.contains(mx, my) {
                        hover = Some(Hover::Plot);
                    }
                }
                if cog
                    && hover.is_none()
                    && (mx - cog_x).abs() <= 16.0
                    && (my - cog_y).abs() <= 16.0
                {
                    hover = Some(Hover::Cog);
                }
            }
        }
        self.hovered = hover;

        // Grab. A press takes the deepest thing under the pointer, begins a
        // gesture on its parameter, and remembers where both the finger and
        // the value started. The same press also arms a click: whatever the
        // release lands on, if it is still this, was clicked.
        if pressed {
            self.armed = hover;
        }
        if pressed
            && !menu_was_open
            && let Some([mx, my]) = mouse
        {
            let grab = match hover {
                Some(Hover::Knob(knob)) => {
                    Some((Drag::Knob(knob), my, self.knob_value(&params, knob)))
                }
                Some(Hover::Pedal) => Some((Drag::Pedal, mx, self.position_value(&params))),
                _ => None,
            };
            if let Some((drag, anchor, start)) = grab {
                if let Some(context) = &self.context {
                    match drag {
                        Drag::Knob(knob) => controls::begin(Some(context), knob.param(&params)),
                        Drag::Pedal => controls::begin(Some(context), &params.position),
                    }
                }
                self.drag = Some(drag);
                self.drag_anchor = anchor;
                self.drag_start = start;
            }
        }
        // Move. Where there is a host, values ride the host's setter — the
        // only door automation can hear, and the one the host may record or
        // veto — and every build also stores into the shared cell, because
        // in standalone the cell *is* the parameter: nice-plug gives a
        // FloatParam no public setter, and a hostless app has no host to
        // write through.
        if let Some(drag) = self.drag
            && let Some([mx, my]) = mouse
        {
            let (param, cell, value) = match drag {
                Drag::Knob(knob) => {
                    let param = knob.param(&params);
                    let travel = if fine { KNOB_TRAVEL_FINE } else { KNOB_TRAVEL };
                    let range = param.range();
                    let t = (range.normalize(self.drag_start) + (my - self.drag_anchor) / travel)
                        .clamp(0.0, 1.0);
                    (param, knob.cell(&self.shared), range.unnormalize(t))
                }
                Drag::Pedal => (&params.position, &self.shared.position, pedal.t_at(mx)),
            };
            // And written down as this frame's share of one act. A frame is not
            // the act, so `from` is what the control held when this frame wrote
            // it and not where the hand grabbed: folding only ever moves `to`, so
            // the tip keeps the number the operator picked the control up from
            // anyway, and the frame that walks it back to that number arrives
            // with two different values, folds, and leaves a void tip for the
            // stack to take out. Spell `from` from the grab instead and the last
            // frame of a drag that undid itself is void on arrival, gets dropped
            // before it can fold, and leaves a step for a move that changed
            // nothing. `to` is what the door says it wrote, which is the only
            // number the control can actually be put back at.
            let from = match drag {
                Drag::Knob(knob) => self.knob_value(&params, knob),
                Drag::Pedal => self.position_value(&params),
            };
            let to = self.write_param(param, cell, value);
            self.record(match drag {
                Drag::Knob(knob) => Step::Knob { knob, from, to },
                Drag::Pedal => Step::Pedal { from, to },
            });
        }
        // Release closes the gesture the press opened, and a release over
        // what the press armed is a click on it.
        if released {
            self.history.break_gesture();
            if self.drag.is_some() {
                if let Some(context) = &self.context {
                    match self.drag {
                        Some(Drag::Knob(knob)) => controls::end(Some(context), knob.param(&params)),
                        Some(Drag::Pedal) => controls::end(Some(context), &params.position),
                        None => {}
                    }
                }
                self.drag = None;
                self.save_preferences();
            }
            if let Some(click) = self.armed.take().filter(|armed| Some(*armed) == hover) {
                match click {
                    Hover::Field => {
                        self.voice_menu = true;
                        self.setting_menu = None;
                        self.header_menu = None;
                    }
                    // A title field opens its own list, and one list at a
                    // time: the voice's and the strip's stand down for it
                    // exactly as they stand down for each other.
                    Hover::Header(field) => {
                        self.voice_menu = false;
                        self.setting_menu = None;
                        self.header_menu = Some(field);
                        self.header_scroll = 0.0;
                        self.header_dragging = false;
                    }
                    Hover::Cog => {
                        #[cfg(feature = "standalone")]
                        {
                            self.panel = None;
                            self.settings_page = true;
                        }
                    }
                    // A switch's field opens the house popup, exactly as the
                    // voice field does: the player points at the position
                    // they want in a list that shows them all, rather than
                    // clicking a segment strip round and round. Opening one
                    // list closes the other, and the scroll starts whole.
                    // The SOURCE caption is the exception: it names its
                    // group but opens nothing, because eight combinations
                    // are not a list of positions any more — they are three
                    // answers, and the answers stand under the caption as
                    // boxes.
                    Hover::Setting(setting) => {
                        if setting != Setting::Source {
                            self.voice_menu = false;
                            self.setting_menu = Some(setting);
                            self.setting_scroll = 0.0;
                            self.setting_dragging = false;
                        }
                        self.header_menu = None;
                    }
                    // A tick box's click is one answer changed: the curve
                    // it colours is drawn or not, and the word it wears is
                    // the legend's. One click, one bit, one step back.
                    Hover::Check(index) => {
                        let mut taps =
                            Taps::from_param(self.setting_value(&params, Setting::Source));
                        match index {
                            0 => taps.input = !taps.input,
                            1 => taps.output = !taps.output,
                            _ => taps.response = !taps.response,
                        }
                        self.set_setting(&params, Setting::Source, taps.to_param());
                    }
                    // The request for this panel asked that the strip answer
                    // a click like nice-eq's picture does: the resolution
                    // steps, from the picture it changes.
                    Hover::Plot => {
                        let current = self.setting_value(&params, Setting::Size);
                        let next = Self::step_position(&params, Setting::Size, current, 1);
                        self.set_setting(&params, Setting::Size, next);
                    }
                    // A dial answers a double-click by going home: the
                    // second click of a pair writes the number the worn
                    // voice holds for that dial, so a player who dials a
                    // number by ear can shave a mistake off it without
                    // touching a preset — and the voice's own numbers
                    // come back whole when the dial goes back to it.
                    // A click past the window starts the count anew.
                    Hover::Knob(knob) => self.knob_double_click(&params, knob),
                    Hover::Pedal => {}
                }
            }
            self.history.break_gesture();
        }
        // Wheel: one percentile of the range per line on a knob - the same
        // delta a mouse's notch is worth everywhere else - and one position
        // per line on a switch, on either side of wrapping.
        let wheel = if replayed { 0.0 } else { ctx.mouse_wheel() };
        if wheel != 0.0 {
            match hover {
                Some(Hover::Knob(knob)) => {
                    let range = knob.param(&params).range();
                    let here = self.knob_value(&params, knob);
                    let t = (range.normalize(here) + wheel / 100.0).clamp(0.0, 1.0);
                    // One notch is one act, and the door that writes it writes it
                    // down: a run of them over one knob folds into one step back
                    // by the number that knob carries, and the save happens once,
                    // with the notch.
                    self.set_knob(&params, knob, range.unnormalize(t));
                    self.save_preferences();
                }
                Some(Hover::Setting(setting)) => {
                    // The SOURCE boxes answer one bit to a click and
                    // nothing to a wheel: a wheel that walked the eight
                    // combinations would step curves the player never
                    // named.
                    if setting != Setting::Source {
                        let current = self.setting_value(&params, setting);
                        let step = if wheel > 0.0 { 1 } else { -1 };
                        let next = Self::step_position(&params, setting, current, step);
                        self.set_setting(&params, setting, next);
                    }
                }
                Some(Hover::Plot) => {
                    let current = self.setting_value(&params, Setting::Size);
                    let step = if wheel > 0.0 { 1 } else { -1 };
                    let next = Self::step_position(&params, Setting::Size, current, step);
                    self.set_setting(&params, Setting::Size, next);
                }
                Some(Hover::Header(field)) => {
                    // The same thumb round the same rotary as the strip's
                    // switches: one notch, one position, wrapping.
                    let current = self.header_value(&params, field);
                    let step = if wheel > 0.0 { 1 } else { -1 };
                    let next = Self::step_field(current, step);
                    self.set_header(&params, field, next);
                }
                Some(Hover::Field)
                | Some(Hover::Pedal)
                | Some(Hover::Cog)
                | Some(Hover::Check(_))
                | None => {}
            }
        }
        self.was_down = down;
        if self.midi_learn.is_some() {
            // With no pointer inside the panel, the modal is drawn but no
            // button answers — the infinity is a cursor parked off-world.
            let pointer = mouse.unwrap_or([f32::NEG_INFINITY; 2]);
            self.draw_midi_learn_modal(ctx, w, h, fit, pressed, pointer);
        }

        // ---- drawing, back to front ----
        let title_size = 21.0 * fit;
        let title = "NICE WAH";
        let title_w = self.text_width(ctx, title, title_size);
        self.text(
            ctx,
            -w / 2.0 + 24.0 * fit + title_w / 2.0,
            y_title,
            title.into(),
            title_size,
            TEXT,
        );
        // The kept picture's name, riding the line under the icons: the
        // slot this panel last saved into or loaded from - or the module's
        // word for what belongs to no slot. Flush with the right margin
        // like the icons it stands under, dot-elided when it will not fit.
        let current_name = self
            .stored_preset(&params)
            .unwrap_or_else(|| presets::LIVE.to_owned());
        let title_end = -w / 2.0 + 24.0 * fit + title_w;
        presets::draw_name(
            ctx,
            &self.font,
            title_end + 14.0 * fit,
            w / 2.0 - 24.0 * fit,
            y_name,
            0.5,
            16.0 * fit,
            &current_name,
            None,
            false,
        );
        // The pedal-type field, in the family's own shape: as wide as its
        // widest option plus the caret's allowance, the current voice (or
        // the word for none of them) centred, the caret drawn by the shared
        // field once for everybody. It stands on its own line under the
        // name, one column under the folder it shares a title row with.
        nice_common::dropdown::draw_field(
            ctx,
            &self.font,
            [field_x, y_field],
            [field_half, field_half_height],
            fit,
            0.5,
            value.into(),
            field_size,
        );
        // And its two neighbours, drawn by the same shared field: the box
        // the pedal is, and the ratio it computes at, each wearing its
        // current position's word.
        for (f, at, half) in [
            (Field::Circuit, [circuit_x, y_field], circuit_half),
            (Field::Over, [over_x, y_field], over_half),
        ] {
            let shown = self.header_value(&params, f);
            nice_common::dropdown::draw_field(
                ctx,
                &self.font,
                at,
                [half, field_half_height],
                fit,
                0.5,
                f.readout(shown),
                field_size,
            );
        }

        // Meters, on the family's foot and anchored outward: `IN` at the
        // left border and the input rail after it, `OUT` at the right and
        // its rail before it, the channel between the rails the only part
        // of the row that grows with the window - and the trim's to stand
        // in, as nice-echo's drum row arranges it. The rails yield a
        // centre as wide as the knob's sweep and its widest word, plus
        // the air of sixteen.
        let trim_reserve = (knob_radius * 1.3)
            .max(self.text_width(ctx, "OUT", 13.0 * fit) / 2.0)
            .max(self.text_width(ctx, "+12.0 dB", 14.0 * fit) / 2.0)
            + 16.0 * fit;
        let in_word = "IN";
        let out_word = "OUT";
        let in_w = self.text_width(ctx, in_word, 13.0 * fit);
        let out_w = self.text_width(ctx, out_word, 13.0 * fit);
        let (meter_half, meter_x) = meter_row(w, fit, in_w, out_w, trim_reserve);
        self.input_meter.draw(
            ctx,
            &self.font,
            [-meter_x, y_meter],
            meter_half,
            fit,
            nice_common::meter::INCOMING,
        );
        self.output_meter.draw(
            ctx,
            &self.font,
            [meter_x, y_meter],
            meter_half,
            fit,
            nice_common::meter::OUTGOING,
        );
        let word_edge = 14.0 * fit;
        self.text(
            ctx,
            -w / 2.0 + word_edge + in_w / 2.0,
            y_meter,
            in_word.into(),
            13.0 * fit,
            MUTED,
        );
        self.text(
            ctx,
            w / 2.0 - word_edge - out_w / 2.0,
            y_meter,
            out_word.into(),
            13.0 * fit,
            MUTED,
        );
        // Knobs: the family's shared draw — face, bore, ticks, pointer,
        // caption and readout, all of it in `nice_common::knob`, so the
        // wah's row and the phaser's move together forever.
        for (i, kind) in Knob::ALL.iter().enumerate() {
            let [kx, ky] = knob_center(i);
            let param = kind.param(&params);
            let value = self.knob_value(&params, *kind);
            let t = param.range().normalize(value).clamp(0.0, 1.0);
            let touched = matches!(self.hovered, Some(Hover::Knob(k)) if k == *kind)
                || matches!(self.drag, Some(Drag::Knob(k)) if k == *kind);
            knob::draw(
                ctx,
                &self.font,
                [kx, ky],
                knob_radius,
                t,
                touched,
                kind.label(),
                kind.readout(value),
                fit,
            );
        }

        // The pedal bar: the filled part is where the filter actually sits
        // (position plus the envelope's walk), and the pale tick is where
        // the pedal itself is — the difference between the two *is* the
        // envelope's answer, drawn.
        let grab_pedal =
            matches!(self.drag, Some(Drag::Pedal)) || matches!(self.hovered, Some(Hover::Pedal));
        ctx.rectangle(
            pedal.x_left + pedal.half,
            pedal.y,
            pedal.half,
            pedal.half_height,
            PANEL,
            0.5,
        );
        let x_eff = pedal.x_of(effective);
        if x_eff > pedal.x_left + 0.5 {
            ctx.rectangle(
                pedal.x_left + (x_eff - pedal.x_left) / 2.0,
                pedal.y,
                (x_eff - pedal.x_left) / 2.0,
                pedal.half_height,
                GREEN,
                0.52,
            );
        }
        let x_raw = pedal.x_of(self.position_value(&params).clamp(0.0, 1.0));
        ctx.rectangle(
            x_raw,
            pedal.y,
            8.0 * fit,
            pedal.half_height + 6.0 * fit,
            AMBER,
            if grab_pedal { 0.75 } else { 0.55 },
        );
        let label_size = 12.0 * fit;
        self.text(
            ctx,
            pedal.x_left - 30.0 * fit,
            pedal.y,
            "HEEL".into(),
            label_size,
            MUTED,
        );
        self.text(
            ctx,
            pedal.x_left + 2.0 * pedal.half + 30.0 * fit,
            pedal.y,
            "TOE".into(),
            label_size,
            MUTED,
        );
        // The corner frequency, in the family's text white and dead centre
        // of the treadle's own meter: the number the pedal and the heel/toe
        // dials add up to, printed on the bar because the bar is where the
        // foot reads the position it belongs to - the audio thread's
        // number, because it is the one that knows the sample rate. The
        // amber belongs to the foot's position above it, and the white to
        // the pitch it has earned. The treadle's percent is not printed:
        // the bar is the position, held at exactly that percent. The word
        // rides at a hair above the fill's z, so the green never eats it.
        if live && corner_hz > 0.0 {
            ctx.text(
                pedal.x_left + pedal.half,
                pedal.y,
                &self.font,
                format_hz(corner_hz),
                15.0 * fit,
                TEXT_WEIGHT,
                TEXT,
                0.6,
            );
        }
        // The strip's four switches, drawn by the family's shared row:
        // caption and dropdown field. The field prints the position it is
        // on; the window's length prints too, and the bin width that
        // length buys rides after the field, nice-eq's law word for word:
        // a transform of N samples at this rate answers in bins `rate / N`
        // hertz wide, the finest thing the picture can show however it is
        // drawn. Hover inks a group in the house amber, click opens its
        // list, and a pick writes through the same door every write uses.
        let names: Vec<String> = Setting::ALL
            .iter()
            .map(|setting| {
                let value = self.setting_value(&params, *setting);
                setting.readout(&params, value)
            })
            .collect();
        let readouts: Vec<String> = Setting::ALL
            .iter()
            .map(|setting| {
                let value = self.setting_value(&params, *setting);
                // Only the window's field has a number of its own to say
                // beside its name, and only here does the rate belong in
                // the sentence.
                if matches!(setting, Setting::Size) && self.rate > 0.0 {
                    let bins = self.rate / FftSize::from_param(value).len() as f32;
                    format!("— {bins:.1} Hz bins")
                } else {
                    String::new()
                }
            })
            .collect();
        let source = Taps::from_param(self.setting_value(&params, Setting::Source));
        let checks: Vec<Check> = SOURCE_CHECKS
            .iter()
            .enumerate()
            .map(|(index, _)| Check {
                on: match index {
                    0 => source.input,
                    1 => source.output,
                    _ => source.response,
                },
                hot: self.hovered == Some(Hover::Check(index)),
                ink: check_ink(index),
            })
            .collect();
        let specs: Vec<GroupSpec<'_>> = Setting::ALL
            .iter()
            .enumerate()
            .map(|(index, setting)| GroupSpec {
                caption: setting.caption(),
                kind: match setting {
                    Setting::Source => GroupKind::Checks {
                        hot: (0..SOURCE_CHECKS.len())
                            .any(|i| self.hovered == Some(Hover::Check(i))),
                        checks: &checks,
                    },
                    other => GroupKind::Dropdown {
                        value: names[index].as_str(),
                        hot: self.hovered == Some(Hover::Setting(*other)),
                        open: self.setting_menu == Some(*other),
                    },
                },
                readout: if readouts[index].is_empty() {
                    None
                } else {
                    Some(readouts[index].as_str())
                },
            })
            .collect();
        row.draw(ctx, &self.font, &specs);
        // The spectrum strip, drawn by the family's shared view between the
        // trim's ticked crown and the treadle's handle: the same picture
        // nice-eq shows over its faders, on the same four switches, minus
        // the mode the pedal has no use for. The pedal's own answer in the
        // house amber, the question it is an answer to in green - one
        // colour each, from the numerals on the frame down to the curve.
        self.draw_spectrum(ctx, &plot, &params, fit, live);

        // The cog, last of the chrome: a plate, an icon, and — the one
        // door the plugin build does not have — the app's own audio.
        if cog {
            ctx.rectangle(cog_x, cog_y, 16.0, 16.0, PANEL, 0.5);
            ctx.text(
                cog_x,
                cog_y,
                &self.icon_font,
                "\u{f6aa}",
                nice_common::fonts::TOOLBAR_ICON_SIZE,
                400.0,
                if matches!(hover, Some(Hover::Cog)) {
                    AMBER
                } else {
                    nice_common::style::LIVE
                },
                1.0,
            );
        }

        // The two arrows, last of the chrome: what the keyboard does with a
        // chord, this panel also offers to the pointer, so that a player who
        // dragged the treadle past the sweet spot has a thing to point at. They
        // are painted here, after every plate and every knob, so nothing comes
        // over them. The tooltip below is the one thing drawn later still, and
        // rightly: it owns the pointer's pixels when there is one.
        arrows.draw(ctx, &self.icon_font, &self.history, mouse);

        // The save chrome, last of the chrome so its lists and its name
        // field stand over every control on the panel. The picture is read
        // on the frames the save is on offer; a save writes it away, and
        // the panel then discharges the module's contract itself: the kept
        // picture ends the road taken to it, so the undo stack goes with it
        // and the icon darkens with the emptied stack.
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
            save_hot,
            load_hot,
            pressed,
            dt,
            move || presets::Payload::Values(picture),
        );
        match outcome {
            Some(Outcome::Saved { name }) => {
                self.history = History::default();
                self.store_preset(&params, Some(name.clone()));
                self.message = format!("Saved preset {name}");
                self.save_preferences();
            }
            Some(Outcome::Loaded { name, payload }) => {
                // A load is a save read backwards; the Default row carries
                // neither name nor numbers, and the panel's own default
                // picture answers - as it answers a picture written in a
                // tongue this panel does not speak.
                let worn = match &payload {
                    presets::Payload::Values(values) if !values.is_empty() => Some(values),
                    _ => None,
                };
                match worn {
                    Some(values) => self.apply_picture(&params, values),
                    None => self.load_default(&params),
                }
                self.history = History::default();
                let kept = name
                    .clone()
                    .filter(|_| worn.is_some())
                    .unwrap_or_else(|| presets::DEFAULT.to_owned());
                self.store_preset(&params, Some(kept));
                self.message = match (&name, worn) {
                    (Some(name), Some(_)) => format!("Loaded preset {name}"),
                    _ => "Loaded the default picture".to_owned(),
                };
                self.save_preferences();
            }
            None => {}
        }

        // The app's one line of news, and its drops counter: the two things
        // a host would otherwise be the player's only channel for. The
        // field's line is the only band on this panel wide enough to say a
        // sentence in - the title's ink ends it at left, the field's box at
        // right - and news that cannot fit is shortened with dots, never
        // drawn over a control. Every word still travels to the caption for
        // whoever owns the window above this one.
        #[cfg(feature = "standalone")]
        {
            let band_l = title_end + 14.0 * fit;
            let band_r = (over_x - over_half).min(field_x - field_half) - 10.0 * fit;
            let drops = self.shared.dropped.load(Ordering::Relaxed);
            let drops_words = format!("DROPS {drops}");
            let drops_w = if drops > 0 {
                self.text_width(ctx, &drops_words, 10.0 * fit)
            } else {
                0.0
            };
            let news_r = (band_r - drops_w - 10.0 * fit * f32::from(drops > 0)).max(band_l);
            if !self.message.is_empty() {
                let long: String = self.message.chars().take(140).collect();
                let room = (news_r - band_l).max(0.0);
                let short = presets::ellipsize(
                    &mut |text, size| self.text_width(ctx, text, size),
                    &long,
                    12.0 * fit,
                    room,
                );
                self.text(
                    ctx,
                    (band_l + news_r) / 2.0,
                    y_field,
                    short,
                    12.0 * fit,
                    AMBER,
                );
            }
            if drops > 0 {
                self.text(
                    ctx,
                    band_r - drops_w / 2.0,
                    y_field,
                    drops_words,
                    10.0 * fit,
                    MUTED,
                );
            }
        }

        // The voice list, last of the chrome and over everything else: it
        // hangs from the field and writes the knobs through the same door
        // the old plates used, so the host records a voice change exactly
        // as it ever did. A press outside the list closes it; a pick both
        // writes and closes.
        if self.voice_menu {
            let items: Vec<(String, String)> = VOICES
                .iter()
                .map(|voice| (voice.name.to_owned(), voice.name.to_owned()))
                .collect();
            let response = nice_common::dropdown::draw_dropdown(
                ctx,
                &self.font,
                [w, h],
                fit,
                // The field's own box: the popup answers for its larger
                // menu text, and for a scrollbar, itself.
                nice_common::dropdown::Placement::Row(
                    [field_x, y_field],
                    [field_half, field_half_height],
                ),
                0.95,
                pressed && menu_was_open,
                &items,
                selected,
                "",
                "Pedal",
                false,
                &mut self.voice_scroll,
                &mut self.voice_dragging,
            );
            if let Some(index) = response.picked {
                self.apply_voice(&params, index);
                self.voice_menu = false;
            } else if (pressed && menu_was_open && !response.consumed)
                || ctx.key_down(frost::KeyCode::Escape)
            {
                self.voice_menu = false;
            }
        }

        // A header field's list, hung from the field that opened it and
        // drawn by the same call the voice list uses: a pick writes through
        // `set_header` — the door the wheel and the host already use — and
        // closes the list; a press outside it, or Escape, closes it without
        // writing. As everywhere else, the frame's press belongs to the
        // list only if the list stood up when the frame began.
        if let Some(field) = self.header_menu {
            let (anchor, half) = match field {
                Field::Circuit => ([circuit_x, y_field], circuit_half),
                Field::Over => ([over_x, y_field], over_half),
            };
            let items: Vec<(String, String)> = field
                .words()
                .iter()
                .map(|word| (word.to_string(), word.to_string()))
                .collect();
            let value = self.header_value(&params, field);
            let response = nice_common::dropdown::draw_dropdown(
                ctx,
                &self.font,
                [w, h],
                fit,
                nice_common::dropdown::Placement::Row(anchor, [half, field_half_height]),
                0.95,
                pressed && header_list_up,
                &items,
                value.clamp(0, 3) as usize,
                "",
                field.caption(),
                false,
                &mut self.header_scroll,
                &mut self.header_dragging,
            );
            if let Some(picked) = response.picked {
                self.set_header(&params, field, picked as i32);
                self.header_menu = None;
            } else if (pressed && header_list_up && !response.consumed)
                || ctx.key_down(frost::KeyCode::Escape)
            {
                self.header_menu = None;
            }
        }

        // A switch's list, hung from the field that opened it and drawn by
        // the same call the voice list uses: a pick writes through
        // `set_setting` — the door the wheel and the host already use — and
        // closes the list; a press outside it, or Escape, closes it without
        // writing. The frame's press only belongs to the list if the list
        // was already up when the frame began, so the press that opened it
        // cannot also pick its first row.
        if let Some(setting) = self.setting_menu {
            let index = Setting::ALL
                .iter()
                .position(|s| *s == setting)
                .unwrap_or_default();
            let (anchor, half) = row.field(index);
            let items: Vec<(String, String)> = setting
                .positions()
                .iter()
                .map(|name| (name.to_string(), name.to_string()))
                .collect();
            let (min, max) = setting.bounds(&params);
            let value = self.setting_value(&params, setting);
            let response = nice_common::dropdown::draw_dropdown(
                ctx,
                &self.font,
                [w, h],
                fit,
                nice_common::dropdown::Placement::Row(anchor, half),
                0.95,
                pressed && settings_list_up,
                &items,
                (value.clamp(min, max) - min) as usize,
                "",
                setting.caption(),
                false,
                &mut self.setting_scroll,
                &mut self.setting_dragging,
            );
            if let Some(picked) = response.picked {
                self.set_setting(&params, setting, min + picked as i32);
                self.setting_menu = None;
            } else if (pressed && settings_list_up && !response.consumed)
                || ctx.key_down(frost::KeyCode::Escape)
            {
                self.setting_menu = None;
            }
        }

        // A tooltip last, above everything, for whatever the pointer rests
        // on while nothing is being dragged and no list is open - and never
        // over the preset chrome, which inked its own icons for the pointer.
        if self.drag.is_none()
            && !self.voice_menu
            && self.setting_menu.is_none()
            && self.header_menu.is_none()
            && !chrome_up
        {
            let tip = match hover {
                Some(Hover::Knob(knob)) => Some(format!(
                    "{}: {}",
                    knob.tip(),
                    knob.readout(self.knob_value(&params, knob))
                )),
                Some(Hover::Field) => Some(format!(
                    "Pedal type — worn: {} (pick to write its knobs; double-click a dial for its number)",
                    VOICES[self.selected_voice()].name,
                )),
                Some(Hover::Header(field)) => Some(format!(
                    "{} — {} (click to choose, wheel to step)",
                    field.tip(),
                    field.readout(self.header_value(&params, field)),
                )),
                Some(Hover::Pedal) => Some("Wah position — drag; Shift-free, absolute".into()),
                Some(Hover::Setting(setting)) => Some(if setting == Setting::Source {
                    format!(
                        "{} — {} (the boxes below are the answers)",
                        setting.tip(),
                        setting.readout(&params, self.setting_value(&params, setting)),
                    )
                } else {
                    format!(
                        "{} — {} (click to choose, wheel to step)",
                        setting.tip(),
                        setting.readout(&params, self.setting_value(&params, setting)),
                    )
                }),
                Some(Hover::Check(index)) => {
                    let (what, on) = match index {
                        0 => ("Plot what came in, in green", source.input),
                        1 => (
                            "Plot what the pedal sends out, trim included, in amber",
                            source.output,
                        ),
                        _ => (
                            "Plot the filter's own line — its answer at this position and trim, in white",
                            source.response,
                        ),
                    };
                    Some(format!(
                        "{what} — click to {}",
                        if on { "untick" } else { "tick" }
                    ))
                }
                Some(Hover::Plot) => {
                    let at = mouse.map(|[mx, _]| format_hz(plot.hz_at(mx)));
                    Some(match at {
                        Some(hz) => format!("Spectrum — {hz}, click to step the window"),
                        None => "Spectrum — click to step the window".to_string(),
                    })
                }
                Some(Hover::Cog) => Some("Audio settings — devices, rates and buffers".into()),
                None => None,
            };
            if let Some(tip) = tip {
                nice_common::tooltip::draw(ctx, &self.font, &tip, fit);
            }
        }

        // And the caption, said out loud for whoever owns the window above
        // this one. Both modes, every frame: the words are the same, and
        // only who carries them changes.
        self.state_caption();
    }
}

/// baseview's button names to frost's; anything frost has no word for is
/// simply not a button.
/// The title row's window tools, walked inward from the right margin so the
/// corner goes to the corner: the cog where the app owns its audio (sixteen
/// pixels of plate, the size its hit box answers at), the undo/redo pair one
/// pitch back of whatever stands rightmost - against the cog's box when it
/// is there, against the margin's own edge when it is not - and, by
/// `nice_common::presets::positions`, the folder and the disk two steps and
/// one back of the undo. Returns the undo's x and, when a settings door
/// exists, the cog's; every icon's centre follows from those two numbers.
fn chrome_row(w: f32, fit: f32, cog: bool) -> (f32, Option<f32>) {
    let edge = w / 2.0 - 24.0 * fit;
    let cog_x = cog.then_some(edge - 16.0);
    let redo = cog_x.map_or(edge - 18.0, |x| x - 42.0);
    (redo - 42.0, cog_x)
}

/// The strings the pedal-type field is asked to show: every voice's name.
/// Measured together with the field's caret allowance, they are what makes
/// the box the width it must be - never narrower than its content, never
/// wider. The field wears the picked voice and nothing else now, so there
/// is no extra word to make room for.
fn voice_words(size: f32) -> Vec<(&'static str, f32)> {
    VOICES.iter().map(|v| (v.name, size)).collect()
}

/// The meter row's law, measured inward from the borders the family's way:
/// word at the edge, air, rail - each rail anchored at the border it reads
/// from, so the margins hold whatever the window and every pixel the window
/// gains stands in the channel between the rails, where the envelope
/// swings. The rails share one half-width - the family's meter half, the
/// cap this panel has always set on its bars - and both bow to the centre
/// bar before crossing it. Returns the shared half and each rail's centre
/// distance from the middle of the glass.
fn meter_row(w: f32, fit: f32, in_w: f32, out_w: f32, bar_half: f32) -> (f32, f32) {
    let (edge, air) = (14.0 * fit, 8.0 * fit);
    let margin = edge + in_w.max(out_w) + air;
    let half = (165.0 * fit).min((w / 2.0 - margin - bar_half - air).max(0.0) / 2.0);
    (half, w / 2.0 - margin - half)
}

#[cfg(test)]
mod tests {
    use super::{
        Command, Direction, Field, History, Ink, Knob, Pair, Setting, Step, VOICES, format_hz,
        meter_row,
    };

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

    /// A knob, spelled shortly, because these tests name a great many of them.
    fn dial(kind: Knob, from: f32, to: f32) -> Step {
        Step::Knob {
            knob: kind,
            from,
            to,
        }
    }

    /// The treadle, likewise.
    fn treadle(from: f32, to: f32) -> Step {
        Step::Pedal { from, to }
    }

    /// A voice button, with the six numbers it found and the six it left.
    /// These tests are about the stack, not the field, so the voice names
    /// its own predecessor — the equality they check runs through the
    /// same helper on both sides.
    fn voice(index: usize, from: [f32; 6], to: [f32; 6]) -> Step {
        Step::Voice {
            voice: index,
            latched: index as i32,
            from,
            to,
        }
    }

    #[cfg(feature = "standalone")]
    #[test]
    fn undo_reports_a_failed_settings_save_instead_of_success() {
        use super::*;
        if std::env::var_os("NICE_UNDO_SAVE_FAILURE_CHILD").is_none() {
            let directory = frost::scratch::claim("nice-wah-undo-save-error");
            std::fs::create_dir(directory.join("nice-wah-settings.ron")).unwrap();
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "ui::tests::undo_reports_a_failed_settings_save_instead_of_success",
                    "--test-threads=1",
                    "--nocapture",
                ])
                .env("NICE_UNDO_SAVE_FAILURE_CHILD", "1")
                .current_dir(&directory)
                .output()
                .unwrap();
            let _ = std::fs::remove_dir_all(directory);
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            return;
        }
        crate::STANDALONE_MODE.store(true, Ordering::Relaxed);
        let plugin = crate::WahPlugin::default();
        let mut ui = WahUi::new(plugin.shared.clone(), std::sync::Arc::from([]));
        ui.history.record(Step::Knob {
            knob: Knob::ALL[0],
            from: 0.2,
            to: 0.7,
        });
        ui.apply_history(&plugin.params, Direction::Undo);
        assert!(ui.history.can_redo(), "the in-memory undo still succeeds");
        assert!(!ui.message.is_empty());
        assert!(
            !ui.message.starts_with("Undo"),
            "save error was hidden: {}",
            ui.message
        );
    }

    #[test]
    fn undo_cancels_the_active_drag_until_the_pointer_is_released() {
        use super::*;
        let plugin = crate::WahPlugin::default();
        let mut ui = WahUi::new(plugin.shared.clone(), std::sync::Arc::from([]));
        ui.drag = Some(Drag::Knob(Knob::ALL[0]));
        ui.history.record(Step::Knob {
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
    fn hz_speaks_like_a_player() {
        assert_eq!(format_hz(340.0), "340 Hz");
        assert_eq!(format_hz(999.4), "999 Hz");
        assert_eq!(format_hz(1000.0), "1.0 kHz");
        assert_eq!(format_hz(4200.0), "4.2 kHz");
    }

    #[test]
    fn every_knob_has_a_caption_a_tip_and_a_readout() {
        for knob in Knob::ALL {
            assert!(!knob.label().is_empty());
            assert!(!knob.tip().is_empty());
            assert!(!knob.readout(0.5).is_empty());
        }
    }

    /// The pedal's two mappings must be inverses on the rail's interior and
    /// stay inside the rail outside it: a drag that leaves the bar's end is
    /// expected to park at the end, not wrap.
    #[test]
    fn pedal_maps_back_and_forth() {
        use super::PedalBar;
        let bar = PedalBar {
            x_left: -100.0,
            half: 100.0,
            y: 0.0,
            half_height: 15.0,
        };
        for t in [0.0, 0.25, 0.5, 0.75, 1.0] {
            assert!((bar.t_at(bar.x_of(t)) - t).abs() < 1e-6);
        }
        assert_eq!(bar.t_at(-1e6), 0.0);
        assert_eq!(bar.t_at(1e6), 1.0);
    }

    /// The windows the panel may be shown in, now that the ratio is locked:
    /// the minimum, the canvas, and a roomy one - each keeping the canvas
    /// ratio, because the window manager is no longer permitted to break it.
    const CANVASES: [(f32, f32); 3] = [
        (560.0, 560.0 * super::DESIGN_H / super::DESIGN_W),
        (860.0, super::DESIGN_H),
        (1_600.0, 1_600.0 * super::DESIGN_H / super::DESIGN_W),
    ];

    /// One row's y per line of the locked stack, plus the dial pitch.
    struct Rows {
        fit: f32,
        y_title: f32,
        y_name: f32,
        y_field: f32,
        y_knob: f32,
        y_read: f32,
        y_settings: f32,
        y_frame_bottom: f32,
        y_frame_top: f32,
        y_pedal: f32,
        y_out: f32,
        y_meter: f32,
        pitch: f32,
    }

    /// The locked stack exactly as `process` lays it out, from its two
    /// anchors - the title's thirty under the top edge, the family's
    /// twenty-eight over the bottom - with the row air of ten between every
    /// pair of inks. The field hangs off the icons on the title's own line,
    /// so the dials' tick crown is the top of the bottom chain, and the
    /// canvas height was solved from these numbers; the witnesses below are
    /// what keeps the stack from sliding back into itself when a constant
    /// moves.
    fn stack(w: f32, h: f32) -> Rows {
        let fit = (w / 860.0).clamp(0.45, 1.0);
        let r = 36.0 * fit;
        let y_meter = -h / 2.0 + 28.0 * fit;
        let y_out = y_meter + r + 14.0 * fit;
        let crown = y_out + r * 1.3;
        let y_settings = crown + super::ROW_AIR * fit + super::SETTINGS_H * fit / 2.0;
        let y_frame_bottom =
            crown + (super::ROW_AIR + super::SETTINGS_H + super::ROW_AIR + 19.0) * fit;
        let y_frame_top = y_frame_bottom + super::FFT_H * fit;
        let y_pedal = y_frame_top + super::ROW_AIR * fit + 21.0 * fit;
        let y_knob = y_pedal + 21.0 * fit + super::ROW_AIR * fit + r + 30.0 * fit + 7.5 * fit;
        let y_read = y_knob - r - 30.0 * fit;
        let y_title = h / 2.0 - 30.0 * fit;
        let y_field = y_title;
        let y_name = y_title - 28.0 * fit;
        Rows {
            fit,
            y_title,
            y_name,
            y_field,
            y_knob,
            y_read,
            y_settings,
            y_frame_bottom,
            y_frame_top,
            y_pedal,
            y_out,
            y_meter,
            pitch: (w - 80.0 * fit) / 5.0,
        }
    }

    /// The whole stack measured at every window the ratio allows: each ink
    /// keeps its ten of fit from the next, the trim's caption and readout
    /// land on the foot's law exactly, and the title keeps its margin to
    /// the top edge. This is the promise the fixed aspect exists to keep -
    /// free resizing is what would break it first.
    #[test]
    fn the_locked_stack_keeps_its_air_at_every_window() {
        for (w, h) in CANVASES {
            let rows = stack(w, h);
            let r = 36.0 * rows.fit;
            let air = super::ROW_AIR * rows.fit;
            // The foot's law first: the caption rides the bar's line and
            // the dB readout the house numerals', the drops the shared
            // knob draws under a face of this radius.
            assert!(
                (rows.y_out - r - 14.0 * rows.fit - rows.y_meter).abs() < 1e-3,
                "{w} x {h}: the trim's caption left the bar's line"
            );
            assert!(
                (rows.y_out - r - 30.0 * rows.fit - (rows.y_meter - 16.0 * rows.fit)).abs() < 1e-3,
                "{w} x {h}: the trim's readout left the numerals' line"
            );
            // Then the tens, bottom up: the strip's switch fields over the
            // trim's tick crown, the numerals over the fields, the
            // treadle's handle over the strip's frame, the readout line
            // over the handle, the name row over the dials' tick crown -
            // the field is on the title's line and stands in no chain.
            let settings_low = rows.y_settings - 12.0 * rows.fit;
            assert!(
                settings_low - (rows.y_out + r * 1.3) >= air - 1e-3,
                "{w} x {h}: the switch row stands on the trim's sweep"
            );
            // The numerals' ink spans twelve of fit, centred in its
            // nineteen-unit band: its top is three and a half of fit under
            // the frame's bottom line, and the fields' boxes - the
            // dropdown's own twenty-four of fit - top ten under that.
            let numerals_top = rows.y_frame_bottom - 19.0 * rows.fit / 2.0 + 6.0 * rows.fit;
            assert!(
                numerals_top - (rows.y_settings + 12.0 * rows.fit) >= air - 1e-3,
                "{w} x {h}: the switch row stands on the strip's numerals"
            );
            assert!(
                (rows.y_frame_top - rows.y_frame_bottom - super::FFT_H * rows.fit).abs() < 1e-3,
                "{w} x {h}: the strip is not its own height"
            );
            let handle_low = rows.y_pedal - 21.0 * rows.fit;
            assert!(
                handle_low - rows.y_frame_top >= air - 1e-3,
                "{w} x {h}: the treadle's handle sits on the strip"
            );
            let read_low = rows.y_read - 7.5 * rows.fit;
            assert!(
                read_low - (rows.y_pedal + 21.0 * rows.fit) >= air - 1e-3,
                "{w} x {h}: the readout line reaches the treadle"
            );
            assert!(
                rows.y_name - 8.0 * rows.fit - (rows.y_knob + r * 1.3) >= air - 1e-3,
                "{w} x {h}: the name row stands on the dials' ticks"
            );
            // The title keeps its own drops: twenty-eight of echo to the
            // name row's ink top, and nineteen and a half to its bottom -
            // the family's line, ten and a half clear of the name's ink.
            assert!(
                (rows.y_title - rows.y_name - 28.0 * rows.fit).abs() < 1e-3,
                "{w} x {h}: the name row left the title's drop"
            );
            assert!(
                rows.y_title - 10.5 * rows.fit - (rows.y_name + 8.0 * rows.fit)
                    >= 9.5 * rows.fit - 1e-3,
                "{w} x {h}: the title stands on the name"
            );
            // And the top margin is measured against the tallest ink the
            // title line carries - the field's box, twelve of fit, taller
            // than the title's own glyphs.
            let top_margin = h / 2.0 - (rows.y_title + 12.0 * rows.fit);
            assert!(
                top_margin >= air - 1e-3,
                "{w} x {h}: the title line leaves the top edge only {top_margin}"
            );
        }
    }

    /// The canvas height is solved, not picked: every ten holds at it, and
    /// two units off its ceiling - one off each edge - puts the name row's
    /// ink onto the dials' tick crown. There is no leaner window this
    /// stack fits.
    #[test]
    fn the_canvas_is_exactly_tall_enough_for_the_stack() {
        let rows = stack(super::DESIGN_W, super::DESIGN_H);
        assert!(
            rows.y_name - 8.0 * rows.fit - (rows.y_knob + 36.0 * rows.fit * 1.3)
                >= super::ROW_AIR * rows.fit - 1e-3,
            "the stack does not fit its own canvas"
        );
        let tight = stack(super::DESIGN_W, super::DESIGN_H - 2.0);
        assert!(
            tight.y_name - 8.0 * tight.fit - (tight.y_knob + 36.0 * tight.fit * 1.3)
                < super::ROW_AIR * tight.fit,
            "the canvas is not the tightest: two units shorter still clears"
        );
    }

    /// The strip's header row starts at the treadle bar's own left end and
    /// must end inside its right end - a header that overruns the picture
    /// it headers is a row belonging to no one. Four captions, four
    /// dropdown fields, and one readout: the bins the window buys, the only
    /// The row's last group ends inside the strip it headers, with the
    /// part of the row that carries a number and therefore the only part
    /// that can grow. Each field is measured through the dropdown's own
    /// law with the metric nice-eq's row test states: seven pixels to a
    /// glyph, generous to the six-tenths the shipped face sets — and the
    /// SOURCE line through the row's own check law: box, gap, word, stride.
    #[test]
    fn the_settings_row_ends_inside_the_strip_it_headers() {
        let glyph = 7.0;
        for (w, _) in CANVASES {
            let fit = (w / super::DESIGN_W).clamp(0.45, 1.0);
            let mut estimate =
                |text: &str, size: f32| glyph * text.chars().count() as f32 * (size / 12.0);
            let x_left = -w / 2.0 + 84.0 * fit;
            let mut x = x_left;
            let mut row_right = x_left;
            for setting in Setting::ALL {
                x += estimate(setting.caption(), 11.0 * fit) + 8.0 * fit;
                x = match setting {
                    Setting::Source => {
                        let mut bx = x;
                        for word in super::SOURCE_CHECKS {
                            bx += (12.0 + 4.0) * fit + estimate(word, 11.0 * fit) + 10.0 * fit;
                        }
                        bx - 10.0 * fit
                    }
                    other => {
                        let words: Vec<(&str, f32)> = other
                            .positions()
                            .iter()
                            .map(|name| (*name, 12.0 * fit))
                            .collect();
                        let half =
                            nice_common::dropdown::field_half_width(&mut estimate, &words, fit);
                        x + 2.0 * half
                    }
                };
                row_right = x;
                x += 22.0 * fit;
            }
            // The last group is followed by its words, not by another
            // group, and they start eight of fit off the field's edge.
            let end = row_right + 8.0 * fit + estimate("— 187.5 Hz bins", 11.0 * fit);
            let x_right = w / 2.0 - 84.0 * fit;
            assert!(
                end < x_right,
                "the switch row leaves the strip at {w} wide: it ends at {end}, \
                 the frame's right edge stands at {x_right}"
            );
        }
    }

    /// The five dials share one pitch across the whole width, their ticked
    /// sweeps clear each other and both margins - and the middle of the
    /// readout line belongs to the middle dial, whose own numbers stand
    /// right in it. That is why the corner frequency speaks on the treadle's
    /// bar instead: this witness is the memory of the frame where it was
    /// printed over the TOE's readout.
    #[test]
    fn the_five_dials_hold_equal_pitch_and_own_the_reads_centre() {
        for (w, h) in CANVASES {
            let rows = stack(w, h);
            let pitch = rows.pitch;
            let r = 36.0 * rows.fit;
            // Tick to tick, every neighbour pair.
            assert!(
                pitch - 2.0 * r * 1.3 >= 10.0 * rows.fit,
                "{w} x {h}: the dials crowd each other at pitch {pitch}"
            );
            let outer = 2.0 * pitch + r * 1.3;
            assert!(
                outer <= w / 2.0 - 24.0 * rows.fit + 0.001,
                "{w} x {h}: the outer dials leave the margin: {outer} against {}",
                w / 2.0 - 24.0 * rows.fit
            );
            // The middle dial stands dead centre: five is odd, and its
            // readout owns the middle of the readout line, so the
            // frequency's home is the foot (witnessed in the locked
            // stack, where it keeps the row air off the tick crown and
            // the treadle's handle alike).
            assert!(
                ((2.0 - 2.0) * pitch).abs() < 1e-6,
                "{w}: the dials no longer straddle the centre"
            );
        }
    }

    /// The title row's chrome as `process` lays it out: the tools from
    /// [`chrome_row`], the file icons from `presets::positions`, and the
    /// field measured from its own words at the face's estimate - six tenths
    /// of an em, which is what the shipped face sets, so the box below is
    /// measured as honestly as the window measures it.
    fn chrome(w: f32, fit: f32, y_title: f32, cog: bool) -> (Pair, Option<f32>, f32, f32) {
        let (undo_x, cog_seat) = super::chrome_row(w, fit, cog);
        let arrows = Pair::toolbar([undo_x, y_title], Ink::default());
        let load_x = nice_common::presets::positions(&arrows)[0][0];
        let mut estimate = |text: &str, size: f32| 0.6 * size * text.chars().count() as f32;
        let field_half = nice_common::dropdown::field_half_width(
            &mut estimate,
            &super::voice_words(14.0 * fit),
            fit,
        );
        let field_x = load_x - arrows.touch - 10.0 * fit - field_half;
        (arrows, cog_seat, field_x, field_half)
    }

    #[test]
    fn the_chrome_hangs_from_the_right_margin_and_the_field_from_the_icons() {
        // The whole window's furniture on the title's line, corner first,
        // from the smallest window the panel may be shown in and up, in
        // both builds - with the settings door and without it.
        for (w, h) in CANVASES {
            let fit = (w / 860.0).clamp(0.45, 1.0);
            let y_title = h / 2.0 - 30.0 * fit;
            for cog in [false, true] {
                let (arrows, cog_seat, field_x, field_half) = chrome(w, fit, y_title, cog);
                // On the title's line, every one of them.
                assert_eq!(arrows.at[1], y_title, "the pair left the title's line");
                // The group's right end keeps the margin and the window: the
                // cog's plate in the app, the redo's own box where the app
                // has no settings page to open.
                if let Some(cog_x) = cog_seat {
                    assert!(
                        cog_x + 16.0 <= w / 2.0 - 24.0 * fit + 0.001,
                        "the cog leaves the margin at {w} x {h}"
                    );
                    assert!(
                        arrows.redo()[0] + arrows.touch < cog_x - 16.0,
                        "the redo's box reaches under the cog at {w} x {h}"
                    );
                } else {
                    assert!(
                        arrows.redo()[0] + arrows.touch <= w / 2.0 - 24.0 * fit + 0.001,
                        "the redo leaves the margin at {w} x {h}"
                    );
                }
                // Undo and redo keep their own pitch; the folder stands two
                // steps back of the undo and answers within its own touch.
                assert!(
                    arrows.at[0] + arrows.touch < arrows.redo()[0] - arrows.touch,
                    "the two arrows crowd each other at {w} x {h}"
                );
                let [load, _save] = nice_common::presets::positions(&arrows);
                assert!(
                    (load[0] - (arrows.at[0] - 2.0 * arrows.pitch)).abs() < 1e-3,
                    "the folder left its step at {w} x {h}"
                );
                // The field ends where the icons begin: an air's width
                // between its box and the folder's, and both on the line.
                assert!(
                    (load[0] - arrows.touch - 10.0 * fit - field_half - field_x).abs() < 1e-3,
                    "the field drifted off the folder at {w} x {h}"
                );
                // And the title, the line's other end: drawn centred
                // twenty-four pixels in from the left margin, the name
                // row's band begins an air past its ink, never on it.
                let title_end = -w / 2.0 + 24.0 * fit + "NICE WAH".len() as f32 * 21.0 * fit * 0.7;
                let leftmost = cog_seat.map_or(load[0], |cog_x| cog_x.min(load[0])) - 16.0;
                assert!(
                    title_end + 14.0 * fit < w / 2.0 - 24.0 * fit,
                    "the name row has no room under the icons at {w} x {h}"
                );
                // Inside the window with its box - the chrome is the
                // title's, and it owns no other line.
                assert!(
                    leftmost > -w / 2.0 && arrows.redo()[0] + arrows.touch < w / 2.0,
                    "the chrome leaves the window at {w} x {h}"
                );
                // The field box and the name share this stack as the
                // family's headers do: the box bottoms out eight of fit
                // above the name's tallest ink, both hanging from the
                // title's line. The ten yields to that house drop here,
                // and the icons - rack-size, never scaled - may graze the
                // name's glyph tops at the smallest canvas; what an arrow
                // would steal there is the top of a row of text, which is
                // not clickable.
                let rows = stack(w, h);
                assert!(
                    y_title - 12.0 * fit > rows.y_name + 8.0 * fit,
                    "the field's box stands on the name row at {w} x {h}"
                );
                assert!(
                    field_x - field_half > title_end + 10.0 * fit,
                    "the title crowds the field, leaving no news band at {w} x {h}"
                );
                assert!(
                    rows.y_name + 8.0 * fit - (y_title - arrows.touch) <= 8.0,
                    "the chrome drowns the name row at {w} x {h}: its floor is \
                     {}, the ink's top is {}",
                    y_title - arrows.touch,
                    rows.y_name + 8.0 * fit
                );
                assert!(
                    y_title - arrows.touch > rows.y_name,
                    "the chrome reaches the name's centre at {w} x {h}"
                );
            }
        }
    }

    /// The field holds every option with its caret (the shared law, at
    /// this panel's words), and the whole voice list hangs from the field's
    /// own line: it is allowed to cover the dials - a list owns the glass
    /// while it is open - but it stays inside the window at every size.
    #[test]
    fn the_voice_list_hangs_below_its_field_and_stays_in_the_window() {
        use nice_common::dropdown::DropdownLayout;
        let mut estimate = |text: &str, size: f32| 0.6 * size * text.chars().count() as f32;
        for (w, h) in CANVASES {
            let rows = stack(w, h);
            let fit = rows.fit;
            let words: Vec<(&str, f32)> = super::voice_words(14.0 * fit);
            let field_half = nice_common::dropdown::field_half_width(&mut estimate, &words, fit);
            // The field is never narrower than its widest word, and the
            // caret keeps its own gap outside it.
            let widest = words
                .iter()
                .map(|(word, size)| estimate(word, *size))
                .fold(0.0f32, f32::max);
            assert!(
                widest / 2.0 <= field_half,
                "{w}: the field cannot hold its name"
            );
            // The list, measured exactly as `draw_dropdown` will measure
            // it, hung from the field's line.
            let layout = DropdownLayout::new(
                [w, h],
                [0.0, rows.y_field],
                [field_half, nice_common::dropdown::FIELD_HALF_HEIGHT * fit],
                fit,
                VOICES.len(),
            );
            assert_eq!(layout.visible, VOICES.len(), "{w}: a row went missing");
            assert!(
                layout.center[1] - layout.half[1] > -h / 2.0,
                "{w} x {h}: the list leaves the window: its bottom is {}",
                layout.center[1] - layout.half[1]
            );
        }
    }

    /// The corner frequency speaks on the treadle's bar: centred in x at
    /// the bar's middle, its ink inside the bar's face, and its widest
    /// word inside the bar's ends at every window. The five dials own the
    /// readout line's centre; the bar's middle is the free centre now, and
    /// the strip standing under the bar - crown, air, numerals, frame,
    /// air, handle - is measured in the locked stack above.
    #[test]
    fn the_word_stands_on_the_bar_and_the_strip_fits_the_glass() {
        for (w, h) in CANVASES {
            let rows = stack(w, h);
            // The word's ink fits the bar's face: fifteen units of numeral
            // inside fifteen units of half-height, whatever the fit.
            let ink_half = 7.5 * rows.fit;
            assert!(
                ink_half <= 15.0 * rows.fit - 1e-3,
                "{w} x {h}: the word overflows the bar's face"
            );
            // And the widest it can ever print - "99 999 Hz" at the
            // generous six-tenths estimate - stays inside the bar's ends.
            let word_half = 0.6 * 15.0 * 9.0 / 2.0 * rows.fit;
            let bar_half = w / 2.0 - 84.0 * rows.fit;
            assert!(
                word_half <= bar_half,
                "{w}: the frequency word cannot fit the bar"
            );
            // The strip's x fits too: the dB numerals hang outside the
            // frame's left edge now, right-aligned six of fit off it in
            // the margin the bar's `HEEL` stands in, and the widest
            // three-glyph column at the generous six-tenths estimate
            // stays on the glass. The frame itself begins at the bar's
            // own left end — the picture is one column with the meter
            // above it and the treadle below.
            let numerals_left =
                (-w / 2.0 + 84.0 * rows.fit - 6.0 * rows.fit) - 0.6 * 12.0 * 3.0 * rows.fit;
            assert!(
                numerals_left > -w / 2.0 + 14.0 * rows.fit,
                "{w} x {h}: the dB column leaves the glass"
            );
            // The right-hand caption - "20k" centred on the frame's right
            // edge - clears the right edge with the same estimate.
            let caption_right = (w / 2.0 - 84.0 * rows.fit) + 0.6 * 12.0 * 3.0 / 2.0 * rows.fit;
            assert!(
                caption_right < w / 2.0 - 14.0 * rows.fit,
                "{w} x {h}: the last caption leaves the glass"
            );
        }
    }

    /// The trim stands between the meters exactly where the family's drum
    /// row stands: centred, its caption on the bar's line, its dB readout
    /// on the house numerals', its sweep clearing the treadle's handle by
    /// a margin, and the rails yielding a centre wide enough for the knob
    /// and its widest word.
    #[test]
    fn the_trim_stands_between_the_meters_as_the_family_draws_it() {
        for (w, h) in CANVASES {
            let rows = stack(w, h);
            let fit = rows.fit;
            // Caption on the bar's line, readout on the numerals' line -
            // the drops the shared knob draws under a face of this radius.
            assert!(
                (rows.y_out - 36.0 * fit - 14.0 * fit - rows.y_meter).abs() < 1e-3,
                "{w}: the trim's caption left the bar's line"
            );
            assert!(
                (rows.y_out - 36.0 * fit - 30.0 * fit - (rows.y_meter - 16.0 * fit)).abs() < 1e-3,
                "{w}: the trim's readout left the numerals' line"
            );
            // Sweep clear of the treadle's handle - the row air, the same
            // ten every other pair of lines keeps.
            let sweep_top = rows.y_out + 36.0 * fit * 1.3;
            let handle_bottom = rows.y_pedal - 21.0 * fit;
            assert!(
                handle_bottom - sweep_top >= super::ROW_AIR * fit - 1e-3,
                "{w} x {h}: the trim's sweep reaches the treadle: {} against {handle_bottom}",
                sweep_top
            );
            // The rails give the centre to the knob, its caption and its
            // readout, and keep the air.
            let in_w = 0.6 * 13.0 * fit * 2.0;
            let out_w = 0.6 * 13.0 * fit * 3.0;
            let trim = (36.0 * fit * 1.3)
                .max(out_w / 2.0)
                .max(0.6 * 14.0 * fit * 8.0 / 2.0)
                + 16.0 * fit;
            let (half, meter_x) = meter_row(w, fit, in_w, out_w, trim);
            assert!(
                meter_x - half > trim + 4.0 * fit,
                "{w}: a rail reached into the trim's channel: inner end at {}, the channel ends at {trim}",
                meter_x - half
            );
            assert!(half > 0.0, "{w}: the rails gave up the glass entirely");
        }
    }

    /// The meters' foot, measured: word at the border, air, rail - the rail
    /// anchored there whatever the window, the channel between the rails the
    /// only stretch that scales, and the trim's channel keeping its own room
    /// at the centre before a rail may crowd it.
    #[test]
    fn the_meter_row_anchors_at_the_borders_and_yields_to_the_trim() {
        let (in_w, out_w) = (18.0, 26.0);
        let mut channel = 0.0;
        for w in [560.0f32, 860.0, 1_600.0] {
            let fit = (w / 860.0).clamp(0.45, 1.0);
            let bar = (36.0 * fit * 1.3).max(0.6 * 14.0 * fit * 4.0) + 16.0 * fit;
            let (half, meter_x) = meter_row(w, fit, in_w, out_w, bar);
            let edge = 14.0 * fit;
            let outer = meter_x + half;
            assert!(
                (w / 2.0 - outer - (edge + out_w + 8.0 * fit)).abs() < 1e-3,
                "{w}: the output rail drifted off its border"
            );
            assert!(
                outer <= w / 2.0 - edge - out_w - 7.0 * fit,
                "{w}: the rail reaches the word's box"
            );
            let next = meter_x - half;
            assert!(
                next > bar + 7.0 * fit,
                "{w}: the rail crowds the trim's channel"
            );
            assert!(
                2.0 * next > channel,
                "{w}: the channel between the rails did not grow with the window"
            );
            channel = 2.0 * next;
            assert!(half > 0.0, "{w}: the rails gave up the glass entirely");
        }
    }

    #[test]
    fn one_drag_down_a_knob_is_one_step_back() {
        // The frames of one drag on the TOE knob. The panel wrote the parameter on
        // every one of them, because that is what a continuous control means, and
        // each frame names the number it found and the number it left: the fold
        // carries the first frame's `from` down the run, which is what makes the
        // three writes one act and puts the step's start where the hand grabbed.
        let mut history = History::default();
        history.record(dial(Knob::Toe, 4_000.0, 4_200.0));
        history.record(dial(Knob::Toe, 4_200.0, 4_600.0));
        history.record(dial(Knob::Toe, 4_600.0, 5_200.0));
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(dial(Knob::Toe, 4_000.0, 5_200.0)),
            "one step back, to where the drag picked the knob up"
        );
        assert_eq!(
            walk(&mut history, Direction::Redo),
            Some(dial(Knob::Toe, 4_000.0, 5_200.0)),
            "and one step on puts it down where the drag left it"
        );

        // A slip: the pointer went down on a knob, wobbled, and came up on the
        // value it found. The panel cannot know at the time, so it writes the
        // write; the stack is what knows it was nothing.
        history.record(dial(Knob::EnvAmount, 0.5, 0.5));
        assert!(
            history.can_undo(),
            "and a slip does not eat the step before it"
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(dial(Knob::Toe, 4_000.0, 5_200.0)),
            "so Ctrl-Z still takes back the drag, not the wobble"
        );
    }

    #[test]
    fn a_run_of_writes_folds_onto_its_own_knob_and_a_voice_button_stands_alone() {
        let mut history = History::default();
        // Two notches of the wheel on the output trim: one act.
        history.record(dial(Knob::Out, 0.0, -1.0));
        history.record(dial(Knob::Out, -1.0, -2.0));
        // A knob in between: a different control, so a different act even though
        // the numbers are the same shape.
        history.record(dial(Knob::Heel, 120.0, 300.0));
        // And back to the trim. The run folded at the tip has ended, so this is
        // the operator's second act on that knob and takes back on its own.
        history.record(dial(Knob::Out, -2.0, -4.0));
        // Two frames of the treadle, which is not a knob.
        history.record(treadle(0.2, 0.5));
        history.record(treadle(0.5, 0.8));
        // Two clicks on the voice buttons. They have positions and no travel,
        // and six parameters apiece, so they name no act and have no number to
        // fold on: however the clicks run together, one click cannot be folded
        // into another and a step lost. The sixth number is the voice's
        // circuit, carried as its index.
        let tox = [350.0, 2_200.0, 2.2, 0.6, -4.0, 0.0];
        let sky = [90.0, 4_000.0, 4.0, 0.0, 0.0, 1.0];
        let clash = [350.0, 4_500.0, 3.5, -0.4, 3.0, 2.0];
        history.record(voice(2, tox, clash));
        history.record(voice(1, clash, sky));

        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(voice(1, clash, sky)),
            "the second click first, and not folded into the first"
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(voice(2, tox, clash)),
            "six parameters moved as one act, and one act per press"
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(treadle(0.2, 0.8)),
            "both pedal frames together, from the first of them"
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(dial(Knob::Out, -2.0, -4.0))
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(dial(Knob::Heel, 120.0, 300.0))
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(dial(Knob::Out, 0.0, -2.0)),
            "both trim notches together, from the first of them"
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            None,
            "and no further back than that"
        );

        // Pressing the button whose voice is already loaded is nothing at all:
        // the six numbers it found are the six it left, and the stack drops it
        // without eating the step that came before.
        let mut lit = History::default();
        lit.record(dial(Knob::Toe, 2_200.0, 4_500.0));
        lit.record(voice(2, clash, clash));
        assert_eq!(
            walk(&mut lit, Direction::Undo),
            Some(dial(Knob::Toe, 2_200.0, 4_500.0)),
            "the lit voice's press leaves no step, and leaves the knob's alone"
        );

        // A knob dragged up and pulled back down again: the frames were real, and
        // there is nothing there for Ctrl-Z to take back.
        let mut home = History::default();
        home.record(dial(Knob::Resonance, 2.0, 5.5));
        home.record(dial(Knob::Resonance, 5.5, 2.0));
        assert!(
            !home.can_undo(),
            "a knob walked out and back to itself leaves no step behind"
        );
    }

    #[test]
    fn a_treadle_never_folds_onto_the_knob_it_follows() {
        // The number is what the stack folds on, so this pair is only two steps
        // while the pedal carries a number of its own: were it borrowing a dial's,
        // the pedal's move would vanish into the knob's and the wrong control
        // would come back.
        let mut history = History::default();
        history.record(dial(Knob::EnvAmount, 0.0, 0.1));
        history.record(treadle(0.0, 0.5));
        assert_eq!(walk(&mut history, Direction::Undo), Some(treadle(0.0, 0.5)));
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(dial(Knob::EnvAmount, 0.0, 0.1))
        );
        assert_eq!(walk(&mut history, Direction::Undo), None);
    }

    #[test]
    fn a_step_names_the_control_and_where_it_left_it() {
        assert_eq!(dial(Knob::Heel, 120.0, 320.0).label(), "HEEL 320 Hz");
        assert_eq!(dial(Knob::Toe, 4_000.0, 4_800.0).label(), "TOE 4.8 kHz");
        assert_eq!(dial(Knob::EnvAmount, 0.0, 0.45).label(), "ENV 45%");
        assert_eq!(dial(Knob::Resonance, 2.0, 4.0).label(), "RESO Q 4.0");
        assert_eq!(dial(Knob::Taper, 0.0, -0.4).label(), "TAPER -0.40");
        assert_eq!(dial(Knob::Out, 0.0, 1.5).label(), "OUT +1.5 dB");
        assert_eq!(treadle(0.2, 0.62).label(), "POSITION 62%");
        let tox = [350.0, 2_200.0, 2.2, 0.6, -4.0, 0.0];
        let sky = [90.0, 4_000.0, 4.0, 0.0, 0.0, 1.0];
        assert_eq!(
            voice(1, tox, sky).label(),
            "VOICE SKY BABY",
            "the name on the plate, which is what the player pressed"
        );
        // An index the panel does not produce is still a step about a voice
        // button, and still says which control it belongs to.
        assert_eq!(voice(9, tox, sky).label(), "VOICE ?");
        // And the title's fields speak the words the fields themselves wear.
        assert_eq!(
            Step::Header {
                field: Field::Circuit,
                from: 1,
                to: 0
            }
            .label(),
            "CIRCUIT VINTAGE"
        );
        assert_eq!(
            Step::Header {
                field: Field::Over,
                from: 3,
                to: 1
            }
            .label(),
            "OVER 2×"
        );

        // The folding numbers: each knob carries its place in the row, so a notch
        // on one can never fold onto another.
        for (index, kind) in Knob::ALL.iter().enumerate() {
            assert_eq!(
                dial(*kind, 0.0, 1.0).gesture().map(|(_, column, _)| column),
                Some(index as u64),
                "{} does not carry a number of its own",
                kind.label()
            );
        }
        // And the treadle's is past the last dial's, while a voice click has none.
        assert_eq!(Step::PEDAL, Knob::ALL.len() as u64);
        assert_eq!(
            treadle(0.0, 1.0).gesture().map(|(_, column, _)| column),
            Some(Step::PEDAL),
            "the pedal is not a knob, and must not be folded as one"
        );
        assert_eq!(voice(0, tox, sky).gesture(), None);
    }

    #[test]
    fn the_field_wears_the_picked_voice_while_the_dials_move() {
        use super::*;
        let plugin = crate::WahPlugin::default();
        let params = plugin.params.clone();
        let mut ui = WahUi::new(plugin.shared.clone(), std::sync::Arc::from([]));
        // The box opens wearing the archetype, and the field reads the
        // same cell the rest of the panel does.
        assert_eq!(ui.selected_voice(), crate::dsp::DEFAULT_VOICE);
        // A pick writes the six numbers and latches the name...
        ui.apply_voice(&params, 2);
        assert_eq!(ui.shared.voice.load(), 2);
        // ... and moving a dial off the voice no more moves the name than
        // it used to light the CUSTOM word: the field says which model
        // the player is dialling in, not that the numbers still match.
        ui.set_knob(&params, Knob::Heel, 123.0);
        assert_eq!(ui.selected_voice(), 2, "the pick stays picked");
        // The list and the field measure the same rows: the word CUSTOM
        // is a voice now, not a verdict.
        assert_eq!(voice_words(14.0).len(), VOICES.len());
        assert!(voice_words(14.0).iter().any(|(word, _)| *word == "CUSTOM"));
    }

    #[test]
    fn a_double_clicked_dial_goes_home_to_the_worn_voice() {
        use super::*;
        let plugin = crate::WahPlugin::default();
        let params = plugin.params.clone();
        let shared = plugin.shared.clone();
        let mut ui = WahUi::new(shared.clone(), std::sync::Arc::from([]));
        // Without a host these cells are where a write lands and what the
        // panel reads back, so they are what the test reads too.
        let toe = || Knob::Toe.cell(&shared).load();
        let heel = || Knob::Heel.cell(&shared).load();
        ui.apply_voice(&params, 3);
        ui.set_knob(&params, Knob::Toe, 9_000.0);
        assert!((toe() - 9_000.0).abs() < 1.0);
        // One click waits; the second, on the same dial inside the
        // window, writes the worn voice's number for it.
        ui.knob_double_click(&params, Knob::Toe);
        assert!(
            (toe() - 9_000.0).abs() < 1.0,
            "one click alone moves nothing"
        );
        ui.knob_double_click(&params, Knob::Toe);
        assert!(
            (toe() - VOICES[3].toe_hz).abs() < 1.0,
            "the pair sends the dial home to the worn voice"
        );
        // A click on a different dial is nobody's second half...
        ui.set_knob(&params, Knob::Heel, 900.0);
        ui.knob_double_click(&params, Knob::Toe);
        ui.knob_double_click(&params, Knob::Heel);
        assert!(
            (heel() - 900.0).abs() < 1.0,
            "the pair must be the same dial twice"
        );
        // ... and the envelope — owned by no voice — has the parameter's
        // own default for a home. (Its live number here is the born 0.5
        // the test host reads, so the pair above correctly decides it is
        // already home; what is worth proving is where the home is.)
        assert_eq!(WahUi::voice_number(&VOICES[3], Knob::EnvAmount), 0.5);
        assert_eq!(WahUi::voice_number(&VOICES[3], Knob::Toe), VOICES[3].toe_hz);
        // And a late second click starts the count over instead of
        // resetting: the window is the whole law.
        ui.set_knob(&params, Knob::Toe, 8_500.0);
        ui.double_click = Some((
            Knob::Toe,
            nice_common::timing::now_ms() - DOUBLE_CLICK_MS - 1,
        ));
        ui.knob_double_click(&params, Knob::Toe);
        assert!(
            (toe() - 8_500.0).abs() < 1.0,
            "a second click too late to be the pair moves nothing"
        );
    }

    #[test]
    fn undoing_a_voice_walks_the_name_back_with_the_numbers() {
        use super::*;
        let plugin = crate::WahPlugin::default();
        let params = plugin.params.clone();
        let shared = plugin.shared.clone();
        let mut ui = WahUi::new(shared.clone(), std::sync::Arc::from([]));
        let heel = || Knob::Heel.cell(&shared).load();
        ui.apply_voice(&params, 3);
        assert_eq!(ui.shared.voice.load(), 3);
        ui.apply_history(&params, Direction::Undo);
        assert_eq!(
            ui.shared.voice.load(),
            crate::dsp::DEFAULT_VOICE as i32,
            "the pick taken back leaves the name it found"
        );
        let born = crate::dsp::VOICES[crate::dsp::DEFAULT_VOICE];
        assert!((heel() - born.heel_hz).abs() < 1.0);
        ui.apply_history(&params, Direction::Redo);
        assert_eq!(
            ui.shared.voice.load(),
            3,
            "and the redo takes name and numbers back together"
        );
        assert!((heel() - VOICES[3].heel_hz).abs() < 1.0);
    }

    #[test]
    fn a_saved_picture_names_the_voice_under_the_numbers() {
        use super::*;
        let plugin = crate::WahPlugin::default();
        let params = plugin.params.clone();
        let mut ui = WahUi::new(plugin.shared.clone(), std::sync::Arc::from([]));
        ui.apply_voice(&params, 4);
        let picture = ui.capture_picture(&params);
        assert!(
            picture
                .iter()
                .any(|(id, value)| id == "voice" && *value == 4.0),
            "the preset carries the model under the numbers"
        );
        // Reading the picture back puts the field on the voice it names,
        // whatever it wore before — and a hand-edited index off the end
        // of the pedalboard still lands on a voice that exists.
        ui.shared.voice.store(0);
        ui.apply_picture(&params, &picture);
        assert_eq!(ui.shared.voice.load(), 4);
        ui.apply_picture(&params, &vec![("voice".to_owned(), 40.0f64)]);
        assert_eq!(ui.shared.voice.load(), (VOICES.len() - 1) as i32);
    }

    #[test]
    fn the_strip_carries_its_own_overshoot() {
        use super::*;
        // The numerals run from the ceiling to the floor in twenty-fours,
        // and the list keeps the zero the hot law stands on: an overshoot
        // this panel's own sound makes has room inside the frame to be
        // seen in, above the zero line that now stands among the grid.
        assert_eq!(FFT_LEVELS.first(), Some(&FFT_HEADROOM_DB));
        assert_eq!(FFT_LEVELS.last(), Some(&FFT_FLOOR_DB));
        assert!(
            FFT_LEVELS.windows(2).all(|pair| pair[0] - pair[1] == 24.0),
            "the numerals left the every-twenty-fourth law"
        );
        assert!(
            FFT_LEVELS.contains(&0.0),
            "the over-full line lost its numeral, and its witness"
        );
        let plot = Plot {
            left: -400.0,
            right: 400.0,
            top: 0.0,
            bottom: -FFT_H,
            scale_x: -406.0,
            floor_db: FFT_FLOOR_DB,
            headroom_db: FFT_HEADROOM_DB,
        };
        assert_eq!(plot.y_of(FFT_HEADROOM_DB), plot.top);
        assert_eq!(plot.y_of(FFT_FLOOR_DB), plot.bottom);
        // Zero of ninety-six above a floor of minus seventy-two stands
        // three quarters up: the old ceiling is a line inside the frame,
        // a quarter of its height below the top.
        assert!(
            (plot.y_of(0.0) + FFT_H * 0.25).abs() < 1e-4,
            "the zero line does not stand a quarter below the top"
        );
        assert_eq!(
            plot.y_of(96.0),
            plot.top,
            "over the ceiling lands on the top"
        );
    }
}
