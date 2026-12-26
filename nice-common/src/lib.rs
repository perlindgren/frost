//! Shared settings, persistence, device discovery, and the machinery a standalone
//! host needs around them: the command endpoint between panel and audio owner,
//! and the rate conversion between two devices. A plugin host owns its devices and
//! its placement; only a standalone application enables `devices` and `standalone`.
//!
//! The undo stack the rack and every plugin panel walk on is here as well
//! (`history`), because this is the one crate both sides already depend on and
//! the folding rules are subtle enough that they should not exist twice.
#![deny(unsafe_code)]

/// Which key press asked for a step back, and the box that request waits in
/// until a frame may run it. Ungated like [`history`], because the rack hears it
/// off winit's events and every plugin panel hears it off baseview's, and the
/// rules of the chord are not allowed to differ between them.
pub mod chord;
#[cfg(feature = "standalone")]
pub mod control;
pub mod dropdown;
/// The arrangements between a hosted editor and the frame its host built —
/// pacing claim, caption offer, keyboard hand. Ungated like [`history`],
/// because the host wants them and every plugin wants them, and they need
/// nothing but a window handle.
pub mod frame;

#[cfg(target_os = "macos")]
pub use macos_metal_view::{
    HostedDragAspect, activate_standalone, editor_work_total, report_editor_work, set_drag_aspect,
    window_layout,
};
/// What a panel or a rack remembers, and how a step is folded, taken back and
/// put back again. Ungated like `meter`: the host wants it and so does every
/// plugin, and it needs nothing but a `Vec`.
pub mod history;
#[cfg(feature = "standalone")]
pub mod resample;
pub mod settings;
pub use settings::{OutputChannels, Preferences, Settings, WindowGeom};
/// The shared spectrum picture — frame, axis, curves — on top of the
/// analyser. Needs the widgets' `frost` for ink and the analyser for the
/// numbers the ink says; a plugin that shows no spectrum carries neither.
#[cfg(all(feature = "spectrum", feature = "widgets"))]
pub mod fftview;
/// The shared spectrum analyser: the transform, the histories and the log axis
/// behind every panel's spectrum picture. Gated on its one dependency, because
/// a plugin that never draws a spectrum should not carry an FFT.
#[cfg(feature = "spectrum")]
pub mod spectrum;
/// The family's one palette, every colour named for what it does. Gated with
/// the widgets that draw it, because its only dependency is `frost`'s `Color`.
#[cfg(feature = "widgets")]
pub mod style;

#[cfg(feature = "devices")]
pub mod devices;

#[cfg(feature = "ui")]
pub mod ui;

pub mod clone_drive;
#[cfg(feature = "widgets")]
pub mod fonts;
#[cfg(feature = "widgets")]
pub mod knob;
pub mod meter;
#[cfg(feature = "widgets")]
pub mod modal;
pub mod oversample;
#[cfg(feature = "widgets")]
pub mod presets;
pub mod timing;
#[cfg(feature = "widgets")]
pub mod tooltip;
/// The peak a meter should publish: the crest of the reconstruction between the
/// samples, not the largest sample. Ungated like `meter`, because every
/// producer in the workspace publishes through it.
pub mod true_peak;

#[cfg(feature = "audio-io")]
pub mod audio_io;

/// The sample formats an ASIO driver's buffers hold, and the arithmetic between
/// them and the `f32` the rings speak. Platform-neutral on purpose: the only
/// build that can hear it is the Windows transport, and the only gate that can
/// run its tests is Linux.
pub mod pcm;

/// The narrow sample-format contract the shared standalone code needs from a
/// device API, so that code does not have to name cpal to exist.
pub mod sample;

/// The Windows transport: one ASIO driver, loaded through `azo`, both
/// directions in one `createBuffers`, with no cpal in the path and no Steinberg
/// SDK in sight.
#[cfg(all(windows, feature = "asio-host"))]
pub mod asio_io;
