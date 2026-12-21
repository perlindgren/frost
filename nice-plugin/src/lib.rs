//! Shared project-owned adapters; dependency sources are never modified.
#![deny(unsafe_code)]
mod chord;
pub mod controls;
mod editor;
mod input;
pub mod lifecycle;
#[cfg(feature = "standalone")]
pub mod standalone;
mod window;
pub use baseview::{PlatformHandle, WindowSize};
pub use editor::{Editor, EditorHandle, PanelThread, WindowConfig, WindowState};
/// The undo vocabulary, from the one crate the rack and the plugin family share.
/// A panel writes parameters and names its own steps; which press takes a step
/// back, and how the steps fold, are not its business and are not its to get
/// wrong, so it is handed [`Chords`] to listen on and [`History`] to record in.
pub use nice_common::chord::Chords;
pub use nice_common::history::{Command, DEPTH, Direction, History};
use std::sync::{Arc, OnceLock};

/// The engine's OFL-licensed text font. The bundler ships its licence.
pub fn font() -> Arc<[u8]> {
    static FONT: OnceLock<Arc<[u8]>> = OnceLock::new();
    FONT.get_or_init(|| {
        Arc::from(&include_bytes!("../../assets/fonts/FiraCode-VariableFont_wght.ttf")[..])
    })
    .clone()
}

mod sizing;
