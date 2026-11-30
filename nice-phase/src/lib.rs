//! Nice Phase: the family's phaser as a CLAP/VST3 plugin, with a frost
//! editor. The DSP lives in [`dsp`]; this file is the interface to the host —
//! parameters the host can automate, a shared view of the metering, the sweep
//! and the cancellations for the editor, and the two plugin-API identities.
//!
//! Eight parameters, of which five are continuous and three are switches: the
//! modulator's speed, the stage tap, the feedback wire, the modulator's shape,
//! the rail's law, the summer's depth, the dry/wet blend and the output trim.
//! There are no named settings any more — the tap and the wire are the two
//! things the five named rows used to differ by, and a model of the SCRIPT /
//! BLOCK / EVH machines is now a preset over these two rather than a row in a
//! table. [`dsp`] keeps the reasoning, `DECISIONS.md` §9 keeps the cost, and §10
//! the two curve axes the hardware never printed an answer for.
#![deny(unsafe_code)]

mod dsp;
mod editor;
#[cfg(feature = "standalone")]
pub mod settings;
#[cfg(feature = "standalone")]
pub mod standalone;
mod ui;

use crossbeam::atomic::AtomicCell;
use editor::PhaseEditor;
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
#[cfg(feature = "standalone")]
use std::sync::Mutex;

/// Set once by the standalone binary before the plugin is built, and read on
/// every side of the boundary ever after. nice-plug's `FloatParam` has no
/// public setter — only a host's `GuiContext` may write one — so without a
/// host the shared cells below are the parameters' truth, and the places
/// that would otherwise defer to a host ask this flag instead. Like
/// nice-wah, nice-tuner and nice-nam, the plugin code itself is one
/// codebase; only the question "who owns the numbers" changes.
pub static STANDALONE_MODE: AtomicBool = AtomicBool::new(false);

const MIN_SIZE: LogicalSize<f32> = LogicalSize::new(560.0, 380.0);
const DEFAULT_SIZE: LogicalSize<f32> = LogicalSize::new(860.0, 440.0);
const RESIZE_HINT: ResizeHint = ResizeHint::resizable().with_min_logical_size(MIN_SIZE);

use nice_plug::prelude::*;

/// What the audio thread publishes for the editor, and nothing more: in a
/// host the editor reads and writes the parameters themselves through the
/// host's parameter API, so only the numbers born inside `process()` need a
/// crossing. Every field is an atomic cell of a single value — the audio
/// thread must never block behind the UI, and a torn meter reading is not
/// worth a lock.
pub struct PhaseSharedState {
    pub input_rms: AtomicCell<f32>,
    /// Linear *true* peak (dBTP) of the input: the crest of the waveform the
    /// DAC rebuilds between the samples, not the loudest sample. A reading
    /// above 1.0 is a finding, not an overflow.
    pub input_peak: AtomicCell<f32>,
    pub output_rms: AtomicCell<f32>,
    /// As the input peak, of what the plugin sent out.
    pub output_peak: AtomicCell<f32>,
    /// Where the modulator stood, 0..1, and the stage frequency that position
    /// named — the sweep as the thread that knows the sample rate ran it.
    pub lfo: AtomicCell<f32>,
    pub center_hz: AtomicCell<f32>,
    /// Where the cancellations actually stand this block — the filter's exact
    /// answer, published rather than recomputed in the view, because computing
    /// it needs the sample rate and the view does not own one. All
    /// [`dsp::MAX_NOTCHES`] cells are written every block whatever the position
    /// says, and a cell the chain does not reach reads `0.0`: a two-section
    /// chain has one hole, so four of the five mark nothing.
    pub notches: [AtomicCell<f32>; dsp::MAX_NOTCHES],
    pub meter_updated: AtomicU64,
    /// The eight parameters as the two threads last saw them. In a host
    /// `process()` mirrors these from the parameters each block, so they say
    /// what the filter actually ran on. In standalone the mirror is skipped
    /// and these cells are the parameters' truth: nice-plug gives a
    /// parameter no public setter, so a hostless app has no other door to
    /// write through, and the view writes these cells directly.
    pub speed: AtomicCell<f32>,
    pub mode: AtomicCell<f32>,
    /// The feedback switch, in the parameter's own integers: `0` open, `1`
    /// closed. The filter is handed a [`bool`] and slews whatever that means.
    pub feedback: AtomicCell<i32>,
    /// The modulator's shape and the rail's law, likewise in their parameter
    /// integers — `0`/`1` each, read back through [`dsp::LfoShape::from_index`]
    /// and [`dsp::SweepLaw::from_index`] so a stray value cannot reach the
    /// filter as anything but a real curve.
    pub lfo_shape: AtomicCell<i32>,
    pub sweep_law: AtomicCell<i32>,
    pub depth: AtomicCell<f32>,
    pub mix: AtomicCell<f32>,
    pub out_db: AtomicCell<f32>,
    /// The block size the standalone pump last ran, frames; the settings
    /// panel shows it so a player can compare the screen with the dropdown.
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
    /// A saved top-left, queued by the standalone host and applied once by
    /// the window handler through the platform API — baseview has no
    /// position concept. Only placement reads it, so it must not warn
    /// without placement.
    #[cfg(feature = "standalone")]
    #[cfg_attr(not(all(windows, feature = "unsafe")), allow(dead_code))]
    pending_geom: Mutex<Option<(i32, i32)>>,
}

impl PhaseSharedState {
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
            speed: self.speed.load(),
            mode: self.mode.load(),
            feedback: self.feedback.load() != 0,
            shape: dsp::LfoShape::from_index(self.lfo_shape.load()),
            law: dsp::SweepLaw::from_index(self.sweep_law.load()),
            depth: self.depth.load(),
            mix: self.mix.load(),
            gain_db: self.out_db.load(),
        }
    }

    /// The other direction: publish what the host's parameters say, so the
    /// cells agree with what the filter is about to run on.
    fn publish(&self, controls: &dsp::Controls) {
        self.speed.store(controls.speed);
        self.mode.store(controls.mode);
        self.feedback.store(controls.feedback as i32);
        self.lfo_shape.store(controls.shape.index());
        self.sweep_law.store(controls.law.index());
        self.depth.store(controls.depth);
        self.mix.store(controls.mix);
        self.out_db.store(controls.gain_db);
    }
}

/// The feedback switch's two positions, in the order the parameter's integers
/// run. One list for the parameter's own host labels, the panel's buttons and
/// the undo step's words, so a position cannot exist in one of them and not the
/// others.
const FEEDBACK_POSITIONS: [&str; 2] = ["OFF", "ON"];

/// A switch's position names, in the order its integers run.
type Labels = &'static [&'static str];
/// The two conversions that let a host show a switch as its positions instead
/// of as an integer: a value to its label, and a typed label back to a value.
type ValueToLabel = Arc<dyn Fn(i32) -> String + Send + Sync>;
type LabelToValue = Arc<dyn Fn(&str) -> Option<i32> + Send + Sync>;

/// A switch the host sees as a stepped integer with names on its positions.
///
/// The feedback wire is a switch, not a knob, and a host's generic UI should
/// say so rather than print a `1`. One helper, so the labels, the parsing of a
/// typed label and the range all come from the same list — the arrangement
/// nice-pi-face, nice-echo and nice-eq run for every switch they publish.
fn switch(name: &str, default: i32, labels: Labels) -> IntParam {
    let low = 0;
    let high = low + labels.len() as i32 - 1;
    let to_text: ValueToLabel = Arc::new(move |value| {
        labels
            .get((value - low) as usize)
            .copied()
            .unwrap_or("?")
            .to_string()
    });
    let to_value: LabelToValue = Arc::new(move |text: &str| {
        let text = text.trim();
        labels
            .iter()
            .position(|label| label.eq_ignore_ascii_case(text))
            .map(|index| low + index as i32)
    });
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

/// The eight parameters, each exactly as the host sees it. Five are plain floats
/// the host can automate; the stage selector is a float too, which is how every
/// selector in this family's history ends up under a host's cursor — a stepped
/// lane if the host offers one, a hard snap by [`dsp::stages_of`] whatever it
/// sends, and a morph between two taps if the host rides one. The other three are
/// the family's stepped integer with names on its positions, because a switch
/// should read `ON` in a host's generic UI rather than `1`.
#[derive(Params)]
pub struct PhaseParams {
    /// The modulator, in cycles per second.
    #[id = "speed"]
    pub speed: FloatParam,
    /// The stage tap, 0 .. 3, read by [`dsp::stages_of`]. The id stays `mode`
    /// because an id is the wire format of every automation a host has written;
    /// what the positions *mean* changed, and `DECISIONS.md` §9 says what an
    /// old session therefore does.
    #[id = "mode"]
    pub mode: FloatParam,
    /// The feedback switch: `0` open, `1` closed.
    #[id = "feedback"]
    pub feedback: IntParam,
    /// What walks the rail: `0` sine, `1` triangle.
    #[id = "lfo_shape"]
    pub lfo_shape: IntParam,
    /// How the position maps onto the rail: `0` logarithmic, `1` linear.
    #[id = "sweep_law"]
    pub sweep_law: IntParam,
    /// How deep the notches cut.
    #[id = "depth"]
    pub depth: FloatParam,
    /// The dry/wet blend.
    #[id = "mix"]
    pub mix: FloatParam,
    /// The output trim.
    #[id = "out_db"]
    pub out_db: FloatParam,
}

impl Default for PhaseParams {
    fn default() -> Self {
        // Four sections at the modulator's middle speed, the switch open, full
        // phase, and no trim of the player's — the wiring the family is known
        // by, until a selector move or a preset says otherwise. The two curve
        // axes open on the positions this plugin has always run: a sine, on a
        // logarithmic rail.
        Self {
            speed: FloatParam::new(
                "Speed",
                0.5,
                FloatRange::Linear {
                    min: 0.05,
                    max: 20.0,
                },
            ),
            mode: FloatParam::new(
                "Mode",
                dsp::DEFAULT_STAGE_INDEX as f32,
                FloatRange::Linear {
                    min: 0.0,
                    max: (dsp::STAGES.len() - 1) as f32,
                },
            ),
            feedback: switch("Feedback", 0, &FEEDBACK_POSITIONS),
            lfo_shape: switch("LFO Shape", 0, &dsp::LfoShape::LABELS),
            sweep_law: switch("Sweep Law", 0, &dsp::SweepLaw::LABELS),
            depth: FloatParam::new("Depth", 1.0, FloatRange::Linear { min: 0.0, max: 1.0 }),
            mix: FloatParam::new("Mix", 1.0, FloatRange::Linear { min: 0.0, max: 1.0 }),
            out_db: FloatParam::new(
                "Output",
                0.0,
                FloatRange::Linear {
                    min: -12.0,
                    max: 12.0,
                },
            ),
        }
    }
}

impl PhaseParams {
    fn controls(&self) -> dsp::Controls {
        dsp::Controls {
            speed: self.speed.value(),
            mode: self.mode.value(),
            feedback: self.feedback.value() != 0,
            shape: dsp::LfoShape::from_index(self.lfo_shape.value()),
            law: dsp::SweepLaw::from_index(self.sweep_law.value()),
            depth: self.depth.value(),
            mix: self.mix.value(),
            gain_db: self.out_db.value(),
        }
    }
}

pub struct PhasePlugin {
    params: Arc<PhaseParams>,
    shared: Arc<PhaseSharedState>,
    filter: dsp::Phase,
    /// True-peak tracking of what arrives and what leaves, one estimator
    /// per channel, kept alive between blocks for the reason in
    /// [`block_stats`].
    tp_in: [TruePeak; 2],
    tp_out: [TruePeak; 2],
}

/// Seed the shared cells from the saved standalone preferences. A `None`
/// preference keeps the parameter's own default, so the settings file can
/// stay a record of moves rather than a snapshot of everything; a value
/// outside the parameter's range is clamped exactly as a host's write would
/// be, because a hand-edited RON is a user error, not a license to feed the
/// filter nonsense.
#[cfg(feature = "standalone")]
pub(crate) fn seed_standalone_params(
    shared: &PhaseSharedState,
    params: &PhaseParams,
    prefs: &settings::PhasePreferences,
) {
    let seed = |cell: &AtomicCell<f32>, param: &FloatParam, saved| {
        if let Some(value) = saved {
            // The normalize round-trip is the clamp the host would have
            // applied, on whatever curve the parameter uses.
            let t = param.range().normalize(value).clamp(0.0, 1.0);
            cell.store(param.range().unnormalize(t));
        }
    };
    seed(&shared.speed, &params.speed, prefs.speed);
    seed(&shared.mode, &params.mode, prefs.mode);
    seed(&shared.depth, &params.depth, prefs.depth);
    seed(&shared.mix, &params.mix, prefs.mix);
    seed(&shared.out_db, &params.out_db, prefs.out_db);
    // The three switches seed on their integers rather than the float
    // round-trip: a hand-edited value outside a switch's positions is clamped to
    // one of them, which is `IntParam`'s own reachability promise — and a file
    // written before a switch existed leaves that switch at its default, because
    // `None` is the absence the field means.
    let seed_switch = |cell: &AtomicCell<i32>, param: &IntParam, saved: Option<i32>| {
        if let Some(value) = saved {
            let (low, high) = nice_plugin::controls::int_bounds(param);
            cell.store(value.clamp(low, high));
        }
    };
    seed_switch(&shared.feedback, &params.feedback, prefs.feedback);
    seed_switch(&shared.lfo_shape, &params.lfo_shape, prefs.lfo_shape);
    seed_switch(&shared.sweep_law, &params.sweep_law, prefs.sweep_law);
}

impl Default for PhasePlugin {
    fn default() -> Self {
        let params = Arc::new(PhaseParams::default());
        let shared = Arc::new(PhaseSharedState {
            input_rms: AtomicCell::new(0.0),
            input_peak: AtomicCell::new(0.0),
            output_rms: AtomicCell::new(0.0),
            output_peak: AtomicCell::new(0.0),
            lfo: AtomicCell::new(0.5),
            center_hz: AtomicCell::new(0.0),
            notches: std::array::from_fn(|_| AtomicCell::new(0.0)),
            meter_updated: AtomicU64::new(0),
            speed: AtomicCell::new(params.speed.value()),
            mode: AtomicCell::new(params.mode.value()),
            feedback: AtomicCell::new(params.feedback.value()),
            lfo_shape: AtomicCell::new(params.lfo_shape.value()),
            sweep_law: AtomicCell::new(params.sweep_law.value()),
            depth: AtomicCell::new(params.depth.value()),
            mix: AtomicCell::new(params.mix.value()),
            out_db: AtomicCell::new(params.out_db.value()),
            buffer_frames: AtomicU32::new(0),
            dropped: AtomicU64::new(0),
            logical_size: AtomicCell::new(DEFAULT_SIZE),
            scale_factor: AtomicCell::new(1.0),
            open: AtomicBool::new(false),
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
                eprintln!("nice-phase: {warning}");
            }
            seed_standalone_params(&shared, &params, &settings.preferences);
        }
        // The rate arrives with `activate`; until then the filter idles at a
        // rate any record could have been made at, and it is re-tuned there.
        let filter = dsp::Phase::new(44_100.0, &shared.controls());
        Self {
            params,
            shared,
            filter,
            tp_in: [TruePeak::new(); 2],
            tp_out: [TruePeak::new(); 2],
        }
    }
}

impl Plugin for PhasePlugin {
    const NAME: &'static str = "Nice Phase";
    const VENDOR: &'static str = "frost developers";
    const URL: &'static str = "https://github.com/perlindgren/frost";
    const EMAIL: &'static str = "";
    const VERSION: &'static str = env!("CARGO_PKG_VERSION");

    /// Mono in, mono out, and nothing else: the box is mono — one signal
    /// through one ganged capacitor bank — and so is this model. The
    /// plugin neither folds a stereo signal down nor widens a mono one;
    /// that width work belongs to the host and the rack, which is exactly
    /// why this is the only layout here.
    const AUDIO_IO_LAYOUTS: &'static [AudioIOLayout] = &[AudioIOLayout {
        main_input_channels: NonZeroU32::new(1),
        main_output_channels: NonZeroU32::new(1),
        ..AudioIOLayout::const_default()
    }];

    type Editor = PhaseEditor;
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
        _: &mut impl ActivateContext<Self>,
    ) -> bool {
        self.filter.set_rate(config.sample_rate);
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
            // One circuit board, one channel: the first channel is the
            // input. Should a host hand over a wider buffer than the mono
            // layout declares, the notches still cut channel 0 alone and
            // leave the other lanes silent — the plugin never folds
            // channels together; width is the host's work, not the
            // phaser's.
            self.filter
                .process_mono(&controls, &input[0][..n], &mut output[0][..n]);
            let (energy, peak) = block_stats(&output, channels, n, &mut self.tp_out);
            output_energy += energy;
            output_peak = output_peak.max(peak);
            count += n;
            for (channel, out) in block.into_iter().enumerate().take(channels) {
                out.copy_from_slice(&output[channel][..n]);
            }
        }
        if count > 0 {
            // The metering is the same pass the filter just ran: energy
            // accumulated as f64 so a long block at low level still reports
            // a truth, published only when the block loop has actually seen
            // samples, so a zero-length call leaves the last truth standing.
            self.shared
                .input_rms
                .store((input_energy / count as f64).sqrt() as f32);
            self.shared
                .output_rms
                .store((output_energy / count as f64).sqrt() as f32);
            self.shared.input_peak.store(input_peak);
            self.shared.output_peak.store(output_peak);
            self.shared.lfo.store(self.filter.lfo_position());
            self.shared.center_hz.store(self.filter.center_hz());
            // Every cell, every block, whatever the position says: the editor
            // draws one fixed set of ticks, and a chain that reaches fewer holes
            // says `0.0` for the rest rather than leaving a stale frequency
            // standing where its notch used to be.
            for (index, cell) in self.shared.notches.iter().enumerate() {
                cell.store(self.filter.notch_hz(index));
            }
            self.shared.meter_updated.store(now_ms(), Ordering::Relaxed);
        }
        ProcessStatus::Normal
    }
}

impl ClapPlugin for PhasePlugin {
    const CLAP_ID: &'static str = "com.frost.nice-phase";
    const CLAP_DESCRIPTION: Option<&'static str> =
        Some("A phaser: two to ten allpass stages, feedback in or out, one shared sweep");
    const CLAP_MANUAL_URL: Option<&'static str> =
        Some("https://github.com/perlindgren/frost/blob/main/docs/plugin-inspiration.md");
    const CLAP_SUPPORT_URL: Option<&'static str> = None;
    const CLAP_FEATURES: &'static [ClapFeature] = &[ClapFeature::AudioEffect, ClapFeature::Phaser];
}

impl Vst3Plugin for PhasePlugin {
    const VST3_CLASS_ID: [u8; 16] = *b"FrostNicePhaseFx";
    const VST3_SUBCATEGORIES: &'static [Vst3SubCategory] =
        &[Vst3SubCategory::Fx, Vst3SubCategory::Modulation];
}

nice_export_clap!(PhasePlugin);
nice_export_vst3!(PhasePlugin);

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
    fn the_host_sees_exactly_the_parameters_we_promised() {
        // The parameter ids are the wire format of every automation a host
        // has ever written; renaming one silently orphans a session. This
        // test exists to make that loud — including the one id that survived
        // a change of meaning, which is `DECISIONS.md` §9's trade.
        let plugin = PhasePlugin::default();
        let map = plugin.params().param_map();
        let mut ids: Vec<&str> = map.iter().map(|(id, _, _)| id.as_str()).collect();
        ids.sort_unstable();
        assert_eq!(
            ids,
            [
                "depth",
                "feedback",
                "lfo_shape",
                "mix",
                "mode",
                "out_db",
                "speed",
                "sweep_law"
            ]
        );
    }

    #[test]
    fn the_defaults_are_four_sections_and_the_wire_open() {
        // Four sections at the modulator's middle speed, the switch open, the
        // summer's own depth, fully wet, level in as level out: the wiring the
        // family is known by, which is what the old default row meant and what
        // these two parameters now say outright.
        let params = PhaseParams::default();
        assert_eq!(params.speed.value(), 0.5);
        assert_eq!(dsp::stages_of(params.mode.value()), 4);
        assert_eq!(params.feedback.value(), 0);
        assert_eq!(params.depth.value(), 1.0);
        assert_eq!(params.mix.value(), 1.0);
        assert_eq!(params.out_db.value(), 0.0);
    }

    #[test]
    fn publishing_leaves_the_cells_saying_what_the_filter_runs_on() {
        // The host half of the deal: `process()` publishes the parameters
        // before reading the cells, so the DSP and the editor answer to one
        // set of numbers even while a host automates them mid-block. The switch
        // crosses an integer-to-bool boundary on the way, so it is in the
        // round-trip being proved.
        let plugin = PhasePlugin::default();
        let mut controls = plugin.params.controls();
        controls.speed = 4.5;
        controls.gain_db = -2.5;
        controls.feedback = true;
        plugin.shared.publish(&controls);
        let read = plugin.shared.controls();
        assert_eq!(read.speed, 4.5);
        assert_eq!(read.gain_db, -2.5);
        assert!(
            read.feedback,
            "a closed switch stays closed through the cells"
        );
        assert_eq!(plugin.shared.feedback.load(), 1);
    }

    #[test]
    fn the_modelling_switches_speak_their_positions_in_their_own_order() {
        // The names and the integers are one list now: `LABELS` is both the host's
        // parameter labels and the panel's plates. What can still go wrong is the
        // order — an integer that reads back as a different position than the
        // plate that wrote it is a switch whose plates lie.
        for (index, label) in dsp::LfoShape::LABELS.iter().enumerate() {
            assert_eq!(
                dsp::LfoShape::from_index(index as i32).index(),
                index as i32,
                "{label} is not the {index}th shape"
            );
        }
        for (index, label) in dsp::SweepLaw::LABELS.iter().enumerate() {
            assert_eq!(
                dsp::SweepLaw::from_index(index as i32).index(),
                index as i32,
                "{label} is not the {index}th law"
            );
        }
        // And both ship on their own lowest position, so a fresh instance is the
        // plugin that existed before either switch was added.
        let params = PhaseParams::default();
        assert_eq!(params.lfo_shape.value(), dsp::LfoShape::Sine.index());
        assert_eq!(params.sweep_law.value(), dsp::SweepLaw::Log.index());
    }

    #[test]
    fn every_position_fits_the_parameter_that_carries_it() {
        // The selector is one float and `STAGES` is its legend: a position the
        // parameter cannot carry would be a position no host can load, and a
        // position past the parameter's own end would be silently unreachable.
        let params = PhaseParams::default();
        let last = (dsp::STAGES.len() - 1) as f32;
        assert_eq!(dsp::stages_of(last), *dsp::STAGES.last().unwrap());
        assert!(params.mode.range().normalize(last) <= 1.0);
        assert!(params.mode.range().normalize(0.0) >= 0.0);
        // Beyond the end the selector clamps rather than wraps — the same total
        // promise the parameter makes to a hand-typed settings file.
        assert_eq!(dsp::stages_of(99.0), 10);
        assert_eq!(dsp::stages_of(-7.0), 2);
    }

    #[test]
    fn a_switch_offers_its_two_positions_and_shows_the_one_it_is_on() {
        // A host prints a parameter's `Display` and lets a player type a value
        // back in, so the two names are part of what a host sees — and the
        // range must hold exactly those two positions, with the default sitting
        // inside it. The same arrangement nice-pi-face and nice-echo run for
        // every switch they publish.
        let params = PhaseParams::default();
        let IntRange::Linear { min, max } = params.feedback.range() else {
            panic!("a switch is a linear integer range");
        };
        assert_eq!((min, max), (0, FEEDBACK_POSITIONS.len() as i32 - 1));
        assert_eq!(
            nice_plugin::controls::int_bounds(&params.feedback),
            (min, max)
        );
        assert_eq!(params.feedback.value(), 0);
        assert_eq!(format!("{}", params.feedback), "OFF");
        // Names are unique, or a typed value would be a coin toss between two
        // positions.
        for (i, a) in FEEDBACK_POSITIONS.iter().enumerate() {
            for b in FEEDBACK_POSITIONS[i + 1..].iter() {
                assert_ne!(a.to_lowercase(), b.to_lowercase(), "{a} vs {b}");
            }
        }
    }

    #[cfg(feature = "standalone")]
    #[test]
    fn saved_moves_seed_the_cells_and_silence_keeps_the_defaults() {
        let plugin = PhasePlugin::default();
        let defaults = plugin.shared.controls();
        seed_standalone_params(
            &plugin.shared,
            &plugin.params,
            &settings::PhasePreferences {
                speed: Some(2.5),
                mode: Some(2.0),
                feedback: Some(1),
                lfo_shape: Some(1),
                sweep_law: Some(1),
                depth: Some(0.6),
                mix: Some(0.4),
                out_db: Some(3.5),
            },
        );
        let seeded = plugin.shared.controls();
        // Tolerance, not identity: seeding walks the parameter's own
        // normalize/unnormalize round-trip, and a knob stored as a fraction
        // of its symmetric range need not come back bit for bit.
        let close = |a: f32, b: f32| (a - b).abs() <= 0.01f32.max(a.abs() * 1e-3);
        assert!(close(seeded.speed, 2.5));
        assert!(close(seeded.mode, 2.0));
        assert!(seeded.feedback, "a saved closed switch comes back closed");
        assert_eq!(
            seeded.shape,
            dsp::LfoShape::Triangle,
            "and so does a saved shape"
        );
        assert_eq!(seeded.law, dsp::SweepLaw::Linear, "and so does a saved law");
        assert!(close(seeded.depth, 0.6));
        assert!(close(seeded.mix, 0.4));
        assert!(close(seeded.gain_db, 3.5));
        // A knob never moved keeps the parameter's own default: the file
        // records moves, it does not restate the plugin.
        let untouched = PhasePlugin::default();
        seed_standalone_params(
            &untouched.shared,
            &untouched.params,
            &settings::PhasePreferences::default(),
        );
        assert_eq!(untouched.shared.controls().speed, defaults.speed);
        assert!(!untouched.shared.controls().feedback);
        // A hand-edited file cannot push a parameter off its range; the
        // round-trip clamps the way a host's write would have, and the switch
        // clamps to one of its two positions rather than inventing a third.
        seed_standalone_params(
            &plugin.shared,
            &plugin.params,
            &settings::PhasePreferences {
                out_db: Some(900.0),
                mode: Some(99.0),
                feedback: Some(-4),
                ..Default::default()
            },
        );
        assert_eq!(plugin.shared.out_db.load(), 12.0);
        assert_eq!(plugin.shared.mode.load(), 3.0);
        assert_eq!(plugin.shared.feedback.load(), 0);
        // The selector's answer is a position either way: ten sections at the
        // clamped end, and the clamped switch is still a switch.
        assert_eq!(dsp::stages_of(plugin.shared.mode.load()), 10);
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
}
