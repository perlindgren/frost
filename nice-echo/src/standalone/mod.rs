//! Plugin-specific setup for the shared mono standalone owner.
pub mod control;
#[cfg(test)]
mod process;
use crate::{EchoPlugin, restored_editor_size, settings::Settings};
use std::sync::{Arc, atomic::Ordering};

pub fn run(mut settings: Settings) -> Result<(), String> {
    let plugin = EchoPlugin::default();
    if let Some(mut window) = settings.window {
        let size = restored_editor_size(window.width, window.height);
        plugin.shared.logical_size.store(size);
        window.width = size.width;
        window.height = size.height;
        settings.window = Some(window);
        // Size rides in through `logical_size`, which baseview understands.
        // Position does not exist in baseview at all, so it queues here and
        // the window handler applies it once, or centres the window when the
        // file never recorded one.
        *plugin.shared.pending_geom.lock().unwrap() = window.x.zip(window.y);
    }
    let editor = crate::editor::create(Arc::clone(&plugin.params), Arc::clone(&plugin.shared));
    let buffers = Arc::clone(&plugin.shared);
    let drops = Arc::clone(&plugin.shared);
    nice_plugin::standalone::run::<_, _, _, _, _, { crate::dsp::BLOCK }, { crate::dsp::BLOCK }>(
        plugin,
        editor,
        settings,
        &control::CONTROL,
        move |count| buffers.buffer_frames.store(count as u32, Ordering::Relaxed),
        move |count| drops.dropped.store(count, Ordering::Relaxed),
    )
}
