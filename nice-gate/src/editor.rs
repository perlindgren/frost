//! Plugin-specific view construction; native editor behavior lives in nice-plugin.
use crate::{GateParams, GateSharedState, MIN_SIZE, RESIZE_HINT};
use std::sync::{Arc, atomic::Ordering};

pub type GateEditor = nice_plugin::Editor<crate::ui::GateUi>;

pub(crate) fn create(params: Arc<GateParams>, shared: Arc<GateSharedState>) -> GateEditor {
    nice_plugin::Editor::new(
        shared.clone(),
        nice_plugin::WindowConfig {
            title: "Nice Gate",
            min_size: nice_plug::editor::dpi::LogicalSize::new(MIN_SIZE.width, MIN_SIZE.height),
            resize_hint: RESIZE_HINT,
        },
        move |context, chords| {
            let mut ui = crate::ui::GateUi::new(Arc::clone(&shared), nice_plugin::font());
            ui.set_params(Arc::clone(&params));
            ui.set_chords(chords);
            if let Some(context) = context {
                ui.set_gui_context(context);
            }
            (crate::ui::static_scene(), ui)
        },
    )
}

impl nice_plugin::WindowState for GateSharedState {
    fn logical_size(&self) -> nice_plug::editor::dpi::LogicalSize<f32> {
        GateSharedState::logical_size(self)
    }
    fn scale_factor(&self) -> f64 {
        GateSharedState::scale_factor(self)
    }
    fn resize_hint(&self) -> Option<nice_plug::editor::ResizeHint> {
        let mut hint = RESIZE_HINT;
        // Native maximize owns the outer rectangle. Normal windows remain
        // aspect-locked; maximized content adapts to the limiting dimension.
        hint.preserve_aspect_ratio = !self.maximized.load(Ordering::Relaxed);
        Some(hint)
    }
    fn maximized_changed(&self, maximized: bool) {
        self.maximized.store(maximized, Ordering::Relaxed);
    }
    fn resized(&self, size: nice_plugin::WindowSize) {
        self.logical_size.store(size.logical.cast());
        self.scale_factor.store(size.scale_factor);
    }
    fn set_open(&self, value: bool) {
        self.open.store(value, Ordering::Release);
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
    /// The caption this panel offers above its window — the kept preset
    /// name and this frame's news, left by the view in `window_title` each
    /// frame. A window this process owns is renamed from it; a host of this
    /// family takes it for the frame above the editor and says so through
    /// `host_took_title`, which is what tells the panel to keep its own
    /// amber line off the drawing.
    fn title_suffix(&self) -> Option<String> {
        self.window_title.lock().unwrap().clone()
    }
    fn host_took_title(&self, taken: bool) {
        self.title_taken.store(taken, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use nice_plugin::WindowState;

    #[test]
    fn maximize_lifts_the_ratio_lock_and_restoring_puts_it_back() {
        let plugin = crate::GatePlugin::default();
        let shared = &plugin.shared;
        shared.maximized_changed(true);
        assert!(!shared.resize_hint().unwrap().preserve_aspect_ratio);
        shared.maximized_changed(false);
        let hint = shared.resize_hint().unwrap();
        assert!(hint.preserve_aspect_ratio);
        assert_eq!(
            (hint.aspect_ratio_width, hint.aspect_ratio_height),
            (crate::ui::DESIGN_W as u32, crate::ui::DESIGN_H as u32)
        );
    }
}
