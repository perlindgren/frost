//! Plugin-specific setup for the shared standalone owner.
pub mod control;
#[cfg(test)]
mod process;
use crate::{EqPlugin, settings::Settings};
use std::sync::{Arc, atomic::Ordering};

pub fn run(settings: Settings) -> Result<(), String> {
    let plugin = EqPlugin::default();
    if let Some(window) = settings.window {
        // Width remembered, height derived — the window opens on its locked
        // ratio (see `restored_editor_size`), so the first drag has no
        // off-ratio predecessor to correct against.
        plugin
            .shared
            .logical_size
            .store(crate::restored_editor_size(window.width, window.height));
        // Size rides in through `logical_size`, which baseview understands.
        // Position does not exist in baseview at all, so it queues here and
        // the window handler applies it once, or centres the window when the
        // file never recorded one.
        *plugin.shared.pending_geom.lock().unwrap() = window.x.zip(window.y);
    }
    let editor = crate::editor::create(Arc::clone(&plugin.params), Arc::clone(&plugin.shared));
    let buffers = Arc::clone(&plugin.shared);
    let drops = Arc::clone(&plugin.shared);
    // The owner's fixed buffer is sized in samples, not frames: this plugin
    // takes one lane of `BLOCK` through every block, so the capacity is the
    // block. Get that ratio wrong and the standalone panics on its first block,
    // in a binary no test runs — the same construction is what `process::tests`
    // build their pump from.
    nice_plugin::standalone::run::<_, _, _, _, _, { crate::dsp::BLOCK }, { crate::dsp::BLOCK }>(
        plugin,
        editor,
        settings,
        &control::CONTROL,
        move |count| buffers.buffer_frames.store(count as u32, Ordering::Relaxed),
        move |count| drops.dropped.store(count, Ordering::Relaxed),
    )
}
