//! Cross-platform MIDI Control Change (CC) input for standalone `nice-rack`.
//!
//! Uses `midir` so Linux exposes a virtual ALSA sequencer port (which
//! PipeWire's ALSA-seq bridge surfaces directly in `qpwgraph`), macOS exposes
//! a CoreMIDI virtual input port, and Windows can open an existing hardware or
//! loopback port later through the same interface.
//!
//! On Linux, when JACK / PipeWire-JACK is available, a `"nice-rack-midi"`
//! client with a `"midi_in"` port is also opened so red PipeWire/JACK MIDI
//! ports can connect directly in `qpwgraph`. Whenever the JACK MIDI port is
//! connected, JACK takes precedence over ALSA sequencer.

use crossbeam::channel::{Receiver, Sender, TryRecvError, bounded};
use midir::{Ignore, MidiInput as MidirInput, MidiInputConnection};
#[cfg(target_os = "linux")]
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

/// A single MIDI Control Change message (channel 0..=15, cc 0..=127, value 0..=127).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MidiCc {
    pub channel: u8,
    pub cc: u8,
    pub value: u8,
}

impl MidiCc {
    /// Parse a 3-byte MIDI Control Change message.
    ///
    /// Returns `None` for non-CC messages or truncated buffers.
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        let status = *bytes.first()?;
        if status & 0xF0 != 0xB0 || bytes.len() < 3 {
            return None;
        }
        Some(Self {
            channel: status & 0x0F,
            cc: bytes[1] & 0x7F,
            value: bytes[2] & 0x7F,
        })
    }

    /// Normalize the 7-bit CC value (`0..=127`) to `0.0..=1.0`.
    pub fn normalized(self) -> f64 {
        f64::from(self.value) / 127.0
    }

    /// Map the 7-bit CC value linearly onto `min..=max`.
    pub fn scale(self, min: f64, max: f64) -> f64 {
        min + self.normalized() * (max - min)
    }
}

#[cfg(target_os = "linux")]
struct JackMidiState {
    _active: jack::AsyncClient<JackMidiNotify, JackMidiProcess>,
    rx: Receiver<MidiCc>,
    connected: Arc<AtomicBool>,
}

#[cfg(target_os = "linux")]
struct JackMidiNotify {
    connected: Arc<AtomicBool>,
}

#[cfg(target_os = "linux")]
fn jack_midi_config_path() -> Option<std::path::PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".config"))
        })?;
    Some(base.join("nice-rack").join("jack-midi-source.txt"))
}

#[cfg(target_os = "linux")]
fn load_jack_midi_source() -> Option<String> {
    let text = std::fs::read_to_string(jack_midi_config_path()?).ok()?;
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

#[cfg(target_os = "linux")]
fn save_jack_midi_source(source: &str) {
    let Some(path) = jack_midi_config_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(path, format!("{source}\n"));
}

#[cfg(target_os = "linux")]
impl jack::NotificationHandler for JackMidiNotify {
    fn ports_connected(
        &mut self,
        client: &jack::Client,
        port_id_a: jack::PortId,
        port_id_b: jack::PortId,
        are_connected: bool,
    ) {
        if let Some(port) = client.port_by_name("nice-rack-midi:midi_in") {
            let count = port.connected_count().unwrap_or(0);
            self.connected
                .store(count > 0 || (are_connected && count > 0), Ordering::Relaxed);
            if are_connected {
                let pa = client.port_by_id(port_id_a).and_then(|p| p.name().ok());
                let pb = client.port_by_id(port_id_b).and_then(|p| p.name().ok());
                let source = match (pa.as_deref(), pb.as_deref()) {
                    (Some("nice-rack-midi:midi_in"), Some(other)) => Some(other),
                    (Some(other), Some("nice-rack-midi:midi_in")) => Some(other),
                    _ => None,
                };
                if let Some(name) = source {
                    save_jack_midi_source(name);
                }
            }
        }
    }
}

#[cfg(target_os = "linux")]
struct JackMidiProcess {
    port: jack::Port<jack::MidiIn>,
    tx: Sender<MidiCc>,
}

#[cfg(target_os = "linux")]
impl jack::ProcessHandler for JackMidiProcess {
    fn process(&mut self, _: &jack::Client, ps: &jack::ProcessScope) -> jack::Control {
        for raw in self.port.iter(ps) {
            if let Some(cc) = MidiCc::parse(raw.bytes) {
                let _ = self.tx.try_send(cc);
            }
        }
        jack::Control::Continue
    }
}

#[cfg(target_os = "linux")]
fn open_jack_midi() -> Option<JackMidiState> {
    let (client, _status) =
        jack::Client::new("nice-rack-midi", jack::ClientOptions::NO_START_SERVER).ok()?;
    let port = client
        .register_port("midi_in", jack::MidiIn::default())
        .ok()?;
    let (tx, rx) = bounded(1024);
    let connected = Arc::new(AtomicBool::new(false));
    let notify = JackMidiNotify {
        connected: Arc::clone(&connected),
    };
    let process = JackMidiProcess { port, tx };
    let active = client.activate_async(notify, process).ok()?;
    if let Some(source) = load_jack_midi_source() {
        let _ = active
            .as_client()
            .connect_ports_by_name(&source, "nice-rack-midi:midi_in");
    }
    Some(JackMidiState {
        _active: active,
        rx,
        connected,
    })
}

/// Active MIDI input handle. Dropping it closes the underlying MIDI connection(s).
pub struct MidiInput {
    _conn: MidiInputConnection<Sender<MidiCc>>,
    rx: Receiver<MidiCc>,
    #[cfg(target_os = "linux")]
    jack: Option<JackMidiState>,
}

impl MidiInput {
    /// Open a virtual MIDI input port named `port_name` (e.g. `"MIDI In"`).
    ///
    /// On Linux this creates an ALSA sequencer input port under client
    /// `"Nice Rack"` and (when JACK / PipeWire-JACK is running) a JACK MIDI
    /// input port `"nice-rack-midi:midi_in"`. Whenever the JACK port is
    /// connected, JACK takes precedence over ALSA sequencer.
    #[cfg(not(target_os = "windows"))]
    pub fn open_virtual(port_name: &str) -> Result<Self, String> {
        use midir::os::unix::VirtualInput;

        let mut input = MidirInput::new("Nice Rack")
            .map_err(|e| format!("failed to initialize MIDI input: {e}"))?;
        input.ignore(Ignore::Sysex | Ignore::Time | Ignore::ActiveSense);

        let (tx, rx) = bounded(1024);
        let conn = input
            .create_virtual(
                port_name,
                |_stamp, bytes, tx| {
                    if let Some(cc) = MidiCc::parse(bytes) {
                        // Drop on overflow rather than blocking the MIDI thread.
                        let _ = tx.try_send(cc);
                    }
                },
                tx,
            )
            .map_err(|e| format!("failed to create virtual MIDI port '{port_name}': {e}"))?;

        #[cfg(target_os = "linux")]
        let jack = open_jack_midi();

        Ok(Self {
            _conn: conn,
            rx,
            #[cfg(target_os = "linux")]
            jack,
        })
    }

    /// Open a virtual MIDI input port. WinMM does not support virtual ports, so
    /// Windows callers should use port selection once that UI exists.
    #[cfg(target_os = "windows")]
    pub fn open_virtual(_port_name: &str) -> Result<Self, String> {
        Err("virtual MIDI input ports are not supported on Windows".to_string())
    }

    /// Non-blocking receive of the next queued CC message, if any.
    ///
    /// On Linux, when the JACK MIDI input port is connected, JACK takes
    /// precedence and queued ALSA-seq messages are discarded.
    pub fn try_recv(&self) -> Option<MidiCc> {
        #[cfg(target_os = "linux")]
        if let Some(jack) = &self.jack
            && jack.connected.load(Ordering::Relaxed)
        {
            while let Ok(_) = self.rx.try_recv() {}
            return match jack.rx.try_recv() {
                Ok(cc) => Some(cc),
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => None,
            };
        }
        match self.rx.try_recv() {
            Ok(cc) => Some(cc),
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => None,
        }
    }

    /// Drain all currently queued CC messages.
    pub fn drain(&self) -> impl Iterator<Item = MidiCc> + '_ {
        std::iter::from_fn(move || self.try_recv())
    }
}

#[cfg(test)]
mod tests {
    use super::MidiCc;

    #[test]
    fn parses_valid_cc_message() {
        let cc = MidiCc::parse(&[0xB2, 11, 64]).expect("valid CC");
        assert_eq!(
            cc,
            MidiCc {
                channel: 2,
                cc: 11,
                value: 64
            }
        );
        assert!((cc.normalized() - 64.0 / 127.0).abs() < 1e-12);
        assert!((cc.scale(400.0, 2000.0) - (400.0 + (64.0 / 127.0) * 1600.0)).abs() < 1e-9);
    }

    #[test]
    fn rejects_non_cc_and_short_messages() {
        assert_eq!(MidiCc::parse(&[0x90, 60, 100]), None);
        assert_eq!(MidiCc::parse(&[0xB0, 11]), None);
        assert_eq!(MidiCc::parse(&[]), None);
    }
}
