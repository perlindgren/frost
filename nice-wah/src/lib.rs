//! Nice Wah: an envelope-sensing wah pedal as a CLAP/VST3 plugin, with a
//! frost editor. The DSP lives in [`dsp`]; this file is the interface to the
//! host — parameters the host can automate, a shared view of the metering
//! for the editor, and the two plugin-API identities.
#![deny(unsafe_code)]

mod dsp;
mod editor;
#[cfg(feature = "standalone")]
pub mod settings;
#[cfg(feature = "standalone")]
pub mod standalone;
mod ui;

use crossbeam::atomic::AtomicCell;
use editor::WahEditor;
use nice_common::meter::block_stats;
use nice_common::meter::feed::MeterCells;
use nice_common::true_peak::TruePeak;
use nice_plug::editor::dpi::LogicalSize;
use rtrb::{Consumer, Producer, RingBuffer};
use std::num::NonZeroU32;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
};

#[cfg(feature = "standalone")]
pub use nice_common::devices;

/// Set once by the standalone binary before the plugin is built, and read on
/// every side of the boundary ever after. nice-plug's `FloatParam` has no
/// public setter — only a host's `GuiContext` may write one — so without a
/// host the shared cells below are the parameters' truth, and the places
/// that would otherwise defer to a host ask this flag instead. Like
/// nice-tuner and nice-nam, the plugin code itself is one codebase; only the
/// question "who owns the numbers" changes.
pub static STANDALONE_MODE: AtomicBool = AtomicBool::new(false);

/// The editor's proportions in one place, as every nice panel keeps them:
/// the design canvas named in [`ui`], its minimum, and the ratio the window
/// is locked to. The wah locks because its rows are a stack, not a scatter:
/// the foot's meter law, the trim between the rails, the spectrum strip, the
/// treadle, the five dials and the two readout lines stand on ten pixels of
/// air each, and only a fixed height per width keeps every one of those tens
/// at every window size. Free resizing here means a row somewhere eats its
/// neighbour.
const MIN_SIZE: LogicalSize<f32> = LogicalSize::new(560.0, 560.0 * ui::DESIGN_H / ui::DESIGN_W);
const DEFAULT_SIZE: LogicalSize<f32> = LogicalSize::new(ui::DESIGN_W, ui::DESIGN_H);
const RESIZE_HINT: ResizeHint = ResizeHint {
    preserve_aspect_ratio: true,
    ..ResizeHint::resizable()
        .with_min_logical_size(MIN_SIZE)
        .with_aspect_ratio(ui::DESIGN_W as u32, ui::DESIGN_H as u32)
};

/// Samples in each analyser ring: the longest window the view's switch
/// reaches (nice-eq's `32k`, which the strip's `WINDOW` shares), so the
/// picture always reads a whole fresh window at any length it asks for and
/// a stalled editor costs it a paused view rather than a growing pile of
/// memory.
const RING_CAPACITY: usize = 1 << 15;

use nice_plug::prelude::*;

/// A switch's position names, in the order its integers run.
type Labels = &'static [&'static str];
/// The two conversions that let a host show a switch as its positions instead
/// of as an integer: a value to its label, and a typed label back to a value.
type ValueToLabel = Arc<dyn Fn(i32) -> String + Send + Sync>;
type LabelToValue = Arc<dyn Fn(&str) -> Option<i32> + Send + Sync>;

/// A stepped parameter, as a switch on the machine is: a handful of named
/// positions, not a number. The labels are what the editor draws and what a
/// host parses a typed value against, so the range and the names come from
/// the same list and a position cannot exist in one place and not the
/// other. nice-eq's builder, word for word, because a switch is a switch.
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

/// The strip's positions: how much analysing the picture may ask for (`Off`
/// is not a picture drawn in black, it is the absence of work); which curves
/// the picture carries — the eight states of the three tick boxes, so the
/// host's automation lane spells what the boxes tick (the other three lists
/// are nice-eq's, unchanged: the strip is the same picture, and a player who
/// knows one knows both); how the columns become ink; and the transform
/// lengths by their size in samples.
const SCOPE_LABELS: Labels = &["Off", "Top", "All"];
const SOURCE_LABELS: Labels = &nice_common::spectrum::Taps::LABELS;
const STYLE_LABELS: Labels = &["Bars", "Line"];
const SIZE_LABELS: Labels = &["1k", "2k", "4k", "8k", "16k", "32k"];
/// Which box the sweep rides in, and how finely to compute it. The circuit
/// names are the four [`dsp::Circuit`]s' own labels, spelled in parameter
/// order; the ratios are the oversampling table's, read as samples per
/// hertz so `1×` says what `Off` means in a switch the player can hear.
const CIRCUIT_LABELS: Labels = &["VINTAGE", "MODERN", "HOTWIRE", "PHASEL"];
const OVER_LABELS: Labels = &["1×", "2×", "4×", "8×"];

/// What the audio thread publishes for the editor, and nothing more: in a
/// host the editor reads and writes the parameters themselves through the
/// host's parameter API, so only the numbers born inside `process()` need a
/// crossing. Every field is an atomic cell of a single value — the audio
/// thread must never block behind the UI, and a torn meter reading is not
/// worth a lock.
/// Global MIDI CC mapping for the wah treadle, stored separately from patches
/// so a physical expression pedal only needs to be calibrated once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "standalone", derive(serde::Serialize, serde::Deserialize))]
pub struct MidiCcMapping {
    pub channel: u8,
    pub cc: u8,
    pub heel: u8,
    pub toe: u8,
}

impl MidiCcMapping {
    /// Map a 7-bit CC value (`0..=127`) onto the normalized treadle position
    /// `0.0..=1.0`, clamping outside `heel..=toe` and supporting inverted
    /// pedals where `heel > toe`.
    pub fn normalize(self, value: u8) -> f32 {
        let heel = f32::from(self.heel);
        let toe = f32::from(self.toe);
        let span = toe - heel;
        if span.abs() < f32::EPSILON {
            return 0.0;
        }
        ((f32::from(value) - heel) / span).clamp(0.0, 1.0)
    }

    fn config_path() -> Option<std::path::PathBuf> {
        #[cfg(target_os = "windows")]
        let base = std::env::var_os("APPDATA").map(std::path::PathBuf::from)?;
        #[cfg(not(target_os = "windows"))]
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(std::path::PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".config"))
            })?;
        Some(base.join("nice-wah").join("midi-mapping.txt"))
    }

    /// Load the global MIDI CC mapping shared across standalone and plugin builds.
    pub fn load_global() -> Option<Self> {
        let path = Self::config_path()?;
        let text = std::fs::read_to_string(path).ok()?;
        let mut parts = text.split_whitespace();
        Some(Self {
            channel: parts.next()?.parse().ok()?,
            cc: parts.next()?.parse().ok()?,
            heel: parts.next()?.parse().ok()?,
            toe: parts.next()?.parse().ok()?,
        })
    }

    /// Save (or clear) the global MIDI CC mapping shared across standalone and plugin builds.
    pub fn save_global(mapping: Option<Self>) {
        let Some(path) = Self::config_path() else {
            return;
        };
        match mapping {
            Some(m) => {
                if let Some(parent) = path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                let _ = std::fs::write(
                    path,
                    format!("{} {} {} {}\n", m.channel, m.cc, m.heel, m.toe),
                );
            }
            None => {
                let _ = std::fs::remove_file(path);
            }
        }
    }
}

pub struct WahSharedState {
    /// The four meter readings and the stamp of the last publish, on the
    /// crossing every plugin panel shares (`nice_common::meter::feed`).
    pub meters: MeterCells,
    /// The effective sweep position — the pedal plus the envelope — that
    /// the filter actually ran at. The panel draws it as the treadle's
    /// fill against the raw pedal's tick: the follower's own level needs
    /// no meter, because that gap is the follower, where it acts.
    pub effective: AtomicCell<f32>,
    /// The frequency the corner actually sits at, hertz: the number the
    /// editor prints, computed by the thread that knows the sample rate.
    pub corner_hz: AtomicCell<f32>,
    /// The seven parameters as the two threads last saw them. In a host
    /// `process()` mirrors these from the parameters each block, so they say
    /// what the filter actually ran on. In standalone the mirror is skipped
    /// and these cells are the parameters' truth: nice-plug gives a
    /// parameter no public setter, so a hostless app has no other door to
    /// write through, and the view writes these cells directly.
    pub position: AtomicCell<f32>,
    pub env_amount: AtomicCell<f32>,
    pub heel_hz: AtomicCell<f32>,
    pub toe_hz: AtomicCell<f32>,
    pub resonance: AtomicCell<f32>,
    pub taper: AtomicCell<f32>,
    pub out_db: AtomicCell<f32>,
    /// The four switches of the spectrum strip, as the host's integers:
    /// the scope of the picture, the end of the box it reads, how it is
    /// drawn, and how long a window it measures. In a host `process()`
    /// mirrors these from the parameters each block like every other
    /// control; in standalone the view writes them and they are the truth.
    /// The audio thread acts on two of them — `Off` and the source write
    /// no ring at all — which is why they cross here at all.
    pub scope: AtomicCell<i32>,
    pub source: AtomicCell<i32>,
    pub style: AtomicCell<i32>,
    pub size: AtomicCell<i32>,
    /// Which circuit the pedal is and how finely to compute it, as the
    /// host's integers. Unlike the strip's switches these reach the audio
    /// thread through [`WahSharedState::controls`], because the filter is
    /// exactly the thing they change.
    pub circuit: AtomicCell<i32>,
    pub oversampling: AtomicCell<i32>,
    /// Which voice the pedal-type field wears: the last one the player
    /// picked, kept while the dials move off it, and the set of numbers
    /// a double-clicked dial goes home to. Not a parameter — no host can
    /// move it, the audio thread never reads it — the panel's choice,
    /// crossing here so the settings seed and the editor share one cell.
    pub voice: AtomicCell<i32>,
    /// Global MIDI CC mapping (`channel`, `cc`, `heel`, `toe`) for the treadle.
    pub midi_mapping: AtomicCell<Option<MidiCcMapping>>,
    /// Most recent MIDI CC message `(channel, cc, value)` seen by `process()`,
    /// used by the treadle learn panel to capture heel and toe endpoints.
    pub last_midi_cc: AtomicCell<Option<(u8, u8, u8)>>,
    /// The rate `activate()` reported. The analyser lives on the UI thread
    /// and bin numbers are only hertz relative to this, so it has to cross.
    pub sample_rate: AtomicCell<f32>,
    /// Feed samples handed to the editor, and blocks the ring refused
    /// because the editor had not drained for a whole window. Counters never
    /// reset during an instance's life: a paused picture should be traceable
    /// to the moment it paused.
    pub feed_samples: AtomicU64,
    pub dropped_samples: AtomicU64,
    /// The analyser rings' consumer halves, parked here while no editor is
    /// open. `WahUi` borrows them on open and returns them on close — main
    /// thread only; the audio thread only ever holds the producers.
    feed: Mutex<Option<(Consumer<f32>, Consumer<f32>)>>,
    /// The block size the standalone pump last ran, frames; the settings
    /// panel shows it so a player can compare the screen with the dropdown.
    pub buffer_frames: AtomicU32,
    /// Capture frames the transport dropped because this app fell behind,
    /// copied off the transport's own counter by the audio owner.
    pub dropped: AtomicU64,
    logical_size: AtomicCell<LogicalSize<f32>>,
    scale_factor: AtomicCell<f64>,
    open: AtomicBool,
    /// Whether the window's native chrome currently owns it as a maximized
    /// rectangle. The aspect lock holds for normal windows and lifts for a
    /// maximized one, because maximizing owns the outer rectangle outright —
    /// the law every aspect-locked panel in the family keeps.
    maximized: AtomicBool,
    /// The caption the view leaves for the window layer each frame: the kept
    /// preset name and this frame's news. The standalone renames its own
    /// window from it; a host of this family takes the same words for the
    /// frame above the editor.
    window_title: Mutex<Option<String>>,
    /// Whether a host said it took the caption. The panel keeps its own
    /// amber news line off the glass when it did — the words are already
    /// above the editor, drawn twice is drawn wrong.
    title_taken: AtomicBool,
    /// The window's top-left, as the platform last reported it. Standalone
    /// only: a window inside a host belongs to the host, position included.
    #[cfg(feature = "standalone")]
    window_pos: Mutex<Option<(i32, i32)>>,
    /// A saved top-left, queued by the standalone host and applied once by
    /// the window handler through the platform API — baseview has no
    /// position concept. Only placement reads it, so it must not warn
    /// without placement.
    #[cfg(feature = "standalone")]
    #[cfg_attr(not(all(windows, feature = "unsafe")), allow(dead_code))]
    pending_geom: Mutex<Option<(i32, i32)>>,
}
impl WahSharedState {
    fn logical_size(&self) -> LogicalSize<f32> {
        self.logical_size.load()
    }
    fn scale_factor(&self) -> f64 {
        self.scale_factor.load()
    }

    /// The DSP's reading of the cells. In standalone this is the parameter
    /// set; in a host it is last block's mirror, one audio block stale at
    /// the very worst.
    fn controls(&self) -> dsp::Controls {
        dsp::Controls {
            position: self.position.load(),
            env_amount: self.env_amount.load(),
            heel_hz: self.heel_hz.load(),
            toe_hz: self.toe_hz.load(),
            q: self.resonance.load(),
            taper: self.taper.load(),
            gain_db: self.out_db.load(),
            circuit: dsp::Circuit::from_index(self.circuit.load()),
            oversampling: nice_common::oversample::Oversampling::from_index(
                self.oversampling.load(),
            ),
        }
    }

    /// The other direction: publish what the host's parameters say, so the
    /// cells agree with what the filter is about to run on.
    fn publish(&self, controls: &dsp::Controls) {
        self.position.store(controls.position);
        self.env_amount.store(controls.env_amount);
        self.heel_hz.store(controls.heel_hz);
        self.toe_hz.store(controls.toe_hz);
        self.resonance.store(controls.q);
        self.taper.store(controls.taper);
        self.out_db.store(controls.gain_db);
        self.circuit.store(controls.circuit.index());
        self.oversampling.store(controls.oversampling.index());
    }

    /// The strip's switches as the enums the drawing and the copy policy
    /// want them: the same four integers `publish_view` leaves behind.
    fn view(&self) -> View {
        View {
            scope: nice_common::spectrum::Scope::from_param(self.scope.load()),
            source: nice_common::spectrum::Taps::from_param(self.source.load()),
            style: nice_common::spectrum::Style::from_param(self.style.load()),
            size: nice_common::spectrum::FftSize::from_param(self.size.load()),
        }
    }

    /// The other direction, for the four switches: publish what the host's
    /// parameters say, so the cells agree with what the strip is about to
    /// draw and the copy policy is about to run on.
    fn publish_view(&self, view: &View) {
        self.scope.store(view.scope.to_param());
        self.source.store(view.source.to_param());
        self.style.store(view.style.to_param());
        self.size.store(view.size.to_param());
    }

    /// Main thread (editor opening): take the analyser feed, if parked.
    pub fn take_feed(&self) -> Option<(Consumer<f32>, Consumer<f32>)> {
        self.feed
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }

    /// Main thread (editor closing): park the feed for the next session.
    pub fn put_feed(&self, feed: (Consumer<f32>, Consumer<f32>)) {
        *self
            .feed
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(feed);
    }
}

/// The spectrum strip's four settings, as one value that can be read and
/// published in a single breath — nice-eq's `View`, at four switches
/// instead of five, because a pedal has no band ladder to pick. The
/// envelope's source keeps the word `tap` for itself, so this panel's copy
/// of the analyser's end-of-box switch is the strip's `source`: three tick
/// boxes' worth of answers, one per curve the picture can carry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct View {
    pub scope: nice_common::spectrum::Scope,
    pub source: nice_common::spectrum::Taps,
    pub style: nice_common::spectrum::Style,
    pub size: nice_common::spectrum::FftSize,
}

/// The parameters, each exactly as the host sees it. The seven are plain
/// floats the host can automate; the voices are not a mode but a set of
/// moves on five of them, which is why a preset is a convenience and
/// automation stays honest. The strip's four are stepped integers: switches
/// have positions, not travel.
#[derive(Params)]
pub struct WahParams {
    /// The treadle, 0 heel to 1 toe.
    #[id = "position"]
    pub position: FloatParam,
    /// How far the envelope may push past the treadle.
    #[id = "env_amount"]
    pub env_amount: FloatParam,
    /// The voice's sweep ends.
    #[id = "heel_hz"]
    pub heel_hz: FloatParam,
    #[id = "toe_hz"]
    pub toe_hz: FloatParam,
    /// The height of the resonance.
    #[id = "resonance"]
    pub resonance: FloatParam,
    /// Where the treadle's resolution sits: −1 toe, +1 heel.
    #[id = "taper"]
    pub taper: FloatParam,
    /// The output trim.
    #[id = "out_db"]
    pub out_db: FloatParam,

    /// The spectrum strip's four switches: how much analysing the picture
    /// may ask for, which end of the pedal it reads, how the columns become
    /// ink, and how long a window it measures. Integers like the machine's
    /// own switches, so a host shows the positions and a preset spells the
    /// picture — the strip is a control surface like any other, and the
    /// feed policy these name is as much the plugin's state as the trim.
    #[id = "scope"]
    pub scope: IntParam,
    /// Which end of the pedal the strip measures. The id is `source` and
    /// not nice-eq's `tap` because on this face the foot already owns the
    /// word: the treadle *is* the wah's tap, and a second one in the
    /// automation list would only teach a mixer to stub a toe.
    #[id = "source"]
    pub source: IntParam,
    #[id = "style"]
    pub style: IntParam,
    #[id = "size"]
    pub size: IntParam,

    /// Which of the four circuits the sweep rides in, and how finely the
    /// saturating stages are computed. These two change what the filter
    /// *is*, which is why they ride into `process()` with the knobs rather
    /// than across the strip's switch cells: a box is chosen, and a
    /// computation is paid for, by the same hand that sets the sweep.
    #[id = "circuit"]
    pub circuit: IntParam,
    #[id = "oversampling"]
    pub oversampling: IntParam,

    /// The slot this panel last saved into or loaded from — the name the
    /// row under the icons shows. Not a parameter no host turns: it is the
    /// plugin's own state, written down beside the parameters by every DAW
    /// and the rack and brought back with the session, so a reopened panel
    /// opens knowing its own name. The standalone keeps the same name in its
    /// settings file. Echo's law, word for word, because a name is a name.
    #[persist = "current_preset"]
    pub current_preset: std::sync::RwLock<Option<String>>,
}

impl Default for WahParams {
    fn default() -> Self {
        // The archetype on the pedalboard: the wide modern sweep, until a
        // voice or a preset says otherwise.
        let voice = dsp::VOICES[dsp::DEFAULT_VOICE];
        Self {
            position: FloatParam::new("Position", 0.5, FloatRange::Linear { min: 0.0, max: 1.0 }),
            env_amount: FloatParam::new(
                "Env Amount",
                0.5,
                FloatRange::Linear { min: 0.0, max: 1.0 },
            ),
            heel_hz: FloatParam::new(
                "Heel",
                voice.heel_hz,
                FloatRange::Linear {
                    min: 40.0,
                    max: 1_000.0,
                },
            )
            .with_unit(" Hz"),
            toe_hz: FloatParam::new(
                "Toe",
                voice.toe_hz,
                FloatRange::Linear {
                    min: 1_500.0,
                    max: 12_000.0,
                },
            )
            .with_unit(" Hz"),
            resonance: FloatParam::new(
                "Resonance",
                voice.q,
                FloatRange::Linear {
                    min: 0.7,
                    max: 12.0,
                },
            ),
            taper: FloatParam::new(
                "Taper",
                voice.taper,
                FloatRange::Linear {
                    min: -1.0,
                    max: 1.0,
                },
            ),
            out_db: FloatParam::new(
                "Output",
                voice.trim_db,
                FloatRange::Linear {
                    min: -12.0,
                    max: 12.0,
                },
            )
            .with_unit(" dB"),
            // The strip opens on the pedal's own answer beside its filter's
            // white line: the picture this panel was built to show. A
            // player who wants the question too — the green in underneath —
            // ticks its box; a player who wants only the line unticks the
            // amber, and then the analyser is fed nothing at all.
            scope: stepped(
                "Spectrum",
                0,
                nice_common::spectrum::Scope::Top.to_param(),
                SCOPE_LABELS,
            ),
            source: stepped(
                "Source",
                0,
                nice_common::spectrum::Taps::DEFAULT.to_param(),
                SOURCE_LABELS,
            ),
            style: stepped(
                "View",
                0,
                nice_common::spectrum::Style::Line.to_param(),
                STYLE_LABELS,
            ),
            size: stepped(
                "Window",
                0,
                nice_common::spectrum::FftSize::DEFAULT.to_param(),
                SIZE_LABELS,
            ),
            // The flat modern box at eight samples per hertz: the model
            // this plugin shipped as, at the ratio its family defaults to.
            // Any of the four can be run into its buffers, so the honest
            // opening answer is the expensive one — the switch is for the
            // player who wants the aliasing back.
            circuit: stepped("Circuit", 0, dsp::Circuit::Modern.index(), CIRCUIT_LABELS),
            oversampling: stepped("Oversampling", 0, 3, OVER_LABELS),
            current_preset: std::sync::RwLock::new(None),
        }
    }
}

impl WahParams {
    /// The DSP's reading of the parameter set. Called at the top of each
    /// block: parameter reads are atomic loads, and taking the whole set at
    /// once is what lets the filter's sample loop touch no atomics at all.
    fn controls(&self) -> dsp::Controls {
        dsp::Controls {
            position: self.position.value(),
            env_amount: self.env_amount.value(),
            heel_hz: self.heel_hz.value(),
            toe_hz: self.toe_hz.value(),
            q: self.resonance.value(),
            taper: self.taper.value(),
            gain_db: self.out_db.value(),
            circuit: dsp::Circuit::from_index(self.circuit.value()),
            oversampling: nice_common::oversample::Oversampling::from_index(
                self.oversampling.value(),
            ),
        }
    }

    /// The same, for the four switches the strip runs on.
    fn view(&self) -> View {
        View {
            scope: nice_common::spectrum::Scope::from_param(self.scope.value()),
            source: nice_common::spectrum::Taps::from_param(self.source.value()),
            style: nice_common::spectrum::Style::from_param(self.style.value()),
            size: nice_common::spectrum::FftSize::from_param(self.size.value()),
        }
    }
}

pub struct WahPlugin {
    params: Arc<WahParams>,
    shared: Arc<WahSharedState>,
    filter: dsp::Wah,
    /// True-peak tracking of what arrives and what leaves, one estimator
    /// per channel, kept alive between blocks for the reason in
    /// [`block_stats`].
    tp_in: [TruePeak; 2],
    tp_out: [TruePeak; 2],
    /// The analyser feed, one ring per end of the pedal. The producers stay
    /// here, on the audio thread, for the whole life of the instance; the
    /// consumers travel to the editor and back through
    /// [`WahSharedState::take_feed`].
    ring_in: Producer<f32>,
    ring_out: Producer<f32>,
    /// Last MIDI-driven treadle position (`0.0..=1.0`), kept across audio
    /// blocks so `self.shared.publish(&controls)` in hosted mode does not snap
    /// the treadle back to the host's static parameter value.
    midi_position: Option<f32>,
    last_host_position: f32,
}

/// Seed the shared cells from the saved standalone preferences. A `None`
/// preference keeps the parameter's own default, so the settings file can
/// stay a record of moves rather than a snapshot of everything; a value
/// outside the parameter's range is clamped exactly as a host's write would
/// be, because a hand-edited RON is a user error, not a license to feed the
/// filter nonsense.
#[cfg(feature = "standalone")]
pub(crate) fn seed_standalone_params(
    shared: &WahSharedState,
    params: &WahParams,
    prefs: &settings::WahPreferences,
) {
    let seed = |cell: &AtomicCell<f32>, param: &FloatParam, saved| {
        if let Some(value) = saved {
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
    seed(&shared.position, &params.position, prefs.position);
    seed(&shared.env_amount, &params.env_amount, prefs.env_amount);
    seed(&shared.heel_hz, &params.heel_hz, prefs.heel_hz);
    seed(&shared.toe_hz, &params.toe_hz, prefs.toe_hz);
    seed(&shared.resonance, &params.resonance, prefs.resonance);
    seed(&shared.taper, &params.taper, prefs.taper);
    shared.midi_mapping.store(prefs.midi_mapping);
    seed(&shared.out_db, &params.out_db, prefs.out_db);
    seed_stepped(&shared.scope, &params.scope, prefs.scope);
    seed_stepped(&shared.source, &params.source, prefs.source);
    seed_stepped(&shared.style, &params.style, prefs.style);
    seed_stepped(&shared.size, &params.size, prefs.fft_size);
    seed_stepped(&shared.circuit, &params.circuit, prefs.circuit);
    seed_stepped(
        &shared.oversampling,
        &params.oversampling,
        prefs.oversampling,
    );
    // The kept name too: the picture the panel opens wearing is the one the
    // last run saved into or loaded from, name included.
    if let Ok(mut slot) = params.current_preset.write() {
        *slot = prefs.current_preset.clone();
    }
    // The voice the field wore, too. Not a parameter — there is no host
    // write to round-trip — so the clamp is its own: a hand-edited index
    // off the end of the pedalboard still lands on a voice that exists.
    if let Some(voice) = prefs.voice {
        shared
            .voice
            .store(voice.clamp(0, dsp::VOICES.len() as i32 - 1));
    }
}

impl Default for WahPlugin {
    fn default() -> Self {
        let params = Arc::new(WahParams::default());
        let shared = Arc::new(WahSharedState {
            meters: MeterCells::new(),

            effective: AtomicCell::new(0.0),
            corner_hz: AtomicCell::new(0.0),
            position: AtomicCell::new(params.position.value()),
            env_amount: AtomicCell::new(params.env_amount.value()),
            heel_hz: AtomicCell::new(params.heel_hz.value()),
            toe_hz: AtomicCell::new(params.toe_hz.value()),
            resonance: AtomicCell::new(params.resonance.value()),
            taper: AtomicCell::new(params.taper.value()),
            out_db: AtomicCell::new(params.out_db.value()),
            scope: AtomicCell::new(params.scope.value()),
            source: AtomicCell::new(params.source.value()),
            style: AtomicCell::new(params.style.value()),
            size: AtomicCell::new(params.size.value()),
            circuit: AtomicCell::new(params.circuit.value()),
            oversampling: AtomicCell::new(params.oversampling.value()),
            voice: AtomicCell::new(dsp::DEFAULT_VOICE as i32),
            midi_mapping: AtomicCell::new(MidiCcMapping::load_global()),
            last_midi_cc: AtomicCell::new(None),
            sample_rate: AtomicCell::new(0.0),
            feed_samples: AtomicU64::new(0),
            dropped_samples: AtomicU64::new(0),
            feed: Mutex::new(None),
            buffer_frames: AtomicU32::new(0),
            dropped: AtomicU64::new(0),
            logical_size: AtomicCell::new(DEFAULT_SIZE),
            scale_factor: AtomicCell::new(1.0),
            open: AtomicBool::new(false),
            maximized: AtomicBool::new(false),
            window_title: Mutex::new(None),
            title_taken: AtomicBool::new(false),
            #[cfg(feature = "standalone")]
            window_pos: Mutex::new(None),
            #[cfg(feature = "standalone")]
            pending_geom: Mutex::new(None),
        });
        // A standalone starts where the player left it; a plugin instance
        // starts at the compiled defaults and the host loads over them.
        #[cfg(feature = "standalone")]
        if STANDALONE_MODE.load(Ordering::Relaxed) {
            let (settings, warning) = settings::Settings::load();
            if let Some(warning) = warning {
                eprintln!("nice-wah: {warning}");
            }
            seed_standalone_params(&shared, &params, &settings.preferences);
        }
        // All four halves of the rings are made here, once, before anything
        // can ask for audio: a real-time path that allocated on first use
        // would be a stall waiting to happen at the worst possible bar.
        let (ring_in, feed_in) = RingBuffer::new(RING_CAPACITY);
        let (ring_out, feed_out) = RingBuffer::new(RING_CAPACITY);
        *shared
            .feed
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some((feed_in, feed_out));
        // The rate arrives with `activate`; until then the filter idles at a
        // rate any record could have been made at, and it is re-tuned there.
        let filter = dsp::Wah::new(44_100.0, &shared.controls());
        let last_host_position = params.position.value();
        Self {
            params,
            shared,
            filter,
            tp_in: [TruePeak::new(); 2],
            tp_out: [TruePeak::new(); 2],
            ring_in,
            ring_out,
            midi_position: None,
            last_host_position,
        }
    }
}

impl Plugin for WahPlugin {
    const NAME: &'static str = "Nice Wah";
    const VENDOR: &'static str = "frost developers";
    const URL: &'static str = "https://github.com/perlindgren/frost";
    const EMAIL: &'static str = "";
    const VERSION: &'static str = env!("CARGO_PKG_VERSION");

    /// Mono in, mono out, and nothing else: the pedal is mono — one guitar
    /// under one foot — and so is this model. The plugin neither folds a
    /// stereo signal down nor widens a mono one; that width work belongs to
    /// the host and the rack, which is exactly why this is the only layout
    /// here.
    const AUDIO_IO_LAYOUTS: &'static [AudioIOLayout] = &[AudioIOLayout {
        main_input_channels: NonZeroU32::new(1),
        main_output_channels: NonZeroU32::new(1),
        ..AudioIOLayout::const_default()
    }];

    const MIDI_INPUT: MidiConfig = MidiConfig::MidiCCs;
    const MIDI_OUTPUT: MidiConfig = MidiConfig::MidiCCs;

    type Editor = WahEditor;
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
        self.filter.set_rate(config.sample_rate);
        self.shared.sample_rate.store(config.sample_rate);
        // The resampler's group delay, carried by every path whatever the
        // switch says: the host moves the whole session by it once, and a
        // rate or circuit switch never has to renegotiate it.
        context.set_latency_samples(self.filter.latency());
        true
    }

    fn reset(&mut self) {
        self.filter.reset();
        // The meters come back empty with it: a crest does not outlive
        // the audio it was read from, and an estimator carrying a block of
        // sound from before the reset would ring into the first block after
        // it.
        for meter in self.tp_in.iter_mut().chain(self.tp_out.iter_mut()) {
            meter.reset();
        }
    }

    fn process(
        &mut self,
        buffer: &mut Buffer,
        _aux: &mut AuxiliaryBuffers,
        context: &mut impl ProcessContext<Self>,
    ) -> ProcessStatus {
        // A host owns the parameters, so publish them before anything reads
        // the cells. In standalone the view owns them, and mirroring here
        // would overwrite what the settings panel just wrote.
        if !STANDALONE_MODE.load(Ordering::Relaxed) {
            let controls = self.params.controls();
            if (controls.position - self.last_host_position).abs() > 1e-6 {
                // Host automation or user drag moved the parameter: yield back to it.
                self.last_host_position = controls.position;
                self.midi_position = None;
            }
            self.shared.publish(&controls);
            let view = self.params.view();
            self.shared.publish_view(&view);
        }
        // Drain incoming MIDI events: capture the latest CC for the learn panel,
        // apply any active global CC mapping to the treadle position, and pass
        // every event through to downstream plugins.
        let active_mapping = self.shared.midi_mapping.load();
        if active_mapping.is_none() {
            self.midi_position = None;
        }
        while let Some(event) = context.next_event() {
            if let NoteEvent::MidiCC {
                channel, cc, value, ..
            } = event
            {
                let value_u8 = (value.clamp(0.0, 1.0) * 127.0).round() as u8;
                self.shared
                    .last_midi_cc
                    .store(Some((channel, cc, value_u8)));
                if let Some(mapping) = active_mapping
                    && mapping.channel == channel
                    && mapping.cc == cc
                {
                    let pos = mapping.normalize(value_u8);
                    self.midi_position = Some(pos);
                }
            }
            let _ = context.try_send_event(event);
        }
        if let Some(pos) = self.midi_position {
            self.shared.position.store(pos);
        }
        let view = self.shared.view();
        let channels = buffer.channels();
        // Three reasons not to copy a single sample: the window is shut, the
        // strip said `off`, or the strip is not watching this end of the
        // pedal. All three are the same answer to the audio thread, and all
        // three leave the filter itself untouched — the analyser watches the
        // signal, it does not own it.
        let wants_in = self.shared.open.load(Ordering::Relaxed)
            && !matches!(view.scope, nice_common::spectrum::Scope::Off)
            && view.source.wants_input();
        let wants_out = self.shared.open.load(Ordering::Relaxed)
            && !matches!(view.scope, nice_common::spectrum::Scope::Off)
            && view.source.wants_output();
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
            if wants_in {
                push(&mut self.ring_in, &self.shared, &input[0][..n]);
            }
            let (energy, peak) = block_stats(&input, channels, n, &mut self.tp_in);
            input_energy += energy;
            input_peak = input_peak.max(peak);
            // One pedal, one filter: the first channel is the input. Should
            // a host hand over a wider buffer than the mono layout declares,
            // the vowel still shapes channel 0 alone and leaves the other
            // lanes silent — the plugin never folds channels together; width
            // is the host's work, not the pedal's.
            self.filter
                .process_mono(&controls, &input[0][..n], &mut output[0][..n]);
            let (energy, peak) = block_stats(&output, channels, n, &mut self.tp_out);
            output_energy += energy;
            output_peak = output_peak.max(peak);
            count += n;
            for (channel, out) in block.into_iter().enumerate().take(channels) {
                out.copy_from_slice(&output[channel][..n]);
            }
            if wants_out {
                // The strip reads the pedal's own answer by default: the
                // sweep is what the picture is there to show moving.
                push(&mut self.ring_out, &self.shared, &output[0][..n]);
            }
        }
        if count > 0 {
            let effective = self.filter.effective_position();
            self.shared.effective.store(effective);
            let controls = self.shared.controls();
            self.shared.corner_hz.store(dsp::sweep_hz(
                effective,
                controls.heel_hz,
                controls.toe_hz,
                controls.taper,
            ));
            // The metering is the same pass the filter just ran, published
            // through the shared `meter::feed` crossing every panel reads.
            self.shared
                .meters
                .publish(count, input_energy, input_peak, output_energy, output_peak);
        }
        ProcessStatus::Normal
    }
}

/// Hand one block of one lane to the analyser. A ring that is full means
/// the editor has not drained for the whole length of the largest window —
/// two thirds of a second at 48 kHz: the block is dropped whole rather than
/// torn, because a half-window is a wrong spectrum and a stale picture is
/// only a stale picture.
fn push(ring: &mut Producer<f32>, shared: &WahSharedState, samples: &[f32]) {
    let counter = if ring.push_entire_slice(samples).is_ok() {
        &shared.feed_samples
    } else {
        &shared.dropped_samples
    };
    counter.fetch_add(samples.len() as u64, Ordering::Relaxed);
}

impl ClapPlugin for WahPlugin {
    const CLAP_ID: &'static str = "com.frost.nice-wah";
    const CLAP_DESCRIPTION: Option<&'static str> =
        Some("An envelope-sensing wah with the three classic voicings");
    const CLAP_MANUAL_URL: Option<&'static str> =
        Some("https://github.com/perlindgren/frost/blob/main/docs/plugin-inspiration.md");
    const CLAP_SUPPORT_URL: Option<&'static str> = None;
    const CLAP_FEATURES: &'static [ClapFeature] = &[ClapFeature::AudioEffect, ClapFeature::Filter];
}

impl Vst3Plugin for WahPlugin {
    const VST3_CLASS_ID: [u8; 16] = *b"FrostNiceWahFx01";
    const VST3_SUBCATEGORIES: &'static [Vst3SubCategory] =
        &[Vst3SubCategory::Fx, Vst3SubCategory::Filter];
}

nice_export_clap!(WahPlugin);
nice_export_vst3!(WahPlugin);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_host_sees_exactly_the_parameters_we_promised() {
        // The parameter ids are the wire format of every automation a host
        // has ever written; renaming one silently orphans a session. This
        // test exists to make that loud.
        let plugin = WahPlugin::default();
        let map = plugin.params().param_map();
        let mut ids: Vec<&str> = map.iter().map(|(id, _, _)| id.as_str()).collect();
        ids.sort_unstable();
        assert_eq!(
            ids,
            [
                "circuit",
                "env_amount",
                "heel_hz",
                "out_db",
                "oversampling",
                "position",
                "resonance",
                "scope",
                "size",
                "source",
                "style",
                "taper",
                "toe_hz"
            ]
        );
    }

    /// The strip's switches, as the host sees them: the positions the panel
    /// clicks through and the defaults the strip opens wearing — the pedal's
    /// own answer beside its filter's white line, on the top window, as a
    /// line. And the copy policy the audio thread runs on: each curve's bit
    /// feeds its end and no other, the response bit feeds nothing at all,
    /// and a picture that ticks no measured end copies no ring.
    #[test]
    fn the_strip_switches_are_switches_and_the_copy_policy_is_their_s() {
        use nice_common::spectrum::{Scope, Taps};
        let params = WahParams::default();
        assert_eq!(Scope::from_param(params.scope.value()), Scope::Top);
        assert_eq!(Taps::from_param(params.source.value()), Taps::DEFAULT);
        assert_eq!(params.source.value(), 6, "out and wah, bits one and two");
        assert_eq!(
            nice_common::spectrum::Style::from_param(params.style.value()),
            nice_common::spectrum::Style::Line
        );
        assert_eq!(
            nice_common::spectrum::FftSize::from_param(params.size.value()),
            nice_common::spectrum::FftSize::DEFAULT
        );
        assert_eq!(
            Taps::DEFAULT,
            Taps {
                input: false,
                output: true,
                response: true,
            },
            "the strip opens on the pedal's answer beside its own line"
        );
        let in_only = Taps::from_param(1);
        assert!(in_only.input && !in_only.output && !in_only.response);
        let none = Taps::from_param(0);
        assert!(
            !none.wants_feed(),
            "a picture with no measured end copies no ring"
        );
    }

    #[test]
    fn the_defaults_are_the_archetype_voice() {
        let voice = dsp::VOICES[dsp::DEFAULT_VOICE];
        let params = WahParams::default();
        assert_eq!(params.heel_hz.value(), voice.heel_hz);
        assert_eq!(params.toe_hz.value(), voice.toe_hz);
        assert_eq!(params.resonance.value(), voice.q);
        assert_eq!(params.taper.value(), voice.taper);
        assert_eq!(params.out_db.value(), voice.trim_db);
        // Pedal down the middle, envelope half wired: a plain wah out of
        // the box, one move from the auto one.
        assert_eq!(params.position.value(), 0.5);
        assert_eq!(params.env_amount.value(), 0.5);
        // And the field wears the voice the numbers were born wearing.
        assert_eq!(
            WahPlugin::default().shared.voice.load(),
            dsp::DEFAULT_VOICE as i32
        );
    }

    #[test]
    fn publishing_leaves_the_cells_saying_what_the_filter_runs_on() {
        // The host half of the deal: `process()` publishes the parameters
        // before reading the cells, so the DSP and the editor answer to one
        // set of numbers even while a host automates them mid-block.
        let plugin = WahPlugin::default();
        let mut controls = plugin.params.controls();
        controls.heel_hz = 123.0;
        controls.gain_db = -2.5;
        plugin.shared.publish(&controls);
        let read = plugin.shared.controls();
        assert_eq!(read.heel_hz, 123.0);
        assert_eq!(read.gain_db, -2.5);
    }

    #[cfg(feature = "standalone")]
    #[test]
    fn saved_moves_seed_the_cells_and_silence_keeps_the_defaults() {
        let plugin = WahPlugin::default();
        let defaults = plugin.shared.controls();
        seed_standalone_params(
            &plugin.shared,
            &plugin.params,
            &settings::WahPreferences {
                position: Some(0.25),
                heel_hz: Some(85.0),
                toe_hz: Some(2_200.0),
                resonance: Some(4.0),
                taper: Some(-0.2),
                out_db: Some(3.5),
                env_amount: None,
                scope: Some(2),
                source: Some(1),
                style: Some(1),
                fft_size: Some(4),
                circuit: Some(3),
                oversampling: Some(2),
                voice: Some(4),
                current_preset: None,
                midi_mapping: None,
            },
        );
        let seeded = plugin.shared.controls();
        // The strip's switches travel with the knobs: the cells the view
        // reads on the panel's thread carry the saved positions, each
        // clamped into its parameter's own bounds the same way.
        assert_eq!(plugin.shared.scope.load(), 2);
        assert_eq!(plugin.shared.source.load(), 1);
        assert_eq!(plugin.shared.style.load(), 1);
        assert_eq!(plugin.shared.size.load(), 4);
        assert_eq!(plugin.shared.circuit.load(), 3);
        assert_eq!(plugin.shared.oversampling.load(), 2);
        // Tolerance, not identity: seeding walks the parameter's own
        // normalize/unnormalize round-trip, and a knob like taper — a
        // symmetric range stored as a fraction of itself — need not come
        // back from it bit for bit.
        let close = |a: f32, b: f32| (a - b).abs() <= 0.01f32.max(a.abs() * 1e-3);
        assert!(close(seeded.position, 0.25));
        assert!(close(seeded.heel_hz, 85.0));
        assert!(close(seeded.toe_hz, 2_200.0));
        assert!(close(seeded.q, 4.0));
        assert!(close(seeded.taper, -0.2));
        assert!(close(seeded.gain_db, 3.5));
        // A knob never moved keeps the parameter's own default: the file
        // records moves, it does not restate the plugin.
        assert_eq!(seeded.env_amount, defaults.env_amount);
        // A hand-edited file cannot push a parameter off its range; the
        // round-trip clamps the way a host's write would have.
        seed_standalone_params(
            &plugin.shared,
            &plugin.params,
            &settings::WahPreferences {
                out_db: Some(900.0),
                ..Default::default()
            },
        );
        assert_eq!(plugin.shared.out_db.load(), 12.0);
    }

    /// The shape that crashed the metering inside a real host: a full block
    /// of stereo, where `channels` is two and `n` is the whole block. The
    /// inlined version sliced the channel dimension by the sample count and
    /// panicked on the first block a CLAP host ever sent.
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
        // reading pinned here: the crest of a constant is the constant, never
        // the overshoot of its own edge.
        let mut tp = [TruePeak::new(); 2];
        block_stats(&scratch, 2, dsp::BLOCK, &mut tp);
        let (energy, peak) = block_stats(&scratch, 2, dsp::BLOCK, &mut tp);
        assert!((energy - (dsp::BLOCK as f64 * (0.25 + 0.0625))).abs() < 1e-9);
        assert_eq!(peak, 0.5);
        // A partial tail block reads only its first `n` samples; whatever
        // the previous block left behind in the scratch is not this block's
        // business.
        scratch[0][0] = 1.0;
        let (energy, peak) = block_stats(&scratch, 1, 0, &mut tp);
        assert_eq!((energy, peak), (0.0, 0.0));
    }

    #[test]
    fn every_voice_fits_the_parameters_that_carry_it() {
        // A preset button writes the parameters, so a voice whose numbers
        // the parameter ranges refuse would write something else instead.
        for voice in dsp::VOICES {
            let mut controls = dsp::Controls::from(voice);
            controls.position = 0.5;
            let params = WahParams {
                heel_hz: FloatParam::new(
                    "",
                    voice.heel_hz,
                    FloatRange::Linear {
                        min: 40.0,
                        max: 1_000.0,
                    },
                ),
                toe_hz: FloatParam::new(
                    "",
                    voice.toe_hz,
                    FloatRange::Linear {
                        min: 1_500.0,
                        max: 12_000.0,
                    },
                ),
                resonance: FloatParam::new(
                    "",
                    voice.q,
                    FloatRange::Linear {
                        min: 0.7,
                        max: 12.0,
                    },
                ),
                taper: FloatParam::new(
                    "",
                    voice.taper,
                    FloatRange::Linear {
                        min: -1.0,
                        max: 1.0,
                    },
                ),
                out_db: FloatParam::new(
                    "",
                    voice.trim_db,
                    FloatRange::Linear {
                        min: -12.0,
                        max: 12.0,
                    },
                ),
                ..WahParams::default()
            };
            let read = params.controls();
            assert_eq!(read.heel_hz, controls.heel_hz, "{} heel", voice.name);
            assert_eq!(read.toe_hz, controls.toe_hz, "{} toe", voice.name);
            assert_eq!(read.q, voice.q, "{} resonance", voice.name);
            assert_eq!(read.taper, voice.taper, "{} taper", voice.name);
            assert_eq!(read.gain_db, voice.trim_db, "{} trim", voice.name);
        }
    }

    /// The window's proportions are law, not suggestion: the hint locks the
    /// canvas the rows are measured against, the minimum keeps the same
    /// ratio so even the smallest window wears the same stack, and the
    /// default is the canvas itself. A tenth of ratio here is a row
    /// somewhere eating its neighbour at every size.
    #[test]
    fn the_window_is_locked_to_the_design_canvas() {
        let hint = RESIZE_HINT;
        assert!(hint.preserve_aspect_ratio);
        assert_eq!(
            (hint.aspect_ratio_width, hint.aspect_ratio_height),
            (ui::DESIGN_W as u32, ui::DESIGN_H as u32)
        );
        assert_eq!(DEFAULT_SIZE.width, ui::DESIGN_W);
        assert_eq!(DEFAULT_SIZE.height, ui::DESIGN_H);
        let ratio = MIN_SIZE.width / MIN_SIZE.height;
        assert!(
            (ratio - ui::DESIGN_W / ui::DESIGN_H).abs() < 1e-3,
            "the minimum breaks the ratio it will be asked to keep: {ratio}"
        );
    }

    /// The one mercy the lock knows: a native maximize owns the outer
    /// rectangle outright, so the ratio lifts for it and comes back when
    /// the window returns to normal.
    #[test]
    fn maximize_lifts_the_ratio_lock_and_restoring_puts_it_back() {
        use nice_plugin::WindowState;
        let plugin = WahPlugin::default();
        let shared = &plugin.shared;
        shared.maximized_changed(true);
        assert!(!shared.resize_hint().unwrap().preserve_aspect_ratio);
        shared.maximized_changed(false);
        let hint = shared.resize_hint().unwrap();
        assert!(hint.preserve_aspect_ratio);
        assert_eq!(
            (hint.aspect_ratio_width, hint.aspect_ratio_height),
            (ui::DESIGN_W as u32, ui::DESIGN_H as u32)
        );
    }

    /// The analyser ring's two halves lead separate lives: the producer
    /// never leaves the plugin, and the consumer waits parked for an editor,
    /// one at a time — closing a window never costs a host audio, and
    /// reopening one never finds a plugin with nowhere to write.
    #[test]
    fn the_feed_travels_to_the_editor_and_back() {
        let plugin = WahPlugin::default();
        let first = plugin
            .shared
            .take_feed()
            .expect("the ring's consumer half is parked at birth");
        assert!(
            plugin.shared.take_feed().is_none(),
            "one editor at a time takes the feed"
        );
        plugin.shared.put_feed(first);
        assert!(
            plugin.shared.take_feed().is_some(),
            "a reopened editor finds its feed"
        );
    }

    /// A picture saved under a name and a session restored from disk are
    /// two halves of the same promise: the panel that reopens knows the
    /// name it closed with, from the settings file in the standalone and
    /// from the host's own state in everything else.
    #[test]
    fn the_kept_name_rides_the_params_into_every_state() {
        let plugin = WahPlugin::default();
        assert_eq!(
            plugin.params.current_preset.read().unwrap().as_deref(),
            None,
            "a fresh panel belongs to no slot"
        );
        *plugin.params.current_preset.write().unwrap() = Some("crying clock".into());
        assert_eq!(
            plugin.params.current_preset.read().unwrap().as_deref(),
            Some("crying clock"),
            "the name the save wrote is the name the row will read"
        );
    }
}
