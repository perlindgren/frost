//! Standalone controls share nice-common's audio and window settings.
pub use nice_common::settings::{OUR_INPUT_LATENCY_DEFAULT, OutputChannels, WindowGeom};
use serde::{Deserialize, Serialize};
pub type Settings = nice_common::Settings<DistPreferences>;
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DistPreferences {
    pub drive: Option<f32>,
    pub tone: Option<f32>,
    pub output: Option<f32>,
    /// Circuit number, spelled the old one-based way: 1 = BS808, 2 = BS9,
    /// 3 = SH-1, 4 = OH-1, 5 = CAT, 6 = Clone, 7 = Shit Face, 8 = Small
    /// Bluff, 9 = Fizz Tune. Missing selects BS808.
    pub variant: Option<u32>,
    /// 1 (Off), 2, 4 or 8; defaults to 8x.
    pub oversampling: Option<u32>,
    /// 0 = guitar straight in, 1 = the pad. Missing selects guitar.
    pub pad: Option<u32>,
    /// 0 = the germanium table, 1 = the silicon reprint. Missing selects
    /// germanium, the first release. Only the Face reads it, as ever.
    pub build: Option<u32>,
    /// The slot the panel last saved into or loaded from. A name rather
    /// than a control — but a saved move all the same, so a settings file
    /// that carries one has been touched.
    pub current_preset: Option<String>,
}
impl nice_common::Preferences for DistPreferences {
    const FILE_NAME: &'static str = "nice-dist-settings.ron";
    const APP_NAME: &'static str = "nice-dist";
    fn is_blank(&self) -> bool {
        self.drive.is_none()
            && self.tone.is_none()
            && self.output.is_none()
            && self.variant.is_none()
            && self.oversampling.is_none()
            && self.current_preset.is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn standalone_controls_and_variant_round_trip_and_seed() {
        for variant in crate::controls::Variant::ALL {
            let settings = Settings {
                preferences: DistPreferences {
                    drive: Some(0.2),
                    tone: Some(0.8),
                    output: Some(0.6),
                    variant: Some(variant.number()),
                    oversampling: Some(8),
                    pad: Some(1),
                    build: Some(1),
                    current_preset: Some("warm".into()),
                },
                ..Default::default()
            };
            let path = frost::scratch::claim("nice-dist-settings").join("settings.ron");
            settings.save_to(&path).unwrap();
            let (restored, warning) = Settings::load_from(&path);
            assert_eq!(warning, None);
            assert_eq!(restored, settings);
            let plugin = crate::DistPlugin::default();
            crate::seed_standalone_params(&plugin.shared, &plugin.params, &restored.preferences);
            assert_eq!(plugin.shared.drive.load(), 0.2);
            assert_eq!(plugin.shared.tone.load(), 0.8);
            assert_eq!(plugin.shared.output.load(), 0.6);
            assert_eq!(plugin.shared.variant.load(), variant.index());
            assert_eq!(plugin.shared.pad.load(), 1);
            assert_eq!(plugin.shared.build.load(), 1);
            // The slot's name seeds with the rest: a reopened app wakes
            // knowing what it was called.
            assert_eq!(
                plugin.params.current_preset.read().unwrap().as_deref(),
                Some("warm")
            );
        }
    }
}
