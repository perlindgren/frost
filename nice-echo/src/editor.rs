//! Plugin-specific view construction; native editor behavior lives in nice-plugin.
use crate::{EchoParams, EchoSharedState, MIN_SIZE};
use std::sync::{Arc, atomic::Ordering};

pub type EchoEditor = nice_plugin::Editor<crate::ui::EchoUi>;

pub(crate) fn create(params: Arc<EchoParams>, shared: Arc<EchoSharedState>) -> EchoEditor {
    let compact = if crate::STANDALONE_MODE.load(Ordering::Relaxed) {
        shared.echo_type.load() == 1 && shared.drum_style.load() == 0
    } else {
        params.echo_type.value() == 1 && params.drum_style.value() == 0
    };
    shared.editor_compact.store(compact, Ordering::Relaxed);
    shared.editor_maximized.store(false, Ordering::Relaxed);
    shared.logical_size.store(crate::editor_size(
        shared.logical_size.load().width,
        compact,
    ));
    nice_plugin::Editor::new(
        shared.clone(),
        nice_plugin::WindowConfig {
            title: "Nice Echo",
            min_size: nice_plug::editor::dpi::LogicalSize::new(
                MIN_SIZE.width,
                crate::CLASSIC_MIN_HEIGHT,
            ),
            resize_hint: crate::editor_hint(compact),
        },
        move |context, chords| {
            let mut ui = crate::ui::EchoUi::new(Arc::clone(&shared), nice_plugin::font());
            ui.set_params(Arc::clone(&params));
            ui.set_chords(chords);
            if let Some(context) = context {
                ui.set_gui_context(context);
            }
            (crate::ui::static_scene(), ui)
        },
    )
}

impl nice_plugin::WindowState for EchoSharedState {
    fn logical_size(&self) -> nice_plug::editor::dpi::LogicalSize<f32> {
        EchoSharedState::logical_size(self)
    }
    fn scale_factor(&self) -> f64 {
        EchoSharedState::scale_factor(self)
    }
    fn resize_hint(&self) -> Option<nice_plug::editor::ResizeHint> {
        let mut hint = crate::editor_hint(self.editor_compact.load(Ordering::Relaxed));
        // Native maximize owns the outer rectangle. Normal windows remain
        // aspect-locked; maximized content adapts to the limiting dimension.
        hint.preserve_aspect_ratio = !self.editor_maximized.load(Ordering::Relaxed);
        Some(hint)
    }
    fn maximized_changed(&self, maximized: bool) {
        self.editor_maximized.store(maximized, Ordering::Relaxed);
    }

    fn minimum_size(&self) -> Option<nice_plug::editor::dpi::LogicalSize<f32>> {
        Some(crate::editor_minimum(
            self.editor_compact.load(Ordering::Relaxed),
        ))
    }
    fn take_resize_request(&self) -> Option<nice_plug::editor::dpi::LogicalSize<f32>> {
        self.editor_resize.swap(None)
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
    /// The caption's tail the view stated last: asked by `nice-plugin` of this
    /// window, owned or hosted, and turned into `Nice Echo - <tail>` there.
    fn title_suffix(&self) -> Option<String> {
        self.window_title.lock().unwrap().clone()
    }
    /// The rack's answer to that offer, kept so the panel knows whether to say
    /// the same words inside its own drawing (see `EchoUi`'s news line).
    fn host_took_title(&self, taken: bool) {
        self.title_taken.store(taken, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use nice_plugin::WindowState;
    #[test]
    fn hosted_resize_hints_fit_maximized_bounds_then_restore_windowed_aspect() {
        let plugin = crate::EchoPlugin::default();
        let shared = &plugin.shared;
        for compact in [false, true] {
            shared
                .editor_compact
                .store(compact, super::Ordering::Relaxed);
            shared.maximized_changed(true);
            let hint = shared.resize_hint().unwrap();
            assert!(!hint.preserve_aspect_ratio);
            let requested = nice_plug::editor::dpi::NativeSize::<u32>::new(1440, 850);
            assert_eq!(hint.adjust_size(requested, requested, 1.0), requested);
            shared.maximized_changed(false);
            let hint = shared.resize_hint().unwrap();
            assert!(hint.preserve_aspect_ratio);
            assert_eq!(hint.aspect_ratio_width, 620);
            assert_eq!(hint.aspect_ratio_height, if compact { 192 } else { 288 });
        }
    }
}
