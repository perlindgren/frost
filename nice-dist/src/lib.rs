//! Nice Dist: independent overdrive models. Inspiration and source mapping:
//! `docs/plugin-inspiration.md`; model names do not claim manufacturer affiliation.
#![deny(unsafe_code)]

const BLOCK: usize = 128;
pub mod controls;
pub mod dsp;
use nice_common::oversample::Oversampling;
mod editor;
#[cfg(feature = "standalone")]
pub mod settings;
#[cfg(feature = "standalone")]
pub mod standalone;
mod ui;

use crossbeam::atomic::AtomicCell;
use editor::DistEditor;
use nice_common::meter::block_stats;
use nice_common::meter::feed::MeterCells;
use nice_common::true_peak::TruePeak;
use nice_plug::editor::dpi::LogicalSize;
use nice_plug::params::InternalParamMut;
use std::num::NonZeroU32;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
};

#[cfg(feature = "standalone")]
pub use nice_common::devices;
use std::sync::Mutex;

/// Standalone owns the shared control cells; a plugin host owns the parameters.
pub static STANDALONE_MODE: AtomicBool = AtomicBool::new(false);

/// The narrowest window the distortion accepts — the type's floor. The editor
/// is aspect-locked to the design canvas, so the height follows from the
/// width, and this width is the one at which the panel's `fit` bottoms at
/// 0.85: the smallest numerals on it (the knobs' readouts, fourteen canvas
/// units) print at 11.9 px and the smallest words — the meter captions,
/// eleven units — at 9.35. Below that the type turns to texture, which is
/// the only thing a minimum exists to prevent. The equaliser's floor, the
/// same 0.85 of the design canvas and the same reasoning — and stated as
/// that fraction, so the minimum grows whenever the canvas does.
const MIN_SIZE: LogicalSize<f32> = LogicalSize::new(0.85 * ui::DESIGN_W, 0.85 * ui::DESIGN_H);
const DEFAULT_SIZE: LogicalSize<f32> = LogicalSize::new(ui::DESIGN_W, ui::DESIGN_H);
/// The editor keeps the design canvas's proportions: standalone windows hold
/// the ratio (a native drag lock where the platform wrapper offers it, an
/// after-the-fact correction everywhere else), hosted resize negotiation gets
/// the same constraint through nice-plug, and a native maximize lifts the lock
/// for as long as it lasts (`WindowState::resize_hint` in editor.rs).
const RESIZE_HINT: ResizeHint = ResizeHint {
    preserve_aspect_ratio: true,
    ..ResizeHint::resizable()
        .with_min_logical_size(MIN_SIZE)
        .with_aspect_ratio(ui::DESIGN_W as u32, ui::DESIGN_H as u32)
};

/// The size a stored width asks for on restart: the width is the player's
/// decision and survives (clamped to what the face can be drawn in), the
/// height is derived from the canvas's own ratio. A stored height is
/// history — the window may have been maximized, or predates the lock,
/// when it was written — and a window that OPENS off the locked ratio
/// gives every resize the window answers a previous to argue with, which
/// is the noise. nice-tuner's law, the equaliser's, this panel's numbers.
#[cfg(feature = "standalone")]
pub(crate) fn restored_editor_size(width: f32, _height: f32) -> LogicalSize<f32> {
    let width = width.max(MIN_SIZE.width);
    LogicalSize::new(width, width * ui::DESIGN_H / ui::DESIGN_W)
}

use nice_plug::prelude::*;

pub struct DistSharedState {
    /// The four meter readings and the stamp of the last publish, on the
    /// crossing every plugin panel shares (`nice_common::meter::feed`).
    pub meters: MeterCells,
    pub drive: AtomicCell<f32>,
    pub tone: AtomicCell<f32>,
    pub output: AtomicCell<f32>,
    pub variant: AtomicCell<i32>,
    pub oversampling: AtomicCell<i32>,
    /// `controls::Pad` as saved: 0 direct, 1 pad, 2 a clean ninth,
    /// 3 a clean twenty-seventh, 4 a clean fourteen. Every box reads
    /// it — the two boxes built for a bare pickup at the jack's own
    /// impedance, the buffered seven as one clean share of it.
    pub pad: AtomicCell<i32>,
    /// `controls::Build` as saved: 0 germanium, 1 silicon. Only the Face
    /// has two transistor tables to pick between and reads it.
    pub build: AtomicCell<i32>,
    pub buffer_frames: AtomicU32,
    pub dropped: AtomicU64,
    logical_size: AtomicCell<LogicalSize<f32>>,
    scale_factor: AtomicCell<f64>,
    open: AtomicBool,
    /// Whether the standalone window is currently natively maximized. A
    /// maximize owns the outer rectangle, so the aspect lock lifts for as
    /// long as it lasts and a restore puts it back — `resize_hint` in
    /// editor.rs reads this; nice-plugin writes it through
    /// `WindowState::maximized_changed`.
    editor_maximized: AtomicBool,
    /// The caption suffix this panel asked for last frame — the slot's
    /// name and the news behind it — which the window layer reads through
    /// `WindowState::title_suffix`, renames the standalone window from, and
    /// offers to the host when a host owns the frame instead.
    window_title: Mutex<Option<String>>,
    #[cfg(feature = "standalone")]
    window_pos: Mutex<Option<(i32, i32)>>,
    #[cfg(feature = "standalone")]
    #[cfg_attr(not(all(windows, feature = "unsafe")), allow(dead_code))]
    pending_geom: Mutex<Option<(i32, i32)>>,
}

impl DistSharedState {
    fn logical_size(&self) -> LogicalSize<f32> {
        self.logical_size.load()
    }
    fn scale_factor(&self) -> f64 {
        self.scale_factor.load()
    }

    fn controls(&self) -> dsp::Controls {
        dsp::Controls {
            drive: self.drive.load(),
            tone: self.tone.load(),
            level: self.output.load(),
        }
    }
    fn publish(&self, params: &DistParams) {
        self.drive.store(params.drive.value());
        self.tone.store(params.tone.value());
        self.output.store(params.output.value());
        self.variant.store(params.variant.value());
        self.oversampling.store(params.oversampling.value());
        self.pad.store(params.pad.value());
        self.build.store(params.build.value());
    }
}

/// Saved knob positions reserved for the future DSP implementation.
#[derive(Params)]
pub struct DistParams {
    #[id = "drive"]
    pub drive: FloatParam,
    #[id = "tone"]
    pub tone: FloatParam,
    #[id = "level"]
    pub output: FloatParam,
    #[id = "variant"]
    pub variant: IntParam,
    #[id = "oversampling"]
    pub oversampling: IntParam,
    #[id = "pad"]
    pub pad: IntParam,
    #[id = "build"]
    pub build: IntParam,
    /// The Face solver's two hidden numbers, published for a host that knows
    /// to ask: Newton steps per tick smoothed over about half a second, and
    /// the worst single tick held for about two, both normalized against the
    /// solver's own pass cap so the wire answers in the 0..1 every CLAP value
    /// keeps. They travel exactly as a nested rack's published widths do —
    /// hidden, non-automatable, named on the wire — and Nice Rack's ledger is
    /// the ear that asks (`PUBLISHED_SOLVER_LOAD` there). Saved and restored
    /// like any parameter, and re-said by the very next audio block.
    #[id = "solver_load"]
    pub solver_load: FloatParam,
    /// See [`DistParams::solver_load`].
    #[id = "solver_peak"]
    pub solver_peak: FloatParam,

    /// The slot this panel last saved into or loaded from — the name the
    /// title line shows. Not a parameter no host turns: it is the plugin's
    /// own state, written down beside the parameters by every DAW and the
    /// rack and brought back with the session, so a reopened panel opens
    /// knowing its own name. The standalone keeps the same name in its
    /// settings file.
    #[persist = "current_preset"]
    pub current_preset: std::sync::RwLock<Option<String>>,
}
impl Default for DistParams {
    fn default() -> Self {
        Self {
            drive: FloatParam::new("Drive", 0.5, FloatRange::Linear { min: 0.0, max: 1.0 }),
            tone: FloatParam::new("Tone", 0.5, FloatRange::Linear { min: 0.0, max: 1.0 }),
            output: FloatParam::new("Level", 0.5, FloatRange::Linear { min: 0.0, max: 1.0 }),
            oversampling: IntParam::new("Oversampling", 3, IntRange::Linear { min: 0, max: 3 })
                .with_value_to_string(Arc::new(|i| Oversampling::from_index(i).label().into()))
                .non_automatable(),
            pad: IntParam::new("Input Pad", 0, IntRange::Linear { min: 0, max: 4 })
                .with_value_to_string(Arc::new(|i| controls::Pad::from_index(i).label().into()))
                .with_string_to_value(Arc::new(|text| {
                    controls::Pad::parse_label(text).map(|p| p.index())
                }))
                .non_automatable(),
            build: IntParam::new("Transistor Build", 0, IntRange::Linear { min: 0, max: 1 })
                .with_value_to_string(Arc::new(|i| controls::Build::from_index(i).label().into()))
                .with_string_to_value(Arc::new(|text| {
                    controls::Build::ALL
                        .iter()
                        .copied()
                        .find(|b| b.label().eq_ignore_ascii_case(text.trim()))
                        .map(|b| b.index())
                }))
                .non_automatable(),
            // The model parameter carries the saved indices, and this series
            // has a deliberate hole (index 6 arrives later); the range must
            // reach the highest index in ALL, not count its rows.
            variant: IntParam::new(
                "Model",
                0,
                IntRange::Linear {
                    min: 0,
                    max: controls::Variant::ALL
                        .iter()
                        .map(|model| model.index())
                        .max()
                        .unwrap_or(0),
                },
            )
            .with_value_to_string(Arc::new(|index| {
                controls::Variant::from_index(index).label().into()
            }))
            .with_string_to_value(Arc::new(|text| {
                controls::Variant::parse_label(text).map(|mode| mode.index())
            }))
            .non_automatable(),
            solver_load: FloatParam::new(
                "Solver load",
                0.0,
                FloatRange::Linear {
                    min: 0.0,
                    max: dsp::MAX_PASSES as f32,
                },
            )
            .hide()
            .non_automatable(),
            solver_peak: FloatParam::new(
                "Solver peak",
                0.0,
                FloatRange::Linear {
                    min: 0.0,
                    max: dsp::MAX_PASSES as f32,
                },
            )
            .hide()
            .non_automatable(),
            current_preset: std::sync::RwLock::new(None),
        }
    }
}

pub struct DistPlugin {
    params: Arc<DistParams>,
    shared: Arc<DistSharedState>,
    effect: dsp::Dist,
    tp_in: [TruePeak; 2],
    tp_out: [TruePeak; 2],
}

#[cfg(feature = "standalone")]
pub(crate) fn seed_standalone_params(
    shared: &DistSharedState,
    params: &DistParams,
    prefs: &settings::DistPreferences,
) {
    let seed = |cell: &AtomicCell<f32>, param: &FloatParam, saved| {
        if let Some(value) = saved {
            let t = param.range().normalize(value).clamp(0.0, 1.0);
            cell.store(param.range().unnormalize(t));
        }
    };
    seed(&shared.drive, &params.drive, prefs.drive);
    seed(&shared.tone, &params.tone, prefs.tone);
    seed(&shared.output, &params.output, prefs.output);
    if let Some(factor) = prefs.oversampling {
        shared
            .oversampling
            .store(Oversampling::from_factor(factor).index());
    }
    if let Some(factor) = prefs.variant {
        shared
            .variant
            .store(controls::Variant::from_number(factor).index());
    }
    if let Some(index) = prefs.pad {
        shared.pad.store(index.min(4) as i32);
    }
    if let Some(index) = prefs.build {
        shared.build.store(index.min(1) as i32);
    }
    // The preset's name is state rather than a control: nothing to seed in
    // the cells, only the name for the title line to show.
    if let Some(name) = prefs.current_preset.clone() {
        *params
            .current_preset
            .write()
            .expect("Poisoned RwLock on write") = Some(name);
    }
}

impl Default for DistPlugin {
    fn default() -> Self {
        let params = Arc::new(DistParams::default());
        let shared = Arc::new(DistSharedState {
            meters: MeterCells::new(),
            drive: AtomicCell::new(params.drive.value()),
            tone: AtomicCell::new(params.tone.value()),
            output: AtomicCell::new(params.output.value()),
            variant: AtomicCell::new(params.variant.value()),
            oversampling: AtomicCell::new(params.oversampling.value()),
            pad: AtomicCell::new(params.pad.value()),
            build: AtomicCell::new(params.build.value()),
            buffer_frames: AtomicU32::new(0),
            dropped: AtomicU64::new(0),
            logical_size: AtomicCell::new(DEFAULT_SIZE),
            scale_factor: AtomicCell::new(1.0),
            open: AtomicBool::new(false),
            editor_maximized: AtomicBool::new(false),
            window_title: Mutex::new(None),
            #[cfg(feature = "standalone")]
            window_pos: Mutex::new(None),
            #[cfg(feature = "standalone")]
            pending_geom: Mutex::new(None),
        });
        #[cfg(feature = "standalone")]
        if STANDALONE_MODE.load(Ordering::Relaxed) {
            let (settings, warning) = settings::Settings::load();
            if let Some(warning) = warning {
                eprintln!("nice-dist: {warning}");
            }
            seed_standalone_params(&shared, &params, &settings.preferences);
        }
        let effect = dsp::Dist::new(
            44_100.0,
            &shared.controls(),
            controls::Variant::from_index(shared.variant.load()),
            Oversampling::from_index(shared.oversampling.load()),
            controls::Pad::from_index(shared.pad.load()),
            controls::Build::from_index(shared.build.load()),
        );
        Self {
            params,
            shared,
            effect,
            tp_in: [TruePeak::new(); 2],
            tp_out: [TruePeak::new(); 2],
        }
    }
}

impl Plugin for DistPlugin {
    const NAME: &'static str = "Nice Dist";
    const VENDOR: &'static str = "frost developers";
    const URL: &'static str = "https://github.com/perlindgren/frost";
    const EMAIL: &'static str = "";
    const VERSION: &'static str = env!("CARGO_PKG_VERSION");

    /// Mono in, mono out, and nothing else: the box is mono — one signal
    /// through one distortion circuit — and so is this model. The plugin
    /// neither folds a stereo signal down nor widens a mono one; that width
    /// work belongs to the host and the rack, which is exactly why this is
    /// the only layout here.
    const AUDIO_IO_LAYOUTS: &'static [AudioIOLayout] = &[AudioIOLayout {
        main_input_channels: NonZeroU32::new(1),
        main_output_channels: NonZeroU32::new(1),
        ..AudioIOLayout::const_default()
    }];

    type Editor = DistEditor;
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
        if !config.sample_rate.is_finite() || config.sample_rate < 8_000.0 {
            return false;
        }
        if !STANDALONE_MODE.load(Ordering::Relaxed) {
            self.shared.publish(&self.params);
        }
        self.effect = dsp::Dist::new(
            config.sample_rate,
            &self.shared.controls(),
            controls::Variant::from_index(self.shared.variant.load()),
            Oversampling::from_index(self.shared.oversampling.load()),
            controls::Pad::from_index(self.shared.pad.load()),
            controls::Build::from_index(self.shared.build.load()),
        );
        context.set_latency_samples(self.effect.latency());
        true
    }

    fn reset(&mut self) {
        self.effect.set_controls(
            &self.shared.controls(),
            controls::Variant::from_index(self.shared.variant.load()),
            Oversampling::from_index(self.shared.oversampling.load()),
            controls::Pad::from_index(self.shared.pad.load()),
            controls::Build::from_index(self.shared.build.load()),
        );
        self.effect.reset();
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
        if !STANDALONE_MODE.load(Ordering::Relaxed) {
            self.shared.publish(&self.params);
        }
        self.effect.set_controls(
            &self.shared.controls(),
            controls::Variant::from_index(self.shared.variant.load()),
            Oversampling::from_index(self.shared.oversampling.load()),
            controls::Pad::from_index(self.shared.pad.load()),
            controls::Build::from_index(self.shared.build.load()),
        );
        let channels = buffer.channels();
        let mut input = [[0.0f32; BLOCK]; 2];
        let mut input_energy = 0.0f64;
        let mut output_energy = 0.0f64;
        let mut input_peak = 0.0f32;
        let mut output_peak = 0.0f32;
        let mut count = 0usize;
        for (_, block) in buffer.iter_blocks(BLOCK) {
            let n = block.samples();
            for (channel, scratch) in input.iter_mut().enumerate().take(channels) {
                let samples = block.get(channel).unwrap();
                scratch[..n].copy_from_slice(&samples[..n]);
            }
            let (energy, peak) = block_stats(&input, channels, n, &mut self.tp_in);
            input_energy += energy;
            input_peak = input_peak.max(peak);
            let mut output = [[0.0f32; BLOCK]; 2];
            for frame in 0..n {
                // The first channel is the input: the layout guarantees one,
                // and the plugin never folds channels together; width is the
                // host's work, not the pedal's.
                output[0][frame] = self.effect.process(input[0][frame]);
            }
            let (energy, peak) = block_stats(&output, channels, n, &mut self.tp_out);
            output_energy += energy;
            output_peak = output_peak.max(peak);
            count += n;
            for (channel, out) in block.into_iter().enumerate().take(channels) {
                out.copy_from_slice(&output[channel][..n]);
            }
        }
        self.shared
            .meters
            .publish(count, input_energy, input_peak, output_energy, output_peak);
        // What the Face solver costs travels the way a nested rack's widths
        // do: two hidden numbers, asked by name by the one host that reads
        // them. A circuit with no solver says zero, which is that host's cue
        // to say nothing at all.
        let (load, peak) = self.effect.take_solver(count).unwrap_or((0.0, 0.0));
        self.publish_solver(load, peak);
        ProcessStatus::Normal
    }
}

impl DistPlugin {
    /// Say the solver's two numbers out loud on the wire. The crate denies
    /// `unsafe` because nothing else in it should need any; this is the one
    /// place that does, and it says so at the door.
    #[allow(unsafe_code)] // SAFETY: stated at each write below.
    fn publish_solver(&self, load: f32, peak: f32) {
        // SAFETY: the same plain-value write nice-plug's own wrapper makes,
        // to two parameters this plugin made and owns — hidden and
        // non-automatable, so neither has a lane or a host control, and the
        // audio thread that writes them here is the only writer their values
        // have. A host ignoring the flags could race a number the next block
        // re-states anyway; both values sit inside their declared 0..cap
        // range by construction, the solver cannot pay more steps than its
        // cap, and the mean of capped costs cannot outrun the cap either.
        unsafe { self.params.solver_load._internal_set_plain_value(load) };
        // SAFETY: as above.
        unsafe { self.params.solver_peak._internal_set_plain_value(peak) };
    }
}

impl ClapPlugin for DistPlugin {
    const CLAP_ID: &'static str = "com.frost.nice-dist";
    const CLAP_DESCRIPTION: Option<&'static str> = Some(
        "Independent BS808, BS9, OH-1, SH-1, CAT and Clone overdrives; no manufacturer affiliation",
    );
    const CLAP_MANUAL_URL: Option<&'static str> =
        Some("https://github.com/perlindgren/frost/blob/main/docs/plugin-inspiration.md");
    const CLAP_SUPPORT_URL: Option<&'static str> = None;
    const CLAP_FEATURES: &'static [ClapFeature] =
        &[ClapFeature::AudioEffect, ClapFeature::Distortion];
}

impl Vst3Plugin for DistPlugin {
    const VST3_CLASS_ID: [u8; 16] = *b"NiceDistPlugin01";
    const VST3_SUBCATEGORIES: &'static [Vst3SubCategory] =
        &[Vst3SubCategory::Fx, Vst3SubCategory::Distortion];
}

nice_export_clap!(DistPlugin);
nice_export_vst3!(DistPlugin);

#[cfg(test)]
mod parameter_tests {
    use super::*;
    #[test]
    fn variants_and_controls_have_distinct_saved_host_ids() {
        let params = DistParams::default();
        assert_eq!(params.variant.value(), controls::Variant::Bs808.index());
        let mut ids: Vec<_> = params
            .param_map()
            .into_iter()
            .map(|(id, _, _)| id)
            .collect();
        ids.sort();
        assert_eq!(
            ids,
            [
                "build",
                "drive",
                "level",
                "oversampling",
                "pad",
                "solver_load",
                "solver_peak",
                "tone",
                "variant"
            ]
        );
    }

    #[test]
    fn the_solver_publishes_two_hidden_numbers_on_the_wire() {
        use nice_plug::prelude::{Param, ParamFlags};
        let params = DistParams::default();
        assert_eq!(params.solver_load.name(), "Solver load");
        assert_eq!(params.solver_peak.name(), "Solver peak");
        for param in [&params.solver_load, &params.solver_peak] {
            assert!(param.flags().contains(ParamFlags::HIDDEN));
            assert!(param.flags().contains(ParamFlags::NON_AUTOMATABLE));
        }
        // The wire's answer is the solver's cost as a share of its own pass
        // cap — the contract Nice Rack's ledger reads by the same number.
        assert_eq!(
            params
                .solver_load
                .preview_normalized(dsp::MAX_PASSES as f32 / 2.0),
            0.5
        );
        assert_eq!(
            params.solver_peak.preview_plain(0.25),
            dsp::MAX_PASSES as f32 / 4.0
        );
    }

    #[test]
    fn the_model_parameter_reaches_every_model() {
        // A model must be selectable through the host-facing parameter, not
        // just visible in the panel's lists: Small Bluff's saved index 7
        // outran the old literal 0..5 range, and every write through the
        // panel's own clamp — `int_bounds` below, the very bound `set`
        // constrains against — folded the pick into Clone without a word.
        // The range now follows ALL, and this keeps it there for every model
        // that appends.
        let params = DistParams::default();
        let (min, max) = nice_plugin::controls::int_bounds(&params.variant);
        assert_eq!(min, 0);
        for model in controls::Variant::ALL {
            assert!(
                model.index() <= max,
                "{} asks for index {} but the parameter ends at {max}",
                model.label(),
                model.index()
            );
        }
    }

    #[test]
    fn the_window_is_locked_to_the_design_canvas_ratio() {
        // The panel's proportions live in one place: `DESIGN_W`/`DESIGN_H`
        // are the default size, the resize hint's ratio, and the ratio the
        // minimum height is derived from, so a layout change moves the
        // window's proportions with the canvas instead of letterboxing it.
        const { assert!(RESIZE_HINT.preserve_aspect_ratio) };
        assert_eq!(
            (
                RESIZE_HINT.aspect_ratio_width,
                RESIZE_HINT.aspect_ratio_height
            ),
            (ui::DESIGN_W as u32, ui::DESIGN_H as u32)
        );
        assert_eq!(
            (DEFAULT_SIZE.width, DEFAULT_SIZE.height),
            (ui::DESIGN_W, ui::DESIGN_H)
        );
        let ratio = ui::DESIGN_W / ui::DESIGN_H;
        assert!((MIN_SIZE.height - MIN_SIZE.width / ratio).abs() < 1e-3);
    }

    /// The saved width is a decision and survives the restart; the saved
    /// height is history — a maximized window, or one from before the lock,
    /// wrote it. Restoration keeps the first and derives the second from the
    /// locked ratio, so the window opens already wearing the shape every
    /// later resize assumes and no correction has a previous to fight.
    #[cfg(feature = "standalone")]
    #[test]
    fn a_restored_window_reopens_on_the_locked_ratio() {
        let at = restored_editor_size(1_000.0, 20.0);
        assert_eq!((at.width, at.height), (1_000.0, 1_000.0 * 440.0 / 860.0));
        let small = restored_editor_size(300.0, 2.0);
        assert_eq!(small.width, MIN_SIZE.width, "the floor survives");
        assert!(
            (small.height - MIN_SIZE.width / (ui::DESIGN_W / ui::DESIGN_H)).abs() < 1e-3,
            "and the height is derived, never restored"
        );
    }
}
