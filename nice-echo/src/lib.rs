//! Nice Echo: Tape and Drum delay models with a frost editor, exported as
//! CLAP/VST3 and as a standalone application. Tape is inspired by the Roland
//! RE-201 Space Echo; Drum is inspired by the Binson Echorec's magnetic drum
//! and four playback heads. These are independent approximations, with no
//! manufacturer affiliation or claim of measured hardware equivalence.
//! `dsp` documents Tape assumptions; `dsp/drum` is implemented in `drum.rs`
//! and documents the Drum design choices. The README links the references.
//!
//! This file is the interface to the host: the parameters a host can automate,
//! a shared view of the metering for the editor, the two plugin-API identities,
//! and the block loop that hands samples to [`dsp`]. The transport snapshots
//! these controls once a block and runs every sample in between against that
//! snapshot, so what a host can say and what the tape is doing never meet in
//! the middle of a block.
//!
//! Tape retains its existing controls and parameter IDs. Drum has separate
//! Input Control, Length of Swell, Volume Echo, Bass/Treble, Selector and head
//! enable parameters, plus an explicitly added tap timeline. Its rotary
//! head-switch position is derived from the four-bit head selection, so custom
//! combinations are represented without inventing a physical switch detent.
#![deny(unsafe_code)]

mod dsp;
mod editor;
#[cfg(feature = "standalone")]
pub mod settings;
#[cfg(feature = "standalone")]
pub mod standalone;
mod ui;

use crossbeam::atomic::AtomicCell;
use editor::EchoEditor;
use nice_common::meter::block_stats;
use nice_common::true_peak::TruePeak;
use nice_plug::editor::dpi::LogicalSize;
use std::num::NonZeroU32;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
};

#[cfg(feature = "standalone")]
pub use nice_common::devices;
use std::sync::Mutex;

/// Set once by the standalone binary before the plugin is built, and read on
/// every side of the boundary ever after. nice-plug's parameters have no
/// public setter — only a host's `GuiContext` may write one — so without a
/// host the shared cells below are the parameters' truth, and the places that
/// would otherwise defer to a host ask this flag instead. Same arrangement as
/// nice-wah, nice-nam, nice-tuner and nice-pi-face: one codebase, and only
/// the question "who owns the numbers" changes.
pub static STANDALONE_MODE: AtomicBool = AtomicBool::new(false);

const MIN_SIZE: LogicalSize<f32> = LogicalSize::new(620.0, 288.0);
const CLASSIC_MIN_HEIGHT: f32 = 192.0;
const DEFAULT_SIZE: LogicalSize<f32> = LogicalSize::new(900.0, 900.0 * 288.0 / 620.0);
const RESIZE_HINT: ResizeHint = ResizeHint {
    preserve_aspect_ratio: true,
    ..ResizeHint::resizable()
        .with_min_logical_size(MIN_SIZE)
        .with_aspect_ratio(620, 288)
};

fn editor_minimum(compact: bool) -> LogicalSize<f32> {
    LogicalSize::new(
        MIN_SIZE.width,
        if compact {
            CLASSIC_MIN_HEIGHT
        } else {
            MIN_SIZE.height
        },
    )
}
fn editor_hint(compact: bool) -> ResizeHint {
    if !compact {
        return RESIZE_HINT;
    }
    let min = editor_minimum(compact);
    ResizeHint {
        preserve_aspect_ratio: true,
        ..ResizeHint::resizable()
            .with_min_logical_size(min)
            .with_aspect_ratio(620, min.height as u32)
    }
}
fn editor_size(width: f32, compact: bool) -> LogicalSize<f32> {
    let min = editor_minimum(compact);
    let width = width.max(min.width);
    LogicalSize::new(width, width * min.height / min.width)
}

/// Keep the saved width while fitting the compact editor proportions.
#[cfg(feature = "standalone")]
fn restored_editor_size(width: f32, _height: f32) -> LogicalSize<f32> {
    editor_size(width, false)
}

use nice_plug::prelude::*;

/// What the audio thread publishes for the editor, and nothing more: in a
/// host the editor reads and writes the parameters themselves through the
/// host's parameter API, so only the numbers born inside `process()` need a
/// crossing. Every field is an atomic cell of a single value — the audio
/// thread must never block behind the UI, and a torn meter reading is not
/// worth a lock.
pub struct EchoSharedState {
    pub input_rms: AtomicCell<f32>,
    /// Linear *true* peak (dBTP) of the input: the crest of the waveform the
    /// DAC rebuilds between the samples, not the loudest sample. A reading
    /// above 1.0 is a finding, not an overflow.
    pub input_peak: AtomicCell<f32>,
    pub output_rms: AtomicCell<f32>,
    pub drum_level: AtomicCell<f32>,
    /// As the input peak, of what the plugin sent out.
    pub output_peak: AtomicCell<f32>,
    pub meter_updated: AtomicU64,
    /// The parameters as the two threads last saw them. In a host `process()`
    /// mirrors these from the parameters each block, so they say what the
    /// transport ran on. In standalone the mirror is skipped and these cells
    /// are the parameters' truth: nice-plug gives a parameter no public
    /// setter, so a hostless app has no other door to write through, and the
    /// view writes these cells directly.
    pub mode: AtomicCell<i32>,
    pub echo_type: AtomicCell<i32>,
    pub drum_style: AtomicCell<i32>,
    /// UI-thread sizing policy and a one-shot request to the window adapter.
    pub editor_compact: AtomicBool,
    pub editor_maximized: AtomicBool,
    pub editor_resize: AtomicCell<Option<LogicalSize<f32>>>,
    pub drum_input: AtomicCell<f32>,
    pub drum_swell: AtomicCell<f32>,
    pub drum_volume: AtomicCell<f32>,
    /// The trim between the two meters, in dB: applied to the drum's output
    /// before the metering that feeds `OUT`, so the dial says what the meter
    /// shows.
    pub drum_output_volume: AtomicCell<f32>,
    pub drum_tone: AtomicCell<f32>,
    pub drum_tempo: AtomicCell<f32>,
    pub drum_division: AtomicCell<i32>,
    pub drum_tap_gain_db: [AtomicCell<f32>; 4],
    pub drum_tap_positions: [AtomicCell<f32>; 3],
    pub drum_selector: AtomicCell<i32>,
    pub drum_heads: AtomicCell<i32>,
    pub drum_oversampling: AtomicCell<i32>,
    pub drum_input_model: AtomicCell<i32>,

    pub repeat_rate: AtomicCell<f32>,
    pub intensity: AtomicCell<f32>,
    pub echo_volume: AtomicCell<f32>,
    pub reverb_volume: AtomicCell<f32>,
    pub treble: AtomicCell<f32>,
    pub bass: AtomicCell<f32>,
    pub echo_switch: AtomicCell<i32>,
    pub output_level: AtomicCell<i32>,
    /// The block size the standalone pump last ran, frames; the settings panel
    /// shows it so a player can compare the screen with the dropdown.
    pub buffer_frames: AtomicU32,
    /// Capture frames the transport dropped because this app fell behind,
    /// copied off the transport's own counter by the audio owner.
    pub dropped: AtomicU64,
    logical_size: AtomicCell<LogicalSize<f32>>,
    scale_factor: AtomicCell<f64>,
    open: AtomicBool,
    /// The window's top-left, as the platform last reported it. Standalone
    /// only: a window inside a host belongs to the host, position included.
    #[cfg(feature = "standalone")]
    window_pos: Mutex<Option<(i32, i32)>>,
    /// A saved top-left, queued by the standalone host and applied once by the
    /// window handler through the platform API — baseview has no position
    /// concept. Only placement reads it, so it must not warn without
    /// placement.
    #[cfg(feature = "standalone")]
    #[cfg_attr(not(all(windows, feature = "unsafe")), allow(dead_code))]
    pending_geom: Mutex<Option<(i32, i32)>>,
    /// The caption's tail as the view last stated it: the kept picture's name,
    /// with the one line of news behind it while there is one — `Drum Classic 2
    /// - Saved preset Drum Classic 2`. The view states it whether or not this
    /// process owns a window, because both arrangements have a way to show it:
    /// the standalone's own title bar, and a Nice host's frame title, which the
    /// host reads off the editor's window (see `retrace::offer_title`).
    window_title: Mutex<Option<String>>,
    /// Whether the host has taken that caption and put it on the window above
    /// the editor. False until one does, so a panel hosted by somebody who does
    /// not know the arrangement prints its news itself.
    title_taken: AtomicBool,
}

impl EchoSharedState {
    fn logical_size(&self) -> LogicalSize<f32> {
        self.logical_size.load()
    }
    fn scale_factor(&self) -> f64 {
        self.scale_factor.load()
    }

    /// The DSP's reading of the cells. In standalone this is the parameter
    /// set; in a host it is last block's mirror, one audio block stale at the
    /// very worst.
    fn controls(&self) -> dsp::Controls {
        dsp::Controls {
            mode: self.mode.load(),
            echo_type: self.echo_type.load(),
            drum: dsp::DrumControls {
                style: self.drum_style.load(),
                input: self.drum_input.load(),
                swell: self.drum_swell.load(),
                volume: self.drum_volume.load(),
                tone: self.drum_tone.load(),
                tempo: self.drum_tempo.load(),
                division: self.drum_division.load(),
                tap_gain_db: std::array::from_fn(|i| self.drum_tap_gain_db[i].load()),
                tap_positions: std::array::from_fn(|i| self.drum_tap_positions[i].load()),
                selector: self.drum_selector.load(),
                heads: self.drum_heads.load(),
                oversampling: self.drum_oversampling.load(),
                input_model: self.drum_input_model.load(),
                output_volume_db: self.drum_output_volume.load(),
            },
            repeat_rate: self.repeat_rate.load(),
            intensity: self.intensity.load(),
            echo_volume: self.echo_volume.load(),
            reverb_volume: self.reverb_volume.load(),
            treble: self.treble.load(),
            bass: self.bass.load(),
            echo_switch: self.echo_switch.load(),
            output_level: self.output_level.load(),
        }
    }

    /// The other direction: publish what the host's parameters say, so the
    /// cells agree with what the transport is about to run on.
    fn publish(&self, controls: &dsp::Controls) {
        self.mode.store(controls.mode);
        self.echo_type.store(controls.echo_type);
        self.drum_style.store(controls.drum.style);
        self.drum_input.store(controls.drum.input);
        self.drum_swell.store(controls.drum.swell);
        self.drum_volume.store(controls.drum.volume);
        self.drum_tone.store(controls.drum.tone);
        self.drum_tempo.store(controls.drum.tempo);
        self.drum_division.store(controls.drum.division);
        for (cell, value) in self.drum_tap_gain_db.iter().zip(controls.drum.tap_gain_db) {
            cell.store(value);
        }
        for (cell, value) in self
            .drum_tap_positions
            .iter()
            .zip(controls.drum.tap_positions)
        {
            cell.store(value);
        }
        self.drum_selector.store(controls.drum.selector);
        self.drum_heads.store(controls.drum.heads);
        self.drum_oversampling.store(controls.drum.oversampling);
        self.drum_input_model.store(controls.drum.input_model);
        self.drum_output_volume
            .store(controls.drum.output_volume_db);

        self.repeat_rate.store(controls.repeat_rate);
        self.intensity.store(controls.intensity);
        self.echo_volume.store(controls.echo_volume);
        self.reverb_volume.store(controls.reverb_volume);
        self.treble.store(controls.treble);
        self.bass.store(controls.bass);
        self.echo_switch.store(controls.echo_switch);
        self.output_level.store(controls.output_level);
    }
}

/// A switch's position names, in the order its integers run.
type Labels = &'static [&'static str];
/// The two conversions that let a host show a switch as its positions instead
/// of as an integer: a value to its label, and a typed label back to a value.
type ValueToLabel = Arc<dyn Fn(i32) -> String + Send + Sync>;
type LabelToValue = Arc<dyn Fn(&str) -> Option<i32> + Send + Sync>;

/// A switch the host sees as a stepped integer with names on its positions.
///
/// The original's switching is physical — MODE is a twelve-way rotary, the
/// Echo switch a two-way toggle — and a host's generic UI should show that,
/// not a bare number. One helper for every such control means the labels, the
/// parsing of a typed label, and the range all come from the same list, so a
/// position cannot exist in one place and not the others.
/// A typed position name read back as the integer underneath it, against a
/// label list. `stepped()` registers this very function with the host, so a
/// test that asks "what does typing 7 mean" gets the host's answer, not a
/// second copy of the rule.
fn parse_position(labels: Labels, low: i32, text: &str) -> Option<i32> {
    let text = text.trim();
    labels
        .iter()
        .position(|label| label.eq_ignore_ascii_case(text))
        .map(|index| low + index as i32)
}

fn stepped(name: &str, low: i32, default: i32, labels: Labels) -> IntParam {
    let high = low + labels.len() as i32 - 1;
    let to_text: ValueToLabel = Arc::new(move |value| {
        labels
            .get((value - low) as usize)
            .copied()
            .unwrap_or("?")
            .to_string()
    });
    let to_value: LabelToValue = Arc::new(move |text: &str| parse_position(labels, low, text));
    IntParam::new(
        name,
        default,
        IntRange::Linear {
            min: low,
            max: high,
        },
    )
    .with_value_to_string(to_text)
    .with_string_to_value(to_value)
}

/// The tempo the drum machine is built with — and the tempo a double click
/// hands the tempo field back to. Every other dial goes to the middle of its
/// own range, but this one runs 20 to 400 BPM, so its middle is 210, which is
/// nobody's idea of a place to return to.
pub const DEFAULT_TEMPO: f32 = 100.0;

/// The Mode dial's names: the machine's own panel numbers, printed 1 to 12,
/// while the integers underneath run 0 to 11. The retained sources say which
/// heads and the spring each panel position means (the RBMA walk-through and
/// this crate's assumption A-4 record the split); the numbers here are what a
/// player reads off the machine.
const MODE_LABELS: [&str; dsp::MODES] = [
    "1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12",
];
/// The Echo/Normal toggle. NORMAL runs dry and echo together; ECHO is the
/// 100 %-echo position the RBMA walk-through describes. **A-7** records which
/// integer means which.
const DRUM_HEAD_LABELS: [&str; 16] = [
    "Off", "1", "2", "1+2", "3", "1+3", "2+3", "1+2+3", "4", "1+4", "2+4", "1+2+4", "3+4", "1+3+4",
    "2+3+4", "1+2+3+4",
];
const ECHO_SWITCH_LABELS: [&str; 2] = ["Normal", "Echo"];
/// The output-level selector, named for the machine's three output jacks.
/// The service manual states the level each jack is trimmed for;
/// [`dsp::OUTPUT_TRIM_DB`] carries the resulting steps.
const OUTPUT_LEVEL_LABELS: [&str; 3] = ["H", "M", "L"];

/// The parameters, each exactly as the host sees it. Floats for the
/// continuous controls, stepped integers for what the original builds as
/// rotary and toggle switches.
#[derive(Params)]
pub struct EchoParams {
    /// Transport model: Tape (0) or Drum (1). Existing sessions default to Tape.
    #[id = "echo_type"]
    pub echo_type: IntParam,
    #[id = "drum_input"]
    pub drum_input: FloatParam,
    #[id = "drum_swell"]
    pub drum_swell: FloatParam,
    #[id = "drum_volume"]
    pub drum_volume: FloatParam,
    #[id = "drum_tone"]
    pub drum_tone: FloatParam,
    #[id = "drum_style"]
    pub drum_style: IntParam,
    #[id = "drum_tempo"]
    pub drum_tempo: FloatParam,
    #[id = "drum_division"]
    pub drum_division: IntParam,
    #[id = "drum_gain_1"]
    pub drum_gain_1: FloatParam,
    #[id = "drum_gain_2"]
    pub drum_gain_2: FloatParam,
    #[id = "drum_gain_3"]
    pub drum_gain_3: FloatParam,
    #[id = "drum_gain_4"]
    pub drum_gain_4: FloatParam,
    #[id = "drum_position_1"]
    pub drum_position_1: FloatParam,
    #[id = "drum_position_2"]
    pub drum_position_2: FloatParam,
    #[id = "drum_position_3"]
    pub drum_position_3: FloatParam,

    #[id = "drum_selector"]
    pub drum_selector: IntParam,
    #[id = "drum_heads"]
    pub drum_heads: IntParam,
    #[id = "drum_oversampling"]
    pub drum_oversampling: IntParam,
    #[id = "drum_input_model"]
    pub drum_input_model: IntParam,

    /// The Mode dial: which heads and the spring [`dsp::mode_mask`] selects.
    /// Integer 0 is panel position "1".
    #[id = "mode"]
    pub mode: IntParam,
    /// Repeat Rate: tape speed across the A-3 range, 0 = slowest.
    #[id = "repeat_rate"]
    pub repeat_rate: FloatParam,
    /// Intensity: repeat count, crossing unity loop gain near three-quarters
    /// of its travel (A-10).
    #[id = "intensity"]
    pub intensity: FloatParam,
    /// Echo Volume: how much echo in the output.
    #[id = "echo_volume"]
    pub echo_volume: FloatParam,
    /// Reverb Volume: how much spring, working on the mode positions that
    /// have the spring in.
    #[id = "reverb_volume"]
    pub reverb_volume: FloatParam,
    /// Treble, one of the two tone knobs; centred is passthrough.
    #[id = "treble"]
    pub treble: FloatParam,
    /// Bass, the other tone knob; centred is passthrough.
    #[id = "bass"]
    pub bass: FloatParam,
    /// The Echo/Normal toggle: 0 = NORMAL, 1 = ECHO (dry gone).
    #[id = "echo_switch"]
    pub echo_switch: IntParam,
    /// The output-level selector: H, M, L, the service manual's jacks.
    #[id = "output_level"]
    pub output_level: IntParam,
    /// The drum panel's trim between its two meters: −12 to +12 dB, centred
    /// at unity. The tape machine's own output stage stays the H/M/L
    /// selector above; this sits on the drum's tail, ahead of the OUT
    /// meter's tap, so the dial says what the meter shows
    /// (see `drum::Drum::process`).
    #[id = "drum_output_volume"]
    pub drum_output_volume: FloatParam,

    /// The slot this panel last saved into or loaded from — the name the
    /// header shows. Not a parameter no host turns: it is the plugin's own
    /// state, written down beside the parameters by every DAW and the rack
    /// and brought back with the session, so a reopened panel opens knowing
    /// its own name. The standalone keeps the same name in its settings file.
    #[persist = "current_preset"]
    pub current_preset: std::sync::RwLock<Option<String>>,
}

impl Default for EchoParams {
    /// Where the controls sit on a fresh instance: the widest mode the dial
    /// has, mode "11" — all three heads and the spring, a position the RBMA
    /// walk-through lists among those where the Reverb Volume works, so the
    /// factory sound has both effects in it and both knobs audible.
    ///
    /// The Intensity default sits under A-10's unity crossover on purpose:
    /// the walk-through says the higher the Intensity, the more repeats,
    /// until the machine self-oscillates — a first listen should hear the
    /// repeats decay, and the top quarter of the knob is the howling quarter
    /// for whoever wants it. Both tone knobs centre, which this model reads
    /// as passthrough (**A-7**'s companion in `dsp`), and the Echo switch
    /// starts on NORMAL — dry and echo together — because the machine's
    /// normal playing position is not 100 % wet.
    ///
    /// The Repeat Rate default is the weakest number here and says so: the
    /// sources give the machine's tape speeds and this knob's direction of
    /// travel, never a taper (that is A-3), so 0.45 of a linear span from
    /// fastest to slowest is this model's reading of "medium", rounded to
    /// what the evidence supports.
    fn default() -> Self {
        let knob =
            |name, value| FloatParam::new(name, value, FloatRange::Linear { min: 0.0, max: 1.0 });
        Self {
            echo_type: stepped("Type", 0, 0, &["Tape", "Drum"]),
            drum_input: knob("Drum Input Control", 0.5),
            drum_swell: knob("Drum Length of Swell", 0.4),
            drum_volume: knob("Drum Volume Echo", 0.5),
            drum_tone: knob("Drum Bass/Treble", 0.5),
            drum_tempo: FloatParam::new(
                "Drum Tempo",
                DEFAULT_TEMPO,
                FloatRange::Linear {
                    min: 20.0,
                    max: 400.0,
                },
            ),
            drum_style: stepped("Drum Style", 0, 1, &["Classic", "Modern"]),
            drum_division: stepped("Drum Rhythm", 0, 3, &dsp::DRUM_DIVISION_LABELS),
            drum_gain_1: FloatParam::new(
                "Drum Tap 1 Gain",
                0.0,
                FloatRange::Linear {
                    min: -6.0,
                    max: 6.0,
                },
            ),
            drum_gain_2: FloatParam::new(
                "Drum Tap 2 Gain",
                0.0,
                FloatRange::Linear {
                    min: -6.0,
                    max: 6.0,
                },
            ),
            drum_gain_3: FloatParam::new(
                "Drum Tap 3 Gain",
                0.0,
                FloatRange::Linear {
                    min: -6.0,
                    max: 6.0,
                },
            ),
            drum_gain_4: FloatParam::new(
                "Drum Tap 4 Gain",
                0.0,
                FloatRange::Linear {
                    min: -6.0,
                    max: 6.0,
                },
            ),
            drum_position_1: FloatParam::new(
                "Drum Tap 1 Position",
                1.0 / 4.0,
                FloatRange::Linear {
                    min: 0.01,
                    max: 0.99,
                },
            ),
            drum_position_2: FloatParam::new(
                "Drum Tap 2 Position",
                2.0 / 4.0,
                FloatRange::Linear {
                    min: 0.01,
                    max: 0.99,
                },
            ),
            drum_position_3: FloatParam::new(
                "Drum Tap 3 Position",
                3.0 / 4.0,
                FloatRange::Linear {
                    min: 0.01,
                    max: 0.99,
                },
            ),

            drum_selector: stepped("Drum Selector", 0, 1, &["Echo", "Repeat", "Swell"]),
            drum_heads: stepped("Drum Switch (Heads)", 0, 15, &DRUM_HEAD_LABELS),
            drum_input_model: stepped("Drum Input Tube", 0, 1, &["Simple", "Grid-leak", "Full"]),
            drum_oversampling: stepped("Drum Oversampling", 0, 3, &["Off", "2×", "4×", "8×"]),
            mode: stepped("Mode Selector", 0, 10, &MODE_LABELS),
            repeat_rate: knob("Repeat Rate", 0.45),
            intensity: knob("Intensity", 0.4),
            echo_volume: knob("Echo Volume", 0.5),
            reverb_volume: knob("Reverb Volume", 0.3),
            treble: knob("Treble", 0.5),
            bass: knob("Bass", 0.5),
            echo_switch: stepped("Echo/Normal", 0, 0, &ECHO_SWITCH_LABELS),
            output_level: stepped("Output Level", 0, 0, &OUTPUT_LEVEL_LABELS),
            drum_output_volume: FloatParam::new(
                "Drum Output Volume",
                0.0,
                FloatRange::Linear {
                    min: -12.0,
                    max: 12.0,
                },
            ),
            current_preset: std::sync::RwLock::new(None),
        }
    }
}

impl EchoParams {
    pub(crate) fn drum_gains(&self) -> [&FloatParam; 4] {
        [
            &self.drum_gain_1,
            &self.drum_gain_2,
            &self.drum_gain_3,
            &self.drum_gain_4,
        ]
    }
    pub(crate) fn drum_positions(&self) -> [&FloatParam; 3] {
        [
            &self.drum_position_1,
            &self.drum_position_2,
            &self.drum_position_3,
        ]
    }

    /// The DSP's reading of the parameter set. Called at the top of each
    /// block: parameter reads are atomic loads, and taking the whole set at
    /// once is what lets the transport's sample loop touch no atomics at all.
    fn controls(&self) -> dsp::Controls {
        dsp::Controls {
            mode: self.mode.value(),
            echo_type: self.echo_type.value(),
            drum: dsp::DrumControls {
                style: self.drum_style.value(),
                input: self.drum_input.value(),
                swell: self.drum_swell.value(),
                volume: self.drum_volume.value(),
                tone: self.drum_tone.value(),
                tempo: self.drum_tempo.value(),
                division: self.drum_division.value(),
                tap_gain_db: [
                    self.drum_gain_1.value(),
                    self.drum_gain_2.value(),
                    self.drum_gain_3.value(),
                    self.drum_gain_4.value(),
                ],
                tap_positions: [
                    self.drum_position_1.value(),
                    self.drum_position_2.value(),
                    self.drum_position_3.value(),
                ],
                selector: self.drum_selector.value(),
                heads: self.drum_heads.value(),
                oversampling: self.drum_oversampling.value(),
                input_model: self.drum_input_model.value(),
                output_volume_db: self.drum_output_volume.value(),
            },
            repeat_rate: self.repeat_rate.value(),
            intensity: self.intensity.value(),
            echo_volume: self.echo_volume.value(),
            reverb_volume: self.reverb_volume.value(),
            treble: self.treble.value(),
            bass: self.bass.value(),
            echo_switch: self.echo_switch.value(),
            output_level: self.output_level.value(),
        }
    }
}

pub struct EchoPlugin {
    params: Arc<EchoParams>,
    shared: Arc<EchoSharedState>,
    echo: dsp::Echo,
    /// True-peak tracking of what arrives and what leaves, one estimator per
    /// channel, kept alive between blocks for the reason in [`block_stats`].
    tp_in: [TruePeak; 2],
    tp_out: [TruePeak; 2],
}

/// Seed the shared cells from the saved standalone preferences. A `None`
/// preference keeps the parameter's own default, so the settings file stays a
/// record of moves rather than a snapshot of everything; a value outside the
/// parameter's range is clamped exactly as a host's write would be, because a
/// hand-edited RON is a user error, not a license to feed the transport
/// nonsense.
#[cfg(feature = "standalone")]
pub(crate) fn seed_standalone_params(
    shared: &EchoSharedState,
    params: &EchoParams,
    prefs: &settings::EchoPreferences,
) {
    let seed = |cell: &AtomicCell<f32>, param: &FloatParam, saved: Option<f32>| {
        if let Some(value) = saved.filter(|value| value.is_finite()) {
            // The normalize round-trip is the clamp the host would have
            // applied, on whatever curve the parameter uses.
            let t = param.range().normalize(value).clamp(0.0, 1.0);
            cell.store(param.range().unnormalize(t));
        }
    };
    let seed_stepped = |cell: &AtomicCell<i32>, param: &IntParam, saved: Option<i32>| {
        if let Some(value) = saved {
            let IntRange::Linear { min, max } = param.range() else {
                return;
            };
            cell.store(value.clamp(min, max));
        }
    };
    seed_stepped(&shared.drum_style, &params.drum_style, prefs.drum_style);
    seed(&shared.drum_input, &params.drum_input, prefs.drum_input);
    seed(&shared.drum_swell, &params.drum_swell, prefs.drum_swell);
    seed(&shared.drum_volume, &params.drum_volume, prefs.drum_volume);
    seed(
        &shared.drum_output_volume,
        &params.drum_output_volume,
        prefs.drum_output_volume,
    );
    seed(&shared.drum_tone, &params.drum_tone, prefs.drum_tone);
    seed(&shared.drum_tempo, &params.drum_tempo, prefs.drum_tempo);
    seed_stepped(
        &shared.drum_division,
        &params.drum_division,
        prefs.drum_division,
    );
    for (i, param) in params.drum_gains().into_iter().enumerate() {
        seed(
            &shared.drum_tap_gain_db[i],
            param,
            prefs.drum_tap_gain_db.map(|values| values[i]),
        );
    }
    for (i, param) in params.drum_positions().into_iter().enumerate() {
        seed(
            &shared.drum_tap_positions[i],
            param,
            prefs.drum_tap_positions.map(|values| values[i]),
        );
    }
    seed_stepped(
        &shared.drum_selector,
        &params.drum_selector,
        prefs.drum_selector,
    );
    seed_stepped(&shared.drum_heads, &params.drum_heads, prefs.drum_heads);
    seed_stepped(
        &shared.drum_oversampling,
        &params.drum_oversampling,
        prefs
            .drum_oversampling
            .map(|factor| nice_common::oversample::Oversampling::from_factor(factor).index()),
    );
    seed_stepped(
        &shared.drum_input_model,
        &params.drum_input_model,
        prefs.drum_input_model,
    );
    seed_stepped(&shared.mode, &params.mode, prefs.mode);
    seed_stepped(&shared.echo_type, &params.echo_type, prefs.echo_type);
    seed(&shared.repeat_rate, &params.repeat_rate, prefs.repeat_rate);
    seed(&shared.intensity, &params.intensity, prefs.intensity);
    seed(&shared.echo_volume, &params.echo_volume, prefs.echo_volume);
    seed(
        &shared.reverb_volume,
        &params.reverb_volume,
        prefs.reverb_volume,
    );
    seed(&shared.treble, &params.treble, prefs.treble);
    seed(&shared.bass, &params.bass, prefs.bass);
    seed_stepped(&shared.echo_switch, &params.echo_switch, prefs.echo_switch);
    seed_stepped(
        &shared.output_level,
        &params.output_level,
        prefs.output_level,
    );
    // The preset's name is state rather than a control: nothing to seed in
    // the cells, only the name for the header to show.
    if let Some(name) = prefs.current_preset.clone() {
        *params
            .current_preset
            .write()
            .expect("Poisoned RwLock on write") = Some(name);
    }
}

impl Default for EchoPlugin {
    fn default() -> Self {
        let params = Arc::new(EchoParams::default());
        let shared = Arc::new(EchoSharedState {
            input_rms: AtomicCell::new(0.0),
            input_peak: AtomicCell::new(0.0),
            output_rms: AtomicCell::new(0.0),
            drum_level: AtomicCell::new(0.0),
            output_peak: AtomicCell::new(0.0),
            meter_updated: AtomicU64::new(0),
            mode: AtomicCell::new(params.mode.value()),
            echo_type: AtomicCell::new(params.echo_type.value()),
            drum_style: AtomicCell::new(params.drum_style.value()),
            editor_compact: AtomicBool::new(false),
            editor_maximized: AtomicBool::new(false),
            editor_resize: AtomicCell::new(None),
            drum_input: AtomicCell::new(params.drum_input.value()),
            drum_swell: AtomicCell::new(params.drum_swell.value()),
            drum_volume: AtomicCell::new(params.drum_volume.value()),
            drum_output_volume: AtomicCell::new(params.drum_output_volume.value()),
            drum_tone: AtomicCell::new(params.drum_tone.value()),
            drum_tempo: AtomicCell::new(params.drum_tempo.value()),
            drum_division: AtomicCell::new(params.drum_division.value()),
            drum_tap_gain_db: std::array::from_fn(|i| {
                AtomicCell::new(params.drum_gains()[i].value())
            }),
            drum_tap_positions: std::array::from_fn(|i| {
                AtomicCell::new(params.drum_positions()[i].value())
            }),
            drum_selector: AtomicCell::new(params.drum_selector.value()),
            drum_heads: AtomicCell::new(params.drum_heads.value()),
            drum_oversampling: AtomicCell::new(params.drum_oversampling.value()),
            drum_input_model: AtomicCell::new(params.drum_input_model.value()),

            repeat_rate: AtomicCell::new(params.repeat_rate.value()),
            intensity: AtomicCell::new(params.intensity.value()),
            echo_volume: AtomicCell::new(params.echo_volume.value()),
            reverb_volume: AtomicCell::new(params.reverb_volume.value()),
            treble: AtomicCell::new(params.treble.value()),
            bass: AtomicCell::new(params.bass.value()),
            echo_switch: AtomicCell::new(params.echo_switch.value()),
            output_level: AtomicCell::new(params.output_level.value()),
            buffer_frames: AtomicU32::new(0),
            dropped: AtomicU64::new(0),
            logical_size: AtomicCell::new(DEFAULT_SIZE),
            scale_factor: AtomicCell::new(1.0),
            open: AtomicBool::new(false),
            #[cfg(feature = "standalone")]
            window_pos: Mutex::new(None),
            #[cfg(feature = "standalone")]
            pending_geom: Mutex::new(None),
            window_title: Mutex::new(None),
            title_taken: AtomicBool::new(false),
        });
        // A standalone starts where the player left it; a plugin instance
        // starts at the compiled defaults and the host loads over them.
        #[cfg(feature = "standalone")]
        if STANDALONE_MODE.load(Ordering::Relaxed) {
            let (settings, warning) = settings::Settings::load();
            if let Some(warning) = warning {
                eprintln!("nice-echo: {warning}");
            }
            seed_standalone_params(&shared, &params, &settings.preferences);
        }
        // The rate arrives with `activate`; until then the transport idles at
        // a rate any record could have been made at, and it is re-armed
        // there.
        let echo = dsp::Echo::new(48_000.0, &shared.controls());
        Self {
            params,
            shared,
            echo,
            tp_in: [TruePeak::new(); 2],
            tp_out: [TruePeak::new(); 2],
        }
    }
}

impl Plugin for EchoPlugin {
    const NAME: &'static str = "Nice Echo";
    const VENDOR: &'static str = "frost developers";
    const URL: &'static str = "https://github.com/perlindgren/frost";
    const EMAIL: &'static str = "";
    const VERSION: &'static str = env!("CARGO_PKG_VERSION");

    /// Mono in, mono out, and nothing else: the box is mono — one signal
    /// through one tape loop and one spring — and so is this model. The
    /// plugin neither folds a stereo signal down nor widens a mono one;
    /// that width work belongs to the host and the rack, which is exactly
    /// why this is the only layout here.
    const AUDIO_IO_LAYOUTS: &'static [AudioIOLayout] = &[AudioIOLayout {
        main_input_channels: NonZeroU32::new(1),
        main_output_channels: NonZeroU32::new(1),
        ..AudioIOLayout::const_default()
    }];

    type Editor = EchoEditor;
    type SysExMessage = ();
    type BackgroundTask = ();

    fn params(&self) -> Arc<dyn Params> {
        self.params.clone()
    }

    fn editor(&mut self, _: AsyncExecutor<Self>) -> Option<Self::Editor> {
        Some(crate::editor::create(
            self.params.clone(),
            self.shared.clone(),
        ))
    }

    fn activate(
        &mut self,
        _: &AudioIOLayout,
        config: &BufferConfig,
        context: &mut impl ActivateContext<Self>,
    ) -> bool {
        self.echo.set_rate(config.sample_rate);
        context.set_latency_samples(32);
        true
    }

    fn reset(&mut self) {
        // Reset in place: a host may call this on its audio thread.
        // Start the transport from rest at the current parameter values.
        self.echo.reset(&self.params.controls());
        for meter in self.tp_in.iter_mut().chain(self.tp_out.iter_mut()) {
            meter.reset();
        }
    }

    fn process(
        &mut self,
        buffer: &mut Buffer,
        _aux: &mut AuxiliaryBuffers,
        _context: &mut impl ProcessContext<Self>,
    ) -> ProcessStatus {
        // A host owns the parameters, so publish them before anything reads
        // the cells. In standalone the view owns them, and mirroring here
        // would overwrite what the settings panel just wrote.
        if !STANDALONE_MODE.load(Ordering::Relaxed) {
            let controls = self.params.controls();
            self.shared.publish(&controls);
        }
        let channels = buffer.channels();
        let mut input = [[0.0f32; dsp::BLOCK]; 2];
        let mut output = [[0.0f32; dsp::BLOCK]; 2];
        let mut input_energy = 0.0f64;
        let mut output_energy = 0.0f64;
        let mut input_peak = 0.0f32;
        let mut output_peak = 0.0f32;
        let mut count = 0usize;
        for (_, block) in buffer.iter_blocks(dsp::BLOCK) {
            let n = block.samples();
            let controls = self.shared.controls();
            for (channel, scratch) in input.iter_mut().enumerate().take(channels) {
                let samples = block.get(channel).unwrap();
                scratch[..n].copy_from_slice(&samples[..n]);
            }
            let (energy, peak) = block_stats(&input, channels, n, &mut self.tp_in);
            input_energy += energy;
            input_peak = input_peak.max(peak);
            // One tape, one spring, one channel: the first channel is the
            // input. Should a host hand over a wider buffer than the mono
            // layout declares, the echo still rides channel 0 alone and
            // leaves the other lanes silent — the plugin never folds
            // channels together; width is the host's work, not the
            // echo's.
            self.echo
                .process_mono(&controls, &input[0][..n], &mut output[0][..n]);
            let (energy, peak) = block_stats(&output, channels, n, &mut self.tp_out);
            output_energy += energy;
            output_peak = output_peak.max(peak);
            count += n;
            for (channel, out) in block.into_iter().enumerate().take(channels) {
                out.copy_from_slice(&output[channel][..n]);
            }
        }
        self.shared.drum_level.store(self.echo.drum_level());
        if count > 0 {
            // The metering is the same pass the transport just ran: energy
            // accumulated as f64 so a long block at low level still reports a
            // truth, published only when the block loop has actually seen
            // samples, so a zero-length call leaves the last truth standing.
            self.shared
                .input_rms
                .store((input_energy / count as f64).sqrt() as f32);
            self.shared
                .output_rms
                .store((output_energy / count as f64).sqrt() as f32);
            self.shared.input_peak.store(input_peak);
            self.shared.output_peak.store(output_peak);
            self.shared.meter_updated.store(now_ms(), Ordering::Relaxed);
        }
        ProcessStatus::Normal
    }
}

impl ClapPlugin for EchoPlugin {
    const CLAP_ID: &'static str = "com.frost.nice-echo";
    const CLAP_DESCRIPTION: Option<&'static str> = Some(
        "Tape and magnetic-drum echoes inspired by the Roland RE-201 and Binson Echorec; independent and unaffiliated",
    );
    const CLAP_MANUAL_URL: Option<&'static str> =
        Some("https://github.com/perlindgren/frost/blob/main/docs/plugin-inspiration.md");
    const CLAP_SUPPORT_URL: Option<&'static str> = None;
    const CLAP_FEATURES: &'static [ClapFeature] = &[
        ClapFeature::AudioEffect,
        ClapFeature::Delay,
        ClapFeature::Reverb,
    ];
}

impl Vst3Plugin for EchoPlugin {
    /// Sixteen bytes, exactly, and different from every other member's: two
    /// plugins claiming one class id is a host that loads the wrong one.
    const VST3_CLASS_ID: [u8; 16] = *b"FrostNiceEcho001";
    const VST3_SUBCATEGORIES: &'static [Vst3SubCategory] = &[
        Vst3SubCategory::Fx,
        Vst3SubCategory::Delay,
        Vst3SubCategory::Reverb,
    ];
}

// The two plugin entry points, unconditional: the same `cdylib` answers for
// both formats, and `standalone` is a separate concern that brings the device
// transport with it — ASIO through azo on Windows, cpal's hosts and JACK
// elsewhere. A plain comment rather than a doc comment:
// rustdoc has nothing to attach here, and these macros do not carry docs
// through.
nice_export_clap!(EchoPlugin);
nice_export_vst3!(EchoPlugin);

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn echo_type_is_automatable_and_published_without_changing_legacy_defaults() {
        let plugin = EchoPlugin::default();
        assert_eq!(plugin.params.echo_type.value(), 0);
        assert_eq!(plugin.params.echo_type.to_string(), "Tape");
        assert_eq!(
            plugin.params.echo_type.string_to_normalized_value("Drum"),
            Some(1.0)
        );
        let controls = dsp::Controls {
            echo_type: 1,
            ..Default::default()
        };
        plugin.shared.publish(&controls);
        assert_eq!(plugin.shared.controls(), controls);
    }

    #[test]
    fn the_host_sees_exactly_the_parameters_we_promised() {
        // The parameter ids are the wire format of every automation a host
        // will ever write; renaming one silently orphans a session. This
        // crate has not shipped yet, which is why a wrong id could still be
        // changed for free — after the first release, dropping or renaming an
        // id is a migration, and this test is what makes that loud.
        let plugin = EchoPlugin::default();
        let map = plugin.params().param_map();
        let mut ids: Vec<&str> = map.iter().map(|(id, _, _)| id.as_str()).collect();
        ids.sort_unstable();
        assert_eq!(
            ids,
            [
                "bass",
                "drum_division",
                "drum_gain_1",
                "drum_gain_2",
                "drum_gain_3",
                "drum_gain_4",
                "drum_heads",
                "drum_input",
                "drum_input_model",
                "drum_output_volume",
                "drum_oversampling",
                "drum_position_1",
                "drum_position_2",
                "drum_position_3",
                "drum_selector",
                "drum_style",
                "drum_swell",
                "drum_tempo",
                "drum_tone",
                "drum_volume",
                "echo_switch",
                "echo_type",
                "echo_volume",
                "intensity",
                "mode",
                "output_level",
                "repeat_rate",
                "reverb_volume",
                "treble"
            ]
        );
    }

    #[test]
    fn every_switch_offers_the_positions_it_claims_to() {
        // The label lists are what the editor draws and what a host parses a
        // typed value against. A range one narrower than the labels would let
        // a position exist on screen and nowhere in the parameter.
        let params = EchoParams::default();
        let positions = |param: &IntParam| {
            let IntRange::Linear { min, max } = param.range() else {
                panic!("switches are linear integer ranges");
            };
            (max - min + 1) as usize
        };
        assert_eq!(positions(&params.mode), dsp::MODES);
        assert_eq!(positions(&params.echo_switch), ECHO_SWITCH_LABELS.len());
        assert_eq!(positions(&params.output_level), OUTPUT_LEVEL_LABELS.len());
        // And each default is a position the labels actually have.
        for (param, labels) in [
            (&params.mode, &MODE_LABELS[..]),
            (&params.echo_switch, &ECHO_SWITCH_LABELS[..]),
            (&params.output_level, &OUTPUT_LEVEL_LABELS[..]),
        ] {
            let IntRange::Linear { min, max } = param.range() else {
                unreachable!()
            };
            let value = param.value();
            assert!(
                (min..=max).contains(&value),
                "{} defaults outside its range",
                param.name()
            );
            assert!(!labels[(value - min) as usize].is_empty());
        }
    }

    #[test]
    fn the_mode_dial_shows_the_panels_numbers() {
        // The dial prints 1 to 12; the integers run 0 to 11. A host showing
        // "0" or a user typing "13" would be the model arguing with the
        // machine, so the labels carry the panel's numbering and this test
        // pins the off-by-one that connects them.
        let params = EchoParams::default();
        let IntRange::Linear { min, max } = params.mode.range() else {
            unreachable!()
        };
        assert_eq!((min, max), (0, dsp::MODES as i32 - 1));
        for value in min..=max {
            assert_eq!(
                MODE_LABELS[value as usize].parse::<i32>().unwrap(),
                value + 1,
                "panel number must be integer plus one"
            );
        }
        // A typed panel number comes back as the integer underneath it,
        // through the same parse the registered conversion uses.
        let to_value = parse_position(&MODE_LABELS, 0, "7").expect("a panel number parses");
        assert_eq!(to_value, 6);
        assert_eq!(parse_position(&MODE_LABELS, 0, "13"), None);
    }

    #[test]
    fn a_switch_shows_the_name_of_the_position_it_is_on() {
        // Hosts print a parameter's Display and let a user type a value back
        // in, so the names on the switches are part of what a host sees.
        let params = EchoParams::default();
        assert_eq!(format!("{}", params.mode), "11");
        assert_eq!(format!("{}", params.echo_switch), "Normal");
        assert_eq!(format!("{}", params.output_level), "H");
        // Names are unique within a control, or a typed value would be a
        // coin toss between two positions.
        for labels in [
            &MODE_LABELS[..],
            &ECHO_SWITCH_LABELS[..],
            &OUTPUT_LEVEL_LABELS[..],
        ] {
            for (i, a) in labels.iter().enumerate() {
                for b in labels[i + 1..].iter() {
                    assert_ne!(a.to_lowercase(), b.to_lowercase(), "{a} vs {b}");
                }
            }
        }
    }

    #[test]
    fn the_defaults_are_a_configuration_the_sources_describe() {
        // Mode "11": all three heads and the spring — the table's widest
        // combination, and one of the positions the RBMA walk-through says
        // the Reverb Volume works on, so both effects and both their knobs
        // are live on a fresh instance.
        let params = EchoParams::default();
        let controls = params.controls();
        assert_eq!(controls.mode, 10);
        assert_eq!(format!("{}", params.mode), "11");
        assert_eq!(dsp::mode_mask(controls.mode), 0b1111);
        // Intensity sits under A-10's unity crossover: the factory sound
        // decays, and the howling quarter stays for whoever reaches for it.
        assert!(
            dsp::feedback_gain(controls.intensity) < 1.0,
            "factory Intensity must not self-oscillate"
        );
        // Both tone knobs centre — passthrough — and the Echo switch starts
        // on NORMAL, dry and echo together (A-7).
        assert_eq!(params.treble.value(), params.bass.value());
        assert_eq!(controls.treble, 0.5);
        assert_eq!(controls.bass, 0.5);
        assert_eq!(controls.echo_switch, 0);
        // The output selector starts on H, the service manual's hottest jack.
        assert_eq!(controls.output_level, 0);
        // The whole set is what `dsp` itself calls the resting place; if
        // these two ever drift, the plugin and the model disagree about the
        // factory sound and neither says so.
        assert_eq!(controls.mode, dsp::Controls::default().mode);
        assert_eq!(controls.repeat_rate, dsp::Controls::default().repeat_rate);
        assert_eq!(controls.intensity, dsp::Controls::default().intensity);
    }

    #[test]
    fn publishing_leaves_the_cells_saying_what_the_transport_runs_on() {
        // The host half of the deal: `process()` publishes the parameters
        // before reading the cells, so the DSP and the editor answer to one
        // set of numbers even while a host automates them mid-block.
        let plugin = EchoPlugin::default();
        let mut controls = plugin.params.controls();
        controls.mode = 3;
        controls.intensity = 0.9;
        controls.output_level = 2;
        plugin.shared.publish(&controls);
        let read = plugin.shared.controls();
        assert_eq!(read.mode, 3);
        assert_eq!(read.intensity, 0.9);
        assert_eq!(read.output_level, 2);
    }

    #[cfg(feature = "standalone")]
    #[test]
    fn saved_moves_seed_the_cells_and_silence_keeps_the_defaults() {
        let plugin = EchoPlugin::default();
        let defaults = plugin.shared.controls();
        seed_standalone_params(
            &plugin.shared,
            &plugin.params,
            &settings::EchoPreferences {
                mode: Some(4),
                repeat_rate: Some(0.8),
                intensity: Some(0.9),
                echo_switch: Some(1),
                ..Default::default()
            },
        );
        let seeded = plugin.shared.controls();
        // Tolerance, not identity: seeding walks the parameter's own
        // normalize/unnormalize round-trip, and a value need not come back
        // from it bit for bit.
        let close = |a: f32, b: f32| (a - b).abs() <= 0.01f32.max(a.abs() * 1e-3);
        assert!(close(seeded.repeat_rate, 0.8));
        assert!(close(seeded.intensity, 0.9));
        assert_eq!(seeded.mode, 4);
        assert_eq!(seeded.echo_switch, 1);
        // A control never moved keeps the parameter's own default: the file
        // records moves, it does not restate the plugin.
        assert_eq!(seeded.bass, defaults.bass);
        assert_eq!(seeded.output_level, defaults.output_level);
        // A hand-edited file cannot push a parameter off its range; the clamp
        // is the one a host's write would have applied.
        seed_standalone_params(
            &plugin.shared,
            &plugin.params,
            &settings::EchoPreferences {
                repeat_rate: Some(4.0),
                mode: Some(19),
                output_level: Some(7),
                ..Default::default()
            },
        );
        assert_eq!(plugin.shared.repeat_rate.load(), 1.0);
        // Position 20 of a twelve-position dial does not exist; the clamp
        // keeps it on the control's range, and the mask it lands on is one
        // the mode table actually has.
        assert_eq!(plugin.shared.mode.load(), dsp::MODES as i32 - 1);
        assert_eq!(plugin.shared.output_level.load(), 2);
    }

    #[test]
    fn classic_and_modern_editor_sizes_match_their_resize_hints() {
        for compact in [false, true] {
            let hint = editor_hint(compact);
            let expected_height = if compact { 192.0 } else { 288.0 };
            for width in [500.0, 620.0, 900.0, 1240.0] {
                let size = editor_size(width, compact);
                assert!(size.width >= 620.0);
                assert!((size.height / size.width - expected_height / 620.0).abs() < 1e-6);
                assert_eq!(hint.aspect_ratio_height, expected_height as u32);
            }
        }
    }

    #[cfg(feature = "standalone")]
    #[test]
    fn restored_geometry_preserves_width_and_compact_aspect_ratio() {
        for (width, height) in [
            (900.0, 520.0),
            (1100.0, 600.0),
            (620.0, 400.0),
            (500.0, 200.0),
        ] {
            let size = restored_editor_size(width, height);
            assert_eq!(size.width, width.max(620.0));
            assert!((size.height / size.width - 288.0 / 620.0).abs() < 1e-6);
        }
        const { assert!(RESIZE_HINT.preserve_aspect_ratio) };
    }

    #[cfg(feature = "standalone")]
    #[test]
    fn saved_timeline_clamps_all_controls_and_ignores_nonfinite_values() {
        let plugin = EchoPlugin::default();
        seed_standalone_params(
            &plugin.shared,
            &plugin.params,
            &settings::EchoPreferences {
                drum_tempo: Some(900.0),
                drum_division: Some(99),
                drum_tap_gain_db: Some([-20.0, 20.0, f32::NAN, 2.5]),
                drum_tap_positions: Some([-1.0, 2.0, 0.6]),
                ..Default::default()
            },
        );
        let controls = plugin.shared.controls();
        assert_eq!(controls.drum.tempo, 400.0);
        assert_eq!(controls.drum.division, 14);
        assert_eq!(controls.drum.tap_gain_db, [-6.0, 6.0, 0.0, 2.5]);
        for (actual, expected) in controls
            .drum
            .tap_positions
            .into_iter()
            .zip([0.01, 0.99, 0.6])
        {
            assert!((actual - expected).abs() < 1e-6);
        }
        seed_standalone_params(
            &plugin.shared,
            &plugin.params,
            &settings::EchoPreferences {
                drum_tempo: Some(f32::INFINITY),
                ..Default::default()
            },
        );
        assert_eq!(plugin.shared.drum_tempo.load(), 400.0);
    }

    /// The shape that once crashed a sibling's metering inside a real host:
    /// a full block of stereo, where `channels` is two and `n` is the whole
    /// block. An inlined version sliced the channel dimension by the sample
    /// count and panicked on the first block a CLAP host ever sent.
    #[test]
    fn metering_counts_channels_and_samples_in_the_right_order() {
        let mut scratch = [[0.0f32; dsp::BLOCK]; 2];
        for sample in scratch[0].iter_mut() {
            *sample = -0.5;
        }
        for sample in scratch[1].iter_mut() {
            *sample = 0.25;
        }
        // The first block lands on a history of silence, which is an abrupt
        // onset as far as the interpolator is concerned; the second identical
        // block is the steady state the meter settles to, and that is the
        // reading pinned here: the crest of the signal, which for a constant
        // is the constant, and never the overshoot of its own edge.
        let mut tp = [TruePeak::new(); 2];
        block_stats(&scratch, 2, dsp::BLOCK, &mut tp);
        let (energy, peak) = block_stats(&scratch, 2, dsp::BLOCK, &mut tp);
        assert!((energy - (dsp::BLOCK as f64 * (0.25 + 0.0625))).abs() < 1e-9);
        assert_eq!(peak, 0.5);
        // A partial tail block reads only its first `n` samples; whatever the
        // previous block left behind in the scratch is not this block's
        // business.
        scratch[0][0] = 1.0;
        let (energy, peak) = block_stats(&scratch, 1, 0, &mut tp);
        assert_eq!((energy, peak), (0.0, 0.0));
    }

    /// The whole reason the estimators outlive a block: the crest of a
    /// two-sample hump lands a few samples *after* the samples that cause it,
    /// so when those samples are the last two of a block the crest belongs to
    /// the next one. A meter that forgot its history at every block boundary
    /// would read that next block as silence and cap the hump at its loudest
    /// sample — which is exactly the number the interpolator exists to exceed.
    #[test]
    fn a_crest_between_two_blocks_is_still_found() {
        let mut hump = [[0.0f32; dsp::BLOCK]; 2];
        hump[0][dsp::BLOCK - 2] = 0.9;
        hump[0][dsp::BLOCK - 1] = 0.9;
        let silence = [[0.0f32; dsp::BLOCK]; 2];

        let mut tp = [TruePeak::new(); 2];
        let (_, first) = block_stats(&hump, 1, dsp::BLOCK, &mut tp);
        let (_, second) = block_stats(&silence, 1, dsp::BLOCK, &mut tp);

        assert_eq!(first, 0.9, "the block holding the samples reads them");
        assert!(
            second > 0.95,
            "the next block holds no loud sample at all, yet carries the \
             inter-sample crest of the hump: {second}"
        );

        // Where the boundary fell changes nothing: the same hump with the
        // boundary elsewhere reads the same crest.
        let mut whole = [[0.0f32; dsp::BLOCK]; 2];
        whole[0][32] = 0.9;
        whole[0][33] = 0.9;
        let mut tp2 = [TruePeak::new(); 2];
        let (_, alone) = block_stats(&whole, 1, dsp::BLOCK, &mut tp2);
        assert!(
            (alone - second).abs() < 1e-6,
            "same crest, boundary in a different place: {second} vs {alone}"
        );
    }
}
