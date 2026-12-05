//! Standalone gate preferences, kept in the same file as the audio settings.
//!
//! The two parameters are what the standalone remembers between runs. Each
//! is an `Option`: `None` means the control was never moved and the
//! parameter's own default answers, so the file records the player's moves
//! rather than a second copy of the plugin that could drift from the first.
use serde::{Deserialize, Serialize};

pub use nice_common::settings::{OUR_INPUT_LATENCY_DEFAULT, OutputChannels, WindowGeom};

pub type Settings = nice_common::Settings<GatePreferences>;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GatePreferences {
    pub threshold_db: Option<f32>,
    pub release_ms: Option<f32>,
    /// The slot the kept picture lives under — the name the title bar
    /// carries. The parameters are where the picture is; this is the
    /// picture's name, and a standalone that forgot it would open a panel
    /// that contradicted its own save icon.
    pub current_preset: Option<String>,
}

impl nice_common::Preferences for GatePreferences {
    const FILE_NAME: &'static str = "nice-gate-settings.ron";
    const APP_NAME: &'static str = "nice-gate";

    fn is_blank(&self) -> bool {
        self.threshold_db.is_none() && self.release_ms.is_none() && self.current_preset.is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nice_common::Preferences;

    #[test]
    fn application_preferences_round_trip_through_ron() {
        let path = frost::scratch::claim("nice-gate-ron").join("settings.ron");
        let settings = Settings {
            backend: Some("core-audio".into()),
            preferences: GatePreferences {
                threshold_db: Some(-48.5),
                release_ms: Some(35.0),
                current_preset: Some("soft door".into()),
            },
            ..Default::default()
        };
        settings.save_to(&path).unwrap();
        let (restored, warning) = Settings::load_from(&path);
        assert_eq!(restored, settings);
        assert_eq!(warning, None);
    }

    #[test]
    fn an_untouched_panel_is_blank() {
        assert!(GatePreferences::default().is_blank());
        assert!(
            !GatePreferences {
                release_ms: Some(20.0),
                ..Default::default()
            }
            .is_blank()
        );
    }
}
