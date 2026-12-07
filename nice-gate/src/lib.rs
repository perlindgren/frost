//! Nice Gate: a level-sensing noise gate as a CLAP/VST3 plugin, with a
//! frost editor. The DSP lives in [`dsp`]; this file is the interface to
//! the host — parameters the host can automate, a shared view of the
//! metering, the gate's state and its waveform history for the editor, and
//! the two plugin-API identities.
#![deny(unsafe_code)]

mod dsp;
mod editor;
#[cfg(feature = "standalone")]
pub mod settings;
#[cfg(feature = "standalone")]
pub mod standalone;
mod ui;

use crossbeam::atomic::AtomicCell;
use editor::GateEditor;
use nice_common::meter::block_stats;
use nice_common::meter::feed::MeterCells;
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

use nice_plug::prelude::*;

/// Set once by the standalone binary before the plugin is built, and read on
/// every side of the boundary ever after. nice-plug's `FloatParam` has no
/// public setter — only a host's `GuiContext` may write one — so without a
/// host the shared cells below are the parameters' truth, and the places
/// that would otherwise defer to a host ask this flag instead. Like
/// nice-wah and nice-tuner, the plugin code itself is one codebase; only the
/// question "who owns the numbers" changes.
pub static STANDALONE_MODE: AtomicBool = AtomicBool::new(false);

/// Frames of the input the editor can look back on. Four kilobytes' worth
/// of mono history is ~85 ms at 48 kHz — longer than the slowest release
/// the lever can dial, so the face can always watch a whole fade die, and
/// the CRT paints a whole window of it from a max-hold over its columns.
pub const WAVE_FRAMES: usize = 4096;
const WAVE_MASK: u32 = (WAVE_FRAMES - 1) as u32;

/// What the audio thread publishes for the editor, and nothing more: in a
/// host the editor reads and writes the parameters themselves through the
/// host's parameter API, so only the numbers born inside `process()` need a
/// crossing. Every field is an atomic cell of a single value — the audio
/// thread must never block behind the UI, and a torn meter reading is not
/// worth a lock.
pub struct GateSharedState {
    /// The two meter readings and the stamp of the last publish, on the
    /// crossing every plugin panel shares (`nice_common::meter::feed`).
    pub meters: MeterCells,
    /// The applied gain, 1 open and 0 shut: the same number the face
    /// morphs its phosphor on, green to amber.
    pub gain: AtomicCell<f32>,
    /// The detector's reading in decibels — what the CRT's threshold line
    /// is measured against, published so the face can print the number
    /// without recomputing the follower.
    pub level_db: AtomicCell<f32>,
    /// The two parameters as the two threads last saw them. In a host
    /// `process()` mirrors these from the parameters each block, so they
    /// say what the door actually ran on. In standalone the mirror is
    /// skipped and these cells are the parameters' truth: nice-plug gives
    /// a parameter no public setter, so a hostless app has no other door
    /// to write through, and the view writes these cells directly.
    pub threshold_db: AtomicCell<f32>,
    pub release_ms: AtomicCell<f32>,
    /// The input's last [`WAVE_FRAMES`] frames, rectified and channel-maxed
    /// — the absolute value the CRT draws — one atomic `f32` per frame in a
    /// power-of-two ring. The tuner's scope needed *every* frame for its
    /// period detection and so runs an rtrb ring the UI drains; the gate's
    /// scope wants only the freshest window, and a ring whose old end is
    /// simply overwritten says so in its shape: no drain, no backlog, no
    /// consumer to park while no editor is open. The UI thread reads what
    /// the audio thread last wrote, one whole `f32` at a time — a frame
    /// caught mid-write is a frame whose neighbour moved, which a scope
    /// painting at sixty hertz cannot see and a lock could not prevent.
    wave: Vec<AtomicU32>,
    /// The ring's write cursor, wrapping freely; `wave_at(0)` is the newest.
    wave_pos: AtomicU32,
    /// The block size the standalone pump last ran, frames; the settings
    /// panel shows it so a player can compare the screen with the dropdown.
    pub buffer_frames: AtomicU32,
    /// Capture frames the transport dropped because this app fell behind,
    /// copied off the transport's own counter by the audio owner.
    pub dropped: AtomicU64,
    logical_size: AtomicCell<LogicalSize<f32>>,
    scale_factor: AtomicCell<f64>,
    open: AtomicBool,
    maximized: AtomicBool,
    /// The caption this panel would like above its window: the kept preset
    /// name plus this frame's news, put here by the view each frame and read
    /// back by `nice_plugin::WindowState::title_suffix` — the platform
    /// renames its own window from it, a host of this family takes it for
    /// the frame above the editor. Echo's law, because a caption is a
    /// caption.
    window_title: Mutex<Option<String>>,
    /// Whether that host took the caption. A host that did has said the
    /// news out loud, and the panel leaves its amber line undrawn; a host
    /// that did not hears the news from the panel's own drawing instead.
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

impl GateSharedState {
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
            threshold_db: self.threshold_db.load(),
            release_ms: self.release_ms.load(),
        }
    }

    /// The other direction: publish what the host's parameters say, so the
    /// cells agree with what the door is about to run on.
    fn publish(&self, controls: &dsp::Controls) {
        self.threshold_db.store(controls.threshold_db);
        self.release_ms.store(controls.release_ms);
    }

    /// The audio thread's side of the scope: append a frame of rectified,
    /// channel-maxed input. Called once per block with the whole block, so
    /// the ring moves in the loops the metering already runs.
    fn publish_wave(&self, frames: &[f32]) {
        let mut pos = self.wave_pos.load(Ordering::Relaxed);
        for &frame in frames {
            self.wave[(pos & WAVE_MASK) as usize].store(frame.to_bits(), Ordering::Relaxed);
            pos = pos.wrapping_add(1);
        }
        self.wave_pos.store(pos, Ordering::Relaxed);
    }

    /// The UI's side: the absolute input level `ago` frames back, newest
    /// first. Reading behind the cursor by more than the ring holds
    /// repeats the oldest frame standing — a scope's left edge may stretch
    /// the past, but never invents one.
    fn wave_at(&self, ago: usize) -> f32 {
        let ago = ago.min(WAVE_FRAMES - 1);
        let pos = self
            .wave_pos
            .load(Ordering::Relaxed)
            .wrapping_sub(ago as u32 + 1);
        f32::from_bits(self.wave[(pos & WAVE_MASK) as usize].load(Ordering::Relaxed))
    }
}

/// The two parameters, each exactly as the host sees it. The gate is one
/// model and says so: there is no voicing to choose and nothing to mode,
/// just the level the door stands at and the time it takes to fall.
#[derive(Params)]
pub struct GateParams {
    /// The gate level, decibels full scale: the panel's floor to unity.
    #[id = "threshold_db"]
    pub threshold_db: FloatParam,
    /// The release, milliseconds: the time the fall from 0 dB takes.
    #[id = "release_ms"]
    pub release_ms: FloatParam,

    /// The slot this panel last saved into or loaded from — the name the
    /// header shows. Not a parameter no host turns: it is the plugin's own
    /// state, written down beside the parameters by every DAW and the rack
    /// and brought back with the session, so a reopened panel opens knowing
    /// its own name. The standalone keeps the same name in its settings
    /// file. Echo's law, word for word, because a name is a name.
    #[persist = "current_preset"]
    pub current_preset: std::sync::RwLock<Option<String>>,
}

impl Default for GateParams {
    fn default() -> Self {
        Self {
            threshold_db: FloatParam::new(
                "Threshold",
                dsp::DOUBLE_CLICK_THRESHOLD_DB,
                FloatRange::Linear {
                    min: dsp::FLOOR_DB,
                    max: 0.0,
                },
            )
            .with_unit(" dB"),
            release_ms: FloatParam::new(
                "Release",
                dsp::RELEASE_DEFAULT_MS,
                FloatRange::Linear {
                    min: 0.0,
                    max: dsp::RELEASE_MAX_MS,
                },
            )
            .with_unit(" ms"),
            current_preset: std::sync::RwLock::new(None),
        }
    }
}

impl GateParams {
    /// The DSP's reading of the parameter set. Called at the top of each
    /// block: parameter reads are atomic loads, and taking the whole set at
    /// once is what lets the door's sample loop touch no atomics at all.
    fn controls(&self) -> dsp::Controls {
        dsp::Controls {
            threshold_db: self.threshold_db.value(),
            release_ms: self.release_ms.value(),
        }
    }
}

pub struct GatePlugin {
    params: Arc<GateParams>,
    shared: Arc<GateSharedState>,
    gate: dsp::Gate,
    /// True-peak tracking of what arrives and what leaves, one estimator
    /// per channel, kept alive between blocks for the reason in
    /// [`block_stats`].
    tp_in: [TruePeak; 2],
    tp_out: [TruePeak; 2],
    /// Per-frame rectified input, staged block by block for the scope ring
    /// so the crossing is fed once per block rather than once per sample.
    wave: [f32; dsp::BLOCK],
}

/// Seed the shared cells from the saved standalone preferences. A `None`
/// preference keeps the parameter's own default, so the settings file can
/// stay a record of moves rather than a snapshot of everything; a value
/// outside the parameter's range is clamped exactly as a host's write would
/// be, because a hand-edited RON is a user error, not a license to feed the
/// door nonsense.
#[cfg(feature = "standalone")]
pub(crate) fn seed_standalone_params(
    shared: &GateSharedState,
    params: &GateParams,
    prefs: &settings::GatePreferences,
) {
    let seed = |cell: &AtomicCell<f32>, param: &FloatParam, saved| {
        if let Some(value) = saved {
            // The normalize round-trip is the clamp the host would have
            // applied, on whatever curve the parameter uses.
            let t = param.range().normalize(value).clamp(0.0, 1.0);
            cell.store(param.range().unnormalize(t));
        }
    };
    seed(
        &shared.threshold_db,
        &params.threshold_db,
        prefs.threshold_db,
    );
    seed(&shared.release_ms, &params.release_ms, prefs.release_ms);
    // The kept slot rides the same file: a reopened standalone opens
    // knowing its own name, exactly as a restored plugin instance does
    // from the state the host kept beside the parameters.
    if let Ok(mut slot) = params.current_preset.write() {
        *slot = prefs.current_preset.clone();
    }
}

impl Default for GatePlugin {
    fn default() -> Self {
        let params = Arc::new(GateParams::default());
        let shared = Arc::new(GateSharedState {
            meters: MeterCells::new(),
            gain: AtomicCell::new(0.0),
            level_db: AtomicCell::new(dsp::FLOOR_DB),
            threshold_db: AtomicCell::new(params.threshold_db.value()),
            release_ms: AtomicCell::new(params.release_ms.value()),
            wave: (0..WAVE_FRAMES)
                .map(|_| AtomicU32::new(0.0f32.to_bits()))
                .collect(),
            wave_pos: AtomicU32::new(0),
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
                eprintln!("nice-gate: {warning}");
            }
            seed_standalone_params(&shared, &params, &settings.preferences);
        }
        // The rate arrives with `activate`; until then the door idles at a
        // rate any record could have been made at, and it is re-tuned there.
        let gate = dsp::Gate::new(44_100.0, &shared.controls());
        Self {
            params,
            shared,
            gate,
            tp_in: [TruePeak::new(); 2],
            tp_out: [TruePeak::new(); 2],
            wave: [0.0; dsp::BLOCK],
        }
    }
}

use crate::ui::{DESIGN_H, DESIGN_W};

/// The editor's proportions in one place, as every nice panel keeps them:
/// the design canvas named in [`ui`], its minimum, and the ratio the window
/// is locked to.
const MIN_SIZE: LogicalSize<f32> = LogicalSize::new(480.0, 480.0 * DESIGN_H / DESIGN_W);
const DEFAULT_SIZE: LogicalSize<f32> = LogicalSize::new(DESIGN_W, DESIGN_H);
const RESIZE_HINT: ResizeHint = ResizeHint {
    preserve_aspect_ratio: true,
    ..ResizeHint::resizable()
        .with_min_logical_size(MIN_SIZE)
        .with_aspect_ratio(DESIGN_W as u32, DESIGN_H as u32)
};

impl Plugin for GatePlugin {
    const NAME: &'static str = "Nice Gate";
    const VENDOR: &'static str = "frost developers";
    const URL: &'static str = "https://github.com/perlindgren/frost";
    const EMAIL: &'static str = "";
    const VERSION: &'static str = env!("CARGO_PKG_VERSION");

    /// Stereo first — a gate lives on the channel a console hands it,
    /// and the bus pair is the shape most consoles hand a gate — and
    /// mono next, because a door fits whatever bus it is hung on. The
    /// host picks one before it activates: a rack wiring this card into
    /// a mono lane selects the mono entry and the plugin then answers
    /// mono in every port question, and the linked detector behind
    /// [`dsp::Gate`] keeps whatever lanes arrived moving as one door —
    /// it opens on the louder of the two and, given one lane, opens on
    /// it. Mono in is mono out, stereo in is stereo out; the plugin
    /// never widens or folds.
    const AUDIO_IO_LAYOUTS: &'static [AudioIOLayout] = &[
        AudioIOLayout {
            main_input_channels: NonZeroU32::new(2),
            main_output_channels: NonZeroU32::new(2),
            ..AudioIOLayout::const_default()
        },
        AudioIOLayout {
            main_input_channels: NonZeroU32::new(1),
            main_output_channels: NonZeroU32::new(1),
            ..AudioIOLayout::const_default()
        },
    ];

    type Editor = GateEditor;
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
        self.gate.set_rate(config.sample_rate);
        true
    }

    fn reset(&mut self) {
        self.gate.reset();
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
        // would overwrite what the lever or the CRT just wrote.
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
            // The gate's truth is the whole pair at once: one linked
            // decision, one gain, both lanes. The mutable view of the
            // output scratch lives only for the call; what follows reads
            // the plate as a whole again.
            {
                let inputs: [&[f32]; 2] = [&input[0], &input[1]];
                let mut lanes = output.iter_mut();
                let (first, second) = (
                    lanes.next().expect("two lanes"),
                    lanes.next().expect("two lanes"),
                );
                let mut outputs: [&mut [f32]; 2] = [first, second];
                self.gate.process(
                    &controls,
                    &inputs[..channels.min(2)],
                    &mut outputs[..channels.min(2)],
                );
            }
            // The scope's frames, staged block by block: the rectified
            // maximum of what arrived, which is the very quantity the door
            // judged — one line for the eye, one for the gate, no second
            // truth to drift.
            for (frame, slot) in self.wave[..n].iter_mut().enumerate() {
                let mut level = input[0][frame].abs();
                if channels > 1 {
                    level = level.max(input[1][frame].abs());
                }
                *slot = level;
            }
            self.shared.publish_wave(&self.wave[..n]);
            let (energy, peak) = block_stats(&output, channels, n, &mut self.tp_out);
            output_energy += energy;
            output_peak = output_peak.max(peak);
            count += n;
            for (channel, out) in block.into_iter().enumerate().take(channels) {
                out.copy_from_slice(&output[channel][..n]);
            }
        }
        if count > 0 {
            self.shared
                .publish_wave(&self.wave[..count.min(dsp::BLOCK)]);
            self.shared.gain.store(self.gate.gain());
            self.shared.level_db.store(self.gate.level_db());
            // The metering is the same pass the door just ran, published
            // through the shared `meter::feed` crossing every panel reads.
            self.shared
                .meters
                .publish(count, input_energy, input_peak, output_energy, output_peak);
        }
        ProcessStatus::Normal
    }
}

impl ClapPlugin for GatePlugin {
    const CLAP_ID: &'static str = "com.frost.nice-gate";
    const CLAP_DESCRIPTION: Option<&'static str> =
        Some("A level-sensing noise gate with a log-scale CRT");
    const CLAP_MANUAL_URL: Option<&'static str> =
        Some("https://github.com/perlindgren/frost/blob/main/docs/plugin-inspiration.md");
    const CLAP_SUPPORT_URL: Option<&'static str> = None;
    const CLAP_FEATURES: &'static [ClapFeature] = &[ClapFeature::AudioEffect, ClapFeature::Gate];
}

impl Vst3Plugin for GatePlugin {
    const VST3_CLASS_ID: [u8; 16] = *b"FrostNiceGate001";
    const VST3_SUBCATEGORIES: &'static [Vst3SubCategory] =
        &[Vst3SubCategory::Fx, Vst3SubCategory::Dynamics];
}

nice_export_clap!(GatePlugin);
nice_export_vst3!(GatePlugin);

/// A bare shared state for the tests that only need the crossing — the
/// ring, the cells — and no plugin behind them. Test-only: nothing that
/// ships gets to invent a shared state outside `Default`.
#[cfg(test)]
pub(crate) fn test_shared() -> Arc<GateSharedState> {
    Arc::new(GateSharedState {
        meters: MeterCells::new(),
        gain: AtomicCell::new(0.0),
        level_db: AtomicCell::new(dsp::FLOOR_DB),
        threshold_db: AtomicCell::new(dsp::DOUBLE_CLICK_THRESHOLD_DB),
        release_ms: AtomicCell::new(dsp::RELEASE_DEFAULT_MS),
        wave: (0..WAVE_FRAMES)
            .map(|_| AtomicU32::new(0.0f32.to_bits()))
            .collect(),
        wave_pos: AtomicU32::new(0),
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
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_host_sees_exactly_the_parameters_we_promised() {
        // The parameter ids are the wire format of every automation a host
        // has ever written; renaming one silently orphans a session. This
        // test exists to make that loud.
        let plugin = GatePlugin::default();
        let map = plugin.params().param_map();
        let mut ids: Vec<&str> = map.iter().map(|(id, _, _)| id.as_str()).collect();
        ids.sort_unstable();
        assert_eq!(ids, ["release_ms", "threshold_db"]);
    }

    #[test]
    fn the_door_offers_stereo_first_and_mono_next() {
        // The rack asks and the door answers: both bus shapes are on
        // the list, the console pair first so every host defaults to it
        // before it is asked otherwise, and the mono entry narrowing
        // both directions — a door never hears more lanes than it
        // speaks back with, and never fewer.
        let layouts = GatePlugin::AUDIO_IO_LAYOUTS;
        let width = |l: &AudioIOLayout| {
            (
                l.main_input_channels.map(|c| c.get()),
                l.main_output_channels.map(|c| c.get()),
            )
        };
        assert_eq!(layouts.len(), 2, "a stereo default and a mono answer");
        assert_eq!(
            width(&layouts[0]),
            (Some(2), Some(2)),
            "stereo is the default"
        );
        assert_eq!(
            width(&layouts[1]),
            (Some(1), Some(1)),
            "mono narrows both ways"
        );
        for layout in layouts {
            assert!(
                layout.aux_input_ports.is_empty() && layout.aux_output_ports.is_empty(),
                "one door on one bus, no side-chain lane"
            );
        }
    }

    #[test]
    fn the_defaults_are_the_double_clicks() {
        // The panel's two forget-buttons promise -60 dB and 20 ms, and the
        // parameters carry the very same pair out of the box — the promise
        // and the product are one number each.
        let params = GateParams::default();
        assert_eq!(params.threshold_db.value(), dsp::DOUBLE_CLICK_THRESHOLD_DB);
        assert_eq!(params.threshold_db.value(), -60.0);
        assert_eq!(params.release_ms.value(), dsp::RELEASE_DEFAULT_MS);
        assert_eq!(params.release_ms.value(), 20.0);
    }

    #[test]
    fn publishing_leaves_the_cells_saying_what_the_door_runs_on() {
        // The host half of the deal: `process()` publishes the parameters
        // before reading the cells, so the DSP and the editor answer to one
        // set of numbers even while a host automates them mid-block.
        let plugin = GatePlugin::default();
        let mut controls = plugin.params.controls();
        controls.threshold_db = -42.5;
        controls.release_ms = 87.5;
        plugin.shared.publish(&controls);
        let read = plugin.shared.controls();
        assert_eq!(read.threshold_db, -42.5);
        assert_eq!(read.release_ms, 87.5);
    }

    #[test]
    fn the_wave_ring_reads_back_newest_first() {
        // The scope's one crossing, checked as a contract: what the audio
        // side pushes in order, the UI side reads back in age order, and a
        // walk older than the ring repeats its oldest standing frame
        // instead of inventing silence or wrapping to the new end.
        let state = test_shared();
        state.publish_wave(&[0.25, 0.5, 1.0]);
        assert_eq!(state.wave_at(0), 1.0);
        assert_eq!(state.wave_at(1), 0.5);
        assert_eq!(state.wave_at(2), 0.25);
        // A full wrap: every slot 0.75, then the ages read it back and the
        // deep past clamps to the oldest slot, never to a zero nobody wrote.
        state.publish_wave(&[0.75f32; WAVE_FRAMES]);
        assert_eq!(state.wave_at(0), 0.75);
        assert_eq!(state.wave_at(WAVE_FRAMES - 1), 0.75);
        assert_eq!(
            state.wave_at(WAVE_FRAMES * 3),
            0.75,
            "the deep past repeats"
        );
    }

    #[test]
    fn the_editor_ratio_is_the_design_canvas_ratio() {
        // One place states the proportions, and the window lock states
        // them the same way — the law nice-tuner wrote, kept here too.
        const { assert!(RESIZE_HINT.preserve_aspect_ratio) };
        assert_eq!(
            (
                RESIZE_HINT.aspect_ratio_width,
                RESIZE_HINT.aspect_ratio_height
            ),
            (DESIGN_W as u32, DESIGN_H as u32)
        );
        let default = GatePlugin::default();
        let size = default.shared.logical_size();
        assert_eq!((size.width, size.height), (DESIGN_W, DESIGN_H));
        assert!(
            (MIN_SIZE.height - MIN_SIZE.width * DESIGN_H / DESIGN_W).abs() < 1e-3,
            "the minimum sits on the locked ratio too"
        );
    }

    #[cfg(feature = "standalone")]
    #[test]
    fn saved_moves_seed_the_cells_and_silence_keeps_the_defaults() {
        let plugin = GatePlugin::default();
        let defaults = plugin.shared.controls();
        seed_standalone_params(
            &plugin.shared,
            &plugin.params,
            &settings::GatePreferences {
                threshold_db: Some(-48.0),
                release_ms: Some(66.0),
                current_preset: Some("soft door".into()),
            },
        );
        let seeded = plugin.shared.controls();
        assert_eq!(seeded.threshold_db, -48.0);
        assert_eq!(seeded.release_ms, 66.0);
        // The kept slot seeds too: the standalone opens knowing its name.
        assert_eq!(
            plugin.params.current_preset.read().unwrap().as_deref(),
            Some("soft door")
        );
        // A control the file never mentions keeps the parameter's own
        // default: the file records moves, it does not restate the plugin.
        // A fresh plugin, because that is the only situation a seed runs
        // in — the cells of a started session are the running truth.
        let fresh = GatePlugin::default();
        seed_standalone_params(
            &fresh.shared,
            &fresh.params,
            &settings::GatePreferences {
                threshold_db: Some(-48.0),
                release_ms: None,
                ..Default::default()
            },
        );
        assert_eq!(fresh.shared.threshold_db.load(), -48.0);
        assert_eq!(fresh.shared.release_ms.load(), defaults.release_ms);
        assert_eq!(fresh.params.current_preset.read().unwrap().as_deref(), None);
        // A hand-edited file cannot push a parameter off its range; the
        // round-trip clamps the way a host's write would have.
        let edited = GatePlugin::default();
        seed_standalone_params(
            &edited.shared,
            &edited.params,
            &settings::GatePreferences {
                threshold_db: Some(40.0),
                release_ms: Some(-9.0),
                ..Default::default()
            },
        );
        assert_eq!(edited.shared.threshold_db.load(), 0.0);
        assert_eq!(edited.shared.release_ms.load(), 0.0);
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
