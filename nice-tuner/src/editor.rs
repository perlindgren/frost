//! Plugin-specific view construction; native editor behavior lives in nice-plugin.
use crate::{MIN_SIZE, RESIZE_HINT, TunerParams, TunerSharedState};
use std::sync::{Arc, atomic::Ordering};

pub type TunerEditor = nice_plugin::Editor<crate::tuner_ui::TunerUi>;
#[cfg(feature = "standalone")]
pub type TunerEditorHandle = nice_plugin::EditorHandle;

pub(crate) fn create(params: Arc<TunerParams>, shared: Arc<TunerSharedState>) -> TunerEditor {
    nice_plugin::Editor::new(
        shared.clone(),
        nice_plugin::WindowConfig {
            title: "Nice Tuner",
            min_size: MIN_SIZE,
            resize_hint: RESIZE_HINT,
        },
        move |context, chords| {
            let mut ui = crate::tuner_ui::TunerUi::new(Arc::clone(&shared), nice_plugin::font());
            ui.set_chords(chords);
            ui.set_params(Arc::clone(&params));
            if let Some(context) = context {
                ui.set_host_controls(crate::host_controls::HostControls::new(
                    Arc::clone(&params),
                    context,
                ));
            }
            (crate::tuner_ui::static_scene(), ui)
        },
    )
}

impl nice_plugin::WindowState for TunerSharedState {
    fn logical_size(&self) -> nice_plug::editor::dpi::LogicalSize<f32> {
        TunerSharedState::logical_size(self)
    }
    fn scale_factor(&self) -> f64 {
        TunerSharedState::scale_factor(self)
    }
    fn resize_hint(&self) -> Option<nice_plug::editor::ResizeHint> {
        // Native maximize owns the outer rectangle. Normal windows stay
        // locked to the design canvas's proportions; maximized content
        // adapts to the limiting dimension through the `fit` letterbox.
        let mut hint = RESIZE_HINT;
        hint.preserve_aspect_ratio = !self.editor_maximized.load(Ordering::Relaxed);
        Some(hint)
    }
    fn maximized_changed(&self, maximized: bool) {
        self.editor_maximized.store(maximized, Ordering::Relaxed);
    }
    fn resized(&self, size: nice_plugin::WindowSize) {
        self.logical_size.store(size.logical.cast());
        self.scale_factor.store(size.scale_factor);
    }
    fn set_open(&self, value: bool) {
        self.open.store(value, Ordering::Release);
    }
    /// The caption's tail the view stated last — the preset slot this panel
    /// stands under. Asked by `nice-plugin` of this window, owned or hosted:
    /// the standalone renames its own title bar from it, and a rack of this
    /// family puts the same words on the module's tab.
    fn title_suffix(&self) -> Option<String> {
        self.window_title.lock().unwrap().clone()
    }
    fn standalone(&self) -> bool {
        cfg!(feature = "standalone") && crate::STANDALONE_MODE.load(Ordering::Relaxed)
    }
    fn allow_placement(&self) -> bool {
        cfg!(all(windows, feature = "standalone", feature = "unsafe"))
    }
    #[cfg(feature = "standalone")]
    fn position(&self) -> Option<(i32, i32)> {
        *self.window_pos.lock().unwrap()
    }
    #[cfg(feature = "standalone")]
    fn pending_position(&self) -> Option<(i32, i32)> {
        *self.pending_geom.lock().unwrap()
    }
    #[cfg(feature = "standalone")]
    fn set_position(&self, value: (i32, i32)) {
        *self.window_pos.lock().unwrap() = Some(value);
    }
    #[cfg(feature = "standalone")]
    fn save_geometry(&self, geometry: nice_common::WindowGeom) -> Result<(), String> {
        crate::settings::Settings::save_window(geometry)
    }
    #[cfg(feature = "standalone")]
    fn prepare(&self, parented: bool) {
        if !self.standalone() || parented {
            return;
        }
        if let Some(g) = crate::settings::Settings::load().0.window {
            // Width remembered, height derived — the window opens on its
            // locked ratio (see `restored_editor_size`), so the first drag
            // has no off-ratio predecessor to correct against.
            self.logical_size
                .store(crate::restored_editor_size(g.width, g.height));
            *self.pending_geom.lock().unwrap() = g.x.zip(g.y);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::TunerSharedState;
    use nice_plugin::WindowState;

    #[test]
    fn the_window_title_carries_the_caption_the_view_stated() {
        // The window layer renames from what the panel leaves in
        // `window_title`: bare until a slot is first claimed, the slot's
        // name after — the same words standalone and rack read side by side.
        let shared = TunerSharedState::new();
        assert_eq!(shared.title_suffix(), None);
        *shared.window_title.lock().unwrap() = Some("Open A".into());
        assert_eq!(shared.title_suffix().as_deref(), Some("Open A"));
    }
}
