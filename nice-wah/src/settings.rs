//! Standalone wah preferences, kept in the same file as the audio settings.
//!
//! The seven parameters, the strip's four switches, the two switches of
//! the header — circuit and oversampling — and the voice the pedal-type
//! field wears are what the standalone remembers between runs. Each is an
//! `Option`: `None` means the control was
//! never moved and the parameter's own default answers, so the file records
//! the player's moves rather than a second copy of the plugin that could
//! drift from the first.
use serde::{Deserialize, Serialize};

pub use crate::MidiCcMapping;
pub use nice_common::settings::{OUR_INPUT_LATENCY_DEFAULT, OutputChannels, WindowGeom};

pub type Settings = nice_common::Settings<WahPreferences>;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WahPreferences {
    pub position: Option<f32>,
    pub env_amount: Option<f32>,
    pub heel_hz: Option<f32>,
    pub toe_hz: Option<f32>,
    pub resonance: Option<f32>,
    pub taper: Option<f32>,
    pub out_db: Option<f32>,
    /// The strip's switches, as the host's integers. `fft_size` is nice-eq's
    /// name for the window switch in the settings file: `size` alone beside a
    /// window geometry would say the wrong thing about the same number.
    pub scope: Option<i32>,
    pub source: Option<i32>,
    pub style: Option<i32>,
    pub fft_size: Option<i32>,
    /// Which of the four circuits the pedal was left as, and how finely
    /// its saturating stages were being computed — both as the host's
    /// integers, same as the strip's switches.
    pub circuit: Option<i32>,
    pub oversampling: Option<i32>,
    /// The voice the pedal-type field was wearing — not a parameter (no
    /// host can move it) but what the player picked, and the set of
    /// numbers double-clicked dials go home to. As a voice index.
    pub voice: Option<i32>,
    /// The slot the last save or load named. A name is part of what the
    /// player left, not a second copy of the plugin: `None` means the
    /// picture on the glass belongs to no slot, and the file says so.
    pub current_preset: Option<String>,
    /// Global MIDI CC mapping (channel, cc, heel, toe) for the treadle.
    pub midi_mapping: Option<MidiCcMapping>,
}

impl nice_common::Preferences for WahPreferences {
    const FILE_NAME: &'static str = "nice-wah-settings.ron";
    const APP_NAME: &'static str = "nice-wah";

    fn is_blank(&self) -> bool {
        self.position.is_none()
            && self.env_amount.is_none()
            && self.heel_hz.is_none()
            && self.toe_hz.is_none()
            && self.resonance.is_none()
            && self.taper.is_none()
            && self.out_db.is_none()
            && self.scope.is_none()
            && self.source.is_none()
            && self.style.is_none()
            && self.fft_size.is_none()
            && self.circuit.is_none()
            && self.oversampling.is_none()
            && self.voice.is_none()
            && self.current_preset.is_none()
            && self.midi_mapping.is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn application_preferences_round_trip_through_ron() {
        let path = frost::scratch::claim("nice-wah-ron").join("settings.ron");
        let settings = Settings {
            backend: Some("core-audio".into()),
            preferences: WahPreferences {
                heel_hz: Some(85.0),
                toe_hz: Some(2_200.0),
                resonance: Some(4.0),
                taper: Some(-0.2),
                out_db: Some(3.5),
                voice: Some(4),
                ..Default::default()
            },
            ..Default::default()
        };
        settings.save_to(&path).unwrap();
        let (restored, warning) = Settings::load_from(&path);
        assert_eq!(warning, None);
        assert_eq!(restored, settings);
        // Never touched means never claimed: the defaults stay the plugin's.
        assert!(Settings::default().position.is_none());
        assert!(Settings::default().is_blank());
    }

    #[test]
    fn parameters_and_audio_share_a_flat_configuration() {
        let settings = Settings {
            backend: Some("core-audio".into()),
            preferences: WahPreferences {
                position: Some(0.7),
                env_amount: Some(0.9),
                ..Default::default()
            },
            ..Default::default()
        };
        let path = frost::scratch::claim("nice-wah-flat-ron").join("settings.ron");
        settings.save_to(&path).unwrap();
        let value: ron::Value = ron::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let ron::Value::Map(fields) = value else {
            panic!("expected settings map");
        };
        assert_eq!(
            fields.get(&ron::Value::from("backend")),
            Some(&ron::Value::from(Some("core-audio")))
        );
        assert_eq!(
            fields.get(&ron::Value::from("position")),
            Some(&ron::Value::from(Some(0.7)))
        );
        assert!(fields.get(&ron::Value::from("preferences")).is_none());
        assert!(Settings::path().ends_with("nice-wah-settings.ron"));
    }

    #[cfg(feature = "standalone")]
    #[test]
    fn disabling_audio_preserves_the_pedal() {
        let settings = Settings {
            backend: Some("dummy".into()),
            preferences: WahPreferences {
                heel_hz: Some(85.0),
                ..Default::default()
            },
            ..Default::default()
        };
        let resolved = nice_common::devices::Snapshot::default()
            .resolve_settings(&settings)
            .unwrap();
        assert_eq!(resolved.heel_hz, Some(85.0));
    }
}
