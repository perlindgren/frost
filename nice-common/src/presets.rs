//! Shared preset toolbar artwork. Preset collections will use
//! `<plugin>_presets.ron`; file operations are intentionally not wired yet.
use crate::fonts::{ICON_PRESET_LOAD, ICON_PRESET_SAVE};
use crate::history::buttons::Pair;
use frost::Context;
use std::sync::Arc;

/// Centres of Load and Save, immediately left of Undo and Redo.
pub fn positions(history: &Pair) -> [[f32; 2]; 2] {
    [
        [history.at[0] - 2.0 * history.pitch, history.at[1]],
        [history.at[0] - history.pitch, history.at[1]],
    ]
}

/// Show the proposed folder-open and disk icons, disabled until preset
/// behaviour is defined. These deliberately have no hover or click response.
pub fn draw_pending(ctx: &mut Context, icons: &Arc<[u8]>, history: &Pair) {
    for (at, glyph) in positions(history)
        .into_iter()
        .zip([ICON_PRESET_LOAD, ICON_PRESET_SAVE])
    {
        ctx.text(
            at[0],
            at[1],
            icons,
            glyph,
            history.size,
            history.ink.weight,
            history.ink.empty,
            history.ink.z,
        );
    }
}
