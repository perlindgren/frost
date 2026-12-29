//! Cross-platform MIDI Control Change (CC) input for standalone `nice-rack`.
//!
//! Uses `midir` so Linux exposes a virtual ALSA sequencer port (which
//! PipeWire's ALSA-seq bridge surfaces directly in `qpwgraph`), macOS exposes
//! a CoreMIDI virtual input port, and Windows can open an existing hardware or
//! loopback port later through the same interface.
//!
//! On Linux, when JACK / PipeWire-JACK is available, a `"nice-rack-midi"`
//! client with a `"midi_in"` port is also opened so red PipeWire/JACK MIDI
//! ports can connect directly in `qpwgraph`. Neither door is trusted to be
//! the only one: a poll drains the JACK queue first and the ALSA queue after,
//! because PipeWire's JACK emulation reports connections it does not honour.

use crossbeam::channel::{Receiver, Sender, bounded};
use midir::{Ignore, MidiInput as MidirInput, MidiInputConnection};

/// Follow a gesture's footprints down the pipe — the ALSA door, the JACK
/// door, and the rack's poll. Set `NICE_EDITOR_TRACE` to get these.
pub(crate) fn trace(text: &str) {
    use std::sync::OnceLock;
    static ON: OnceLock<bool> = OnceLock::new();
    if *ON.get_or_init(|| std::env::var_os("NICE_EDITOR_TRACE").is_some()) {
        eprintln!("[midi] {text}");
    }
}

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
}

#[cfg(target_os = "linux")]
struct JackMidiNotify;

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
        // A connection naming our port is worth remembering, whatever the
        // JACK emulation says about counts — PipeWire's `connected_count`
        // and even `port_by_name` answer too often with the confidence of
        // a stranger guessing house numbers.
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

#[cfg(target_os = "linux")]
struct JackMidiProcess {
    port: jack::Port<jack::MidiIn>,
    tx: Sender<MidiCc>,
}

#[cfg(target_os = "linux")]
impl jack::ProcessHandler for JackMidiProcess {
    fn process(&mut self, _: &jack::Client, ps: &jack::ProcessScope) -> jack::Control {
        use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
        static CYCLED: AtomicBool = AtomicBool::new(false);
        static CYCLES: AtomicU64 = AtomicU64::new(0);
        if !CYCLED.swap(true, Ordering::Relaxed) {
            trace("jack cycle ran at least once");
        }
        let cycle = CYCLES.fetch_add(1, Ordering::Relaxed);
        if cycle.is_multiple_of(512) {
            trace(&format!("jack cycle heartbeat #{cycle}"));
        }
        for raw in self.port.iter(ps) {
            match MidiCc::parse(raw.bytes) {
                Some(cc) => {
                    trace(&format!("jack door heard {cc:?}"));
                    let _ = self.tx.try_send(cc);
                }
                None => trace(&format!(
                    "jack door saw non-CC {} bytes {:02X?}",
                    raw.bytes.len(),
                    raw.bytes
                )),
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
    let process = JackMidiProcess { port, tx };
    let active = client.activate_async(JackMidiNotify, process).ok()?;
    {
        let client = active.as_client();
        trace(&format!("jack client live as '{}'", client.name()));
        if let Some(p) = client.port_by_name("nice-rack-midi:midi_in") {
            trace(&format!(
                "jack port '{}' registered, {} connection(s)",
                p.name().unwrap_or_default(),
                p.connected_count().unwrap_or(usize::MAX)
            ));
        } else {
            trace("jack port_by_name('nice-rack-midi:midi_in') found nothing");
        }
    }
    if let Some(source) = load_jack_midi_source() {
        let ok = active
            .as_client()
            .connect_ports_by_name(&source, "nice-rack-midi:midi_in")
            .is_ok();
        trace(&format!(
            "jack remembered source '{source}' reconnected: {ok}"
        ));
    }
    Some(JackMidiState {
        _active: active,
        rx,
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
                        trace(&format!("alsa door heard {cc:?}"));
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
    /// Under PipeWire the ALSA-seq port and the JACK port are two doors to
    /// one bridge, and neither reports its connections honestly to the other.
    /// So no door is trusted to be the only one: the JACK queue is drained
    /// first, and the ALSA queue answers when it is quiet. A source plugged
    /// into both doors arrives twice — a Control Change set to the same value
    /// twice is the same value, and losing the player's gesture outright is
    /// the worse crime.
    pub fn try_recv(&self) -> Option<MidiCc> {
        #[cfg(target_os = "linux")]
        if let Some(jack) = &self.jack
            && let Some(cc) = jack.rx.try_recv().ok()
        {
            return Some(cc);
        }
        self.rx.try_recv().ok()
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
