//! The Nice Echo editor view.
//!
//! **This is the family's face, worn by this machine.** It gives every control
//! a place on screen and a readout, so the plugin, its parameters, the host's
//! automation and the standalone settings page can all be exercised. The tape
//! path is selected by Type: Tape has three heads and a spring; Drum has four
//! heads on a magnetic-drum approximation. What this layout shows is
//! honest: the Mode knob points at the panel position the DSP is actually
//! using and names in words what that position routes, and every readout is
//! the parameter's own value, read back each frame. The
//! conventions are the family's: absolute coordinates scaled by a `fit` factor,
//! hit tests run against the same frame's geometry the drawing used, and a
//! value read from the same place the control is written, so the two cannot
//! disagree.
//!
//! frost's window space has its origin at the window's centre and the y axis
//! pointing up, so hit tests compare against `Context::mouse_position` in the
//! same coordinates and nothing is ever negated.
use crate::{EchoParams, EchoSharedState};
use crossbeam::atomic::AtomicCell;
use frost::{Color, Context, Process, Scene, SceneNode, Shape};
use nice_common::chord::Chords;
use nice_common::history::buttons::{Ink, Pair};
use nice_common::history::{Command, Direction, History};
use nice_common::knob::{self, AMBER, BORE, GREEN, MUTED, PANEL, TEXT};
use nice_common::meter::PeakMeter;
use nice_plug::context::gui::GuiContext;
use nice_plug::prelude::{FloatParam, IntParam};
use nice_plugin::controls;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

#[cfg(feature = "standalone")]
use crate::settings::{EchoPreferences, Settings};
#[cfg(feature = "standalone")]
use nice_common::ui::{AudioPanel, Event};

/// The heaviest cut the embedded font has: `FiraCode-VariableFont_wght.ttf`
/// carries a single `wght` axis spanning 300..700, so 700 is as black as it
/// gets.
const TEXT_WEIGHT: f32 = 700.0;

/// The header's name, and the size it is drawn at. The layout measures it —
/// the dropdown group's margin is set from its right edge — so the string
/// and the size live where both the drawing and the measuring can see them.
const TITLE: &str = "NICE ECHO";
const TITLE_SIZE: f32 = 21.0;

/// The pointer travel that carries a dial from one end of its range to the
/// other, in logical pixels; Shift stretches it for fine moves. The family's
/// numbers rather than this window's, so a drag feels the same in any of these
/// plugins whatever it is dragging.
const DIAL_TRAVEL: f32 = knob::TRAVEL;
const DIAL_TRAVEL_FINE: f32 = knob::TRAVEL_FINE;

/// The Drum panel's Selector Switch position a double click lands on, numbered
/// the way the panel numbers them: four, which is the fourth head alone - a
/// single delay tap, the sound a player reaches for first.
const SINGLE_TAP_POSITION: i32 = 4;

/// How far the pointer must carry a dial before the press behind it counts as a
/// turn rather than the first half of a double click: a twenty-fifth of the
/// knob's travel, four percent of its range. Under that the number has barely
/// moved, which is what a hand resting on a button looks like; over it the
/// player was turning the knob and does not want it moved from under them.
const TURN_OF_A_DIAL: f32 = 1.0 / 25.0;

/// The lane's own type: which head is which, how many milliseconds it is from
/// the record head, what gain it sits at, and where the lane's zero is. These
/// are the numbers a player reads off the Drum panel from across a rack, so
/// they are set larger than the captions beside the knobs, and stated once so
/// the rows under the lane can be spaced from them.
const TAP_NUMERAL: f32 = 16.5;
const TAP_READOUT: f32 = 15.0;

/// What a saved picture says about one control, asked by the id the host sees.
/// Pictures are keyed by id and hold the plain values as the panel showed them;
/// a control written twice answers with its last writing, which is the only one
/// a panel can act on. Asked of it today by the words the `Default` row earns
/// (see [`EchoUi::default_tidings`], which needs it in either host) and by the
/// tests that read a picture back to check one.
fn value_in(picture: &nice_common::presets::Values, id: &str) -> Option<f64> {
    picture
        .iter()
        .rev()
        .find(|(key, _)| key == id)
        .map(|(_, value)| *value)
}

/// The three groups across the window. The controls name their own slot, so
/// this list is only the captions — a control cannot be left out of the layout
/// by forgetting to add it to a table. Reverb Volume sits in the output column
/// because in this model that is where it works: the spring is summed at the
/// output and never re-enters the tape loop, so its knob belongs beside the
/// other two that decide what leaves the machine.
const GROUPS: [&str; 3] = ["ECHO", "TONE", "OUTPUT"];

const fn rgb(r: u8, g: u8, b: u8) -> Color {
    Color {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a: 1.0,
    }
}

/// The window's ground is a palette role now — `STAGE`, the ground every
/// plugin's own window paints.
const BG: Color = nice_common::style::STAGE;

/// The one colour that declines a skin: the face of the drum-echo's magic-eye
/// tube, a dark phosphor green-black. It is a picture of a physical device —
/// a light theme lightens the room around the tube, never the tube — so it is
/// named here and deliberately absent from `nice_common::style`. `rgb` exists
/// in this file only to mix it; the glow and rays over it are computed from
/// the drum's level and need no numbers of their own.
const CRT_FACE: Color = rgb(4, 22, 12);

/// The continuous controls. Each names itself, the parameter it owns and its
/// place in the layout, and nothing else about a dial lives here — value, range
/// and formatting come off the parameter itself, so a range change in `lib.rs`
/// cannot leave the view disagreeing with the DSP.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dial {
    DrumInput,
    DrumSwell,
    DrumVolume,
    DrumTone,
    /// The trim standing between the two meters: outside the control grid,
    /// placed on the meter row by `rows`.
    DrumOutput,
    Tempo,
    TapGain(usize),
    TapPosition(usize),

    RepeatRate,
    Intensity,
    EchoVolume,
    Treble,
    Bass,
    ReverbVolume,
}

impl Dial {
    const ALL: [Dial; 19] = [
        Dial::DrumInput,
        Dial::DrumSwell,
        Dial::DrumVolume,
        Dial::DrumTone,
        Dial::DrumOutput,
        Dial::Tempo,
        Dial::TapGain(0),
        Dial::TapGain(1),
        Dial::TapGain(2),
        Dial::TapGain(3),
        Dial::TapPosition(0),
        Dial::TapPosition(1),
        Dial::TapPosition(2),
        Dial::RepeatRate,
        Dial::Intensity,
        Dial::EchoVolume,
        Dial::Treble,
        Dial::Bass,
        Dial::ReverbVolume,
    ];

    fn is_drum(self) -> bool {
        matches!(
            self,
            Self::DrumInput
                | Self::DrumSwell
                | Self::DrumVolume
                | Self::DrumTone
                | Self::DrumOutput
                | Self::Tempo
                | Self::TapGain(_)
                | Self::TapPosition(_)
        )
    }

    fn label(self) -> &'static str {
        match self {
            Dial::DrumInput => "INPUT CONTROL",
            Dial::DrumSwell => "LENGTH OF SWELL",
            Dial::DrumVolume => "VOLUME",
            Dial::DrumTone => "BASS/TREBLE",
            // The foot's word law: the meters are `IN` and `OUT`, and the
            // trim that stands between them is captioned with the output's
            // word too - the row speaks those two words and no others,
            // here and in every panel of the family.
            Dial::DrumOutput => "OUT",
            Dial::Tempo => "TEMPO",
            Dial::TapGain(_) => "TAP GAIN",
            Dial::TapPosition(_) => "TAP TIMING",
            Dial::RepeatRate => "REPEAT RATE",
            Dial::Intensity => "INTENSITY",
            Dial::EchoVolume => "ECHO VOLUME",
            Dial::Treble => "TREBLE",
            Dial::Bass => "BASS",
            Dial::ReverbVolume => "REVERB VOLUME",
        }
    }

    fn tip(self) -> &'static str {
        match self {
            Dial::DrumInput => "Input Control: gain into the valve preamp",
            Dial::DrumSwell => "Length of Swell: repeat feedback; Echo mode has no feedback",
            Dial::DrumVolume => "Volume Echo: delayed signal mixed with the dry signal",
            Dial::DrumTone => "Bass/Treble: one tone balance on the delayed signal",
            Dial::DrumOutput => {
                "Output trim after the machine: -12 to +12 dB, centred at unity; the OUT meter reads the result"
            }
            Dial::Tempo => "Tempo in BPM; the rhythm is a fraction of a 4/4 bar",
            Dial::TapGain(_) => {
                "Vertical drag: gain; double-click: reset gain/timing; right-click: on/off"
            }
            Dial::TapPosition(_) => "Horizontal drag: timing within the timeline",
            Dial::RepeatRate => "Tape speed — slow tape stretches the delay, fast tape shortens it",
            Dial::Intensity => {
                "How much of the echo returns to the record head; past about three quarters the loop feeds itself and howls"
            }
            Dial::EchoVolume => "How much echo head in the output",
            Dial::Treble => "Treble on the record path — centred is passthrough",
            Dial::Bass => "Bass on the record path — centred is passthrough",
            Dial::ReverbVolume => {
                "How much spring tank in the output; the mode knob decides whether there is any to hear"
            }
        }
    }

    fn param<'a>(&self, params: &'a EchoParams) -> &'a FloatParam {
        match self {
            Dial::DrumInput => &params.drum_input,
            Dial::DrumSwell => &params.drum_swell,
            Dial::DrumVolume => &params.drum_volume,
            Dial::DrumTone => &params.drum_tone,
            Dial::DrumOutput => &params.drum_output_volume,
            Dial::Tempo => &params.drum_tempo,
            Dial::TapGain(i) => params.drum_gains()[*i],
            Dial::TapPosition(i) => params.drum_positions()[*i],
            Dial::RepeatRate => &params.repeat_rate,
            Dial::Intensity => &params.intensity,
            Dial::EchoVolume => &params.echo_volume,
            Dial::Treble => &params.treble,
            Dial::Bass => &params.bass,
            Dial::ReverbVolume => &params.reverb_volume,
        }
    }

    fn cell<'a>(&self, shared: &'a EchoSharedState) -> &'a AtomicCell<f32> {
        match self {
            Dial::DrumInput => &shared.drum_input,
            Dial::DrumSwell => &shared.drum_swell,
            Dial::DrumVolume => &shared.drum_volume,
            Dial::DrumTone => &shared.drum_tone,
            Dial::DrumOutput => &shared.drum_output_volume,
            Dial::Tempo => &shared.drum_tempo,
            Dial::TapGain(i) => &shared.drum_tap_gain_db[*i],
            Dial::TapPosition(i) => &shared.drum_tap_positions[*i],
            Dial::RepeatRate => &shared.repeat_rate,
            Dial::Intensity => &shared.intensity,
            Dial::EchoVolume => &shared.echo_volume,
            Dial::Treble => &shared.treble,
            Dial::Bass => &shared.bass,
            Dial::ReverbVolume => &shared.reverb_volume,
        }
    }

    /// The id the host sees this dial under — and so does a saved preset,
    /// which stores the panel by exactly the names `param_map()` publishes.
    /// The test at the bottom of this file keeps this table and the parameter
    /// declarations from ever drifting apart.
    fn id(self) -> &'static str {
        match self {
            Dial::DrumInput => "drum_input",
            Dial::DrumSwell => "drum_swell",
            Dial::DrumVolume => "drum_volume",
            Dial::DrumTone => "drum_tone",
            Dial::DrumOutput => "drum_output_volume",
            Dial::Tempo => "drum_tempo",
            Dial::TapGain(0) => "drum_gain_1",
            Dial::TapGain(1) => "drum_gain_2",
            Dial::TapGain(2) => "drum_gain_3",
            Dial::TapGain(3) => "drum_gain_4",
            Dial::TapPosition(0) => "drum_position_1",
            Dial::TapPosition(1) => "drum_position_2",
            Dial::TapPosition(2) => "drum_position_3",
            Dial::TapGain(_) | Dial::TapPosition(_) => "",
            Dial::RepeatRate => "repeat_rate",
            Dial::Intensity => "intensity",
            Dial::EchoVolume => "echo_volume",
            Dial::Treble => "treble",
            Dial::Bass => "bass",
            Dial::ReverbVolume => "reverb_volume",
        }
    }

    fn readout(self, value: f32) -> String {
        match self {
            // The far playback head in milliseconds: the number the machine's
            // own delay time is quoted as (A-1 puts it at about 340 ms at the
            // slowest speed), so the knob reads in the unit the talk is in.
            Dial::Tempo => format!("{value:.1} BPM"),
            Dial::TapGain(_) => format!("{value:+.1} dB"),
            Dial::DrumOutput => format!("{value:+.1} dB"),
            Dial::TapPosition(_) => format!("{:.1}%", value * 100.0),
            Dial::RepeatRate => format!("{:.0} ms", crate::dsp::tap_seconds(value, 2) * 1000.0),
            _ => format!("{:.0}%", value * 100.0),
        }
    }

    /// The value a double click hands this dial back to, and the number the load
    /// list's `Default` row gives it: the middle of its own range, because a
    /// knob's middle is what a hand reads as "back to where it started", and the
    /// range is the parameter's own — a change there moves this with it.
    ///
    /// Tempo is the exception, by name: its range runs 20 to 400 BPM, so its
    /// middle is 210, which is nobody's idea of a place to come back to. It
    /// returns to the tempo the machine is built with — 100.
    fn home(self, params: &EchoParams) -> f32 {
        match self {
            Dial::Tempo => crate::DEFAULT_TEMPO,
            dial => dial.param(params).range().unnormalize(0.5),
        }
    }
}

/// The switches — what the original builds as physical switching: the twelve-
/// position Mode selector, the two-position Echo switch, and the three-way
/// output-level selector for the machine's H, M and L jacks. The Mode selector
/// has no slot: twelve names do not fit a column, so it gets a stepped rotary
/// of its own at the bottom — turned by drag or wheel, detenting through the
/// twelve positions the way the panel switch does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Switch {
    Style,
    Division,
    Oversampling,
    InputModel,
    Heads,
    Selector,
    Type,
    Mode,
    Echo,
    OutputLevel,
}

impl Switch {
    const ALL: [Switch; 10] = [
        Switch::Style,
        Switch::Division,
        Switch::Oversampling,
        Switch::InputModel,
        Switch::Heads,
        Switch::Selector,
        Switch::Mode,
        Switch::Echo,
        Switch::OutputLevel,
        Switch::Type,
    ];

    fn visible(self, drum: bool) -> bool {
        match self {
            Self::Type => true,
            Self::Style
            | Self::Heads
            | Self::Selector
            | Self::Oversampling
            | Self::Division
            | Self::InputModel => drum,
            _ => !drum,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Switch::Style => "STYLE",
            Switch::Division => "RHYTHM",
            Switch::Oversampling => "OVERSAMPLING",
            Switch::InputModel => "INPUT TUBE",
            Switch::Type => "TYPE",
            Switch::Heads => "SELECTOR SWITCH",
            Switch::Selector => "SELECTOR",
            Switch::Mode => "MODE SELECTOR",
            Switch::Echo => "ECHO/NORMAL",
            Switch::OutputLevel => "OUTPUT LEVEL",
        }
    }

    fn tip(self) -> &'static str {
        match self {
            Switch::Style => {
                "Classic: nominal taps at 75/150/225/300 ms; Modern: editable timeline"
            }
            Switch::InputModel => {
                "Simple: zero-grid bias; Grid-leak: dynamic bias; Full: measured plate/grid laws"
            }
            Switch::Division => "Fraction of a 4/4 bar; dot: dotted, t: triplet",
            Switch::Oversampling => {
                "Drum nonlinear processing rate; 32-sample host latency at every setting"
            }
            Switch::Type => {
                "Tape: RE-201-inspired tape and spring; Drum: Echorec-inspired four-head magnetic drum"
            }
            Switch::Heads => {
                "Switch: head combinations; faders also allow combinations between dial positions; double-click: position 4, one tap"
            }
            Switch::Selector => {
                "Echo: one repeat; Repeat: feedback; Swell: adds all-head diffusion, without a spring; double-click: Repeat"
            }
            Switch::Mode => {
                "Which playback heads and whether the spring reach the output, on the panel's own twelve positions; double-click: position 11"
            }
            Switch::Echo => "NORMAL keeps the dry signal in with the echo; ECHO is 100 % echo",
            Switch::OutputLevel => "The three output jacks, trimmed eight dB apart: H, M, L",
        }
    }

    /// The names on the positions, in the order the parameter's integers run.
    fn positions(self) -> &'static [&'static str] {
        match self {
            Switch::Style => &["Classic", "Modern"],
            Switch::Division => &crate::dsp::DRUM_DIVISION_LABELS,
            Switch::Oversampling => &["Off", "2×", "4×", "8×"],
            Switch::InputModel => &["Simple", "Grid-leak", "Full"],
            Switch::Type => &["Tape", "Drum"],
            Switch::Heads => &crate::DRUM_HEAD_LABELS,
            Switch::Selector => &["Echo", "Repeat", "Swell"],
            Switch::Mode => &crate::MODE_LABELS[..],
            Switch::Echo => &crate::ECHO_SWITCH_LABELS[..],
            Switch::OutputLevel => &crate::OUTPUT_LEVEL_LABELS[..],
        }
    }

    /// The position this switch's Default is: the value the machine was built
    /// with, except where a player has asked the reset machine for a different
    /// starting point. Two are: the Selector Switch on its fourth position -
    /// one head, one tap, the sound the drum machine is built around - and the
    /// Input Tube on the modelled tube rather than the simpler one the machine
    /// is shipped with. Oversampling and Style need no saying: the machine is
    /// born at 8x and Modern, which is what the player asks to come back to.
    ///
    /// Both the double click and the load list's `Default` row answer with this.
    /// The column switches are never asked for a double click - a click there
    /// already means "the next one", and two of those is what a double click
    /// there has always been - but they are asked for a home, and this is it.
    fn home(self) -> i32 {
        match self {
            Switch::Heads => crate::dsp::drum_mask(SINGLE_TAP_POSITION - 1),
            // The last of the three names the tube is offered under.
            Switch::InputModel => 2,
            switch => switch.cell(&crate::EchoPlugin::default().shared).load(),
        }
    }

    fn param<'a>(&self, params: &'a EchoParams) -> &'a IntParam {
        match self {
            Switch::Style => &params.drum_style,
            Switch::Division => &params.drum_division,
            Switch::Oversampling => &params.drum_oversampling,
            Switch::InputModel => &params.drum_input_model,
            Switch::Type => &params.echo_type,
            Switch::Heads => &params.drum_heads,
            Switch::Selector => &params.drum_selector,
            Switch::Mode => &params.mode,
            Switch::Echo => &params.echo_switch,
            Switch::OutputLevel => &params.output_level,
        }
    }

    fn cell<'a>(&self, shared: &'a EchoSharedState) -> &'a AtomicCell<i32> {
        match self {
            Switch::Style => &shared.drum_style,
            Switch::Division => &shared.drum_division,
            Switch::Oversampling => &shared.drum_oversampling,
            Switch::InputModel => &shared.drum_input_model,
            Switch::Type => &shared.echo_type,
            Switch::Heads => &shared.drum_heads,
            Switch::Selector => &shared.drum_selector,
            Switch::Mode => &shared.mode,
            Switch::Echo => &shared.echo_switch,
            Switch::OutputLevel => &shared.output_level,
        }
    }

    /// The id the host sees this switch under, as [`Dial::id`] for the dials.
    fn id(self) -> &'static str {
        match self {
            Switch::Mode => "mode",
            Switch::Echo => "echo_switch",
            Switch::OutputLevel => "output_level",
            Switch::Type => "echo_type",
            Switch::Style => "drum_style",
            Switch::Division => "drum_division",
            Switch::Selector => "drum_selector",
            Switch::Heads => "drum_heads",
            Switch::Oversampling => "drum_oversampling",
            Switch::InputModel => "drum_input_model",
        }
    }

    /// The first and last integer this switch's parameter accepts.
    fn bounds(self, params: &EchoParams) -> (i32, i32) {
        controls::int_bounds(self.param(params))
    }

    /// The name of the position a value is on, clamped because a hand-edited
    /// settings file may hold anything.
    fn readout(self, params: &EchoParams, value: i32) -> String {
        let (min, max) = self.bounds(params);
        let index = (value.clamp(min, max) - min) as usize;
        self.positions()
            .get(index)
            .copied()
            .unwrap_or("?")
            .to_string()
    }
}

/// Which panel position a mode-knob drag has wound to: the drag's travel
/// since the press, added in normalised space to the position the press
/// started on and snapped to the nearest detent — a stepped rotary refuses
/// to settle between two positions. Clamped at both ends, because the
/// switch has stops and a hand dragged past either should stay on the last
/// real position, not wrap or run off the panel.
fn mode_detent(travel: f32, delta_px: f32, start: f32) -> usize {
    let last = (crate::dsp::MODES - 1) as f32;
    let t = (start + delta_px / travel).clamp(0.0, 1.0);
    ((t * last).round() as usize).min(crate::dsp::MODES - 1)
}

fn selector_detent(travel: f32, delta: f32, start: f32) -> usize {
    ((start + delta / travel).clamp(0.0, 1.0) * 2.0).round() as usize
}

/// One thing the operator did to one control, in the two values that describe
/// it: what the control held before, and what it holds now.
///
/// Both are carried, and neither is looked up at replay time, because the world
/// the step returns to may have moved on: a step can be walked a hundred frames
/// later, after automation has touched the same parameter, and a step that had
/// to ask what used to be there would find out too late that nothing remembers.
/// That is the rule [`nice_common::history`] is built on; what lives here is
/// only this panel's vocabulary and the split between its two kinds of act.
///
/// A dial is travel and the Mode knob is a turn, so both name the act they
/// belong to and the stack folds the frames or detents of one hand into the one
/// step worth taking back. The two switches in the columns have positions and no
/// travel — a click of a toggle is a whole act — so they name nothing, every
/// click stands alone, and a step back walks one position.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Step {
    Tap4Reset {
        from: TapValue,
        division: i32,
    },
    Dial {
        dial: Dial,
        from: f32,
        to: f32,
    },
    Switch {
        switch: Switch,
        from: i32,
        to: i32,
    },
    Tap {
        head: usize,
        from: TapValue,
        to: TapValue,
    },
}

impl Step {
    /// Which of the panel's controls this step stands on, in the one number the
    /// stack folds on: the dials counted as they are declared and the switches
    /// counted after them, so a turn of the Mode knob can never be taken for a
    /// dial. Only the two kinds that fold are ever asked, but a number looked up
    /// in one place cannot drift from the control it names.
    fn column(self) -> u64 {
        match self {
            Step::Tap4Reset { .. } => 104,
            Step::Dial { dial, .. } => {
                Dial::ALL.iter().position(|one| *one == dial).unwrap_or(0) as u64
            }
            Step::Tap { head, .. } => 100 + head as u64,
            Step::Switch { switch, .. } => {
                Dial::ALL.len() as u64
                    + Switch::ALL
                        .iter()
                        .position(|one| *one == switch)
                        .unwrap_or(0) as u64
            }
        }
    }
}

impl Command for Step {
    fn label(&self) -> String {
        match self {
            // The panel's own caption and the panel's own readout, joined: the
            // words the control prints next to itself, which are the words the
            // operator just watched move.
            Step::Tap4Reset { .. } => "Tap 4: 0 dB / 300 ms".into(),
            Step::Tap { head, to, .. } => format!("Tap {} {:+.1} dB", head + 1, to.gain),
            Step::Dial { dial, to, .. } => format!("{} {}", dial.label(), dial.readout(*to)),
            Step::Switch { switch, to, .. } => format!(
                "{} {}",
                switch.label(),
                usize::try_from(*to)
                    .ok()
                    .and_then(|position| switch.positions().get(position))
                    .copied()
                    .unwrap_or("?")
            ),
        }
    }

    fn gesture(&self) -> Option<(u8, u64, u64)> {
        match self {
            Step::Tap { .. }
            | Step::Dial { .. }
            | Step::Switch {
                switch: Switch::Mode | Switch::Heads | Switch::Selector,
                ..
            } => Some((0, self.column(), 0)),
            Step::Switch { .. } | Step::Tap4Reset { .. } => None,
        }
    }

    fn fold(&mut self, later: &Self) {
        match (self, later) {
            (Step::Tap { to, .. }, Step::Tap { to: last, .. }) => *to = *last,
            (Step::Dial { to, .. }, Step::Dial { to: last, .. }) => *to = *last,
            (Step::Switch { to, .. }, Step::Switch { to: last, .. }) => *to = *last,
            _ => {}
        }
    }

    fn is_void(&self) -> bool {
        match self {
            Step::Tap4Reset { from, division } => {
                from.gain == 0.0 && from.time == 100.0 && *division == 3
            }
            Step::Tap { from, to, .. } => from == to,
            Step::Dial { from, to, .. } => from == to,
            Step::Switch { from, to, .. } => from == to,
        }
    }
}

/// What the pointer is on. A control of the view's own making: the cog is not a
/// parameter in this sense, so it is named beside them.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Hit {
    Dial(Dial),
    Switch(Switch),
    Tap(usize),
    Tempo,
    Cog,
}

/// Where a control sits, and what it is: the layout as data. Each control names
/// its own column and row, so the compiler — not a table that can be forgotten
/// — is what makes a new parameter appear on screen. `None` means the control
/// sits outside the three-column grid: the Mode selector, a stepped rotary at
/// the bottom centre, turned by drag or wheel rather than clicked.
trait Placement {
    fn slot(&self) -> Option<(usize, usize)>;
}

impl Placement for Dial {
    fn slot(&self) -> Option<(usize, usize)> {
        match self {
            Dial::DrumInput => Some((0, 0)),
            Dial::DrumSwell => Some((0, 1)),
            Dial::DrumVolume => Some((0, 2)),
            Dial::DrumTone => Some((1, 0)),
            Dial::Tempo | Dial::TapGain(_) | Dial::TapPosition(_) | Dial::DrumOutput => None,
            Dial::RepeatRate => Some((0, 0)),
            Dial::Intensity => Some((0, 1)),
            Dial::EchoVolume => Some((0, 2)),
            Dial::Treble => Some((1, 0)),
            Dial::Bass => Some((1, 1)),
            Dial::ReverbVolume => Some((2, 0)),
        }
    }
}

impl Placement for Switch {
    fn slot(&self) -> Option<(usize, usize)> {
        match self {
            Switch::Type | Switch::Mode | Switch::Heads | Switch::Division => None,
            Switch::Selector => Some((2, 0)),
            Switch::Style => None,
            Switch::Oversampling => Some((1, 2)),
            Switch::InputModel => Some((0, 3)),
            Switch::Echo => Some((2, 1)),
            Switch::OutputLevel => Some((2, 2)),
        }
    }
}

/// One control as it sits on screen this frame: where it is, what it says, and
/// what owns it. Drawing and hit testing read the same list, so what can be
/// clicked is what can be seen.
#[derive(Clone)]
struct Row {
    label: &'static str,
    readout: String,
    x: f32,
    y: f32,
    half: f32,
    /// The fraction of the bar to fill: a dial's place in its range.
    fill: f32,
    /// A switch draws one segment per position instead of a fill; a dial has
    /// no positions.
    positions: Option<usize>,
    active: usize,
    hit: Hit,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct TapValue {
    gain: f32,
    time: f32,
}

fn tap_ink(gain: f32, active: bool) -> Color {
    if !active {
        MUTED
    } else if gain > 0.0 {
        GREEN
    } else if gain < 0.0 {
        AMBER
    } else {
        TEXT
    }
}

/// A diagonal gesture edits gain and timing as one undoable act. Tap four's
/// time is tempo; the other three carry their fraction of the timeline.
fn moved_tap(head: usize, start: TapValue, delta: [f32; 2], span: f32, half: f32) -> TapValue {
    TapValue {
        gain: (start.gain + delta[1] * 6.0 / half).clamp(-6.0, 6.0),
        time: if head == 3 {
            (start.time / (1.0 + delta[0] / span).max(0.01)).clamp(20.0, 400.0)
        } else {
            (start.time + delta[0] / span).clamp(0.01, 0.99)
        },
    }
}

#[derive(Clone, Copy)]
enum Drag {
    Tap {
        head: usize,
        start: TapValue,
        anchor: [f32; 2],
    },
    Dial(Dial),
    /// The Mode rotary: a drag winds through the twelve detents, and every
    /// detent it crosses is written as it is crossed — the way turning a
    /// panel switch makes the machine change as your hand moves. The position
    /// the press found rides along with it, because that, and not the previous
    /// detent, is where the one step the turn leaves in the history starts.
    Mode(Switch, i32),
}

pub struct EchoUi {
    shared: Arc<EchoSharedState>,
    icon_font: Arc<[u8]>,
    font: Arc<[u8]>,
    geometry: Option<GeometryCache>,
    meter_geometry: Option<MeterRow>,
    params: Option<Arc<EchoParams>>,
    context: Option<GuiContext>,
    input_meter: PeakMeter,
    output_meter: PeakMeter,
    was_down: bool,
    type_open: bool,
    division_open: bool,
    emulation_open: Option<Switch>,
    /// The tapped-tempo field, wearing `SignedNumber`: one number is all
    /// the control holds, so the door takes digits, a point and a sign —
    /// exactly what its commit parses — and nothing else the keyboard
    /// carries.
    tempo_input: frost::TextInput,
    /// The save icon's list and name field; the whole behaviour is the
    /// shared module's (see nice-common's presets docs), and this panel only
    /// hands it the picture and, on a save, its emptied undo stack.
    saver: nice_common::presets::Saver,
    save_hot: bool,
    load_hot: bool,
    /// A/B against the picture the panel last kept: Space walks out to it
    /// and home, Escape and Enter belong to the away leg — nice-common's
    /// presets docs own the whole behaviour.
    compare: nice_common::presets::Compare,
    was_space: bool,
    was_right: bool,
    tap_dragged: bool,
    last_tap_press: Option<(usize, Instant, [f32; 2])>,
    /// The control a press last landed on, with its moment. A dial answers a
    /// single press with a drag waiting to happen and a rotary with nothing at
    /// all, so a second press of the same one is free to mean something else:
    /// it goes home (see [`EchoUi::double_click`]).
    last_press: Option<(Hit, Instant)>,
    type_scroll: f32,
    type_dragging: bool,
    replay_pointer: nice_common::chord::ReplayPointer,
    drag: Option<Drag>,
    /// The pointer coordinate and the dial's own value at the moment a drag
    /// grabbed: moves are deltas from there, so the value under the finger never
    /// jumps, however the control was last set — and it is the same number a
    /// drag's step starts from.
    drag_anchor: f32,
    drag_start: f32,
    hovered: Option<Hit>,
    /// What the current press started on. A release over the same thing is a
    /// click; a release anywhere else was a drag that wandered off.
    armed: Option<Hit>,
    /// What this window can take back. The stack belongs to the window and not
    /// to the plugin, because it is the hand at this window's controls that is
    /// being undone: two instances of this panel over one set of parameters each
    /// undo their own work, and neither is surprised by the other.
    history: History<Step>,
    /// The chord this panel's window heard, parked there by the event thread.
    /// Shared with the window, so a view rebuilt after a lost device starts
    /// listening on the box its operator has already been pressing.
    chords: Arc<Chords>,
    /// Whether what is being written right now came out of the history rather
    /// than out of the operator's hand. Recording is off while it is set, which
    /// is the whole of what keeps an undo from writing itself down and then
    /// handing back its own taking-back as the next step.
    replaying: bool,
    #[cfg(feature = "standalone")]
    settings_page: bool,
    /// What the machine has just done, in the player's language: which undo
    /// step was taken back, which picture was saved, loaded or merely
    /// selected, and the audio owner's refusals. Kept whatever the host,
    /// because the panel is the only thing that will ever say these words for
    /// a player in someone else's window. See [`Self::set_status`] for where
    /// they are read out.
    status: Option<String>,
    /// The settings page keeps its own button edge: the page is drawn (and the
    /// main view's bookkeeping skipped) before `was_down` is next read.
    #[cfg(feature = "standalone")]
    pressed: bool,
    #[cfg(feature = "standalone")]
    applied: Settings,
    #[cfg(feature = "standalone")]
    panel: Option<AudioPanel<EchoPreferences>>,
}

impl EchoUi {
    pub fn new(shared: Arc<EchoSharedState>, font: Arc<[u8]>) -> Self {
        Self {
            shared,
            icon_font: nice_common::fonts::icon_font(),
            font,
            geometry: None,
            meter_geometry: None,
            params: None,
            context: None,
            input_meter: PeakMeter::new(nice_common::timing::now_ms()),
            output_meter: PeakMeter::new(nice_common::timing::now_ms()),
            was_down: false,
            type_open: false,
            division_open: false,
            emulation_open: None,
            tempo_input: frost::TextInput::default().with_kind(frost::InputKind::SignedNumber),
            saver: nice_common::presets::Saver::new("nice-echo-presets.ron"),
            save_hot: false,
            load_hot: false,
            compare: nice_common::presets::Compare::default(),
            was_space: false,
            was_right: false,
            tap_dragged: false,
            last_tap_press: None,
            last_press: None,
            type_scroll: 0.0,
            type_dragging: false,
            replay_pointer: Default::default(),
            drag: None,
            drag_anchor: 0.0,
            drag_start: 0.0,
            hovered: None,
            armed: None,
            history: Default::default(),
            chords: Arc::new(Chords::new()),
            replaying: false,
            #[cfg(feature = "standalone")]
            settings_page: false,
            status: None,
            #[cfg(feature = "standalone")]
            pressed: false,
            #[cfg(feature = "standalone")]
            applied: Settings::load().0,
            #[cfg(feature = "standalone")]
            panel: None,
        }
    }

    /// Receives the parameters to read their ranges and formats. Every number
    /// this view shows is read back every frame, so host automation moves the
    /// interface whether or not the user is touching it.
    pub fn set_params(&mut self, params: Arc<EchoParams>) {
        self.params = Some(params);
    }

    /// Receives the host's write door on top of the parameters. Writes go
    /// through it wherever it exists; where it does not, the shared cells are
    /// the truth and carry the writes instead.
    pub fn set_gui_context(&mut self, context: GuiContext) {
        self.context = Some(context);
    }

    /// Receives the box the window parks its `Ctrl-Z` in. The view cannot hear
    /// the chord itself — the key events come to the window, and this end only
    /// ever sees a frame — so the window hands over the mailbox and the view
    /// reads it once a frame, at the top, before it reads anything else.
    pub fn set_chords(&mut self, chords: Arc<Chords>) {
        self.chords = chords;
    }

    /// Tell the player what the machine just did, or stop telling them.
    ///
    /// The words are kept in either arrangement; only where they are read out
    /// differs, and neither arrangement shows them twice. Where this process
    /// owns its window they ride the title, after the kept preset's name, which
    /// is the family's rule: `Nice Echo - <preset> - <news>`. Where a host owns
    /// the window they are drawn on the panel itself, because a host prints its
    /// own caption and has nothing to say about a picture inside a plugin it
    /// invited in - a hosted player would otherwise learn of a load only from
    /// the numbers that moved under them. That is why the news is not a
    /// standalone-only field: it used to be, and a rack's player saw none of
    /// it.
    pub fn set_status(&mut self, news: Option<String>) {
        self.status = news;
    }

    fn text(&self, ctx: &mut Context, x: f32, y: f32, text: String, size: f32, color: Color) {
        ctx.text(x, y, &self.font, text, size, TEXT_WEIGHT, color, 0.5);
    }

    fn text_width(&self, ctx: &Context, text: &str, size: f32) -> f32 {
        ctx.text_width(&self.font, text, size, TEXT_WEIGHT)
    }

    /// Where a control's value is authoritative: the shared cell in standalone,
    /// where the view is the only writer and nice-plug gives a parameter no
    /// public setter; the host's parameter everywhere else, where automation
    /// writes it and a paused host would leave a mirrored cell stale.
    fn dial_value(&self, params: &EchoParams, dial: Dial) -> f32 {
        controls::value(
            dial.param(params),
            crate::STANDALONE_MODE.load(Ordering::Relaxed),
            || dial.cell(&self.shared).load(),
        )
    }

    fn switch_value(&self, params: &EchoParams, switch: Switch) -> i32 {
        controls::value(
            switch.param(params),
            crate::STANDALONE_MODE.load(Ordering::Relaxed),
            || switch.cell(&self.shared).load(),
        )
    }

    /// Which machine the panel is showing: the drum machine, or the tape one.
    /// Nearly everything below the header hangs on this — which controls exist,
    /// which of them a Default is allowed to touch, and what the tap lane has to
    /// say about itself.
    fn drum_machine(&self, params: &EchoParams) -> bool {
        self.switch_value(params, Switch::Type) == 1
    }

    /// A dial write worth remembering: the door the wheel walks and the door a
    /// replay of the history walks, with the value the control held read *before*
    /// the write so that the step carries both of its values. The settings file
    /// is written after it, from here and not from the caller, because what the
    /// history puts back is as much what the player left this panel with as what
    /// their own hand left there.
    fn set_dial(&mut self, params: &EchoParams, dial: Dial, value: f32) {
        let from = self.dial_value(params, dial);
        let to = self.write_dial(params, dial, value);
        self.record(Step::Dial { dial, from, to });
        self.save_preferences();
    }

    /// Decide what a press of `hit` means for the double click, and remember it
    /// so the next press can be compared with this one.
    ///
    /// Two presses of the same control inside half a second are a double click,
    /// and the memory is spent on it; anything else starts the pair again. The
    /// window is the one Windows itself counts a double click at rather than the
    /// tap lane's shorter one, and no place is compared, because a hand aiming
    /// at a knob the width of a fingertip lands less exactly than one hitting a
    /// lane - and because the control's own identity, the thing under the
    /// pointer twice, is the whole question. What a *turn* is, the drag's frames
    /// answer: they forget the press the moment the pointer has carried the
    /// control (see the `Drag::Dial` and `Drag::Mode` arms).
    fn double_click(&mut self, hit: Hit, now: Instant) -> bool {
        let window = Duration::from_millis(500);
        let double = self
            .last_press
            .is_some_and(|(last, when)| last == hit && now.duration_since(when) < window);
        self.last_press = if double { None } else { Some((hit, now)) };
        double
    }

    /// The write on its own: clamp through the parameter's own range, ride the
    /// host's automation door when there is one, and always leave the cell saying
    /// the same thing — in a host the next block's mirror confirms it, in
    /// standalone the cell *is* the sound. A drag goes through here rather than
    /// through [`Self::set_dial`], because the step a drag belongs to starts where
    /// the press found the dial, not where last frame left it. Answers with the
    /// value that was actually written, because that is the value a step has to be
    /// written down as: the number the pointer asked for may never have existed on
    /// the parameter, and a step holding it would move the dial somewhere it
    /// cannot go.
    fn write_dial(&mut self, params: &EchoParams, dial: Dial, value: f32) -> f32 {
        self.maybe_depart(params);
        controls::write(self.context.as_ref(), dial.param(params), value, |value| {
            dial.cell(&self.shared).store(value)
        })
    }

    fn set_switch(&mut self, params: &EchoParams, switch: Switch, position: i32) {
        let from = self.switch_value(params, switch);
        let to = controls::set(
            self.context.as_ref(),
            switch.param(params),
            position,
            |value| switch.cell(&self.shared).store(value),
        );
        self.record(Step::Switch { switch, from, to });
        self.save_preferences();
    }

    /// A switch write without the automation door's begin/end pair, the settings
    /// file or the record: a drag brackets its whole travel in one pair of those
    /// and saves once at the release, rather than announcing every detent
    /// it crosses as a separate gesture the host would have to undo one by
    /// one. A turn of the Mode knob writes through here and records its one step
    /// itself, from the position the press found. Answers with the position that
    /// was actually written, clamped into the parameter's own range so a stale
    /// cell or a hand-edited file cannot put a switch in a position it does not
    /// have.
    fn write_switch(&mut self, params: &EchoParams, switch: Switch, position: i32) -> i32 {
        self.maybe_depart(params);
        controls::write(
            self.context.as_ref(),
            switch.param(params),
            position,
            |value| switch.cell(&self.shared).store(value),
        )
    }

    /// Write a step down, unless it was the history that moved the value: a
    /// step that recorded itself would leave the operator undoing an undo,
    /// and the step back they asked for would be the thing that got taken
    /// back. Nor while the comparison is showing the remembered picture: the
    /// excursion writes nothing down, so stepping back off it leaves the
    /// stack exactly as the step into it found it.
    fn record(&mut self, step: Step) {
        if !self.replaying && !self.compare.comparing() {
            self.history.record_control(step, self.drag.is_some());
        }
    }

    /// Close the active automation gesture before replay and require release
    /// before another pointer edit can start.
    fn cancel_drag(&mut self, params: &EchoParams) {
        if let Some(drag) = self.drag.take()
            && let Some(context) = &self.context
        {
            match drag {
                Drag::Tap { head, .. } => {
                    controls::end(Some(context), Dial::TapGain(head).param(params));
                    controls::end(Some(context), Self::tap_time_dial(head).param(params));
                }
                Drag::Dial(dial) => controls::end(Some(context), dial.param(params)),
                Drag::Mode(switch, _) => controls::end(Some(context), switch.param(params)),
            }
        }
        self.armed = None;
        self.replay_pointer.cancel();
        self.history.break_gesture();
    }

    /// Walk one step of the history, whichever way was asked for.
    ///
    /// The tip is read, run, and only then is the stack told to move: a step there
    /// was none of has not happened, and a stack that moved anyway would leave the
    /// operator standing one step away from the picture in front of them. Running
    /// it means the same two doors the operator's own hand uses, with recording off
    /// for the duration — so a host hears a replay as the writes they are, while
    /// the walk itself is never written down again.
    fn apply_history(&mut self, params: &EchoParams, direction: Direction) {
        let had_drag = self.drag.is_some();
        self.cancel_drag(params);
        let Some(step) = match direction {
            Direction::Undo => self.history.undo(),
            Direction::Redo => self.history.redo(),
        }
        .copied() else {
            // The empty answer is news too: a player who reached for a step
            // that is not there should hear that, not watch nothing happen.
            self.set_status(Some(match direction {
                Direction::Undo => "Nothing left to undo".into(),
                Direction::Redo => "Nothing to redo".into(),
            }));
            if had_drag {
                self.save_preferences();
            }
            return;
        };
        // A step taken is worth naming, whichever host this is: it is the
        // answer to the chord the player just played.
        self.set_status(Some(format!("{} — {}", direction.word(), step.label())));
        self.replaying = true;
        match (step, direction) {
            (Step::Tap4Reset { from, division }, Direction::Undo) => {
                self.restore_tap4(params, from, division)
            }
            (Step::Tap4Reset { .. }, Direction::Redo) => self.restore_tap4(
                params,
                TapValue {
                    gain: 0.0,
                    time: 100.0,
                },
                3,
            ),
            (Step::Tap { head, from, .. }, Direction::Undo) => self.set_tap(params, head, from),
            (Step::Tap { head, to, .. }, Direction::Redo) => self.set_tap(params, head, to),
            (Step::Dial { dial, from, .. }, Direction::Undo) => self.set_dial(params, dial, from),
            (Step::Dial { dial, to, .. }, Direction::Redo) => self.set_dial(params, dial, to),
            (Step::Switch { switch, from, .. }, Direction::Undo) => {
                self.set_switch(params, switch, from)
            }
            (Step::Switch { switch, to, .. }, Direction::Redo) => {
                self.set_switch(params, switch, to)
            }
        }
        self.replaying = false;
        self.history.commit(direction);
    }

    /// Standalone persistence: what the player sets is what the next launch
    /// seeds from. The audio fields ride along untouched because this only ever
    /// reads and writes the flattened preferences half of the file.
    /// The panel's whole picture, in the vocabulary a preset is written in:
    /// every dial at its plain value and every switch at its position, each
    /// under the id the host sees — and `apply_picture` below is the same
    /// vocabulary read back.
    fn capture_picture(&self, params: &EchoParams) -> nice_common::presets::Values {
        let mut values: nice_common::presets::Values = Dial::ALL
            .iter()
            .map(|dial| (dial.id().to_owned(), self.dial_value(params, *dial) as f64))
            .collect();
        values.extend(Switch::ALL.iter().map(|switch| {
            (
                switch.id().to_owned(),
                self.switch_value(params, *switch) as f64,
            )
        }));
        values
    }

    /// The picture the load list's `Default` row means for one of the two
    /// machines: every control at the place this machine starts from. Most
    /// controls start where they were built; the switches of the machine in
    /// question start at their own home, and its TYPE at itself, because a reset
    /// is nobody asking to become the other machine.
    fn default_picture(&self, drum: bool) -> nice_common::presets::Values {
        let born = crate::EchoPlugin::default();
        let mut values: nice_common::presets::Values = Dial::ALL
            .iter()
            .map(|dial| (dial.id().to_owned(), dial.cell(&born.shared).load() as f64))
            .collect();
        values.extend(Switch::ALL.iter().map(|switch| {
            let at = match switch {
                // Which machine this is, is not up for a reset to decide.
                Switch::Type => drum as i32,
                // The switches this machine owns start at home; the other one's
                // keep the numbers they were built with, so a reset never moves
                // controls the player cannot see.
                _ if switch.visible(drum) => switch.home(),
                _ => switch.cell(&born.shared).load(),
            };
            (switch.id().to_owned(), at as f64)
        }));
        values
    }

    /// Load the defaults for the machine the player is looking at: the Tape
    /// panel's Default is the tape machine's, the Drum panel's is the drum
    /// machine's with one tap selected and the tube worked hard. A single flat
    /// picture for both would either move the player to another model under
    /// their hand or leave half of its controls off-screen.
    fn load_default(&mut self, params: &EchoParams) {
        let picture = self.default_picture(self.drum_machine(params));
        self.apply_picture(params, &picture);
    }

    /// What the `Default` row is worth to the player, in the few words a
    /// caption has room for: the choices it makes that are not the machine's
    /// factory ones, each spelled as the panel prints it. A machine whose
    /// Default is simply how it was built says that instead, which is the
    /// honest thing to answer a reset with.
    fn default_tidings(&self, params: &EchoParams, drum: bool) -> String {
        let picture = self.default_picture(drum);
        let born = crate::EchoPlugin::default();
        let moved: Vec<String> = Switch::ALL
            .iter()
            .filter(|switch| switch.visible(drum) && **switch != Switch::Type)
            .filter_map(|switch| {
                let at = value_in(&picture, switch.id())? as i32;
                (at != switch.cell(&born.shared).load())
                    .then(|| format!("{} {}", switch.label(), switch.readout(params, at)))
            })
            .collect();
        if moved.is_empty() {
            "As this machine was built".to_owned()
        } else {
            moved.join(", ")
        }
    }

    /// Write a whole picture in one go — a load, or either leg of the A/B
    /// comparison. Every control travels the same door an operator edit uses,
    /// so the host hears each parameter move; the panel records no undo steps
    /// for a jump across the whole board and saves its preferences once, at
    /// the end. Ids it does not own it leaves alone.
    fn apply_picture(&mut self, params: &EchoParams, values: &nice_common::presets::Values) {
        self.replaying = true;
        for (id, value) in values {
            if let Some(dial) = Dial::ALL.iter().find(|dial| dial.id() == id) {
                controls::set(
                    self.context.as_ref(),
                    dial.param(params),
                    *value as f32,
                    |value| dial.cell(&self.shared).store(value),
                );
            } else if let Some(switch) = Switch::ALL.iter().find(|switch| switch.id() == id) {
                controls::set(
                    self.context.as_ref(),
                    switch.param(params),
                    *value as i32,
                    |value| switch.cell(&self.shared).store(value),
                );
            }
        }
        self.replaying = false;
        self.save_preferences();
    }

    /// The comparison's memory is the picture the panel gave up, and an edit
    /// is one of the two ways a panel gives one up: the first touch after a
    /// settle writes down the untouched picture it is walking away from,
    /// before that touch lands. Later touches in the same excursion say
    /// nothing — the picture given up was the one the first touch left — and
    /// while a remembered picture is being shown an edit belongs to that
    /// picture, which the comparison keeps on its own side of the step.
    fn maybe_depart(&mut self, params: &EchoParams) {
        if self.replaying || self.compare.anchored() {
            return;
        }
        let abandoned = self.stored_preset(params);
        let values = self.capture_picture(params);
        self.compare.replaced(abandoned, values);
    }

    /// The slot name the plugin's state carries: a DAW or the rack restored
    /// it with the session, the standalone seeded it from the settings file.
    /// `None` until the first save or load — the panel belongs to no slot.
    fn stored_preset(&self, params: &EchoParams) -> Option<String> {
        match params.current_preset.read() {
            Ok(name) => name.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    /// Say which slot this picture is kept under, where the host can save it.
    fn store_preset(&self, params: &EchoParams, name: Option<String>) {
        match params.current_preset.write() {
            Ok(mut slot) => *slot = name,
            Err(poisoned) => *poisoned.into_inner() = name,
        }
    }

    /// The caption this panel would like, preset first and news behind it:
    /// `Drum Classic 1`, or `Drum Classic 2 - Saved preset Drum Classic 2`,
    /// with a picture belonging to no slot under the module's live word.
    /// `nice-plugin` reads it back through the window state's `title_suffix`
    /// (see [`Self::state_caption`]) and prefixes the plugin's name, which is
    /// the family's rule for a caption - and it asks whether the host took it,
    /// which is how this panel knows whether to draw the news itself.
    ///
    /// A caption is no place for a paragraph, so the news is capped at the 75
    /// characters the panel's old amber line capped it at. The panel's own
    /// drawing of [`Self::status`] is not capped this way: it shrinks to its
    /// band instead, which keeps a long refusal legible rather than cutting it
    /// mid-word.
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

    /// Say this panel's caption out loud, by leaving it where the window layer
    /// reads it: `nice-plugin` asks the window state for `title_suffix` each
    /// frame, renames its own window from it in the standalone, and offers the
    /// same words to the host when a host owns the window instead (see
    /// [`Self::caption`] for the words themselves).
    fn state_caption(&self) {
        let suffix = self.caption();
        let mut title = self.shared.window_title.lock().unwrap();
        if title.as_deref() != Some(suffix.as_str()) {
            *title = Some(suffix);
        }
    }

    fn save_preferences(&mut self) {
        #[cfg(feature = "standalone")]
        if crate::STANDALONE_MODE.load(Ordering::Relaxed) {
            let shared = &self.shared;
            let mut settings = Settings::load().0;
            settings.mode = Some(shared.mode.load());
            settings.echo_type = Some(shared.echo_type.load());
            settings.drum_input = Some(shared.drum_input.load());
            settings.drum_swell = Some(shared.drum_swell.load());
            settings.drum_volume = Some(shared.drum_volume.load());
            settings.drum_output_volume = Some(shared.drum_output_volume.load());
            settings.drum_tone = Some(shared.drum_tone.load());
            settings.drum_style = Some(shared.drum_style.load());
            settings.drum_tempo = Some(shared.drum_tempo.load());
            settings.drum_division = Some(shared.drum_division.load());
            settings.drum_tap_gain_db =
                Some(std::array::from_fn(|i| shared.drum_tap_gain_db[i].load()));
            settings.drum_tap_positions =
                Some(std::array::from_fn(|i| shared.drum_tap_positions[i].load()));
            settings.drum_selector = Some(shared.drum_selector.load());
            settings.drum_input_model = Some(shared.drum_input_model.load());
            settings.drum_heads = Some(shared.drum_heads.load());
            settings.drum_oversampling = Some(
                nice_common::oversample::Oversampling::from_index(shared.drum_oversampling.load())
                    .factor() as u32,
            );

            settings.repeat_rate = Some(shared.repeat_rate.load());
            settings.intensity = Some(shared.intensity.load());
            settings.echo_volume = Some(shared.echo_volume.load());
            settings.reverb_volume = Some(shared.reverb_volume.load());
            settings.treble = Some(shared.treble.load());
            settings.bass = Some(shared.bass.load());
            settings.echo_switch = Some(shared.echo_switch.load());
            settings.output_level = Some(shared.output_level.load());
            if let Some(params) = self.params.as_ref() {
                settings.current_preset = self.stored_preset(params);
            }
            if let Err(error) = settings.save() {
                self.set_status(Some(error));
            }
        }
    }

    /// The next (or, with `step` of `-1`, previous) position of a switch,
    /// wrapping — the way a thumb comes back round a rotary switch.
    fn step_position(params: &EchoParams, switch: Switch, current: i32, step: i32) -> i32 {
        let (min, max) = switch.bounds(params);
        let span = max - min + 1;
        min + (current.clamp(min, max) - min + step).rem_euclid(span)
    }

    /// Initial rows, read from the controls' own slots: three groups across
    /// the window, each a caption and its controls. Built once and read by both
    /// the hit tests and the drawing, so the two cannot drift apart. The Mode
    /// knob is not in here — it has no slot, and gets its own geometry.
    fn rows(&self, params: &EchoParams, layout: &Layout, drum: bool) -> Vec<Row> {
        let mut rows: Vec<Row> = Vec::new();
        if drum {
            for (slot, dial) in [
                (0, Dial::DrumInput),
                (1, Dial::DrumSwell),
                (2, Dial::DrumVolume),
                (4, Dial::DrumTone),
            ] {
                let value = self.dial_value(params, dial);
                rows.push(Row {
                    label: dial.label(),
                    readout: dial.readout(value),
                    x: layout.drum_x(slot),
                    y: layout.drum_y(),
                    half: layout.drum_radius(),
                    fill: dial.param(params).range().normalize(value).clamp(0.0, 1.0),
                    positions: None,
                    active: 0,
                    hit: Hit::Dial(dial),
                });
            }
            // The output trim stands between the two meters: centred on the
            // row at the same size as every other dial, its sweep clearing
            // the bars by the centre reservation `meter_geometry` makes, and
            // its caption and readout hanging in the strip the row's raised
            // bottom margin now provides.
            let value = self.dial_value(params, Dial::DrumOutput);
            rows.push(Row {
                label: Dial::DrumOutput.label(),
                readout: Dial::DrumOutput.readout(value),
                x: 0.0,
                y: layout.drum_meter_y(),
                half: layout.drum_radius(),
                fill: Dial::DrumOutput
                    .param(params)
                    .range()
                    .normalize(value)
                    .clamp(0.0, 1.0),
                positions: None,
                active: 0,
                hit: Hit::Dial(Dial::DrumOutput),
            });
            let value = self.switch_value(params, Switch::Selector).clamp(0, 2);
            rows.push(Row {
                label: "ECHO/REP/SWELL",
                readout: ["ECHO", "REP", "SWELL"][value as usize].into(),
                x: layout.drum_x(5),
                y: layout.drum_y(),
                half: layout.drum_radius(),
                fill: value as f32 / 2.0,
                positions: Some(3),
                active: value as usize,
                hit: Hit::Switch(Switch::Selector),
            });
            return rows;
        }
        for dial in Dial::ALL.into_iter().filter(|dial| dial.is_drum() == drum) {
            let Some((column, index)) = dial.slot() else {
                continue;
            };
            let value = self.dial_value(params, dial);
            let fill = dial.param(params).range().normalize(value).clamp(0.0, 1.0);
            rows.push(Row {
                label: dial.label(),
                readout: dial.readout(value),
                x: layout.column_x(column),
                y: layout.row_y(index),
                half: layout.bar_half,
                fill,
                positions: None,
                active: 0,
                hit: Hit::Dial(dial),
            });
        }
        for switch in Switch::ALL
            .into_iter()
            .filter(|switch| switch.visible(drum))
        {
            let Some((column, index)) = switch.slot() else {
                continue;
            };
            let (min, max) = switch.bounds(params);
            let value = self.switch_value(params, switch).clamp(min, max);
            let span = (max - min).max(1) as f32;
            rows.push(Row {
                label: switch.label(),
                readout: switch.readout(params, value),
                x: layout.column_x(column),
                y: layout.row_y(index),
                half: layout.bar_half,
                fill: (value - min) as f32 / span,
                positions: Some((max - min + 1) as usize),
                active: (value - min) as usize,
                hit: Hit::Switch(switch),
            });
        }
        // Top row first, then left to right: the order the eye meets them, and
        // the order a tabbing pointer should follow.
        rows.sort_by(|a, b| {
            b.y.partial_cmp(&a.y)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(a.x.partial_cmp(&b.x).unwrap_or(std::cmp::Ordering::Equal))
        });
        rows
    }

    fn cached_geometry(
        &mut self,
        params: &EchoParams,
        width: f32,
        height: f32,
        drum: bool,
        measure: &mut dyn FnMut(&str, f32) -> f32,
    ) -> (Layout, Timeline, Arc<Vec<Row>>) {
        let compact = drum && self.switch_value(params, Switch::Style) == 0;
        if self.geometry.as_ref().is_none_or(|cache| {
            cache.layout.width != width
                || cache.layout.height != height
                || cache.drum != drum
                || cache.layout.compact != compact
        }) {
            let layout = Layout::for_view(width, height, compact, measure);
            self.geometry = Some(GeometryCache {
                rows: Arc::new(self.rows(params, &layout, drum)),
                timeline: layout.timeline(),
                layout,
                drum,
            });
            self.meter_geometry = None;
        }
        let standalone = crate::STANDALONE_MODE.load(Ordering::Relaxed);
        let cache = self.geometry.as_mut().unwrap();
        for row in Arc::make_mut(&mut cache.rows) {
            match row.hit {
                Hit::Dial(dial) => {
                    let value = controls::value(dial.param(params), standalone, || {
                        dial.cell(&self.shared).load()
                    });
                    let fill = dial.param(params).range().normalize(value).clamp(0.0, 1.0);
                    if row.fill != fill {
                        row.fill = fill;
                        row.readout = dial.readout(value);
                    }
                }
                Hit::Switch(switch) => {
                    let (min, max) = switch.bounds(params);
                    let value = controls::value(switch.param(params), standalone, || {
                        switch.cell(&self.shared).load()
                    })
                    .clamp(min, max);
                    let active = (value - min) as usize;
                    if row.active != active {
                        row.active = active;
                        row.fill = (value - min) as f32 / (max - min).max(1) as f32;
                        row.readout = if drum && switch == Switch::Selector {
                            ["ECHO", "REP", "SWELL"][active].into()
                        } else {
                            switch.readout(params, value)
                        };
                    }
                }
                _ => unreachable!("rows contain only dials and switches"),
            }
        }
        (cache.layout, cache.timeline, Arc::clone(&cache.rows))
    }

    fn draw_function_dial(&self, ctx: &mut Context, row: &Row, hot: bool, fit: f32) {
        let r = row.half;
        for i in 0..3 {
            let a = (i as f32 * 135.0 - 135.0).to_radians();
            let color = if i == row.active { GREEN } else { MUTED };
            ctx.line(
                row.x + a.sin() * r * 1.06,
                row.y + a.cos() * r * 1.06,
                row.x + a.sin() * r * 1.22,
                row.y + a.cos() * r * 1.22,
                color,
                2.0 * fit,
                0.45,
            );
        }
        ctx.circle(row.x, row.y, r, PANEL, 0.5);
        ctx.circle(row.x, row.y, r * 0.66, BORE, 0.52);
        let a = (row.active as f32 * 135.0 - 135.0).to_radians();
        ctx.line(
            row.x,
            row.y,
            row.x + a.sin() * r * 0.9,
            row.y + a.cos() * r * 0.9,
            if hot { AMBER } else { TEXT },
            3.0 * fit,
            0.55,
        );
        self.text(
            ctx,
            row.x,
            row.y - r - 14.0 * fit,
            row.label.into(),
            13.0 * fit,
            MUTED,
        );
        self.text(
            ctx,
            row.x,
            row.y - r - 30.0 * fit,
            row.readout.clone(),
            14.0 * fit,
            TEXT,
        );
    }

    fn draw_timeline(&self, ctx: &mut Context, params: &EchoParams, line: Timeline) {
        let fit = line.fit;
        let seconds = crate::dsp::drum_seconds(
            self.dial_value(params, Dial::Tempo),
            self.switch_value(params, Switch::Division),
        );
        let mask = self.switch_value(params, Switch::Heads);
        ctx.line(line.left, line.y, line.right, line.y, MUTED, fit, 0.35);
        ctx.line(
            line.left,
            line.y - 4.0 * fit,
            line.left,
            line.y + 4.0 * fit,
            MUTED,
            fit,
            0.36,
        );
        // The lane's zero, spelled as the milliseconds it counts from and set
        // on the row they are written on, so it reads as that row's own start.
        self.text(
            ctx,
            line.left,
            line.y - line.half - 31.0 * fit,
            "0 ms".into(),
            TAP_READOUT * fit,
            MUTED,
        );
        // Fixed reference ticks stay put when a head is dragged away.
        for head in 0..3 {
            let x = line.x((head + 1) as f32 * 0.25);
            ctx.line(
                x,
                line.y - 5.0 * fit,
                x,
                line.y + 5.0 * fit,
                MUTED,
                fit,
                0.37,
            );
        }
        for head in 0..4 {
            let gain = self.dial_value(params, Dial::TapGain(head));
            let position = if head == 3 {
                1.0
            } else {
                self.dial_value(params, Dial::TapPosition(head))
            };
            let x = line.x(position);
            let active = mask & (1 << head) != 0;
            let hot = self.hovered == Some(Hit::Tap(head))
                || matches!(self.drag, Some(Drag::Tap { head: h, .. }) if h == head);
            let ink = tap_ink(gain, active);
            ctx.line(
                x,
                line.y - line.half,
                x,
                line.y + line.half,
                if hot { MUTED } else { BORE },
                3.0 * fit,
                0.4,
            );
            for step in [-1.0, 0.0, 1.0] {
                let y = line.y + step * line.half;
                ctx.line(x - 4.0 * fit, y, x + 4.0 * fit, y, MUTED, fit, 0.41);
            }
            let y = line.y + gain / 6.0 * line.half;
            if active {
                ctx.line(x, line.y, x, y, ink, 3.0 * fit, 0.43);
            }
            ctx.rectangle(
                x,
                y,
                if active { 8.0 } else { 6.0 } * fit,
                3.5 * fit,
                ink,
                0.45,
            );
            self.text(
                ctx,
                x,
                line.y + line.half + 14.0 * fit,
                format!("{gain:+.1} dB"),
                TAP_READOUT * fit,
                ink,
            );
            self.text(
                ctx,
                x,
                line.y - line.half - 14.0 * fit,
                (head + 1).to_string(),
                TAP_NUMERAL * fit,
                ink,
            );
            self.text(
                ctx,
                x,
                line.y - line.half - 31.0 * fit,
                format!("{:.0} ms", seconds * position * 1000.0),
                TAP_READOUT * fit,
                ink,
            );
        }
        let (tempo, half) = line.tempo();
        ctx.rectangle(tempo[0], tempo[1], half[0], half[1], PANEL, 0.4);
        let focused = self.tempo_input.focused();
        let draft = if focused {
            self.tempo_input.buffer().chars().take(8).collect()
        } else {
            format!("{:.1}", self.dial_value(params, Dial::Tempo))
        };
        // The caret columns below measure from the draft's advance box, so
        // the drawn glyphs belong in that box too: `Canvas::text` centers
        // visible ink, and a draft edged with spaces would otherwise slide
        // its digits out from under the caret (the preset name field's
        // anchor has the identical treatment).
        let left = tempo[0] - self.text_width(ctx, &draft, 14.0 * fit) / 2.0;
        let lead = draft.chars().take_while(|&c| c == ' ').count();
        let body = draft[lead..].trim_end();
        if !body.is_empty() {
            let lead_w = self.text_width(ctx, &draft[..lead], 14.0 * fit);
            let body_w = self.text_width(ctx, body, 14.0 * fit);
            self.text(
                ctx,
                left + lead_w + body_w / 2.0,
                tempo[1],
                body.to_owned(),
                14.0 * fit,
                if focused { AMBER } else { TEXT },
            );
        }
        if focused {
            let columns: [f32; 9] = std::array::from_fn(|index| {
                left + self.text_width(
                    ctx,
                    &draft.chars().take(index).collect::<String>(),
                    14.0 * fit,
                )
            });
            let column = |index: usize| columns[index.min(8)];
            if let Some((start, end)) = self.tempo_input.selection_range() {
                let a = column(start);
                let b = column(end);
                ctx.rectangle(
                    (a + b) / 2.0,
                    tempo[1],
                    (b - a) / 2.0,
                    9.0 * fit,
                    Color { a: 0.2, ..AMBER },
                    0.46,
                );
            }
            if self.tempo_input.blink_on() {
                let x = column(self.tempo_input.cursor_column());
                ctx.line(
                    x,
                    tempo[1] - 8.0 * fit,
                    x,
                    tempo[1] + 8.0 * fit,
                    AMBER,
                    fit,
                    0.5,
                );
            }
        }
        self.text(
            ctx,
            tempo[0],
            tempo[1] + 18.0 * fit,
            "BPM".into(),
            9.0 * fit,
            MUTED,
        );
        if focused {
            ctx.line(
                tempo[0] - half[0],
                tempo[1] - half[1],
                tempo[0] + half[0],
                tempo[1] - half[1],
                AMBER,
                2.0 * fit,
                0.5,
            );
        }
        let (at, half) = line.division();
        nice_common::dropdown::draw_field(
            ctx,
            &self.font,
            at,
            half,
            fit,
            0.4,
            Switch::Division.readout(params, self.switch_value(params, Switch::Division)),
            field_text_size(Switch::Division) * fit,
        );
        self.text(
            ctx,
            at[0],
            at[1] + 18.0 * fit,
            "RHYTHM".into(),
            FIELD_CAPTION_SIZE * fit,
            MUTED,
        );
    }

    fn tap_time_dial(head: usize) -> Dial {
        if head == 3 {
            Dial::Tempo
        } else {
            Dial::TapPosition(head)
        }
    }

    fn tap_value(&self, params: &EchoParams, head: usize) -> TapValue {
        TapValue {
            gain: self.dial_value(params, Dial::TapGain(head)),
            time: self.dial_value(params, Self::tap_time_dial(head)),
        }
    }

    fn write_tap(&mut self, params: &EchoParams, head: usize, value: TapValue) -> TapValue {
        TapValue {
            gain: self.write_dial(params, Dial::TapGain(head), value.gain),
            time: self.write_dial(params, Self::tap_time_dial(head), value.time),
        }
    }

    fn set_tap(&mut self, params: &EchoParams, head: usize, value: TapValue) {
        for dial in [Dial::TapGain(head), Self::tap_time_dial(head)] {
            controls::begin(self.context.as_ref(), dial.param(params));
        }
        let from = self.tap_value(params, head);
        let to = self.write_tap(params, head, value);
        for dial in [Dial::TapGain(head), Self::tap_time_dial(head)] {
            controls::end(self.context.as_ref(), dial.param(params));
        }
        self.record(Step::Tap { head, from, to });
        self.save_preferences();
    }

    fn toggle_head(&mut self, params: &EchoParams, head: usize) {
        let mask = self.switch_value(params, Switch::Heads);
        self.set_switch(params, Switch::Heads, mask ^ (1 << head));
    }

    fn reset_tap(&mut self, params: &EchoParams, head: usize) {
        if head < 3 {
            self.set_tap(
                params,
                head,
                TapValue {
                    gain: 0.0,
                    time: (head + 1) as f32 * 0.25,
                },
            );
        } else {
            // Reset the global timing pair too: preserving an arbitrary
            // division could put the tempo needed for 300ms outside its range.
            let from = self.tap_value(params, 3);
            let division = self.switch_value(params, Switch::Division);
            self.restore_tap4(
                params,
                TapValue {
                    gain: 0.0,
                    time: 100.0,
                },
                3,
            );
            self.record(Step::Tap4Reset { from, division });
        }
    }

    fn restore_tap4(&mut self, params: &EchoParams, value: TapValue, division: i32) {
        for dial in [Dial::TapGain(3), Dial::Tempo] {
            controls::begin(self.context.as_ref(), dial.param(params));
        }
        controls::begin(self.context.as_ref(), Switch::Division.param(params));
        self.write_tap(params, 3, value);
        self.write_switch(params, Switch::Division, division);
        for dial in [Dial::TapGain(3), Dial::Tempo] {
            controls::end(self.context.as_ref(), dial.param(params));
        }
        controls::end(self.context.as_ref(), Switch::Division.param(params));
        self.save_preferences();
    }

    fn commit_tempo(&mut self, params: &EchoParams) {
        if let Ok(value) = self.tempo_input.buffer().trim().parse::<f32>()
            && value.is_finite()
        {
            controls::begin(self.context.as_ref(), Dial::Tempo.param(params));
            self.set_dial(params, Dial::Tempo, value);
            controls::end(self.context.as_ref(), Dial::Tempo.param(params));
        }
        self.tempo_input.set_focus(false);
    }

    /// The shared audio-settings page: the same panel nice-nam, nice-tuner,
    /// nice-wah and the rack run, with this app's preferences flattened into it.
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
            panel.note = self.status.clone();
            panel
        });
        panel.live_frames = Some(self.shared.buffer_frames.load(Ordering::Relaxed));
        let size = self.shared.logical_size();
        let window = nice_common::ui::window_geometry(
            [size.width, size.height],
            *self.shared.window_pos.lock().unwrap(),
            panel.draft.window,
        );
        // No extra rows. Every application control here is a plugin parameter,
        // and a parameter is set on the main view — where the host's automation
        // door is — and remembered in this same file. Giving the panel a second
        // door to one number is how a settings file ends up disagreeing with the
        // sound, which is why nice-nam's `extras` is empty too.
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
            // Whatever the page had to say was the page's business; leaving it
            // retires the sentence, title and panel alike.
            self.set_status(None);
        }
        self.panel = Some(panel);
    }
}

/// Geometry lives for the window size and model, independent of animation.
struct GeometryCache {
    layout: Layout,
    drum: bool,
    rows: Arc<Vec<Row>>,
    timeline: Timeline,
}

/// Shared geometry for drawing and hit testing.
#[derive(Clone, Copy)]
struct Layout {
    title_y: f32,
    width: f32,
    height: f32,
    compact: bool,
    fit: f32,
    y_head: f32,
    column_half: f32,
    bar_half: f32,
    /// The Mode knob, bottom centre: the one control outside the grid, with
    /// a number and a caption stacked under it the way the family's knobs
    /// stack a readout, so the geometry lives with the rest of the geometry.
    mode_radius: f32,
    mode_y: f32,
    fields: HeaderFields,
    /// The right edge of the "NICE ECHO" title, measured in the face that
    /// draws it. The dropdown group hangs off this rather than off a fixed
    /// number: title and group are the header's two halves, and one margin
    /// keeps them apart at every size.
    title_end: f32,
}

/// The header dropdowns' half-widths, each measured from the widest option
/// its field can ever show, at the size that field draws it. A field
/// therefore grows to its own content: nothing clips, nothing floats, and
/// adding an option to a switch resizes its field with no layout edit
/// anywhere. The BPM field is not here: it is typed into, and holds the
/// tempo's digits whatever the window asks them to say.
#[derive(Clone, Copy)]
struct HeaderFields {
    model: f32,
    input: f32,
    oversampling: f32,
    style: f32,
    rhythm: f32,
}

/// The size at which each header dropdown draws its value, unscaled — one
/// place, so a field's measured width and the drawing of its text can never
/// disagree about how big that field's words are.
fn field_text_size(switch: Switch) -> f32 {
    match switch {
        Switch::Type => 16.0,
        Switch::InputModel | Switch::Oversampling => 13.0,
        Switch::Style | Switch::Division => 12.0,
        _ => 13.0,
    }
}

const FIELD_CAPTION_SIZE: f32 = 9.0;

/// The strings one field must hold — its options, at the field's own size,
/// already `fit`-scaled — for [`nice_common::dropdown::field_half_width`].
/// The caption is deliberately absent: it is what the field *is*, not what it
/// can say, and a name longer than the longest option (OVERSAMPLING) borrows
/// the inter-field air rather than stretching every box to the header's
/// loudest word.
fn field_strings(options: &'static [&'static str], size: f32) -> Vec<(&'static str, f32)> {
    options.iter().map(|option| (*option, size)).collect()
}

/// The face's own advance: `FiraCode-VariableFont_wght.ttf` is monospace at
/// 0.6 em, so a test with no window measures exactly what the view will
/// measure from the real face — no padding for a glyph wider than the one
/// shipped. If the embedded face ever changes, this constant changes with it.
#[cfg(test)]
fn estimate_text_width(text: &str, size: f32) -> f32 {
    0.6 * size * text.chars().count() as f32
}

impl Layout {
    #[cfg(test)]
    fn new(width: f32, height: f32) -> Self {
        Self::for_view(width, height, false, &mut estimate_text_width)
    }

    #[cfg(test)]
    fn for_view_test(width: f32, height: f32, compact: bool) -> Self {
        Self::for_view(width, height, compact, &mut estimate_text_width)
    }

    /// `measure` turns a string and a size into a width: the real face from
    /// the view, a monospace estimate from a test with no window. The header's
    /// dropdown fields measure their own options and captions through it
    /// ([`HeaderFields`]), which is the whole of why they need measuring.
    fn for_view(
        width: f32,
        height: f32,
        compact: bool,
        measure: &mut dyn FnMut(&str, f32) -> f32,
    ) -> Self {
        let minimum_height = if compact {
            crate::CLASSIC_MIN_HEIGHT
        } else {
            crate::MIN_SIZE.height
        };
        // One scale for controls, text and chrome, even in a maximized rectangle
        // whose aspect differs from the normal, aspect-locked editor.
        let fit = 0.66
            * (width / crate::MIN_SIZE.width)
                .min(height / minimum_height)
                .max(0.01);
        let span = width / 2.0 - 22.0 * fit;
        let words =
            |switch: Switch| field_strings(switch.positions(), field_text_size(switch) * fit);
        let fields = HeaderFields {
            model: nice_common::dropdown::field_half_width(measure, &words(Switch::Type), fit),
            input: nice_common::dropdown::field_half_width(
                measure,
                &words(Switch::InputModel),
                fit,
            ),
            oversampling: nice_common::dropdown::field_half_width(
                measure,
                &words(Switch::Oversampling),
                fit,
            ),
            style: nice_common::dropdown::field_half_width(measure, &words(Switch::Style), fit),
            rhythm: nice_common::dropdown::field_half_width(measure, &words(Switch::Division), fit),
        };
        Self {
            title_y: height / 2.0 - 26.0 * fit,
            width,
            height,
            compact,
            fit,
            y_head: height / 2.0 - 150.0 * fit,
            column_half: span / GROUPS.len() as f32 - 10.0 * fit,
            bar_half: (span / GROUPS.len() as f32 - 10.0 * fit) * 0.42,
            mode_radius: 34.0 * fit,
            // Tape's mode dial must still clear its grid in the shorter window.
            mode_y: (-height / 2.0 + 190.0 * fit).min(height / 2.0 - 312.0 * fit),
            fields,
            title_end: -width / 2.0 + 22.0 * fit + measure(TITLE, TITLE_SIZE * fit),
        }
    }

    fn extra_height(&self) -> f32 {
        let design_height = if self.compact {
            400.0 * crate::CLASSIC_MIN_HEIGHT / crate::MIN_SIZE.height
        } else {
            400.0
        };
        (self.height - design_height * self.fit).max(0.0)
    }

    /// The header's right-hand chrome: folder, save, undo, redo — and the
    /// cog, where the app owns its audio. These ride the same centre line as
    /// the dropdown boxes to their left — frost anchors text at its centre,
    /// so sharing `title_y` is sharing the visual middle — and stand two
    /// larger than the 24·fit boxes, 26·fit glyphs packed at a 32·fit pitch
    /// and hugging the window's right margin: a supporting line, quiet
    /// against controls the player reads. The cog takes the rightmost slot
    /// and extra air before it: another kind of control earns its own space.
    fn toolbar(&self, cog: bool) -> Pair {
        const ICON: f32 = 26.0;
        const PITCH: f32 = 32.0;
        const TOUCH: f32 = 14.0;
        const COG_AIR: f32 = 10.0;
        // The face ships one weight, and the engine declines to fake another:
        // an ask of 700 draws exactly what 400 does. The ink keeps the default.
        let mut pair = Pair::toolbar(
            [0.0, self.title_y],
            Ink {
                z: 1.0,
                ..Default::default()
            },
        );
        pair.pitch = PITCH * self.fit;
        pair.size = ICON * self.fit;
        pair.touch = TOUCH * self.fit;
        let right = self.chrome_right();
        pair.at[0] = right
            - pair.pitch
            - if cog {
                COG_AIR * self.fit + pair.pitch
            } else {
                0.0
            };
        pair
    }

    /// The centre of the header's rightmost icon slot: a 26·fit margin to
    /// the window's edge, then half of the 26·fit glyph. The cog stands here
    /// when it exists; the redo takes it when it does not.
    fn chrome_right(&self) -> f32 {
        self.width / 2.0 - (26.0 + 13.0) * self.fit
    }

    /// The band the one line of news is centred in, when a host owns the window
    /// and the panel has to say it itself: from the ink of the row above - the
    /// credit and the kept name, 16 type standing 28 under the title line - down
    /// to the highest ink of the controls below.
    ///
    /// Below is whichever reaches higher, the rotary's outermost tick (drawn at
    /// 1.22 radii) or the top row of dials, because the two trade places between
    /// the machines and between the two heights of window: on the drum the
    /// selector's ticks stand barely a line above the news' old fixed row, on the
    /// tape the first dial row is far lower. Centring in the band is therefore
    /// the only rule that reads the same in all four.
    fn news_band(&self, rotary: (f32, f32), rows: &[Row]) -> (f32, f32) {
        let above = self.title_y - (28.0 + 8.0) * self.fit;
        let below = rows.iter().fold(rotary.0 + rotary.1 * 1.22, |top, row| {
            top.max(row.y + row.half)
        });
        (above, below)
    }

    fn meter_y(&self, height: f32) -> f32 {
        // The family's foot — the drum row's own number, since the trim
        // caption put the drum's bars here too: the bar stands twenty-eight
        // of fit above the bottom edge, the house numerals hang sixteen
        // under it, and their baseline keeps the twelve of border that
        // nice-eq's law keeps everywhere else.
        -height / 2.0 + 28.0 * self.fit
    }

    fn drum_meter_y(&self) -> f32 {
        // Anchor the scale to the bottom, with room for its numerals and the
        // output trim's caption and readout hanging under it — the knob stands
        // centred on this row at full dial size — and a margin below them.
        -self.height / 2.0 + 72.0 * self.fit
    }

    fn timeline(&self) -> Timeline {
        Timeline {
            left: self.drum_x(0),
            right: self.drum_x(6),
            // The lane hangs from the meter row rather than the space
            // between the dial rows: the gain text (`-2.6 dB`), the lane's
            // own ink, the head numerals and `ms` text, the meters and their
            // numerals all ride this one anchor, so the block moves as one.
            // A shorter window now lifts the whole lower half toward the
            // analog row instead of leaving a gap over the lane. The reach
            // makes the gain text's gap under the analog readouts equal to
            // the `ms` row's gap down to the trim knob's ticked crown at
            // every window keeping the 620:288 aspect.
            y: self.drum_meter_y() + 113.0 * self.fit,
            tempo_field: self.header_field(3, self.title_y),
            division_field: self.header_field(4, self.title_y),
            half: 20.0 * self.fit,
            fit: self.fit,
        }
    }

    fn drum_x(&self, slot: usize) -> f32 {
        let pitch = (self.width - 40.0 * self.fit) / 7.0;
        (slot as f32 - 3.0) * pitch
    }
    fn drum_y(&self) -> f32 {
        // Keep the analog row close to the header; the tap lane follows it
        // rather than opening an expanding gap across the middle of the
        // view. The 91 puts the row's ink 27·fit under the subtitle's —
        // a quarter off the 36 this line used to keep.
        self.title_y - 91.0 * self.fit - self.extra_height() * if self.compact { 0.5 } else { 0.25 }
    }
    fn drum_radius(&self) -> f32 {
        30.0 * self.fit
    }
    /// The dropdown fields after Type, each as wide as its own content
    /// ([`HeaderFields`]) and walked at a constant gap, with room for the
    /// chrome even at the minimum window width. Shared by drawing, popup
    /// and hits.
    fn header_field(&self, slot: usize, title_y: f32) -> ([f32; 2], [f32; 2]) {
        // The BPM field is typed into, not dropped down: it holds the tempo's
        // digits — five of them at its fourteen-point size — and no caret,
        // so its box is the one the digits need, not a measured string.
        const TEMPO: f32 = 24.0;
        let halves = [
            self.fields.input,
            self.fields.oversampling,
            self.fields.style,
            TEMPO * self.fit,
            self.fields.rhythm,
        ];
        // The group walks from the model selector's own right edge, so the
        // selector's measured width moves the whole row with it.
        let mut left = self.group_left() + 2.0 * self.fields.model + 8.0 * self.fit;
        for half in &halves[..slot] {
            left += 2.0 * half + 6.0 * self.fit;
        }
        (
            [left + halves[slot], title_y],
            [
                halves[slot],
                nice_common::dropdown::FIELD_HALF_HEIGHT * self.fit,
            ],
        )
    }

    /// Where the dropdown group begins: a fixed margin past the title's
    /// measured right edge, so the title may be reworded and the group keeps
    /// its distance without anyone re-picking a constant.
    fn group_left(&self) -> f32 {
        self.title_end + 16.0 * self.fit
    }
    fn emulation(&self, switch: Switch, title_y: f32) -> ([f32; 2], [f32; 2]) {
        self.header_field(
            match switch {
                Switch::InputModel => 0,
                Switch::Oversampling => 1,
                Switch::Style => 2,
                _ => unreachable!("only emulation settings live in these dropdowns"),
            },
            title_y,
        )
    }

    fn type_selector(&self, title_y: f32) -> ([f32; 2], [f32; 2]) {
        (
            [self.group_left() + self.fields.model, title_y],
            [
                self.fields.model,
                nice_common::dropdown::FIELD_HALF_HEIGHT * self.fit,
            ],
        )
    }

    fn column_x(&self, index: usize) -> f32 {
        let span = self.width / 2.0 - 22.0 * self.fit;
        (index as f32 + 0.5) / GROUPS.len() as f32 * 2.0 * span - span
    }

    fn row_y(&self, index: usize) -> f32 {
        self.y_head - (index as f32 + 1.0) * 33.0 * self.fit
    }

    /// Lay the meter row out from both borders inward.
    ///
    /// `in_label` and `out_label` are the measured widths of the two labels and
    /// `numeral` half the width of the widest numeral the meter paints — the
    /// widget centres a numeral on its tick, so the `-48` at one end and the `0`
    /// at the other reach half a numeral past the bar. A bar drawn to the border
    /// therefore hangs outside the window, so the row is built from the borders
    /// in and what does not fit comes off the bars, never over the edge.
    ///
    /// The house word law holds on both feet: `IN` reads from the left border
    /// and its rail stands after it, `OUT` reads from the right border and its
    /// rail stands before it. The words live at the edges and nowhere between
    /// the rails.
    ///
    /// `dial` is the width to reserve at the row's centre for the drum's output
    /// trim — its sweep and the caption and readout hanging under it — and the
    /// bars shorten for it before they come near it. The tape row passes
    /// nothing; the strip is empty there.
    fn meter_row(&self, in_label: f32, out_label: f32, numeral: f32, dial: f32) -> MeterRow {
        // The control columns' own gutter, so `IN` starts where the first
        // column starts.
        let edge = 22.0 * self.fit;
        let gap = 16.0 * self.fit;
        // What the row has always wanted: 250 px of bar at the 900 px design
        // size. A window too narrow for that, its labels and its numerals takes
        // the difference out of both bars, which is what keeps the right one on
        // screen instead of over the edge.
        let wanted = self.width / 4.0 - 100.0 * self.fit;
        let available =
            (self.width - 2.0 * edge - 3.0 * gap - in_label - out_label - 4.0 * numeral - dial)
                / 4.0;
        let half = wanted.min(available).max(0.0);
        let left = -self.width / 2.0 + edge;
        let right = self.width / 2.0 - edge;
        MeterRow {
            half,
            in_label: left + in_label / 2.0,
            in_bar: left + in_label + gap + numeral + half,
            out_bar: right - out_label - gap - numeral - half,
            out_label: right - out_label / 2.0,
        }
    }
}

#[derive(Clone, Copy)]
struct Timeline {
    left: f32,
    right: f32,
    y: f32,
    tempo_field: ([f32; 2], [f32; 2]),
    division_field: ([f32; 2], [f32; 2]),
    half: f32,
    fit: f32,
}
impl Timeline {
    fn span(self) -> f32 {
        self.right - self.left
    }
    fn x(self, position: f32) -> f32 {
        self.left + self.span() * position
    }
    fn tempo(self) -> ([f32; 2], [f32; 2]) {
        self.tempo_field
    }
    fn division(self) -> ([f32; 2], [f32; 2]) {
        self.division_field
    }
}

/// The meter row's four places, both bars the same length by construction. A
/// bar's scale reaches `numeral` past its end — the width the caller handed to
/// [`Layout::meter_row`], which is what it draws there.
#[derive(Clone, Copy)]
struct MeterRow {
    /// Half the length of either bar.
    half: f32,
    in_label: f32,
    in_bar: f32,
    out_label: f32,
    out_bar: f32,
}

/// The scene behind the view: the same flat wash every nice plugin opens on, so
/// the editor and a screenshot of it agree on the background.
pub fn static_scene() -> Scene {
    Scene {
        root: SceneNode {
            shape: Some(Shape::Background { color: BG }),
            ..Default::default()
        },
        ..Default::default()
    }
}

impl Process for EchoUi {
    fn process(&mut self, ctx: &mut Context, dt: f32) {
        // A refusal from the audio owner arrives in a slot the panel wrote
        // nothing to; it belongs to the view until the view shows it.
        #[cfg(feature = "standalone")]
        if let Some(error) = crate::standalone::control::take_error() {
            self.set_status(Some(error));
            self.applied = Settings::default();
            self.panel = None;
        }
        #[cfg(feature = "standalone")]
        if crate::STANDALONE_MODE.load(Ordering::Relaxed) && self.settings_page {
            // The page owns the panel, the chord included: an ask heard here is
            // emptied out rather than kept, because a step that walked the
            // controls while the operator was choosing an audio device would
            // arrive as news when the page closed.
            self.chords.clear();
            self.draw_settings_page(ctx);
            return;
        }
        let Some(params) = self.params.clone() else {
            self.text(ctx, 0.0, 0.0, "NICE ECHO".into(), 24.0, MUTED);
            return;
        };
        // One step, if the operator asked for one — by the chord the window heard
        // on its event stream, or by a click on the arrows at the panel's right
        // hand end. It runs here, above everything the frame reads, so the picture
        // drawn below is the picture after the walk. Requests are handled in event order.
        // The undo chords keep their old rule about fields that own the keys,
        // and stand down outright while the comparison shows a remembered
        // picture: an undo pressed there would spend a step of the stack the
        // excursion promised to leave untouched.
        let ask = if self.tempo_input.focused() || self.saver.naming() || self.compare.comparing() {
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
        let drum = self.switch_value(&params, Switch::Type) == 1;
        // The header's fields measure their own strings in the face they will
        // be drawn in — a rebuild of the cached geometry is the one time per
        // window size this costs anything, and a wider option in a switch is
        // the only thing that can make a field grow.
        let font = Arc::clone(&self.font);
        let (layout, timeline, rows) =
            self.cached_geometry(&params, w, h, drum, &mut |text, size| {
                ctx.text_width(&font, text, size, TEXT_WEIGHT)
            });
        let fit = layout.fit;
        let compact = layout.compact;
        if self.shared.editor_compact.swap(compact, Ordering::Relaxed) != compact {
            self.cancel_drag(&params);
            self.tempo_input.set_focus(false);
            self.division_open = false;
            self.shared
                .editor_resize
                .store(Some(crate::editor_size(w, compact)));
        }

        // ---- geometry, once, shared by drawing and hit testing ----
        let y_title = layout.title_y;
        let y_meter = if drum {
            // The meters ride on the trim's caption line rather than the
            // knob's: the knob widget hangs `OUT` at radius + 14·fit =
            // 44·fit under the centre, which stands on the row line, so the
            // bar — and the `IN` and `OUT` labels that ride it — drop by
            // that much to join it.
            layout.drum_meter_y() - 44.0 * fit
        } else {
            layout.meter_y(h)
        };
        let cog = crate::STANDALONE_MODE.load(Ordering::Relaxed);
        let cog_x = layout.chrome_right();
        let mode_x = if drum { layout.drum_x(6) } else { 0.0 };
        let mode_y = if drum { layout.drum_y() } else { layout.mode_y };
        let mode_radius = if drum {
            layout.drum_radius()
        } else {
            layout.mode_radius
        };

        // The header's chrome scales with the panel, as the dropdowns do.
        let arrows = layout.toolbar(cog);

        let rotary = if drum { Switch::Heads } else { Switch::Mode };
        let rotary_value = self.switch_value(&params, rotary);
        let mode_index = if drum {
            crate::dsp::drum_mode(rotary_value)
        } else {
            Some(rotary_value.clamp(0, 11) as usize)
        };
        let (type_at, type_half) = layout.type_selector(y_title);
        // The preset list and its name field hold the panel exactly as a
        // dropdown does: nothing behind them answers a press while they are up.
        let popup_was_open = self.type_open
            || self.division_open
            || self.emulation_open.is_some()
            || self.saver.active();
        let (tempo_at, tempo_half) = timeline.tempo();
        let (division_at, division_half) = timeline.division();

        // ---- pointer bookkeeping: an edge on press, a delta against this
        // frame's position for drags, hover straight from containment ----
        let mouse = if popup_was_open {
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

        // An arrow gets the first claim on a press: it stands where nothing else is
        // clickable, and a step taken here must not also grab whatever the corner
        // ever grows next to it.
        if pressed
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
        // — the naming, the file, the contract. `popup_was_open` above already
        // hid `mouse` while a list is up, so this cannot fire into itself.
        if pressed
            && self.history.can_undo()
            && let Some(at) = mouse
            && nice_common::presets::Saver::save_hit(&arrows, at)
        {
            self.saver.open();
        } else if pressed
            && let Some(at) = mouse
            && nice_common::presets::Saver::load_hit(&arrows, at)
        {
            self.saver.open_load();
        }

        // The A/B comparison. Space walks between the live picture and the
        // one the panel last kept — by a save or a load; Escape, while away,
        // returns to the current picture; Enter settles the shown one down as
        // current, with a load's contract: the undo stack goes with the road
        // travelled. None of the three belongs to the panel while a list, a
        // name field or the tempo box has the keys, or a drag is on its way.
        // The saver's own flows own their keys outright: a space typed into
        // a half-named preset belongs to the name, not to the comparison.
        let space = ctx.key_down(frost::KeyCode::Space);
        if !popup_was_open
            && !self.saver.active()
            && !self.tempo_input.focused()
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
                    // The remembered picture may have belonged to no slot, in
                    // which case there is no name to report: the name row
                    // already reads `live`, and the news says no more than it.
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

        let mut hover = None;
        self.save_hot = self.history.can_undo()
            && !popup_was_open
            && mouse.is_some_and(|at| nice_common::presets::Saver::save_hit(&arrows, at));
        self.load_hot = !popup_was_open
            && mouse.is_some_and(|at| nice_common::presets::Saver::load_hit(&arrows, at));
        if let Some([mx, my]) = mouse {
            for row in rows.iter() {
                if if drum {
                    knob::contains([row.x, row.y], row.half, [mx, my])
                } else {
                    (mx - row.x).abs() <= layout.column_half && (my - row.y).abs() <= 11.0 * fit
                } {
                    hover = Some(row.hit);
                }
            }
            if hover.is_none() && knob::contains([mode_x, mode_y], mode_radius, [mx, my]) {
                hover = Some(Hit::Switch(rotary));
            }
            if cog
                && hover.is_none()
                && (mx - cog_x).abs() <= 16.0 * fit
                && (my - y_title).abs() <= 16.0 * fit
            {
                hover = Some(Hit::Cog);
            }
        }
        if !popup_was_open
            && mouse.is_some_and(|[mx, my]| {
                (mx - type_at[0]).abs() <= type_half[0] && (my - type_at[1]).abs() <= type_half[1]
            })
        {
            hover = Some(Hit::Switch(Switch::Type));
        }
        if drum && !popup_was_open {
            for switch in [Switch::InputModel, Switch::Oversampling, Switch::Style] {
                let (at, half) = layout.emulation(switch, y_title);
                if mouse.is_some_and(|[x, y]| {
                    (x - at[0]).abs() <= half[0] && (y - at[1]).abs() <= half[1]
                }) {
                    hover = Some(Hit::Switch(switch));
                }
            }
        }
        if drum
            && !compact
            && !popup_was_open
            && let Some([x, y]) = mouse
        {
            for head in 0..4 {
                let position = if head == 3 {
                    1.0
                } else {
                    self.dial_value(&params, Dial::TapPosition(head))
                };
                if (x - timeline.x(position)).abs() <= 12.0 * fit
                    && y <= timeline.y + timeline.half + 7.0 * fit
                    && y >= timeline.y - timeline.half - 22.0 * fit
                {
                    hover = Some(Hit::Tap(head));
                }
            }
            if (x - tempo_at[0]).abs() <= tempo_half[0] && (y - tempo_at[1]).abs() <= tempo_half[1]
            {
                hover = Some(Hit::Tempo);
            }
            if (x - division_at[0]).abs() <= division_half[0]
                && (y - division_at[1]).abs() <= division_half[1]
            {
                hover = Some(Hit::Switch(Switch::Division));
            }
        }
        self.hovered = hover;
        let right = ctx.mouse_button_down(frost::MouseButton::Right);
        if right
            && !self.was_right
            && !popup_was_open
            && self.drag.is_none()
            && let Some(Hit::Tap(head)) = hover
        {
            self.toggle_head(&params, head);
            self.last_tap_press = None;
        }
        self.was_right = right;
        if pressed && self.tempo_input.focused() && hover != Some(Hit::Tempo) {
            self.commit_tempo(&params);
        }
        if pressed && hover == Some(Hit::Tempo) {
            // A press here focuses the field, which is what a hand reaching for
            // the tempo means to do. A second press on it is the same ask every
            // other control answers with a reset, and the tempo's home is the
            // machine's own 100 BPM rather than the 210 its range is half; the
            // field stays focused with the number written in it, so a player who
            // meant to type has only to type.
            if self.double_click(Hit::Tempo, Instant::now()) {
                let home = Dial::Tempo.home(&params);
                self.set_dial(&params, Dial::Tempo, home);
                self.tempo_input.adopt(format!("{home:.1}"));
            } else {
                self.tempo_input
                    .adopt(format!("{:.1}", self.dial_value(&params, Dial::Tempo)));
            }
            for _ in 0..self.tempo_input.buffer().chars().count() {
                self.tempo_input.select_left();
            }
            self.tempo_input.set_focus(true);
        }
        if !drum {
            self.tempo_input.set_focus(false);
            self.division_open = false;
            self.emulation_open = None;
        }
        if self.tempo_input.focused() {
            if ctx.key_down(frost::KeyCode::Escape) {
                self.tempo_input.set_focus(false);
            } else if self.tempo_input.process_keys(ctx, dt) {
                self.commit_tempo(&params);
            }
        }

        if pressed && hover == Some(Hit::Switch(Switch::Division)) {
            self.division_open = true;
        }
        if pressed
            && let Some(Hit::Switch(
                switch @ (Switch::InputModel | Switch::Oversampling | Switch::Style),
            )) = hover
        {
            self.emulation_open = Some(switch);
        }
        if pressed && hover == Some(Hit::Switch(Switch::Type)) {
            self.type_open = true;
        }
        if pressed {
            if !matches!(hover, Some(Hit::Tap(_))) {
                self.last_tap_press = None;
            }
            // A press on anything else - the lane, the cog, a dropdown - is a
            // different act, and ends any pair being counted. The tempo field
            // counts its own pair, being reset like the rest.
            if !matches!(hover, Some(Hit::Dial(_) | Hit::Switch(_) | Hit::Tempo)) {
                self.last_press = None;
            }
            self.armed = hover.filter(|hit| {
                !matches!(
                    hit,
                    Hit::Switch(
                        Switch::Type
                            | Switch::Division
                            | Switch::InputModel
                            | Switch::Oversampling
                            | Switch::Style
                    ) | Hit::Tap(_)
                        | Hit::Tempo
                )
            });
            self.drag_anchor = mouse.map(|[mx, _]| mx).unwrap_or(0.0);
            if let Some(Hit::Tap(head)) = hover
                && let Some(at) = mouse
            {
                let double = self.last_tap_press.is_some_and(|(previous, when, point)| {
                    previous == head
                        && when.elapsed() < Duration::from_millis(350)
                        && (point[0] - at[0]).abs() < 4.0 * fit
                        && (point[1] - at[1]).abs() < 4.0 * fit
                });
                if double {
                    // The first click already toggled this head; the second
                    // restores its enable state before resetting gain/timing.
                    self.toggle_head(&params, head);
                    self.reset_tap(&params, head);
                    self.last_tap_press = None;
                } else {
                    self.last_tap_press = Some((head, Instant::now(), at));
                    self.tap_dragged = false;
                    self.drag = Some(Drag::Tap {
                        head,
                        start: self.tap_value(&params, head),
                        anchor: at,
                    });
                    for dial in [Dial::TapGain(head), Self::tap_time_dial(head)] {
                        controls::begin(self.context.as_ref(), dial.param(&params));
                    }
                }
            } else if let Some(Hit::Dial(dial)) = hover {
                if self.double_click(Hit::Dial(dial), Instant::now()) {
                    // Two presses, no turn between them: the dial goes back to
                    // its home through the door a hand edit uses, so the undo
                    // stack holds the number that was given up. The press is
                    // spent, so it will not also click on the way out; and no
                    // drag is opened, because holding the button down after a
                    // reset and wandering off turns nothing.
                    self.armed = None;
                    let home = dial.home(&params);
                    self.set_dial(&params, dial, home);
                } else {
                    self.drag_start = self.dial_value(&params, dial);
                    self.drag = Some(Drag::Dial(dial));
                    controls::begin(self.context.as_ref(), dial.param(&params));
                }
            } else if let Some(Hit::Switch(switch)) = hover
                && (switch == rotary || (drum && switch == Switch::Selector))
            {
                if self.double_click(Hit::Switch(switch), Instant::now()) {
                    // The same for a rotary, which a single press leaves where
                    // it was: the pointer asks for the position the control
                    // likes to live in, and the twelve-position Selector Switch
                    // is answered with one tap.
                    self.armed = None;
                    let home = switch.home();
                    self.set_switch(&params, switch, home);
                } else {
                    let last = if switch == Switch::Selector {
                        2
                    } else {
                        crate::dsp::MODES as i32 - 1
                    };
                    let detent = if switch == Switch::Selector {
                        self.switch_value(&params, switch)
                    } else {
                        mode_index.unwrap_or(0) as i32
                    };
                    self.drag = Some(Drag::Mode(switch, detent.clamp(0, last)));
                    controls::begin(self.context.as_ref(), switch.param(&params));
                }
            }
        }
        // A drag is a delta from where the press started, in normalised space,
        // so the number under the pointer never jumps however the control was
        // last set.
        if let Some(dragged) = self.drag
            && let Some([mx, my]) = mouse
        {
            let travel = if fine { DIAL_TRAVEL_FINE } else { DIAL_TRAVEL } * fit;
            match dragged {
                Drag::Tap {
                    head,
                    start,
                    anchor,
                } => {
                    let from = self.tap_value(&params, head);
                    let delta = [mx - anchor[0], my - anchor[1]];
                    if delta[0].abs().max(delta[1].abs()) > 3.0 * fit {
                        self.tap_dragged = true;
                        self.last_tap_press = None;
                    }
                    if self.tap_dragged {
                        let to = self.write_tap(
                            &params,
                            head,
                            moved_tap(head, start, delta, timeline.span(), timeline.half),
                        );
                        self.record(Step::Tap { head, from, to });
                    }
                }
                Drag::Dial(dial) => {
                    let param = dial.param(&params);
                    let t = (param.range().normalize(self.drag_start)
                        + (mx - self.drag_anchor) / travel)
                        .clamp(0.0, 1.0);
                    let value = param.range().unnormalize(t);
                    // The frame's write, and the step it is a frame of. `from`
                    // is the value this frame found, not the one the press
                    // found: folding only ever moves `to`, so the step the stack
                    // is left holding still runs from where the hand grabbed —
                    // and the frame that walks the dial back to that number
                    // arrives with two different values, folds, and leaves a
                    // void tip for the stack to take out. Spelled from the grab
                    // instead, that last frame would be void on arrival, be
                    // dropped before it could fold, and leave behind a step for
                    // a drag that had changed nothing.
                    let from = self.dial_value(&params, dial);
                    let to = self.write_dial(&params, dial, value);
                    if (t - param.range().normalize(self.drag_start)).abs() > TURN_OF_A_DIAL {
                        // The pointer carried the dial further than a hand
                        // resting on a button does: this was a turn, and the
                        // press it grew out of is not half of a double click.
                        self.last_press = None;
                    }
                    self.record(Step::Dial { dial, from, to });
                }
                Drag::Mode(switch, from) => {
                    // Every detent the hand crosses is written as it is
                    // crossed; the sound follows the knob mid-turn. The step is
                    // written once for the turn, because the frames of a turn are
                    // one act. Record the preceding detent, so returning to
                    // the starting value can fold the step back to nothing.
                    let last = if switch == Switch::Selector {
                        2
                    } else {
                        crate::dsp::MODES as i32 - 1
                    };
                    let detent = if switch == Switch::Selector {
                        selector_detent(travel, mx - self.drag_anchor, from as f32 / last as f32)
                    } else {
                        mode_detent(travel, mx - self.drag_anchor, from as f32 / last as f32)
                    };
                    let previous = self.switch_value(&params, switch);
                    let value = if switch == Switch::Heads {
                        crate::dsp::drum_mask(detent as i32)
                    } else {
                        detent as i32
                    };
                    if value != previous
                        && (switch != Switch::Heads
                            || mode_index.is_some()
                            || (mx - self.drag_anchor).abs() > 2.0 * fit)
                    {
                        let to = self.write_switch(&params, switch, value);
                        // A detent crossed is a turn of the rotary, and a turn
                        // is not half of a double click.
                        self.last_press = None;
                        self.record(Step::Switch {
                            switch,
                            from: previous,
                            to,
                        });
                    }
                }
            }
        }
        if released {
            self.history.break_gesture();
            if let Some(dragged) = self.drag.take() {
                if let Some(context) = &self.context {
                    match dragged {
                        Drag::Tap { head, .. } => {
                            controls::end(Some(context), Dial::TapGain(head).param(&params));
                            controls::end(Some(context), Self::tap_time_dial(head).param(&params));
                        }
                        Drag::Dial(dial) => controls::end(Some(context), dial.param(&params)),
                        Drag::Mode(switch, _) => {
                            controls::end(Some(context), switch.param(&params))
                        }
                    }
                }
                if let Drag::Tap { head, .. } = dragged {
                    if !self.tap_dragged && hover == Some(Hit::Tap(head)) {
                        self.toggle_head(&params, head);
                    } else {
                        self.last_tap_press = None;
                    }
                }
                self.save_preferences();
            }
            if let Some(click) = self.armed.take().filter(|armed| Some(*armed) == hover) {
                match click {
                    Hit::Cog => {
                        #[cfg(feature = "standalone")]
                        {
                            self.panel = None;
                            self.settings_page = true;
                            if self.shared.editor_compact.swap(false, Ordering::Relaxed) {
                                self.shared
                                    .editor_resize
                                    .store(Some(crate::editor_size(w, false)));
                            }
                        }
                    }
                    Hit::Switch(switch) => {
                        // A release over the mode knob that never turned
                        // it says nothing: a rotary switches nothing until
                        // it is turned, and every detent a real turn
                        // crossed was written while the drag was still
                        // moving. The column switches cycle, the way a
                        // small switch under a thumb does.
                        if !matches!(switch, Switch::Mode | Switch::Heads | Switch::Selector) {
                            let current = self.switch_value(&params, switch);
                            let position = Self::step_position(&params, switch, current, 1);
                            self.set_switch(&params, switch, position);
                        }
                    }
                    Hit::Dial(_) | Hit::Tap(_) | Hit::Tempo => {}
                }
            }
            self.history.break_gesture();
        }
        // Wheel: one percentile of the range per line for a dial, the same
        // delta a mouse's notch is worth everywhere else; for the mode knob,
        // one detent per line, wrapping.
        let wheel = if replayed
            || self.type_open
            || self.division_open
            || self.emulation_open.is_some()
            || self.tempo_input.focused()
        {
            0.0
        } else {
            ctx.mouse_wheel()
        };
        if wheel != 0.0 {
            match hover {
                Some(Hit::Dial(dial)) => {
                    let param = dial.param(&params);
                    let t = (param.range().normalize(self.dial_value(&params, dial))
                        + wheel / 100.0)
                        .clamp(0.0, 1.0);
                    let value = param.range().unnormalize(t);
                    self.set_dial(&params, dial, value);
                }
                Some(Hit::Switch(switch)) => {
                    let current = self.switch_value(&params, switch);
                    let step = if wheel > 0.0 { 1 } else { -1 };
                    let next = if switch == Switch::Heads {
                        crate::dsp::drum_mask(
                            (crate::dsp::drum_mode(current).unwrap_or(0) as i32 + step)
                                .rem_euclid(12),
                        )
                    } else {
                        Self::step_position(&params, switch, current, step)
                    };
                    self.set_switch(&params, switch, next);
                }
                Some(Hit::Tempo) => {
                    let value = self.dial_value(&params, Dial::Tempo) + wheel;
                    controls::begin(self.context.as_ref(), Dial::Tempo.param(&params));
                    self.set_dial(&params, Dial::Tempo, value);
                    controls::end(self.context.as_ref(), Dial::Tempo.param(&params));
                }
                Some(Hit::Tap(_)) | Some(Hit::Cog) | None => {}
            }
        }
        self.was_down = down;

        // ---- drawing, back to front ----
        let title_size = TITLE_SIZE * fit;
        let title_w = self.text_width(ctx, TITLE, title_size);
        self.text(
            ctx,
            -w / 2.0 + 22.0 * fit + title_w / 2.0,
            y_title,
            TITLE.into(),
            title_size,
            TEXT,
        );
        let subtitle = if drum {
            "INSPIRED BY THE BINSON ECHOREC 2 T7E"
        } else {
            "INSPIRED BY THE ROLAND RE-201 SPACE ECHO"
        };
        let subtitle_w = self.text_width(ctx, subtitle, 16.0 * fit);
        self.text(
            ctx,
            -w / 2.0 + 22.0 * fit + subtitle_w / 2.0,
            y_title - 28.0 * fit,
            subtitle.into(),
            16.0 * fit,
            MUTED,
        );
        // The kept picture's name, riding the credit's baseline to the right
        // margin: the slot this panel last saved into or loaded from — or
        // the module's word for what belongs to no slot. While comparing,
        // both names with the side not on the controls dimmed, and whatever
        // cannot fit between the credit and the margin ends in dots.
        let current_name = self
            .stored_preset(&params)
            .unwrap_or_else(|| nice_common::presets::LIVE.to_owned());
        nice_common::presets::draw_name(
            ctx,
            &self.font,
            -w / 2.0 + 22.0 * fit + subtitle_w + 14.0 * fit,
            w / 2.0 - 22.0 * fit,
            y_title - 28.0 * fit,
            0.5,
            16.0 * fit,
            &current_name,
            self.compare.sides(),
            self.compare.showing_b(),
        );
        // The same words, stated for the window layer: renamed straight onto
        // the standalone's title bar, offered to a host that built the frame -
        // and drawn by this panel itself further down, until a host says it
        // took them.
        self.state_caption();

        nice_common::dropdown::draw_field(
            ctx,
            &self.font,
            type_at,
            type_half,
            fit,
            0.4,
            if drum { "Drum" } else { "Tape" }.into(),
            field_text_size(Switch::Type) * fit,
        );
        self.text(
            ctx,
            type_at[0],
            type_at[1] + 18.0 * fit,
            "MODEL".into(),
            FIELD_CAPTION_SIZE * fit,
            MUTED,
        );

        if drum {
            for switch in [Switch::InputModel, Switch::Oversampling, Switch::Style] {
                let (at, half) = layout.emulation(switch, y_title);
                nice_common::dropdown::draw_field(
                    ctx,
                    &self.font,
                    at,
                    half,
                    fit,
                    0.4,
                    switch.readout(&params, self.switch_value(&params, switch)),
                    field_text_size(switch) * fit,
                );
                self.text(
                    ctx,
                    at[0],
                    at[1] + 18.0 * fit,
                    switch.label().into(),
                    FIELD_CAPTION_SIZE * fit,
                    MUTED,
                );
            }
        }

        // Meter values: the audio thread publishes linear readings and stamps
        // the frame it published one; a thread that has gone quiet (a suspended
        // host) drops the meters to silence rather than freezing them lit —
        // both rules live once in `nice_common::meter::feed`.
        let now = nice_common::timing::now_ms();
        let live = self.shared.meters.live(now);
        self.shared
            .meters
            .tick(&mut self.input_meter, &mut self.output_meter, now);
        // The meter row, measured before it is placed: `PeakMeter::draw` paints
        // its scale at 16 px with `-48` as its widest numeral, and a width taken
        // from the same shaping is what the row subtracts at each end.
        let (in_label, out_label) = ("IN", "OUT");
        let scale = 12.0 * fit;
        let row = if let Some(row) = self.meter_geometry {
            row
        } else {
            // On the drum row the middle is not empty: the full-size trim
            // knob standing on the line, wider of its sweep and the caption
            // and readout hanging under it, plus a breathing margin, is what
            // `meter_row` now shortens the bars for. Tape reserves nothing.
            let dial = if drum {
                2.0 * ((30.0 * fit * 1.3)
                    .max(self.text_width(ctx, Dial::DrumOutput.label(), 13.0 * fit) / 2.0)
                    .max(self.text_width(ctx, "+12.0 dB", 14.0 * fit) / 2.0)
                    + 16.0 * fit)
            } else {
                0.0
            };
            let row = layout.meter_row(
                self.text_width(ctx, in_label, scale),
                self.text_width(ctx, out_label, scale),
                self.text_width(ctx, "-48", 16.0 * fit) / 2.0,
                dial,
            );
            self.meter_geometry = Some(row);
            row
        };
        self.text(ctx, row.in_label, y_meter, in_label.into(), scale, MUTED);
        // The meters now ride 44·fit under the knob's centre; the trim's dB
        // readout hangs 60·fit under it. The house row — sixteen of fit
        // under the bar, the drop this drum row taught the family — puts the
        // `-48..0` numerals on the readout's line for free, and the tape's
        // bar, where it has always stood, now wears the same close row.
        let numerals_below = nice_common::meter::NUMERALS_BELOW;
        self.input_meter.draw_rail_at(
            ctx,
            &self.font,
            [row.in_bar, y_meter],
            row.half,
            fit,
            nice_common::meter::INCOMING,
            numerals_below,
            nice_common::meter::RAIL_TOP_DB,
        );
        self.text(ctx, row.out_label, y_meter, out_label.into(), scale, MUTED);
        self.output_meter.draw_rail_at(
            ctx,
            &self.font,
            [row.out_bar, y_meter],
            row.half,
            fit,
            nice_common::meter::OUTGOING,
            numerals_below,
            nice_common::meter::RAIL_TOP_DB,
        );

        if !drum {
            for (index, head) in GROUPS.iter().enumerate() {
                let head_w = self.text_width(ctx, head, 13.0 * fit);
                self.text(
                    ctx,
                    layout.column_x(index) - layout.column_half + head_w / 2.0,
                    layout.y_head,
                    (*head).into(),
                    13.0 * fit,
                    MUTED,
                );
            }
        }
        for row in rows.iter() {
            if drum {
                let hot = self.hovered == Some(row.hit)
                    || matches!(self.drag,Some(Drag::Dial(dial)) if row.hit==Hit::Dial(dial))
                    || matches!(self.drag,Some(Drag::Mode(Switch::Selector,_)) if row.hit==Hit::Switch(Switch::Selector));
                if row.hit == Hit::Switch(Switch::Selector) {
                    self.draw_function_dial(ctx, row, hot, fit);
                } else {
                    knob::draw(
                        ctx,
                        &self.font,
                        [row.x, row.y],
                        row.half,
                        row.fill,
                        hot,
                        row.label,
                        row.readout.clone(),
                        fit,
                    );
                }
                continue;
            }
            let held = matches!(self.drag, Some(Drag::Dial(dial)) if row.hit == Hit::Dial(dial));
            let hot = held || self.hovered == Some(row.hit);
            let lw = self.text_width(ctx, row.label, 13.0 * fit);
            self.text(
                ctx,
                row.x - layout.column_half + lw / 2.0,
                row.y,
                row.label.into(),
                13.0 * fit,
                if hot { AMBER } else { TEXT },
            );
            match row.positions {
                Some(positions) => {
                    // A switch: one segment per position, the current one lit.
                    let gap = 3.0 * fit;
                    let segment =
                        (2.0 * row.half - gap * (positions - 1) as f32) / positions as f32;
                    for position in 0..positions {
                        let sx =
                            row.x - row.half + segment / 2.0 + position as f32 * (segment + gap);
                        let on = position == row.active;
                        ctx.rectangle(
                            sx,
                            row.y,
                            segment / 2.0,
                            6.0 * fit,
                            if on { GREEN } else { BORE },
                            0.4,
                        );
                    }
                }
                None => {
                    ctx.rectangle(row.x, row.y, row.half, 3.0 * fit, BORE, 0.35);
                    let fill = row.fill.clamp(0.0, 1.0);
                    if fill > 0.0 {
                        ctx.rectangle(
                            row.x - row.half + row.half * fill,
                            row.y,
                            row.half * fill,
                            3.0 * fit,
                            if hot { AMBER } else { GREEN },
                            0.45,
                        );
                    }
                }
            }
            let rw = self.text_width(ctx, &row.readout, 13.0 * fit);
            self.text(
                ctx,
                row.x + layout.column_half - rw / 2.0,
                row.y,
                row.readout.clone(),
                13.0 * fit,
                if hot { AMBER } else { TEXT },
            );
        }

        if drum {
            if !compact {
                self.draw_timeline(ctx, &params, timeline);
            }
            let level = if live {
                self.shared.drum_level.load().clamp(0.0, 1.0)
            } else {
                0.0
            };
            let x = layout.drum_x(3);
            let y = layout.drum_y();
            for layer in (1..=8).rev() {
                let spread = layer as f32 / 8.0;
                ctx.circle(
                    x,
                    y,
                    (25.0 + 12.0 * spread) * fit,
                    Color {
                        r: 0.1,
                        g: 1.0,
                        b: 0.3,
                        a: level * 0.035 * (1.0 - spread * 0.6),
                    },
                    0.35,
                );
            }
            ctx.circle(x, y, 26.0 * fit, PANEL, 0.4);
            ctx.circle(x, y, 23.0 * fit, CRT_FACE, 0.41);
            let shadow = (1.0 - level) * 2.4;
            let phosphor = Color {
                r: 0.12 + 0.2 * level,
                g: 0.35 + 0.65 * level,
                b: 0.17 + 0.2 * level,
                a: 1.0,
            };
            for ray in 0..=64 {
                let angle = -2.8 + 5.6 * ray as f32 / 64.0;
                if angle.abs() >= shadow {
                    let (sx, sy) = angle.sin_cos();
                    ctx.line(
                        x + sx * 5.0 * fit,
                        y + sy * 5.0 * fit,
                        x + sx * 21.0 * fit,
                        y + sy * 21.0 * fit,
                        phosphor,
                        1.5 * fit,
                        0.43,
                    );
                }
            }
            ctx.circle(x, y, 5.0 * fit, BORE, 0.44);
            self.text(ctx, x, y - 44.0 * fit, "LEVEL".into(), 13.0 * fit, MUTED);
        }

        // The Mode knob, bottom centre, because twelve positions belong to
        // no one group. The pointer and the lit detent both mark the
        // position the DSP is using — knob and sound read the same cell —
        // and the two lines under it name the position and say, in words
        // the mode table itself writes, what that position routes.
        let mode_hot = self.hovered == Some(Hit::Switch(rotary))
            || matches!(self.drag, Some(Drag::Mode(switch, _)) if switch == rotary);
        let mode_value = mode_index.unwrap_or(0);
        let mode_angle = |t: f32| (t * 270.0 - 135.0).to_radians();
        self.text(
            ctx,
            mode_x,
            if drum {
                mode_y - mode_radius - 14.0 * fit
            } else {
                mode_y + mode_radius + 14.0 * fit
            },
            rotary.label().into(),
            13.0 * fit,
            if mode_hot { AMBER } else { MUTED },
        );
        // The detent ring: twelve marks on the family's sweep, the current
        // one lit the way the panel's own switch clicks into a notch.
        for position in 0..crate::dsp::MODES {
            let a = mode_angle(position as f32 / (crate::dsp::MODES - 1) as f32);
            let on = Some(position) == mode_index;
            ctx.line(
                mode_x + a.sin() * mode_radius * 1.06,
                mode_y + a.cos() * mode_radius * 1.06,
                mode_x + a.sin() * mode_radius * 1.22,
                mode_y + a.cos() * mode_radius * 1.22,
                if on {
                    if mode_hot { AMBER } else { GREEN }
                } else {
                    MUTED
                },
                if on { 2.5 * fit } else { 2.0 * fit },
                0.45,
            );
        }
        ctx.circle(mode_x, mode_y, mode_radius, PANEL, 0.5);
        ctx.circle(mode_x, mode_y, mode_radius * 0.66, BORE, 0.52);
        if mode_index.is_some() {
            let a = mode_angle(mode_value as f32 / (crate::dsp::MODES - 1) as f32);
            ctx.line(
                mode_x,
                mode_y,
                mode_x + a.sin() * mode_radius * 0.9,
                mode_y + a.cos() * mode_radius * 0.9,
                if mode_hot { AMBER } else { TEXT },
                3.0 * fit,
                0.55,
            );
        }
        // The panel number and what the position routes — the caption built
        // from the mask the mixer itself reads, so label and sound cannot
        // disagree. On the drum the two share one line under the knob: the
        // number keeps its size and colour, the routing rides beside it at
        // the smaller one, the pair centred.
        let number = if drum {
            mode_index
                .map(|value| (value + 1).to_string())
                .unwrap_or_else(|| {
                    if rotary_value == 0 {
                        "Off".into()
                    } else {
                        "Custom".into()
                    }
                })
        } else {
            Switch::Mode.readout(&params, mode_value as i32)
        };
        let routes = if drum {
            crate::dsp::drum_caption(rotary_value).replace("Heads ", "")
        } else {
            crate::dsp::mode_caption(mode_value as i32)
        };
        if drum {
            let y = mode_y - mode_radius - 30.0 * fit;
            let gap = 8.0 * fit;
            let w_number = self.text_width(ctx, &number, 16.0 * fit);
            let w_routes = self.text_width(ctx, &routes, 12.0 * fit);
            let left = mode_x - (w_number + gap + w_routes) / 2.0;
            self.text(
                ctx,
                left + w_number / 2.0,
                y,
                number,
                16.0 * fit,
                if mode_hot { AMBER } else { TEXT },
            );
            self.text(
                ctx,
                left + w_number + gap + w_routes / 2.0,
                // Frost centres text on its anchor, so the smaller routing
                // drops a little to sit its baseline on the number's.
                y - 1.4 * fit,
                routes,
                12.0 * fit,
                if mode_hot { AMBER } else { MUTED },
            );
        } else {
            self.text(
                ctx,
                mode_x,
                mode_y - mode_radius - 18.0 * fit,
                number,
                16.0 * fit,
                if mode_hot { AMBER } else { TEXT },
            );
            self.text(
                ctx,
                mode_x,
                mode_y - mode_radius - 36.0 * fit,
                routes,
                12.0 * fit,
                if mode_hot { AMBER } else { MUTED },
            );
        }

        // The cog: the icon on its own, as the two arrows beside it are, with no
        // plate under it — and the one door the plugin build does not have: the
        // app's own audio.
        if cog {
            ctx.text(
                cog_x,
                y_title,
                &self.icon_font,
                "\u{f6aa}",
                24.0 * fit,
                400.0,
                if hover == Some(Hit::Cog) {
                    AMBER
                } else {
                    nice_common::style::LIVE
                },
                1.0,
            );
        }

        // The two arrows, last of the chrome and first to answer a press: what the
        // keyboard does with a chord, this panel also offers to the pointer, so
        // that a player who wound the Intensity into a howl has a thing to point
        // at. They stand on the title's line beside the cog, and they are painted
        // here, after every plate, so nothing comes over them.
        arrows.draw(ctx, &self.icon_font, &self.history, mouse);
        // The two preset icons are painted at the end of the frame, with the
        // list and name field they belong to — see the save chrome below.

        // The machine's one line of news, for a player whose window belongs to
        // somebody else. A host prints its own caption and, unless it is one of
        // ours, has nothing to say about a picture inside a plugin it invited
        // in, so the panel says it here instead: the same words the standalone
        // puts in its title, at the right-hand end of the band between the kept
        // name and the controls, in the amber the family keeps for a word
        // addressed to the operator rather than drawn as part of the machine.
        //
        // Two things can put those words elsewhere, and either one retires the
        // line: `cog` is the same question the settings button asks - where this
        // panel has a cog, it has a title of its own - and a host of this family
        // that took the caption onto the frame above has already said it. One
        // sentence, said once.
        if !cog
            && !self.shared.title_taken.load(Ordering::Relaxed)
            && let Some(news) = &self.status
        {
            let band = w - 44.0 * fit;
            let asked = 12.0 * fit;
            let measured = self.text_width(ctx, news, asked);
            let (size, width) = if measured > band {
                (asked * band / measured, band)
            } else {
                (asked, measured)
            };
            let (above, below) = layout.news_band((mode_y, mode_radius), &rows);
            self.text(
                ctx,
                w / 2.0 - 22.0 * fit - width / 2.0,
                (above + below) / 2.0,
                news.clone(),
                size,
                AMBER,
            );
        }

        // The app's drops counter. The one line of news that stood beside it
        // rides the window title where this process owns one, and the line
        // above where a host does; the drops count stays on the panel either
        // way, as no title rule carries it and a player who is losing frames
        // should see it while looking at the sound.
        #[cfg(feature = "standalone")]
        {
            let drops = self.shared.dropped.load(Ordering::Relaxed);
            if drops > 0 {
                self.text(
                    ctx,
                    cog_x,
                    h / 2.0 - 105.0 * fit,
                    format!("DROPS {drops}"),
                    10.0 * fit,
                    MUTED,
                );
            }
        }

        // A tooltip last, above everything, for whatever the pointer rests on
        // while nothing is being dragged.
        if self.drag.is_none()
            && !self.type_open
            && !self.division_open
            && self.emulation_open.is_none()
            && !self.tempo_input.focused()
        {
            let tip = match hover {
                Some(Hit::Dial(dial)) => Some(format!(
                    "{}: {} - double-click centres",
                    dial.tip(),
                    dial.readout(self.dial_value(&params, dial))
                )),
                // The mode knob carries its own sentence under the dial, and a
                // pointer that rests there should hear the same sentence: the
                // number the panel is on *and* what that position routes.
                Some(Hit::Switch(Switch::Mode)) => Some(format!(
                    "{}: {} — {}",
                    Switch::Mode.tip(),
                    Switch::Mode.readout(&params, self.switch_value(&params, Switch::Mode)),
                    crate::dsp::mode_caption(self.switch_value(&params, Switch::Mode))
                )),
                Some(Hit::Switch(switch)) => Some(format!(
                    "{}: {}",
                    switch.tip(),
                    switch.readout(&params, self.switch_value(&params, switch))
                )),
                Some(Hit::Tap(head)) => Some(format!(
                    "Tap {}: click on/off; drag gain/timing; double-click resets; right-click also toggles",
                    head + 1
                )),
                Some(Hit::Tempo) => Some(format!(
                    "Click to type tempo in BPM; wheel adjusts by 1 BPM; double-click to {}",
                    Dial::Tempo.readout(Dial::Tempo.home(&params))
                )),
                Some(Hit::Cog) => Some("Audio settings — devices, rates and buffers".into()),
                None => None,
            };
            if let Some(tip) = tip {
                nice_common::tooltip::draw(ctx, &self.font, &tip, fit);
            }
        }
        if self.division_open {
            let choices: Vec<_> = crate::dsp::DRUM_DIVISION_LABELS
                .iter()
                .map(|name| (name.to_string(), name.to_string()))
                .collect();
            let response = nice_common::dropdown::draw_dropdown(
                ctx,
                &self.font,
                [w, h],
                fit,
                // The field's own box, at the field's size; the popup answers
                // for its larger menu text itself, and for its scrollbar.
                nice_common::dropdown::Placement::Row(division_at, division_half),
                0.95,
                pressed && popup_was_open,
                &choices,
                self.switch_value(&params, Switch::Division) as usize,
                "",
                "Rhythm",
                false,
                &mut self.type_scroll,
                &mut self.type_dragging,
            );
            if let Some(index) = response.picked {
                self.set_switch(&params, Switch::Division, index as i32);
                self.division_open = false;
            } else if (pressed && popup_was_open && !response.consumed)
                || ctx.key_down(frost::KeyCode::Escape)
            {
                self.division_open = false;
            }
        }
        if let Some(switch) = self.emulation_open {
            let (at, half) = layout.emulation(switch, y_title);
            let choices: Vec<_> = switch
                .positions()
                .iter()
                .map(|name| (name.to_string(), name.to_string()))
                .collect();
            let response = nice_common::dropdown::draw_dropdown(
                ctx,
                &self.font,
                [w, h],
                fit,
                nice_common::dropdown::Placement::Row(at, half),
                0.95,
                pressed && popup_was_open,
                &choices,
                self.switch_value(&params, switch) as usize,
                "",
                switch.label(),
                false,
                &mut self.type_scroll,
                &mut self.type_dragging,
            );
            if let Some(index) = response.picked {
                self.set_switch(&params, switch, index as i32);
                self.emulation_open = None;
            } else if (pressed && popup_was_open && !response.consumed)
                || ctx.key_down(frost::KeyCode::Escape)
            {
                self.emulation_open = None;
            }
        }
        if self.type_open {
            let response = nice_common::dropdown::draw_dropdown(
                ctx,
                &self.font,
                [w, h],
                fit,
                nice_common::dropdown::Placement::Row(type_at, type_half),
                0.95,
                pressed && popup_was_open,
                &[
                    ("Tape".into(), "Tape".into()),
                    ("Drum".into(), "Drum".into()),
                ],
                self.switch_value(&params, Switch::Type) as usize,
                "",
                "Type",
                false,
                &mut self.type_scroll,
                &mut self.type_dragging,
            );
            if let Some(index) = response.picked {
                self.set_switch(&params, Switch::Type, index as i32);
                self.type_open = false;
            } else if (pressed && popup_was_open && !response.consumed)
                || ctx.key_down(frost::KeyCode::Escape)
            {
                self.type_open = false;
            }
        }

        // The save chrome, last of all so its list and its name field stand
        // over every control on the panel. The picture is read on the frames
        // the save is on offer; a save writes it away, and the panel then
        // discharges the module's contract itself: the kept picture ends the
        // road taken to it, so the undo stack goes with it and the icon
        // darkens with the emptied stack.
        // The current slot lives in the plugin's state — a DAW or the rack
        // saves it with the parameters, the standalone with the settings —
        // and the lists read it back from there, so a restored panel opens
        // knowing its own name.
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
                // The contract, discharged by the panel: the picture is kept,
                // the road to it is behind the player — and it is the B side
                // for the next spacebar.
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
                // neither name nor numbers, and the panel's own default picture
                // answers — as it answers any picture this panel cannot wear,
                // a document among its numbers being the one case. The picture
                // this load displaces is the one the space bar will recall:
                // read it while the controls still hold it.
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
                    _ => {
                        let drum = self.drum_machine(&params);
                        Some(self.default_tidings(&params, drum))
                    }
                };
                self.set_status(news);
            }
            None => {}
        }
    }
}

/// baseview's button names to frost's; anything frost has no word for is simply
/// not a button.
#[cfg(test)]
mod tests {
    use super::{
        Command, Dial, Direction, History, Layout, Pair, Placement, Step, Switch, TAP_READOUT,
        mode_detent,
    };

    #[test]
    fn fader_lane_fits_below_the_dial_and_above_the_bottom_meters() {
        for (w, h) in [(620.0, 400.0), (900.0, 520.0), (1400.0, 800.0)] {
            let layout = Layout::new(w, h);
            let line = layout.timeline();
            // The gain readout rides above the lane, the head numerals and
            // their milliseconds below it, all in the lane's own larger type:
            // what is guarded is how far that type reaches up toward the analog
            // dials and down toward the meters, at the small end of the window
            // where there is least to spare.
            assert!(
                line.y + line.half + (14.0 + TAP_READOUT) * layout.fit
                    < layout.drum_y() - layout.drum_radius() - 35.0 * layout.fit
            );
            assert!(
                line.y - line.half - (31.0 + 6.0) * layout.fit
                    > layout.drum_meter_y() + layout.drum_radius() * 1.3
            );
            assert!(
                layout.drum_x(3) - 37.0 * layout.fit
                    > layout.drum_x(2) + layout.drum_radius() * 1.3
            );
            assert!(
                layout.drum_x(3) + 37.0 * layout.fit
                    < layout.drum_x(4) - layout.drum_radius() * 1.3
            );
        }
    }

    #[test]
    fn the_tap_lane_rides_the_meter_row_and_balances_its_gaps() {
        // The lane, the meters, the numerals: one rigid block anchored to
        // the bottom. The player's law — the gain text's gap under the
        // analog readouts equals the `ms` row's gap down to the trim knob's
        // ticked crown — holds at every window that keeps the aspect.
        for (w, h) in [
            (620.0, 288.0),
            (900.0, 418.0),
            (1_240.0, 576.0),
            (2_000.0, 929.0),
        ] {
            let l = Layout::new(w, h);
            let line = l.timeline();
            assert!(
                ((line.y - l.drum_meter_y()) - 113.0 * l.fit).abs() < 0.001,
                "the lane slipped off its anchor at {w}x{h}"
            );
            let readout_bottom = l.drum_y() - 65.0 * l.fit;
            let gain_top = line.y + 36.0 * l.fit;
            let ms_bottom = line.y - 50.0 * l.fit;
            let trim_crown = l.drum_meter_y() + 39.0 * l.fit;
            assert!(
                ((readout_bottom - gain_top) - (ms_bottom - trim_crown)).abs() < 0.5 * l.fit,
                "the lane sits crooked at {w}x{h}: {:.1} above, {:.1} below",
                readout_bottom - gain_top,
                ms_bottom - trim_crown,
            );
        }
    }

    #[test]
    fn drum_meter_clears_the_taps_and_keeps_a_scaled_bottom_margin() {
        for (w, h) in [
            (620.0, 288.0),
            (900.0, 418.0),
            (620.0, 400.0),
            (900.0, 400.0),
            (900.0, 520.0),
            (1400.0, 800.0),
        ] {
            let l = Layout::new(w, h);
            let lane = l.timeline();
            let tap_bottom = lane.y - lane.half - 32.0 * l.fit;
            // The trim stands centred on the row at full dial size: it is
            // the top of the strip now, and the lane above keeps clear of
            // its reach.
            let meter_top = l.drum_meter_y() + l.drum_radius() * 1.3;
            let gap = tap_bottom - meter_top;
            assert!(gap > 2.0 * l.fit, "the lane crowds the trim at {w}x{h}");
            // And the deepest hanging ink — the scale numerals, dropped to
            // the trim's readout line at 60·fit under the row, plus their
            // own height — keeps a scaled margin from the window's bottom.
            let bottom_margin = l.drum_meter_y() - 68.0 * l.fit + h / 2.0;
            assert!((bottom_margin - 4.0 * l.fit).abs() < 0.001);
        }
    }

    #[test]
    fn the_drum_meter_row_makes_room_for_the_trim_between_the_bars() {
        // The trim stands at the row's centre. The bars are what give way to
        // it — never the dial, never the window's edge.
        for (w, h) in [
            (405.0, 400.0),
            (620.0, 288.0),
            (900.0, 418.0),
            (620.0, 400.0),
            (900.0, 520.0),
            (2_000.0, 1_200.0),
        ] {
            let l = Layout::new(w, h);
            let numeral = 15.0 * l.fit;
            // The caller's reservation: the full-size knob's sweep, wider of
            // that and the caption and readout hanging under it, plus the
            // breathing margin. 30·fit overstates the measured `OUT`
            // half-width, so this is the pessimism test.
            let reach = 2.0 * ((30.0 * l.fit * 1.3).max(30.0 * l.fit) + 16.0 * l.fit);
            let plain = l.meter_row(21.0 * l.fit, 30.0 * l.fit, numeral, 0.0);
            let room = l.meter_row(21.0 * l.fit, 30.0 * l.fit, numeral, reach);
            assert!(
                room.half <= plain.half + 0.001,
                "a reserved centre let the bars grow at {w}"
            );
            let knob = 30.0 * l.fit * 1.3 + 1.0;
            assert!(
                room.in_bar + room.half + knob <= 0.0 && room.out_bar - room.half - knob >= 0.0,
                "the trim stands on a bar at {w}: ends at {:.1} and {:.1}, knob reaches {knob:.1}",
                room.in_bar + room.half,
                room.out_bar - room.half,
            );
            assert!(
                room.in_bar + room.half < room.out_bar - room.half,
                "the two bars cross at {w}"
            );
        }
        // And the knob's top keeps clear of the tap lane that crowds the
        // row from above — the sizes the lane is measured at elsewhere.
        for (w, h) in [
            (620.0, 288.0),
            (900.0, 418.0),
            (620.0, 400.0),
            (900.0, 400.0),
            (900.0, 520.0),
            (1400.0, 800.0),
        ] {
            let l = Layout::new(w, h);
            let lane = l.timeline();
            assert!(
                lane.y - lane.half - 32.0 * l.fit > l.drum_meter_y() + 30.0 * l.fit * 1.3,
                "the tap lane crowds the trim at {w}x{h}"
            );
        }
    }

    #[test]
    fn the_caption_for_the_window_layer_carries_the_kept_name_and_the_news() {
        // What the panel states for a window to wear: the kept slot's name, or
        // the module's word for a picture that belongs to no slot, with what the
        // machine just did behind it while that lasts. Stated in either host -
        // the standalone renames its own window from it and a Nice host wears it
        // on the frame above the editor - so nothing here needs the standalone
        // feature.
        let plugin = crate::EchoPlugin::default();
        let mut ui = super::EchoUi::new(plugin.shared.clone(), std::sync::Arc::from([]));
        ui.set_params(std::sync::Arc::clone(&plugin.params));
        ui.state_caption();
        assert_eq!(
            plugin.shared.window_title.lock().unwrap().as_deref(),
            Some(nice_common::presets::LIVE)
        );
        *plugin.params.current_preset.write().unwrap() = Some("Drum Classic 1".into());
        ui.state_caption();
        assert_eq!(
            plugin.shared.window_title.lock().unwrap().as_deref(),
            Some("Drum Classic 1")
        );
        // The news rides behind the name while it lasts, and leaves with it.
        ui.set_status(Some("Saved preset Drum Classic 1".into()));
        ui.state_caption();
        assert_eq!(
            plugin.shared.window_title.lock().unwrap().as_deref(),
            Some("Drum Classic 1 - Saved preset Drum Classic 1")
        );
        ui.set_status(None);
        ui.state_caption();
        assert_eq!(
            plugin.shared.window_title.lock().unwrap().as_deref(),
            Some("Drum Classic 1")
        );
    }

    #[test]
    fn the_news_line_stands_down_only_for_a_host_that_said_it_took_the_caption() {
        use super::*;
        use nice_plugin::WindowState as _;
        // The panel prints its news itself unless somebody else has promised to:
        // a foreign host never takes the offered caption, so the line stays, and
        // a rack of ours that has taken it retires the line rather than letting
        // the player read one sentence twice.
        let plugin = crate::EchoPlugin::default();
        let shared = &plugin.shared;
        assert!(!shared.title_taken.load(Ordering::Relaxed));
        shared.host_took_title(true);
        assert!(shared.title_taken.load(Ordering::Relaxed));
        shared.host_took_title(false);
        assert!(!shared.title_taken.load(Ordering::Relaxed));
    }

    #[test]
    fn a_hosted_panel_keeps_the_news_a_host_will_not_print() {
        use super::*;
        // A host owns its caption, so nothing outside this panel will ever say
        // that a load happened or that there was nothing left to undo. The
        // words are therefore kept whether or not this process owns a window:
        // the panel draws them itself, which is the hosted player's only
        // channel for them. Nothing here needs the standalone feature.
        let plugin = crate::EchoPlugin::default();
        let mut ui = EchoUi::new(plugin.shared.clone(), Arc::from([]));
        ui.set_params(Arc::clone(&plugin.params));
        assert_eq!(ui.status, None);
        // The empty answer to `Ctrl-Z` is news: a step that is not there should
        // say so rather than leave the player watching a still panel.
        ui.apply_history(&plugin.params, Direction::Undo);
        assert_eq!(ui.status.as_deref(), Some("Nothing left to undo"));
        ui.set_status(Some("Loaded preset Drum Classic 2".into()));
        assert_eq!(ui.status.as_deref(), Some("Loaded preset Drum Classic 2"));
        ui.set_status(None);
        assert_eq!(ui.status, None);
    }

    #[test]
    fn the_news_line_has_room_between_the_row_above_and_the_controls_below() {
        use super::*;
        let plugin = crate::EchoPlugin::default();
        let ui = EchoUi::new(plugin.shared.clone(), Arc::from([]));
        for (w, h, compact) in [
            (620.0, 192.0, true),
            (1000.0, 310.0, true),
            (620.0, 288.0, false),
            (1000.0, 465.0, false),
            (1400.0, 650.0, false),
        ] {
            let l = if compact {
                Layout::for_view_test(w, h, true)
            } else {
                Layout::new(w, h)
            };
            for drum in [false, true] {
                let rotary = if drum {
                    (l.drum_y(), l.drum_radius())
                } else {
                    (l.mode_y, l.mode_radius)
                };
                let rows = ui.rows(&plugin.params, &l, drum);
                let (above, below) = l.news_band(rotary, &rows);
                // The line stands in the middle of the band, and is 12 tall: the
                // band has to hold it with air on both sides, or the centring is
                // a line drawn over whatever it was meant to sit between.
                assert!(
                    above - below >= 16.0 * l.fit,
                    "the news band is only {:.1} wide at {w}x{h} compact {compact} drum {drum}",
                    above - below
                );
            }
        }
    }

    #[test]
    fn original_drum_row_and_emulation_dropdowns_fit_resized_windows() {
        use super::*;
        let plugin = crate::EchoPlugin::default();
        let ui = EchoUi::new(plugin.shared.clone(), Arc::from([]));
        for (w, h) in [
            (620.0, 264.0),
            (900.0, 264.0),
            (620.0, 400.0),
            (900.0, 400.0),
            (900.0, 520.0),
            (1400.0, 800.0),
        ] {
            let l = Layout::new(w, h);
            let f = l.fit;
            let rows = ui.rows(&plugin.params, &l, true);
            let expected = [
                (0, Hit::Dial(Dial::DrumInput)),
                (1, Hit::Dial(Dial::DrumSwell)),
                (2, Hit::Dial(Dial::DrumVolume)),
                (4, Hit::Dial(Dial::DrumTone)),
                (5, Hit::Switch(Switch::Selector)),
            ];
            // The analog row, apart from the trim: that one stands on the
            // meter row at the centre, not on the row of dials.
            let analog: Vec<_> = rows
                .iter()
                .filter(|row| row.hit != Hit::Dial(Dial::DrumOutput))
                .collect();
            assert_eq!(analog.len(), expected.len());
            let trim = rows
                .iter()
                .filter(|row| row.hit == Hit::Dial(Dial::DrumOutput))
                .count();
            assert_eq!(trim, 1, "the meter row carries exactly one trim");
            let trim = rows
                .iter()
                .find(|row| row.hit == Hit::Dial(Dial::DrumOutput))
                .unwrap();
            assert_eq!(trim.x, 0.0);
            assert_eq!(trim.y, l.drum_meter_y());
            assert_eq!(trim.half, l.drum_radius());
            for (row, (slot, hit)) in analog.iter().zip(expected) {
                assert_eq!(row.x, l.drum_x(slot));
                assert!(row.hit == hit);
                assert_eq!(row.y, l.drum_y());
            }
            for slot in 0..7 {
                assert!(l.drum_x(slot).abs() + l.drum_radius() * 1.3 < w / 2.0);
                if slot < 6 {
                    assert!(
                        l.drum_x(slot) + l.drum_radius() * 1.3
                            < l.drum_x(slot + 1) - l.drum_radius() * 1.3
                    );
                }
            }
            let y = h / 2.0 - 26.0 * f;
            let (ty, th) = l.type_selector(y);
            let (input, ih) = l.emulation(Switch::InputModel, y);
            let (os, oh) = l.emulation(Switch::Oversampling, y);
            assert!(ty[0] + th[0] + 4.0 * f < input[0] - ih[0]);
            assert!(input[0] + ih[0] + 4.0 * f < os[0] - oh[0]);
            let pair = arrows(w, f, y);
            let load_left = nice_common::presets::positions(&pair)[0][0] - pair.touch;
            let (bpm, bh) = l.header_field(3, y);
            let (rhythm, rh) = l.header_field(4, y);
            let (style, sh) = l.emulation(Switch::Style, y);
            assert!(os[0] + oh[0] + 4.0 * f < style[0] - sh[0]);
            assert!(style[0] + sh[0] + 4.0 * f < bpm[0] - bh[0]);
            assert!(bpm[0] + bh[0] + 4.0 * f < rhythm[0] - rh[0]);
            assert!(rhythm[0] + rh[0] + 4.0 * f < load_left);
            assert!(y + 22.5 * f < h / 2.0);
            assert!(l.drum_y() + l.drum_radius() * 1.3 < y - 30.0 * f);
            let header_gap = y - (l.drum_y() + l.drum_radius() * 1.3);
            assert!(header_gap >= 20.0 * f);
            let lane = l.timeline();
            // The lane hangs from the meter row, so the strip under the
            // analog readouts is a fixed reach at the aspect and opens only
            // with the window's extra height — three quarters of it, since
            // the readouts themselves sink half as much.
            let tap_gap =
                (l.drum_y() - l.drum_radius() - 53.0 * f) - (lane.y + lane.half + 19.0 * f);
            assert!(tap_gap >= 3.0 * f && tap_gap <= 5.0 * f + 0.75 * l.extra_height());
            assert!(bpm[1] - bh[1] > l.drum_y() + l.drum_radius() * 1.3 + 10.0 * f);
        }
    }
    #[test]
    fn function_dial_has_three_detents_and_its_drag_is_one_undo_step() {
        use super::*;
        assert_eq!(selector_detent(200.0, 0.0, 0.5), 1);
        assert_eq!(selector_detent(200.0, 49.0, 0.0), 0);
        assert_eq!(selector_detent(200.0, 51.0, 0.0), 1);
        assert_eq!(selector_detent(200.0, 151.0, 0.0), 2);
        assert_eq!(selector_detent(200.0, -500.0, 1.0), 0);
        assert_eq!(selector_detent(200.0, 500.0, 0.0), 2);
        let mut history = History::default();
        history.record_control(
            Step::Switch {
                switch: Switch::Selector,
                from: 0,
                to: 1,
            },
            true,
        );
        history.record_control(
            Step::Switch {
                switch: Switch::Selector,
                from: 1,
                to: 2,
            },
            true,
        );
        assert!(matches!(
            history.undo(),
            Some(Step::Switch {
                switch: Switch::Selector,
                from: 0,
                to: 2
            })
        ));
        history.commit(Direction::Undo);
        assert!(!history.can_undo());
    }

    #[test]
    fn geometry_cache_reuses_rows_and_invalidates_on_resize_or_model_change() {
        use super::*;
        let plugin = crate::EchoPlugin::default();
        let mut ui = EchoUi::new(plugin.shared.clone(), Arc::from([]));
        let (_, _, rows) =
            ui.cached_geometry(&plugin.params, 900.0, 400.0, true, &mut estimate_text_width);
        let original = Arc::as_ptr(&rows);
        drop(rows);
        let (_, _, rows) =
            ui.cached_geometry(&plugin.params, 900.0, 400.0, true, &mut estimate_text_width);
        assert_eq!(original, Arc::as_ptr(&rows));
        let old_x = rows[0].x;
        let (_, _, resized) =
            ui.cached_geometry(&plugin.params, 620.0, 264.0, true, &mut estimate_text_width);
        assert_ne!(rows[0].x, resized[0].x);
        assert_ne!(old_x, resized[0].x);
        let (_, _, tape) = ui.cached_geometry(
            &plugin.params,
            620.0,
            264.0,
            false,
            &mut estimate_text_width,
        );
        assert!(
            tape.iter()
                .all(|row| !matches!(row.hit, Hit::Dial(dial) if dial.is_drum()))
        );
        assert!(
            resized
                .iter()
                .any(|row| row.hit == Hit::Dial(Dial::DrumInput))
        );
    }

    #[test]
    fn cached_rows_follow_parameter_changes_without_moving_controls() {
        use super::*;
        let plugin = crate::EchoPlugin::default();
        let mut ui = EchoUi::new(plugin.shared.clone(), Arc::from([]));
        let (layout, _, before) =
            ui.cached_geometry(&plugin.params, 900.0, 400.0, true, &mut estimate_text_width);
        let changed = EchoParams {
            drum_input: FloatParam::new(
                "Drum Input Control",
                0.8,
                nice_plug::prelude::FloatRange::Linear { min: 0.0, max: 1.0 },
            ),
            ..EchoParams::default()
        };
        let (_, _, after) =
            ui.cached_geometry(&changed, 900.0, 400.0, true, &mut estimate_text_width);
        let fresh = ui.rows(&changed, &layout, true);
        assert_ne!(before[0].fill, after[0].fill);
        for (cached, fresh) in after.iter().zip(fresh) {
            assert_eq!(
                (cached.x, cached.y, cached.half),
                (fresh.x, fresh.y, fresh.half)
            );
            assert_eq!(cached.readout, fresh.readout);
            assert_eq!(cached.fill, fresh.fill);
            assert_eq!(cached.active, fresh.active);
        }
    }

    #[test]
    fn enlarging_the_editor_scales_controls_toolbar_and_meter_geometry_uniformly() {
        let base = Layout::new(620.0, 264.0);
        for factor in [1.5, 2.0, 3.0] {
            let enlarged = Layout::new(620.0 * factor, 264.0 * factor);
            let close = |scaled: f32, original: f32| {
                assert!(
                    (scaled - original * factor).abs() < 0.001,
                    "{scaled} != {original} * {factor}"
                );
            };
            close(enlarged.fit, base.fit);
            close(enlarged.title_y, base.title_y);
            close(enlarged.drum_y(), base.drum_y());
            close(enlarged.drum_radius(), base.drum_radius());
            close(enlarged.timeline().y, base.timeline().y);
            close(enlarged.drum_meter_y(), base.drum_meter_y());
            for slot in 0..7 {
                close(enlarged.drum_x(slot), base.drum_x(slot));
            }
            for slot in 0..5 {
                let (at, half) = enlarged.header_field(slot, enlarged.title_y);
                let (old_at, old_half) = base.header_field(slot, base.title_y);
                for axis in 0..2 {
                    close(at[axis], old_at[axis]);
                    close(half[axis], old_half[axis]);
                }
            }
            let large_toolbar = enlarged.toolbar(true);
            let small_toolbar = base.toolbar(true);
            close(large_toolbar.size, small_toolbar.size);
            close(large_toolbar.pitch, small_toolbar.pitch);
            close(large_toolbar.touch, small_toolbar.touch);
            for axis in 0..2 {
                close(large_toolbar.at[axis], small_toolbar.at[axis]);
            }
            let small_meter =
                base.meter_row(21.0 * base.fit, 30.0 * base.fit, 15.0 * base.fit, 0.0);
            let large_meter = enlarged.meter_row(
                21.0 * enlarged.fit,
                30.0 * enlarged.fit,
                15.0 * enlarged.fit,
                0.0,
            );
            close(large_meter.half, small_meter.half);
            close(large_meter.in_bar, small_meter.in_bar);
            close(large_meter.out_bar, small_meter.out_bar);
        }
    }

    #[test]
    fn classic_compacts_height_without_shrinking_controls_or_meter_margins() {
        for scale in [1.0, 1.5, 2.0] {
            let modern = Layout::for_view_test(620.0 * scale, 300.0 * scale, false);
            let classic =
                Layout::for_view_test(620.0 * scale, crate::CLASSIC_MIN_HEIGHT * scale, true);
            assert!((classic.fit - modern.fit).abs() < 1e-5);
            assert!((classic.drum_radius() - modern.drum_radius()).abs() < 1e-5);
            let bottom_margin = |l: &Layout| l.drum_meter_y() - 68.0 * l.fit + l.height / 2.0;
            assert!((bottom_margin(&classic) - bottom_margin(&modern)).abs() < 0.001);
            // The trim stands centred on the row in both styles. Modern
            // must keep the tap lane off the knob's reach; classic has no
            // centre column at all — the slot above the trim is empty — so
            // what must clear there is the neighbour dials' own sweep.
            let knob_top = |l: &Layout| l.drum_meter_y() + l.drum_radius() * 1.3;
            let tap_bottom = modern.timeline().y - modern.timeline().half - 32.0 * modern.fit;
            assert!(tap_bottom - knob_top(&modern) > 2.0 * modern.fit);
            assert!(
                classic.drum_x(2).abs() - classic.drum_radius() * 1.3 > classic.drum_radius() * 1.3,
                "the neighbour dial leans on the trim"
            );
            let toolbar = classic.toolbar(true);
            let (style, sh) = classic.emulation(Switch::Style, classic.title_y);
            let load_left = nice_common::presets::positions(&toolbar)[0][0] - toolbar.touch;
            assert!(style[0] + sh[0] < load_left);
        }
    }

    #[test]
    fn classic_style_invalidates_cached_geometry_and_is_undoable() {
        use super::*;
        let plugin = crate::EchoPlugin::default();
        let mut ui = EchoUi::new(plugin.shared.clone(), Arc::from([]));
        let (layout, _, modern_rows) =
            ui.cached_geometry(&plugin.params, 620.0, 264.0, true, &mut estimate_text_width);
        assert!(!layout.compact);
        let params = EchoParams {
            drum_style: IntParam::new(
                "Drum Style",
                0,
                nice_plug::prelude::IntRange::Linear { min: 0, max: 1 },
            ),
            ..EchoParams::default()
        };
        let (compact, _, classic_rows) =
            ui.cached_geometry(&params, 620.0, 264.0, true, &mut estimate_text_width);
        assert!(compact.compact);
        assert!(!Arc::ptr_eq(&modern_rows, &classic_rows));
        ui.set_switch(&plugin.params, Switch::Style, 0);
        assert_eq!(plugin.shared.drum_style.load(), 0);
        ui.apply_history(&plugin.params, Direction::Undo);
        assert_eq!(plugin.shared.drum_style.load(), 1);
        ui.apply_history(&plugin.params, Direction::Redo);
        assert_eq!(plugin.shared.drum_style.load(), 0);
    }

    #[test]
    fn maximized_rectangles_fit_both_styles_using_the_limiting_dimension() {
        for compact in [false, true] {
            for (width, height) in [
                (1440.0, 850.0),
                (1920.0, 1080.0),
                (3440.0, 1440.0),
                (1280.0, 1024.0),
            ] {
                let layout = Layout::for_view_test(width, height, compact);
                let minimum_height = if compact {
                    crate::CLASSIC_MIN_HEIGHT
                } else {
                    crate::MIN_SIZE.height
                };
                let scale = (width / 620.0).min(height / minimum_height);
                assert!((layout.fit - 0.66 * scale).abs() < 1e-5);
                let toolbar = layout.toolbar(true);
                assert!(toolbar.redo()[0] + toolbar.touch < width / 2.0);
                let (rhythm, half) = layout.header_field(4, layout.title_y);
                let load_left = nice_common::presets::positions(&toolbar)[0][0] - toolbar.touch;
                assert!(rhythm[0] + half[0] < load_left);
                for slot in 0..7 {
                    assert!(layout.drum_x(slot).abs() + layout.drum_radius() * 1.3 < width / 2.0);
                }
                let lowest_control = layout.drum_y() - layout.drum_radius() - 52.0 * layout.fit;
                assert!(lowest_control > layout.drum_meter_y() + 4.0 * layout.fit);
                if !compact {
                    let timeline = layout.timeline();
                    assert!(timeline.y + timeline.half < lowest_control);
                    assert!(
                        timeline.y - timeline.half - 32.0 * layout.fit
                            > layout.drum_meter_y() + 4.0 * layout.fit
                    );
                }
                assert!(layout.drum_meter_y() - 34.0 * layout.fit > -height / 2.0);
                // The trim's readout line, which now also carries the meter
                // numerals, hangs deeper than the bare numerals used to: even
                // that ink stays inside the window.
                assert!(layout.drum_meter_y() - 68.0 * layout.fit > -height / 2.0);
            }
        }
    }

    #[test]
    fn model_field_fits_four_letter_names_and_caret() {
        let layout = Layout::new(900.0, 400.0);
        let (_, half) = layout.type_selector(layout.title_y);
        // Four monospaced letters at 16px, plus a caret and padding.
        assert!(2.0 * half[0] >= (4.0 * 10.0 + 20.0) * layout.fit);
        assert!(half[0] < 40.0 * layout.fit);
    }

    #[test]
    fn type_selector_fits_between_title_and_preset_toolbar() {
        for (w, h) in [(620.0, 400.0), (900.0, 520.0), (1400.0, 800.0)] {
            let layout = Layout::new(w, h);
            let y = h / 2.0 - 26.0 * layout.fit;
            let (at, half) = layout.type_selector(y);
            let title_end = -w / 2.0
                + 22.0 * layout.fit
                + "NICE ECHO".len() as f32 * 7.0 * 21.0 / 12.0 * layout.fit;
            let pair = arrows(w, layout.fit, y);
            let load_left = nice_common::presets::positions(&pair)[0][0] - pair.touch;
            assert!(at[0] - half[0] > title_end + 8.0 * layout.fit);
            assert!(at[0] + half[0] < load_left - 8.0 * layout.fit);
            assert!(at[1] + half[1] < h / 2.0);
        }
    }

    #[test]
    fn changing_type_is_undoable_and_drives_the_standalone_cell() {
        use super::*;
        let plugin = crate::EchoPlugin::default();
        let mut ui = EchoUi::new(plugin.shared.clone(), std::sync::Arc::from([]));
        ui.set_switch(&plugin.params, Switch::Type, 1);
        assert_eq!(plugin.shared.echo_type.load(), 1);
        ui.apply_history(&plugin.params, Direction::Undo);
        assert_eq!(plugin.shared.echo_type.load(), 0);
        ui.apply_history(&plugin.params, Direction::Redo);
        assert_eq!(plugin.shared.echo_type.load(), 1);
    }

    #[test]
    fn undo_cancels_the_active_drag_until_the_pointer_is_released() {
        use super::*;
        let plugin = crate::EchoPlugin::default();
        let mut ui = EchoUi::new(plugin.shared.clone(), std::sync::Arc::from([]));
        ui.drag = Some(Drag::Dial(Dial::ALL[0]));
        ui.history.record(Step::Dial {
            dial: Dial::ALL[0],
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
    fn every_control_has_a_caption_a_tip_and_a_place() {
        for dial in Dial::ALL {
            assert!(!dial.label().is_empty());
            assert!(!dial.tip().is_empty());
            assert!(!dial.readout(0.5).is_empty());
        }
        for switch in Switch::ALL {
            assert!(!switch.label().is_empty());
            assert!(!switch.tip().is_empty());
            assert!(!switch.positions().is_empty());
        }
    }

    #[test]
    fn no_two_controls_share_a_slot() {
        // The layout is the controls' own choice of column and row. Two claiming
        // one slot would draw one over the other, and a player would spend the
        // rest of the session dragging a control they cannot see.
        for drum in [false, true] {
            let mut slots: Vec<(usize, usize)> = Dial::ALL
                .iter()
                .filter(|dial| dial.is_drum() == drum)
                .filter_map(|dial| dial.slot())
                .chain(
                    Switch::ALL
                        .iter()
                        .filter(|switch| switch.visible(drum))
                        .filter_map(|switch| switch.slot()),
                )
                .collect();
            let count = slots.len();
            slots.sort_unstable();
            slots.dedup();
            assert_eq!(slots.len(), count, "overlapping controls in drum={drum}");
        }
        // The controls the grid does not place are drawn by name: the Mode
        // rotary, the tempo and tap lane's members, and the output trim
        // standing on the meter row — so exactly that many may opt out.
        let outside = Dial::ALL
            .iter()
            .filter(|dial| dial.slot().is_none())
            .count()
            + Switch::ALL
                .iter()
                .filter(|switch| switch.slot().is_none())
                .count();
        assert_eq!(outside, 14);
    }

    #[test]
    fn the_mode_knob_lands_on_the_detent_a_drag_points_at() {
        // The knob turns by pixels, but the panel it stands for clicks between
        // twelve positions. If the rounding were off by one detent, the pointer
        // and the sound would part company — the dial would point at a
        // position the mixer is not routing, the one disagreement a stepped
        // knob can have with its panel, and the rounding is where it lives.
        let travel = 200.0; // DIAL_TRAVEL at the design width's fit
        let at = |position: usize| position as f32 / (crate::dsp::MODES - 1) as f32;

        // A drag shorter than half a detent (200 px over 11 of them) has not
        // reached the next one, and must not pretend it has.
        assert_eq!(mode_detent(travel, 0.0, at(5)), 5, "a still knob holds");
        assert_eq!(mode_detent(travel, 5.0, at(5)), 5, "5 px is not a detent");
        assert_eq!(mode_detent(travel, -5.0, at(5)), 5);
        // Past half a detent, it has arrived.
        assert_eq!(mode_detent(travel, 10.0, at(5)), 6);
        assert_eq!(mode_detent(travel, -10.0, at(5)), 4);
        // Ends stop instead of wrapping: the panel switch has no position above
        // twelve, and a drag that wrapped would put the sound somewhere the
        // pointer never passed. A turn past the end parks on the end.
        assert_eq!(mode_detent(travel, -400.0, at(5)), 0);
        assert_eq!(mode_detent(travel, 400.0, at(5)), crate::dsp::MODES - 1);
        assert_eq!(
            mode_detent(travel, -50.0, at(0)),
            0,
            "position 1 has no below"
        );
        assert_eq!(mode_detent(travel, 50.0, at(11)), crate::dsp::MODES - 1);
    }

    #[test]
    fn the_mode_knob_stays_inside_the_window_at_every_size() {
        // The knob sits below the grid with a number and a caption stacked under
        // it, so it has three things to keep in the window: its own label above,
        // its caption below, and the grid's last row it must not crowd. The
        // margins are the drawn extents, not guesses — `ctx.text` centres a
        // block on its anchor, so half a cap height reaches past each one.
        for (width, height) in [
            (620.0, 264.0),
            (900.0, 264.0),
            (620.0, 400.0),
            (900.0, 400.0),
            (900.0, 520.0),
            (2_000.0, 1_200.0),
        ] {
            let layout = Layout::new(width, height);
            let fit = layout.fit;
            // MODE label: anchored a label's gap above the rim, half a 13 px
            // glyph past that.
            let label_top = layout.mode_y + layout.mode_radius + 14.0 * fit + 7.0 * fit;
            let last_row = layout.row_y(2);
            assert!(
                label_top < last_row - 6.0 * fit,
                "the mode knob crowds the last grid row at {width}x{height}: {label_top} >= {last_row}"
            );
            // Caption: anchored under the number, half a 12 px glyph below it.
            let caption_bottom = layout.mode_y - layout.mode_radius - 36.0 * fit - 6.0 * fit;
            assert!(
                caption_bottom > -height / 2.0,
                "the mode caption falls off the bottom at {width}x{height}: {caption_bottom}"
            );
        }
    }

    #[test]
    fn the_view_reaches_every_parameter_the_host_sees() {
        // The dials and the switches are what a player can reach without a
        // host. A parameter missing from them is a number only a host can move;
        // two controls driving one parameter is a pair that fights when either
        // is dragged. The pairing is by the parameter object itself, so it
        // cannot be satisfied by a name that happens to match.
        use nice_plug::prelude::{Param, Params};

        let plugin = crate::EchoPlugin::default();
        let params = &plugin.params;
        let map = params.param_map();

        let mut view: Vec<&str> = Dial::ALL
            .iter()
            .map(|dial| dial.param(params).name())
            .collect();
        view.extend(Switch::ALL.iter().map(|switch| switch.param(params).name()));
        assert_eq!(
            view.len(),
            map.len(),
            "the view and the host do not offer the same number of controls"
        );
        let mut names = view.clone();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), view.len(), "two controls share one parameter");
    }

    #[test]
    fn each_control_drives_the_cell_of_its_own_parameter() {
        // A dial wired to the wrong cell would look exactly right and move
        // something else, and the two truths — the parameter and the cell — are
        // only reconciled at construction. Seeded from the defaults, every pair
        // must agree, control by control.
        let plugin = crate::EchoPlugin::default();
        for dial in Dial::ALL {
            assert_eq!(
                dial.param(&plugin.params).value(),
                dial.cell(&plugin.shared).load(),
                "{} does not drive its own cell",
                dial.label()
            );
        }
        for switch in Switch::ALL {
            assert_eq!(
                switch.param(&plugin.params).value(),
                switch.cell(&plugin.shared).load(),
                "{} does not drive its own cell",
                switch.label()
            );
        }
    }

    #[test]
    fn the_layout_stays_inside_the_window_at_every_size() {
        // These rows are absolute coordinates scaled by `fit`; a small window
        // must still land them inside itself, or the first thing a player meets
        // is controls they cannot reach.
        for (width, height) in [
            (620.0, 264.0),
            (900.0, 264.0),
            (620.0, 400.0),
            (900.0, 400.0),
            (900.0, 520.0),
            (2_000.0, 1_200.0),
        ] {
            let layout = Layout::new(width, height);
            for column in 0..super::GROUPS.len() {
                let left = layout.column_x(column) - layout.column_half;
                let right = layout.column_x(column) + layout.column_half;
                assert!(left > -width / 2.0, "column {column} leaves the left");
                assert!(right < width / 2.0, "column {column} leaves the right");
            }
            assert!(layout.row_y(2) > -height / 2.0, "the last row falls off");
        }
    }

    #[test]
    fn the_meter_row_stays_inside_the_window_at_every_size() {
        // `PeakMeter::draw` centres a numeral on its tick, so the scale reaches
        // half a numeral past the bar's end. The row is built from the borders,
        // which makes staying inside a property of the layout rather than of one
        // lucky window width.
        //
        // The widths are the ones the view measures at the design size, scaled
        // by `fit` as the drawn text is; the second pass carries three times
        // the numeral, because a row that cannot hold its own scale is the case
        // that must shorten the bars rather than cross the border.
        for (width, height) in [
            (405.0, 400.0),
            (620.0, 264.0),
            (900.0, 264.0),
            (620.0, 400.0),
            (900.0, 520.0),
            (2_000.0, 1_200.0),
        ] {
            let layout = Layout::new(width, height);
            for wide in [1.0, 3.0] {
                let numeral = 15.0 * wide * layout.fit;
                let row = layout.meter_row(21.0 * layout.fit, 30.0 * layout.fit, numeral, 0.0);
                let right = row.out_bar + row.half + numeral;
                let left = row.in_bar - row.half - numeral;
                assert!(
                    right <= width / 2.0,
                    "the output meter leaves the right at {width}: {right} > {}",
                    width / 2.0
                );
                assert!(
                    left >= -width / 2.0,
                    "the input meter leaves the left at {width}: {left}"
                );
                assert!(
                    row.in_bar + row.half < row.out_bar - row.half,
                    "the two bars cross at {width}"
                );
                assert!(
                    row.in_label < row.in_bar - row.half && row.out_label > row.out_bar + row.half,
                    "a word stands between its bar and the centre at {width}"
                );
            }
        }
        // The minimum layout has an 89px half-bar; the same proportions
        // should be retained at a 900px window width.
        let design = Layout::new(900.0, 520.0).meter_row(21.0, 30.0, 15.0, 0.0);
        assert!(
            (design.half - 89.0 * 900.0 / 620.0).abs() < 0.01,
            "the design width lost meter length: {}",
            design.half
        );
    }

    /// Walk the stack the one way its own doc asks for: read the tip, run it —
    /// here, say nothing, since these tests are about the stack and not about the
    /// parameters — and move the tip only for a step there was.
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

    /// A dial's travel, spelled shortly, because these tests name a great many of
    /// them.
    fn dial(dial: Dial, from: f32, to: f32) -> Step {
        Step::Dial { dial, from, to }
    }

    /// A click on one of the two switches standing in the columns.
    fn click(switch: Switch, from: i32, to: i32) -> Step {
        Step::Switch { switch, from, to }
    }

    /// A detent crossed on the Mode knob.
    fn turn(from: i32, to: i32) -> Step {
        Step::Switch {
            switch: Switch::Mode,
            from,
            to,
        }
    }

    #[test]
    fn one_drag_across_a_dial_is_one_step_back() {
        // The frames of one drag on Intensity. The view wrote the parameter on
        // every one of them, because that is what a continuous control means: the
        // value moved three times and the operator moved the knob once.
        let mut history = History::default();
        history.record(dial(Dial::Intensity, 0.4, 0.5));
        history.record(dial(Dial::Intensity, 0.5, 0.62));
        history.record(dial(Dial::Intensity, 0.62, 0.8));
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(dial(Dial::Intensity, 0.4, 0.8)),
            "one step back, to where the drag picked the knob up"
        );
        assert_eq!(
            walk(&mut history, Direction::Redo),
            Some(dial(Dial::Intensity, 0.4, 0.8)),
            "and one step on puts it down where the drag left it"
        );

        // A slip: the pointer went down on a dial, wobbled, and came up on the
        // value it found. The view cannot know that at the time, so it writes the
        // write; the stack is what knows it was nothing.
        history.record(dial(Dial::Treble, 0.5, 0.5));
        assert!(
            history.can_undo(),
            "and a slip does not eat the step before it"
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(dial(Dial::Intensity, 0.4, 0.8)),
            "so Ctrl-Z still takes back the drag, not the wobble"
        );
    }

    #[test]
    fn two_presses_of_one_control_make_a_double_click_and_every_other_pair_does_not() {
        use super::*;
        let plugin = crate::EchoPlugin::default();
        let mut ui = EchoUi::new(plugin.shared.clone(), std::sync::Arc::from([]));
        let at = |ms: u64| Instant::now() + Duration::from_millis(ms);
        let tone = Hit::Dial(Dial::DrumTone);
        // A dial answers a press with a drag waiting to happen, never with a
        // number: the first press of a pair is nothing on its own.
        assert!(!ui.double_click(tone, at(0)));
        // The window is the half second a double click is counted at rather
        // than the tap lane's shorter one, so a deliberate pair on a knob the
        // width of a fingertip lands however steadily the hand was held.
        assert!(
            ui.double_click(tone, at(480)),
            "the same dial, in the window"
        );
        assert!(
            !ui.double_click(tone, at(500)),
            "a third press starts a new pair rather than resetting twice"
        );
        assert!(
            !ui.double_click(tone, at(1040)),
            "and half a second after the last press is a new click, not a pair"
        );
        assert!(
            ui.double_click(tone, at(1100)),
            "which is then the first of the next pair"
        );
        // A pair belongs to one control, and to two presses of it in a row: a
        // dial does not answer for the rotary beside it, and a press of the one
        // spends the pair being counted on the other.
        assert!(!ui.double_click(Hit::Switch(Switch::Heads), at(1200)));
        assert!(
            !ui.double_click(tone, at(1240)),
            "that press was the Selector Switch's, so nothing is a pair yet"
        );
        assert!(
            !ui.double_click(Hit::Switch(Switch::Heads), at(1280)),
            "and the rotary's earlier press was spent by the dial in between"
        );
        assert!(
            ui.double_click(Hit::Switch(Switch::Heads), at(1320)),
            "two presses in a row on the rotary are"
        );
    }

    #[test]
    fn a_double_clicked_dial_lands_in_the_middle_of_its_own_range() {
        use super::*;
        // The middle a dial goes back to is the parameter's own, read through
        // its range - so a range change in `lib.rs` moves this with it and no
        // table of constants can go stale. Turn a dial away and hand it back,
        // and the shared cell, which is what the standalone panel reads, says
        // the middle again. The tempo is apart: see below.
        let plugin = crate::EchoPlugin::default();
        let mut ui = EchoUi::new(plugin.shared.clone(), std::sync::Arc::from([]));
        for dial in Dial::ALL {
            let centre = dial.home(&plugin.params);
            if dial != Dial::Tempo {
                assert_eq!(
                    centre,
                    dial.param(&plugin.params).range().unnormalize(0.5),
                    "{}: the middle of its own range",
                    dial.label()
                );
            }
            let aside = dial.param(&plugin.params).range().unnormalize(0.9);
            ui.set_dial(&plugin.params, dial, aside);
            assert_ne!(dial.cell(&plugin.shared).load(), centre, "{}", dial.label());
            ui.set_dial(&plugin.params, dial, centre);
            assert_eq!(dial.cell(&plugin.shared).load(), centre, "{}", dial.label());
        }
        // Three of them spelled out, because these are the numbers a player
        // reads off the panel: the trim at unity, a tap at its own level, and a
        // tone with nothing added to it.
        assert_eq!(Dial::DrumOutput.home(&plugin.params), 0.0);
        assert_eq!(Dial::TapGain(0).home(&plugin.params), 0.0);
        assert_eq!(Dial::DrumTone.home(&plugin.params), 0.5);
    }

    #[test]
    fn the_tempo_goes_home_to_the_machines_own_tempo_not_to_half_its_range() {
        use super::*;
        // The tempo field's range runs 20 to 400 BPM, so the middle every other
        // dial returns to is 210 - a dance tempo, and not the one the machine is
        // built at. It goes to 100 instead, which is also what the load list's
        // `Default` row gives it: one number, said the same way in both places.
        let plugin = crate::EchoPlugin::default();
        let ui = EchoUi::new(plugin.shared.clone(), std::sync::Arc::from([]));
        let tempo = Dial::Tempo;
        assert_eq!(tempo.home(&plugin.params), 100.0, "the machine's own tempo");
        assert_ne!(
            tempo.home(&plugin.params),
            tempo.param(&plugin.params).range().unnormalize(0.5),
            "and deliberately not the middle of its range"
        );
        assert_eq!(
            tempo.readout(tempo.home(&plugin.params)),
            "100.0 BPM",
            "which is what the field will say when it gets there"
        );
        for drum in [true, false] {
            assert_eq!(
                value_in(&ui.default_picture(drum), tempo.id()),
                Some(100.0),
                "the Default row of the {} machine",
                if drum { "drum" } else { "tape" }
            );
        }
    }

    #[test]
    fn the_selector_switch_goes_home_to_one_tap_and_the_other_rotaries_to_theirs() {
        use super::*;
        // The Drum panel's twelve-position Selector Switch answers a double
        // click with its fourth position: the fourth head alone, one delay tap.
        // The parameter counts head masks, so it is the panel's numbering that
        // has to be checked here - detent index three, which is the fourth
        // position the knob is printed with.
        let home = Switch::Heads.home();
        assert_eq!(home, crate::dsp::drum_mask(SINGLE_TAP_POSITION - 1));
        assert_eq!(home, 8, "the fourth head, and no other");
        assert_eq!(crate::dsp::drum_mode(home), Some(3));
        // The three-position Echo / Rep / Swell dial lands in the middle of its
        // three, and the Tape's Mode Selector on the position the model ships
        // with.
        assert_eq!(Switch::Selector.home(), 1, "Repeat, the centre of three");
        let born = crate::EchoPlugin::default();
        assert_eq!(Switch::Mode.home(), born.params.mode.value());
    }

    #[test]
    fn a_turn_of_the_mode_knob_is_one_step_back() {
        // Three detents crossed in one turn of the knob. Each one moved the sound
        // as it was reached — that is the point of a stepped rotary — and each one
        // is a frame of the same act.
        let mut history = History::default();
        history.record(turn(3, 4));
        history.record(turn(4, 6));
        history.record(turn(6, 7));
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(turn(3, 7)),
            "the knob goes back to the position the hand took it from"
        );
        assert_eq!(
            walk(&mut history, Direction::Redo),
            Some(turn(3, 7)),
            "and comes to the position it was let go on"
        );

        // A turn out and a turn back: every detent was real, and there is nothing
        // there for Ctrl-Z to take back.
        let mut home = History::default();
        home.record(turn(7, 9));
        home.record(turn(9, 7));
        assert!(
            !home.can_undo(),
            "a knob wound out and back to itself leaves no step behind"
        );
    }

    #[test]
    fn a_run_of_writes_folds_onto_its_own_dial_and_a_click_stands_alone() {
        let mut history = History::default();
        // Two wheel notches on the bass dial: one act.
        history.record(dial(Dial::Bass, 0.5, 0.55));
        history.record(dial(Dial::Bass, 0.55, 0.6));
        // The treble in between: a different control, so a different act even
        // though the numbers are the same shape.
        history.record(dial(Dial::Treble, 0.5, 0.45));
        // And back to the bass. The run that folded at the tip has ended, so this
        // is the operator's second act on that dial and takes back on its own.
        history.record(dial(Dial::Bass, 0.6, 0.7));
        // Two clicks on the output-level selector, which has positions and no
        // travel.
        history.record(click(Switch::OutputLevel, 0, 1));
        history.record(click(Switch::OutputLevel, 1, 2));

        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(click(Switch::OutputLevel, 1, 2)),
            "the second click first, and not folded into the first"
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(click(Switch::OutputLevel, 0, 1)),
            "two clicks on one switch are two steps back"
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(dial(Dial::Bass, 0.6, 0.7))
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(dial(Dial::Treble, 0.5, 0.45))
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            Some(dial(Dial::Bass, 0.5, 0.6)),
            "both notches together, from the first of them"
        );
        assert_eq!(
            walk(&mut history, Direction::Undo),
            None,
            "and no further back than that"
        );
    }

    #[test]
    fn a_step_names_the_control_and_where_it_left_it() {
        // The words the control prints beside itself, which are the words the
        // operator just watched move.
        assert_eq!(dial(Dial::Intensity, 0.0, 0.42).label(), "INTENSITY 42%");
        assert_eq!(click(Switch::Echo, 0, 1).label(), "ECHO/NORMAL Echo");
        assert_eq!(click(Switch::OutputLevel, 2, 0).label(), "OUTPUT LEVEL H");
        assert_eq!(turn(0, 6).label(), "MODE SELECTOR 7");
        // The repeat rate is the one dial whose readout is not a percentage, and
        // its label is the same caption with the milliseconds the panel prints.
        assert_eq!(
            dial(Dial::RepeatRate, 0.0, 0.5).label(),
            format!("REPEAT RATE {}", Dial::RepeatRate.readout(0.5))
        );
        // A position the panel does not have — from a settings file, say, at
        // either end of the integers — is still a step, and still says which
        // control it belongs to.
        assert_eq!(turn(0, 40).label(), "MODE SELECTOR ?");
        assert_eq!(click(Switch::Echo, 0, -2).label(), "ECHO/NORMAL ?");

        // Every drag target needs its own history key, across both models.
        let mut keys: Vec<_> = Dial::ALL
            .iter()
            .map(|control| dial(*control, 0.0, 1.0).gesture().unwrap().1)
            .collect();
        keys.push(turn(0, 1).gesture().unwrap().1);
        keys.push(click(Switch::Heads, 1, 2).gesture().unwrap().1);
        let count = keys.len();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), count, "two distinct controls share a drag key");
        assert_eq!(
            click(Switch::Echo, 0, 1).gesture(),
            None,
            "a toggle has no travel to fold"
        );
        assert_eq!(click(Switch::OutputLevel, 0, 1).gesture(), None);
    }

    /// The pair as the panel places it, so the test argues about the same numbers
    /// the drawing does.
    fn arrows(w: f32, fit: f32, y_title: f32) -> Pair {
        let mut layout = Layout::new(w, 400.0);
        layout.fit = fit;
        layout.title_y = y_title;
        layout.toolbar(true)
    }

    #[test]
    fn the_arrows_stand_beside_the_cog_the_panel_has() {
        // This panel's top-right corner belongs to the cog: it is drawn on the
        // title's line at `w/2 − 26·fit`, and it is the one control here that only
        // exists in a standalone build, while the arrows are drawn in both. So the
        // pair counts back from the cog's plate, and the numbers it counts are the
        // ones this test re-states — the cog's own ±16 box, the pair's fourteen
        // of touch box, the thirty of pitch between the arrows, and ten of air
        // before the cog — at every size the window can be resized to, the
        // smallest of them first.
        for (width, height) in [(620.0f32, 400.0), (900.0, 520.0), (2_000.0, 1_200.0)] {
            let layout = Layout::new(width, height);
            let fit = layout.fit;
            let y_title = height / 2.0 - 26.0 * fit;
            let cog_x = layout.chrome_right();
            let arrows = arrows(width, fit, y_title);
            // Clear of the cog's plate and of the box a press is accepted over, so
            // a pointer aimed at the one never asks for the other.
            assert!(
                arrows.redo()[0] + arrows.touch <= cog_x - 16.0 * fit,
                "the redo's box reaches the cog at {width} x {height}: it ends at {}, \
                 the cog's box starts at {}",
                arrows.redo()[0] + arrows.touch,
                cog_x - 16.0 * fit
            );
            // Inside the window with its box, both ways: a target hanging off the
            // edge is a target the pointer leaves.
            assert!(
                arrows.redo()[0] + arrows.touch <= width / 2.0,
                "the redo's box leaves the window at {width} x {height}"
            );
            assert!(
                arrows.at[0] - arrows.touch > -width / 2.0,
                "the undo's box leaves the window at {width} x {height}"
            );
            // Above the first row's hit box, which is as high as the controls reach
            // and the only hit box near the line: the pair answers a pointer aimed
            // at the corner, and nothing down the panel may answer it too.
            let row_top = layout.row_y(0) + 11.0 * fit;
            assert!(
                arrows.at[1] - arrows.touch > row_top,
                "the arrows reach down into the first row at {width} x {height}: their \
                 floor is {}, the row's box tops out at {}",
                arrows.at[1] - arrows.touch,
                row_top
            );
            // And clear of the title and its subtitle, the only other things on the
            // line. Measured with the metric this crate's other geometry tests
            // state — seven pixels to a twelve-pixel glyph — scaled to the size
            // each of them is printed at.
            let glyph = |size: f32| 7.0 * (size / 12.0) * fit;
            let margin = -width / 2.0 + 22.0 * fit;
            let title = margin + "NICE ECHO".len() as f32 * glyph(21.0);
            let subtitle =
                margin + "MODELLED ON THE ROLAND RE-201 SPACE ECHO".len() as f32 * glyph(12.0);
            assert!(
                arrows.at[0] - arrows.touch > title.max(subtitle) + 16.0 * fit,
                "the arrows stand on the title at {width} x {height}: it ends at {title}, \
                 the subtitle at {subtitle}, the undo's box starts at {}",
                arrows.at[0] - arrows.touch
            );
        }
    }

    #[test]
    fn the_preset_names_every_control_by_the_id_the_host_sees() {
        // A preset is only portable if it stores the panel by the same names
        // the host publishes: a private id would read back as a stranger's
        // numbers after any rename. Both directions, or the table is a lie.
        use super::*;
        use nice_plug::prelude::Params;

        let plugin = crate::EchoPlugin::default();
        let ui = EchoUi::new(plugin.shared.clone(), Arc::from([]));
        let picture = ui.capture_picture(&plugin.params);
        assert_eq!(picture.len(), Dial::ALL.len() + Switch::ALL.len());
        assert!(
            picture
                .iter()
                .all(|(id, value)| !id.is_empty() && value.is_finite()),
            "every control is named and numbered"
        );
        let ids: std::collections::HashSet<&str> =
            picture.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids.len(), picture.len(), "two controls share one id");
        let map = plugin.params.param_map();
        let seen: std::collections::HashSet<&str> =
            map.iter().map(|(id, _, _)| id.as_str()).collect();
        assert_eq!(
            ids, seen,
            "the picture and the host do not speak the same ids"
        );
    }

    #[test]
    fn the_picture_is_the_picture_the_panel_shows() {
        // What the player can see is exactly what the save writes: every dial
        // and switch, in order, under its own id, at the number on the panel.
        use super::*;

        let plugin = crate::EchoPlugin::default();
        let ui = EchoUi::new(plugin.shared.clone(), Arc::from([]));
        let picture = ui.capture_picture(&plugin.params);
        for ((id, value), dial) in picture.iter().take(Dial::ALL.len()).zip(Dial::ALL) {
            assert_eq!(id, dial.id(), "a dial arrived at the picture out of order");
            assert_eq!(
                *value,
                f64::from(ui.dial_value(&plugin.params, dial)),
                "{} is not captured as the panel shows it",
                dial.label()
            );
        }
        for ((id, value), switch) in picture.iter().skip(Dial::ALL.len()).zip(Switch::ALL) {
            assert_eq!(
                id,
                switch.id(),
                "a switch arrived at the picture out of order"
            );
            assert_eq!(
                *value,
                f64::from(ui.switch_value(&plugin.params, switch)),
                "{} is not captured as the panel shows it",
                switch.label()
            );
        }
        // And the file keeps exactly what it was given.
        let path = frost::scratch::claim("echo-picture").join("nice-echo-presets.ron");
        let mut collection = nice_common::presets::Collection::default();
        collection.insert("loud".into(), picture.clone());
        collection.save(&path).unwrap();
        let (again, problem) = nice_common::presets::Collection::load(&path);
        assert!(problem.is_none());
        assert_eq!(again.name(0), Some("loud"));
    }

    #[test]
    fn the_host_state_carries_the_current_preset_name() {
        // The name in the header must survive the only persistence a DAW or
        // the rack has: the plugin's own state blob, fields included.
        use super::*;
        use nice_plug::prelude::Params;

        let plugin = crate::EchoPlugin::default();
        let ui = EchoUi::new(plugin.shared.clone(), Arc::from([]));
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
        let again = crate::EchoPlugin::default();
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
        use super::*;

        let plugin = crate::EchoPlugin::default();
        let mut ui = EchoUi::new(plugin.shared.clone(), Arc::from([]));
        let jump: nice_common::presets::Values =
            vec![("intensity".into(), 0.25), ("echo_switch".into(), 1.0)];
        ui.apply_picture(&plugin.params, &jump);
        assert!((plugin.shared.intensity.load() - 0.25).abs() < 1e-6);
        assert_eq!(plugin.shared.echo_switch.load(), 1);
        // Ids the panel does not own are left alone, not guessed at.
        let stray: nice_common::presets::Values = vec![("no_such_thing".into(), 0.5)];
        ui.apply_picture(&plugin.params, &stray);
        assert!((plugin.shared.intensity.load() - 0.25).abs() < 1e-6);
    }

    #[test]
    fn the_tape_default_is_the_machine_as_it_was_built() {
        // The panel's own idea of its defaults (its parameters, read live) and
        // the shared state a fresh instance is constructed with must be one
        // picture, because the tape machine asks to start nowhere else.
        use super::*;

        let plugin = crate::EchoPlugin::default();
        let ui = EchoUi::new(plugin.shared.clone(), Arc::from([]));
        let tape = ui.default_picture(false);
        let fresh = ui.capture_picture(&plugin.params);
        assert_eq!(tape, fresh, "the Tape Default and a fresh panel disagree");
        assert_eq!(tape.len(), Dial::ALL.len() + Switch::ALL.len());
    }

    #[test]
    fn the_drum_default_moves_only_what_a_default_may_move() {
        // The Drum Default is the machine as built, plus the three things a
        // default is for: one head on the Selector Switch, the modelled tube,
        // and still being the drum machine. Oversampling and Style need no
        // saying, because the machine is born at 8x and Modern. Nothing else
        // moves - least of all the tape machine's controls, which a Drum panel
        // cannot even see.
        use super::*;

        let plugin = crate::EchoPlugin::default();
        let ui = EchoUi::new(plugin.shared.clone(), Arc::from([]));
        let born = ui.capture_picture(&plugin.params);
        let drum = ui.default_picture(true);
        let mut apart: Vec<&str> = Vec::new();
        for dial in Dial::ALL {
            if value_in(&drum, dial.id()) != value_in(&born, dial.id()) {
                apart.push(dial.label());
            }
        }
        for switch in Switch::ALL {
            if value_in(&drum, switch.id()) != value_in(&born, switch.id()) {
                apart.push(switch.label());
            }
        }
        assert_eq!(
            apart,
            ["INPUT TUBE", "SELECTOR SWITCH", "TYPE"],
            "the Drum Default differs from the machine as built by exactly what \
             it has to, and by nothing it does not"
        );
        assert_eq!(
            value_in(&drum, Switch::Heads.id()),
            Some(Switch::Heads.home() as f64),
            "one head, one tap: the fourth position"
        );
    }

    #[test]
    fn the_defaults_are_the_choices_the_player_asked_for() {
        use super::*;
        let plugin = crate::EchoPlugin::default();
        let ui = EchoUi::new(plugin.shared.clone(), Arc::from([]));
        let drum = ui.default_picture(true);
        // The three the player named, each at the position the machine calls
        // home and read the way the panel prints it - because those words are
        // what a player looks for, here and in the title.
        for (switch, word) in [
            (Switch::InputModel, "Full"),
            (Switch::Oversampling, "8×"),
            (Switch::Style, "Modern"),
        ] {
            assert_eq!(
                value_in(&drum, switch.id()),
                Some(switch.home() as f64),
                "{}: the Default puts it home",
                switch.label()
            );
            assert_eq!(
                switch.readout(&plugin.params, switch.home()),
                word,
                "{}: and home is this",
                switch.label()
            );
        }
        // And the lane's own numbers: nominal taps, silence, 100 BPM at 1/8.
        assert_eq!(value_in(&drum, Dial::TapGain(0).id()), Some(0.0));
        assert_eq!(value_in(&drum, Dial::TapPosition(0).id()), Some(0.25));
        assert_eq!(value_in(&drum, Dial::Tempo.id()), Some(100.0));
        assert_eq!(value_in(&drum, Switch::Division.id()), Some(3.0), "1/8");
    }

    #[cfg(feature = "standalone")]
    #[test]
    fn the_default_says_what_it_changed_and_the_tape_machine_says_little() {
        use super::*;

        let plugin = crate::EchoPlugin::default();
        let ui = EchoUi::new(plugin.shared.clone(), Arc::from([]));
        // The Drum machine's Default is worth a sentence, in the panel's own
        // words and only for the controls that actually moved.
        assert_eq!(
            ui.default_tidings(&plugin.params, true),
            "INPUT TUBE Full, SELECTOR SWITCH 4"
        );
        // The tape machine starts where it was built, so the honest answer is
        // that short.
        assert_eq!(
            ui.default_tidings(&plugin.params, false),
            "As this machine was built"
        );
    }

    #[test]
    fn the_first_touch_after_a_settle_remembers_the_picture_it_leaves() {
        use super::*;

        let plugin = crate::EchoPlugin::default();
        let mut ui = EchoUi::new(plugin.shared.clone(), Arc::from([]));
        ui.store_preset(&plugin.params, Some("warm".into()));
        assert!(!ui.compare.anchored(), "a fresh panel has given up nothing");

        ui.set_dial(&plugin.params, Dial::Intensity, 0.9);
        assert!(
            ui.compare.anchored(),
            "the first edit remembers the picture it walked away from"
        );

        // Later edits belong to the same excursion: a space steps onto the
        // untouched picture, intensity back at the value it was born with.
        ui.set_dial(&plugin.params, Dial::Intensity, 0.3);
        ui.set_switch(&plugin.params, Switch::Type, 1);
        let live = ui.capture_picture(&plugin.params);
        let back = ui
            .compare
            .toggle(Some("warm".into()), live)
            .expect("the untouched picture is remembered");
        let born = crate::EchoPlugin::default();
        let nice_common::presets::Payload::Values(back) = back else {
            panic!("the panel remembers its own tongue");
        };
        let intensity = back
            .iter()
            .find(|(id, _)| id == "intensity")
            .map(|(_, value)| *value)
            .expect("the picture names its dials by id");
        assert_eq!(intensity, born.shared.intensity.load() as f64);

        // Enter settles it: the shown picture is the current one and the
        // next touch starts a fresh memory.
        assert_eq!(ui.compare.commit(), Some(Some("warm".into())));
        assert!(!ui.compare.anchored());
    }
}

#[cfg(test)]
mod timeline_tests {
    use super::*;

    #[test]
    fn diagonal_drag_changes_gain_and_timing_without_jumping() {
        let initial = TapValue {
            gain: 0.0,
            time: 0.5,
        };
        assert_eq!(moved_tap(1, initial, [0.0, 0.0], 200.0, 32.0), initial);
        assert_eq!(
            moved_tap(1, initial, [50.0, 16.0], 200.0, 32.0),
            TapValue {
                gain: 3.0,
                time: 0.75
            }
        );
        assert_eq!(
            moved_tap(1, initial, [-500.0, -100.0], 200.0, 32.0),
            TapValue {
                gain: -6.0,
                time: 0.01
            }
        );
        assert_eq!(
            moved_tap(1, initial, [500.0, 100.0], 200.0, 32.0),
            TapValue {
                gain: 6.0,
                time: 0.99
            }
        );
    }

    #[test]
    fn fourth_tap_stretches_global_duration_without_changing_head_ratios() {
        let initial = TapValue {
            gain: 0.0,
            time: 100.0,
        };
        let moved = moved_tap(3, initial, [200.0, 0.0], 200.0, 32.0);
        assert_eq!(moved.time, 50.0);
        let old = crate::dsp::drum_seconds(initial.time, 3);
        let new = crate::dsp::drum_seconds(moved.time, 3);
        assert!((old - 0.3).abs() < 1e-6);
        assert!((new - 0.6).abs() < 1e-6);
        assert!((new * 0.25 - 0.15).abs() < 1e-6);
        assert_eq!(
            moved_tap(3, initial, [-1000.0, 0.0], 200.0, 32.0).time,
            400.0
        );
        assert_eq!(
            moved_tap(3, initial, [10000.0, 0.0], 200.0, 32.0).time,
            20.0
        );
    }

    #[test]
    fn timeline_spans_the_outer_knob_centers_and_timing_fields_join_the_header() {
        for (w, h) in [(620.0, 400.0), (900.0, 520.0), (1400.0, 800.0)] {
            let layout = Layout::new(w, h);
            let line = layout.timeline();
            let (tempo, tempo_half) = line.tempo();
            let (rhythm, rhythm_half) = line.division();
            assert!(line.left > -w / 2.0);
            assert!(line.span() > 120.0 * layout.fit);
            assert!(tempo[0] - tempo_half[0] > -w / 2.0 + 20.0 * layout.fit);
            assert_eq!(line.left, layout.drum_x(0));
            assert_eq!(line.right, layout.drum_x(6));
            let title_y = h / 2.0 - 26.0 * layout.fit;
            assert_eq!(tempo[1], title_y);
            assert_eq!(rhythm[1], title_y);
            let (os, oh) = layout.emulation(Switch::Oversampling, title_y);
            assert!(tempo[0] - tempo_half[0] > os[0] + oh[0]);
            assert!(
                layout.drum_x(6) - layout.drum_radius()
                    > layout.drum_x(5) + layout.drum_radius() * 1.3
            );
            assert!(rhythm[0] - rhythm_half[0] > tempo[0] + tempo_half[0]);
            assert!(rhythm[0] + rhythm_half[0] < w / 2.0 - 20.0 * layout.fit);
            assert!(
                line.y + line.half + 20.0 * layout.fit
                    < layout.drum_y() - layout.drum_radius() - 53.0 * layout.fit
            );
            assert!(
                line.y - line.half - 34.0 * layout.fit
                    > layout.drum_meter_y() + layout.drum_radius() * 1.3
            );
        }
    }

    #[test]
    fn a_diagonal_drag_is_one_undo_step_for_both_parameters() {
        let plugin = crate::EchoPlugin::default();
        let mut ui = EchoUi::new(plugin.shared.clone(), Arc::from([]));
        let initial = TapValue {
            gain: 0.0,
            time: 0.5,
        };
        ui.drag = Some(Drag::Tap {
            head: 1,
            start: initial,
            anchor: [0.0, 0.0],
        });
        for to in [
            TapValue {
                gain: 1.0,
                time: 0.55,
            },
            TapValue {
                gain: 3.0,
                time: 0.75,
            },
        ] {
            let from = TapValue {
                gain: plugin.shared.drum_tap_gain_db[1].load(),
                time: plugin.shared.drum_tap_positions[1].load(),
            };
            let actual = ui.write_tap(&plugin.params, 1, to);
            ui.record(Step::Tap {
                head: 1,
                from,
                to: actual,
            });
        }
        ui.apply_history(&plugin.params, Direction::Undo);
        assert!((plugin.shared.drum_tap_gain_db[1].load() - initial.gain).abs() < 1e-6);
        assert!((plugin.shared.drum_tap_positions[1].load() - initial.time).abs() < 1e-6);
        assert!(!ui.history.can_undo());
        ui.apply_history(&plugin.params, Direction::Redo);
        assert!((plugin.shared.drum_tap_gain_db[1].load() - 3.0).abs() < 1e-6);
        assert!((plugin.shared.drum_tap_positions[1].load() - 0.75).abs() < 1e-6);
    }

    #[test]
    fn last_tap_reset_is_300_ms_from_any_rhythm_and_undo_restores_all_three_values() {
        let plugin = crate::EchoPlugin::default();
        let mut ui = EchoUi::new(plugin.shared.clone(), Arc::from([]));
        let old = TapValue {
            gain: 4.0,
            time: 140.0,
        };
        for division in 0..15 {
            ui.restore_tap4(&plugin.params, old, division);
            ui.reset_tap(&plugin.params, 3);
            assert_eq!(plugin.shared.drum_tap_gain_db[3].load(), 0.0);
            assert!(
                (crate::dsp::drum_seconds(
                    plugin.shared.drum_tempo.load(),
                    plugin.shared.drum_division.load()
                ) - 0.3)
                    .abs()
                    < 1e-6
            );
        }
        ui.history = History::default();
        ui.record(Step::Tap4Reset {
            from: old,
            division: 8,
        });
        ui.apply_history(&plugin.params, Direction::Undo);
        assert_eq!(plugin.shared.drum_tap_gain_db[3].load(), 4.0);
        assert_eq!(plugin.shared.drum_tempo.load(), 140.0);
        assert_eq!(plugin.shared.drum_division.load(), 8);
        assert!(!ui.history.can_undo());
        ui.apply_history(&plugin.params, Direction::Redo);
        assert_eq!(plugin.shared.drum_tap_gain_db[3].load(), 0.0);
        assert_eq!(plugin.shared.drum_tempo.load(), 100.0);
        assert_eq!(plugin.shared.drum_division.load(), 3);
    }

    #[test]
    fn reset_restores_nominal_timing_and_gain_and_rhythm_has_all_requested_variants() {
        let plugin = crate::EchoPlugin::default();
        let mut ui = EchoUi::new(plugin.shared.clone(), Arc::from([]));
        let value = TapValue {
            gain: 4.0,
            time: 0.7,
        };
        for head in 0..3 {
            ui.write_tap(&plugin.params, head, value);
            ui.reset_tap(&plugin.params, head);
            assert_eq!(plugin.shared.drum_tap_gain_db[head].load(), 0.0);
            assert_eq!(
                plugin.shared.drum_tap_positions[head].load(),
                (head + 1) as f32 * 0.25
            );
        }
        ui.write_tap(
            &plugin.params,
            3,
            TapValue {
                gain: 4.0,
                time: 140.0,
            },
        );
        ui.reset_tap(&plugin.params, 3);
        assert_eq!(plugin.shared.drum_tap_gain_db[3].load(), 0.0);
        assert_eq!(plugin.shared.drum_tempo.load(), 100.0);
        assert_eq!(plugin.shared.drum_division.load(), 3);
        assert!(
            (crate::dsp::drum_seconds(
                plugin.shared.drum_tempo.load(),
                plugin.shared.drum_division.load()
            ) - 0.3)
                .abs()
                < 1e-6
        );
        assert_eq!(Switch::Division.positions().len(), 15);
        assert_eq!(Switch::Division.positions()[3], "1/8");
        assert_eq!(Switch::Division.positions()[8], "1/8.");
        assert_eq!(Switch::Division.positions()[13], "1/8t");
        ui.tempo_input.adopt("200".into());
        ui.commit_tempo(&plugin.params);
        assert!((plugin.shared.drum_tempo.load() - 200.0).abs() < 1e-4);
        ui.tempo_input.adopt("NaN".into());
        ui.commit_tempo(&plugin.params);
        assert!((plugin.shared.drum_tempo.load() - 200.0).abs() < 1e-4);
    }
}
