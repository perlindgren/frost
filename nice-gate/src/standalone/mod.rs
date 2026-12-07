//! Plugin-specific setup for the shared stereo standalone owner.
pub mod control;
#[cfg(test)]
mod process;
use crate::{GatePlugin, MIN_SIZE, settings::Settings};
use std::sync::{Arc, atomic::Ordering};

/// The shared owner stages both lanes in one flat buffer, and it refuses —
/// before any window exists — a capacity below `BLOCK × outputs`. The
/// family's mono cards get by with one block; the gate ships stereo, so
/// its lorry is twice the road. `the_capacity_covers_every_lane` holds
/// this constant against the layout the plugin actually declares.
const CAPACITY: usize = 2 * crate::dsp::BLOCK;

pub fn run(settings: Settings) -> Result<(), String> {
    let plugin = GatePlugin::default();
    if let Some(window) = settings.window {
        plugin
            .shared
            .logical_size
            .store(nice_plug::editor::dpi::LogicalSize::new(
                window.width.max(MIN_SIZE.width),
                window.height.max(MIN_SIZE.height),
            ));
        // Size rides in through `logical_size`, which baseview understands.
        // Position does not exist in baseview at all, so it queues here and
        // the window handler applies it once, or centres the window when the
        // file never recorded one.
        *plugin.shared.pending_geom.lock().unwrap() = window.x.zip(window.y);
    }
    let editor = crate::editor::create(Arc::clone(&plugin.params), Arc::clone(&plugin.shared));
    let buffers = Arc::clone(&plugin.shared);
    let drops = Arc::clone(&plugin.shared);
    nice_plugin::standalone::run::<_, _, _, _, _, { crate::dsp::BLOCK }, { CAPACITY }>(
        plugin,
        editor,
        settings,
        &control::CONTROL,
        move |count| buffers.buffer_frames.store(count as u32, Ordering::Relaxed),
        move |count| drops.dropped.store(count, Ordering::Relaxed),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The exact arithmetic the shared owner refuses to start under
    /// (`nice_plugin::standalone::run`: `CAPACITY < BLOCK × outputs`).
    /// Tonight the gate shipped the mono cards' capacity, and the only
    /// witness was a standalone binary that exited 1 in silence - the
    /// rule belongs in the suite, not in a double-click.
    #[test]
    fn the_capacity_covers_every_lane() {
        let layout = &<GatePlugin as nice_plug::prelude::Plugin>::AUDIO_IO_LAYOUTS[0];
        let outputs = layout.main_output_channels.map_or(0, |n| n.get()) as usize;
        assert_eq!(outputs, 2, "the gate is a stereo card");
        assert!(
            CAPACITY >= crate::dsp::BLOCK * outputs,
            "the owner would refuse this capacity: {CAPACITY} < {} x {outputs}",
            crate::dsp::BLOCK
        );
    }
}
