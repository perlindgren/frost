//! CLAP hosting prototype with offline rendering and callback-side lifecycle.
//! Main-thread native editors and parameters, with audio-thread event handoff.
#![deny(unsafe_code)]
#![deny(unsafe_op_in_unsafe_fn)]

mod graph;
pub use graph::{Binding, EditorEvent, GraphReport, LiveAudio, LiveSession, LiveStatus, Parameter};

use clack_extensions::{
    audio_ports::*, audio_ports_config::*, gui::*, latency::*, params::*, state::*,
};

use clack_host::{
    events::io::{InputEvents, OutputEvents},
    prelude::*,
};
use std::{
    ffi::CString,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
    },
};

#[derive(Default)]
struct Signals {
    callback: AtomicBool,
    restart: AtomicBool,
    process: AtomicBool,
    last_midi_ms: AtomicU64,
    changed: AtomicBool,
    latency_changed: AtomicBool,
    gui_resize: AtomicU64,
    gui_visibility: AtomicU8,
    params_changed: AtomicBool,
}
#[derive(Clone, Default)]
struct Callbacks(Arc<Signals>);
impl Callbacks {
    /// Whether this instance asked to be visited on the main thread, clearing the ask.
    ///
    /// Several asks before a visit answer as one, which is safe rather than lossy: the
    /// visit is nice-plug's `on_main_thread`, and that function pops its task queue
    /// until it is empty (`wrapper/clap/wrapper.rs:2388`). The drain is also what makes
    /// a caller that keeps one ask outstanding at a time safe to do so — nice-rack's
    /// body is that caller, and its task cannot be stranded by the collapse.
    fn took_request(&self) -> bool {
        self.0.callback.swap(false, Ordering::AcqRel)
    }
}
impl<'a> SharedHandler<'a> for Callbacks {
    fn request_callback(&self) {
        self.0.callback.store(true, Ordering::Release);
    }
    fn request_restart(&self) {
        self.0.restart.store(true, Ordering::Release);
    }
    fn request_process(&self) {
        self.0.process.store(true, Ordering::Release);
    }
}
/// Not the main-thread promise. In clack this trait is the host's own data for a live
/// instance, and its only hook is `initialized`; this host keeps nothing from the
/// moment of instantiation, which is what the empty impl says. The name invites the
/// reading that CLAP's "come back to the main thread" lives here — it does not, and no
/// amount of filling this out would serve a plugin that asks: CLAP's `main-thread`
/// host extension has no binding in clack 0.2.0's `clack-extensions` at all, and
/// nice-plug never asks for it. It posts to a queue and rings the bell below.
///
/// That bell is the core `request_callback` a few lines above: it raises
/// `Signals::callback`, and the instance's owner answers the flag by visiting the
/// plugin's main-thread entry (`pump`, in this file, run from `Owner::service` inside
/// `LiveSession::service`). What one visit covers is spelled out at
/// [`Callbacks::took_request`]. A plugin that asks again *during* its own visit does
/// not queue at all — nice-plug runs that inline (`wrapper/clap/wrapper.rs:358`) — so
/// the inline path is a plugin's own doing, not something this loop can hold back.
///
/// This round trip is the road a hosted rack's chain is built on, witnessed end to end
/// by `nice-rack`'s `rack_clap` milestone test: the first block is silence and the
/// chain arrives after a `service`. A rack that is itself holding cards rings this same
/// bell one level down — its runtime calls `service` on its own session every tick, so
/// a card inside a hosted rack is answered by the rack that holds it.
impl<'a> MainThreadHandler<'a> for Callbacks {}
impl HostLatencyImpl for Callbacks {
    fn changed(&self) {
        self.0.latency_changed.store(true, Ordering::Release);
    }
}
impl HostStateImpl for Callbacks {
    fn mark_dirty(&self) {
        self.0.changed.store(true, Ordering::Release);
    }
}
// Observe changes without retaining events or allocating on the audio thread.
// Publish after process/flush returns, so a simultaneous state capture cannot
// acknowledge the notification before the plugin applies the change.
// MIDI/note output routing is still outside this adapter's scope.
struct OutputChanges<'a> {
    dirty: &'a AtomicBool,
    last_midi_ms: Option<&'a AtomicU64>,
    midi_out: Option<&'a mut Vec<nice_rack_engine::audio::MidiMsg>>,
    observed: bool,
    saw_midi: bool,
}
impl<'a> OutputChanges<'a> {
    fn new(dirty: &'a AtomicBool) -> Self {
        Self {
            dirty,
            last_midi_ms: None,
            midi_out: None,
            observed: false,
            saw_midi: false,
        }
    }
    fn with_midi(
        dirty: &'a AtomicBool,
        last_midi_ms: &'a AtomicU64,
        midi_out: &'a mut Vec<nice_rack_engine::audio::MidiMsg>,
    ) -> Self {
        Self {
            dirty,
            last_midi_ms: Some(last_midi_ms),
            midi_out: Some(midi_out),
            observed: false,
            saw_midi: false,
        }
    }
}
impl clack_host::events::io::OutputEventBuffer for OutputChanges<'_> {
    fn try_push(
        &mut self,
        event: &clack_host::events::UnknownEvent,
    ) -> Result<(), clack_host::events::io::TryPushError> {
        self.observed |= event
            .as_event::<clack_host::events::event_types::ParamValueEvent>()
            .is_some();
        if let Some(midi) = event.as_event::<clack_host::events::event_types::MidiEvent>() {
            self.saw_midi = true;
            if let Some(out) = &mut self.midi_out
                && out.len() < out.capacity()
            {
                out.push(nice_rack_engine::audio::MidiMsg {
                    sample_offset: midi.time(),
                    bytes: midi.data(),
                });
            }
        }
        Ok(())
    }
}
impl Drop for OutputChanges<'_> {
    fn drop(&mut self) {
        if self.observed {
            self.dirty.store(true, Ordering::Release);
        }
        if self.saw_midi
            && let Some(cell) = self.last_midi_ms
        {
            let ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as u64);
            cell.store(ms, Ordering::Relaxed);
        }
    }
}
struct Host;
impl HostHandlers for Host {
    type Shared<'a> = Callbacks;
    type MainThread<'a> = Callbacks;
    type AudioProcessor<'a> = ();
    fn declare_extensions(builder: &mut HostExtensions<Self>, _: &Callbacks) {
        builder
            .register::<HostLatency>()
            .register::<HostState>()
            .register::<HostGui>()
            .register::<HostParams>();
    }
}

/// The widths of an instance's main buses, read as the pair of numbers the
/// rack draws on the card. The same question the graph adapter asks before it
/// wires an instance in; here it is answered with the widths themselves.
pub(crate) fn main_bus_widths(
    instance: &mut PluginInstance<Host>,
) -> Result<(nice_rack_engine::Channels, nice_rack_engine::Channels), String> {
    let handle = instance.plugin_handle();
    let extension = handle
        .get_extension::<PluginAudioPorts>()
        .ok_or("Plugin has no audio ports")?;
    let mut buffer = AudioPortInfoBuffer::new();
    let mut query = |direction| {
        if extension.count(&handle, direction) != 1 {
            return Err("Only a single main audio bus is supported".to_owned());
        }
        let port = extension
            .get(&handle, 0, direction, &mut buffer)
            .ok_or("Could not query plugin bus")?;
        if !port.flags.contains(AudioPortFlags::IS_MAIN) {
            return Err("Plugin bus is not a main bus".into());
        }
        u8::try_from(port.channel_count)
            .ok()
            .and_then(nice_rack_engine::Channels::new)
            .ok_or_else(|| "Plugin main bus carries no usable channel count".into())
    };
    Ok((query(true)?, query(false)?))
}

/// Ask a deactivated instance to take the bus it is about to be wired into:
/// walk its own port-config list — the list a plugin with more than one bus
/// shape publishes, and nice-plug's CLAP wrapper publishes one entry per
/// declared layout — and select the entry whose main input carries exactly
/// `input` channels and, when `output` names a width, whose main output
/// carries that too. After a success every port question the plugin answers,
/// it answers about the new bus. A plugin with no list, or with no entry of
/// the asked-for width, declines and the instance keeps the bus it came with.
pub(crate) fn adopt_width(
    instance: &mut PluginInstance<Host>,
    input: u32,
    output: Option<u32>,
) -> bool {
    let handle = instance.plugin_handle();
    let Some(configs) = handle.get_extension::<PluginAudioPortsConfig>() else {
        return false;
    };
    let mut buffer = AudioPortsConfigBuffer::new();
    for index in 0..configs.count(&handle) {
        let Some(config) = configs.get(&handle, index, &mut buffer) else {
            continue;
        };
        let fits = config
            .main_input
            .is_some_and(|main| main.channel_count == input)
            && output.is_none_or(|width| {
                config
                    .main_output
                    .is_some_and(|main| main.channel_count == width)
            });
        if fits && configs.select(&handle, config.id).is_ok() {
            return true;
        }
    }
    false
}

#[derive(Debug, Clone)]
pub struct Descriptor {
    pub id: String,
    pub name: String,
    pub vendor: String,
    pub version: String,
    pub description: String,
}

/// Every entry this process has opened, held for the life of the process.
///
/// Native plugins may leave threads or callbacks running after their last
/// instance is destroyed. Unmapping that code can crash the process. NAM now
/// joins its preparation worker, but this host cannot establish every plugin's
/// shutdown contract. Keep one entry per distinct file mapped until process
/// exit, when the operating system releases it.
static LOADED: Mutex<Vec<(PathBuf, PluginEntry)>> = Mutex::new(Vec::new());

/// An entry whose lifetime is managed by Clack. Instantiation stays on the
/// caller's main thread. Only explicitly trusted entries may be loaded.
#[derive(Clone)]
pub struct Entry(PluginEntry);
impl Entry {
    /// Load native executable code, including any dynamic-library constructors.
    ///
    /// The library then stays mapped for the life of the process, whether or
    /// not this handle and everything built from it is dropped, because a
    /// plugin's own threads are not something a host can account for: see
    /// [`LOADED`].
    ///
    /// # Safety
    /// The caller must ensure this library and its plugins are trustworthy and
    /// comply with the CLAP ABI/contracts. Paths and metadata cannot prove this.
    /// See Clack's PluginEntry::load safety contract. This prototype provides no
    /// crash isolation and must be called from the application's main thread.
    #[allow(unsafe_code)]
    pub unsafe fn load(path: &Path) -> Result<Self, String> {
        // Two spellings of one file are one plugin, so a card dropped and
        // dropped again does not ask the same entry to initialise twice.
        let key = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let known = LOADED
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .find(|(kept, _)| *kept == key)
            .map(|(_, entry)| entry.clone());
        if let Some(entry) = known {
            return Ok(Self(entry));
        }
        // SAFETY: caller accepts the same native-library and CLAP contracts.
        // The lock above was released before this call: loading runs the
        // plugin's own initialisation, and foreign code does not get to run
        // while holding our mutex.
        let entry = unsafe { PluginEntry::load(path) }
            .map_err(|error| error.to_string())
            .map(Self)?;
        LOADED
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push((key, entry.0.clone()));
        Ok(entry)
    }

    /// Query a class's currently selected main buses without activating DSP.
    pub fn main_channels(
        &self,
        id: &str,
    ) -> Result<(nice_rack_engine::Channels, nice_rack_engine::Channels), String> {
        main_bus_widths(&mut self.bus_instance(id)?)
    }

    /// The same question asked with a width: what would this class's main
    /// buses be if the rack asked it to carry `want` on its input? A class
    /// whose default bus is already that width answers it immediately; one
    /// that is not is asked through its own port-config list — the list a
    /// plugin with more than one bus shape publishes — and answers with the
    /// config whose main input is exactly that width, output and all. A
    /// class that offers no such config answers with its own default
    /// anyway: refusing the card is the rack's job, not this one's.
    ///
    /// The answer is a query, not a commitment. CLAP keeps a selected
    /// config on the instance it was selected on, and this instance is
    /// thrown away; the chain builder selects again on the instance it
    /// actually runs, and finds exactly the width this promised.
    pub fn main_channels_taking(
        &self,
        id: &str,
        want: Option<nice_rack_engine::Channels>,
    ) -> Result<(nice_rack_engine::Channels, nice_rack_engine::Channels), String> {
        let mut instance = self.bus_instance(id)?;
        let (inputs, outputs) = main_bus_widths(&mut instance)?;
        match want {
            Some(want) if want != inputs => {
                if adopt_width(&mut instance, want.count() as u32, None) {
                    main_bus_widths(&mut instance)
                } else {
                    Ok((inputs, outputs))
                }
            }
            _ => Ok((inputs, outputs)),
        }
    }

    /// The same question asked of both ends at once: what would this class's
    /// main buses be if the rack asked it to carry `want_in` in *and* `want_out`
    /// out? A width asked of one end travels through the class's own port-config
    /// list and brings the other end with it, so a class whose bus shapes pair
    /// unequally answers a one-ended ask with the pair it happens to have; this
    /// door only accepts a config whose two buses are the two widths named, and
    /// a class offering no such pairing keeps the buses it came with rather than
    /// wearing half of what was asked. The answer is a query, exactly as
    /// [`Entry::main_channels_taking`]'s is: the chain builder selects again on
    /// the instance it actually runs.
    pub fn main_channels_at(
        &self,
        id: &str,
        want_in: nice_rack_engine::Channels,
        want_out: nice_rack_engine::Channels,
    ) -> Result<(nice_rack_engine::Channels, nice_rack_engine::Channels), String> {
        let mut instance = self.bus_instance(id)?;
        let (inputs, outputs) = main_bus_widths(&mut instance)?;
        if inputs == want_in && outputs == want_out {
            return Ok((inputs, outputs));
        }
        if adopt_width(
            &mut instance,
            want_in.count() as u32,
            Some(want_out.count() as u32),
        ) {
            main_bus_widths(&mut instance)
        } else {
            Ok((inputs, outputs))
        }
    }

    /// A throwaway instance of a class for asking it bus questions: nothing
    /// activated, no state loaded, dropped as soon as it has answered.
    fn bus_instance(&self, id: &str) -> Result<PluginInstance<Host>, String> {
        let class = CString::new(id).map_err(|error| error.to_string())?;
        let shared = Callbacks::default();
        let main = shared.clone();
        let info = HostInfo::new(
            "Nice Rack",
            "frost",
            "https://github.com/perlindgren/frost",
            "0.1.0",
        )
        .map_err(|error| error.to_string())?;
        PluginInstance::<Host>::new(|_| shared, |_| main, &self.0, &class, &info)
            .map_err(|error| error.to_string())
    }

    pub fn descriptors(&self) -> Result<Vec<Descriptor>, String> {
        let factory = self
            .0
            .get_plugin_factory()
            .ok_or("CLAP entry has no plugin factory")?;
        factory
            .plugin_descriptors()
            .map(|descriptor| {
                Ok(Descriptor {
                    vendor: descriptor
                        .vendor()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    version: descriptor
                        .version()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    description: descriptor
                        .description()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    id: descriptor
                        .id()
                        .ok_or("Plugin descriptor has no ID")?
                        .to_str()
                        .map_err(|e| e.to_string())?
                        .into(),
                    name: descriptor
                        .name()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                })
            })
            .collect()
    }

    /// Process one offline block on a worker, keeping callbacks, activation,
    /// state I/O and deactivation on this main thread. This is a diagnostic
    /// operation, not a realtime graph processor. Only single mono/stereo main
    /// buses are accepted. A plugin requesting restart is reported to the caller.
    pub fn probe(&self, id: &str, sample_rate: f64, frames: u32) -> Result<ProbeReport, String> {
        if !sample_rate.is_finite() || sample_rate <= 0.0 || frames == 0 || frames > 65536 {
            return Err("Probe requires a positive sample rate and 1..=65536 frames".into());
        }
        let id = CString::new(id).map_err(|e| e.to_string())?;
        let signals = Callbacks::default();
        let shared = signals.clone();
        let main = signals.clone();
        let info = HostInfo::new(
            "Nice Rack Probe",
            "frost",
            "https://github.com/perlindgren/frost",
            "0.1.0",
        )
        .map_err(|e| e.to_string())?;
        let mut instance = PluginInstance::<Host>::new(|_| shared, |_| main, &self.0, &id, &info)
            .map_err(|e| e.to_string())?;
        pump(&mut instance, &signals);
        let (inputs, outputs) = {
            let handle = instance.plugin_handle();
            let ports = handle
                .get_extension::<PluginAudioPorts>()
                .ok_or("Plugin does not expose audio ports")?;
            let mut scratch = AudioPortInfoBuffer::new();
            let mut channels = |input| -> Result<usize, String> {
                if ports.count(&handle, input) != 1 {
                    return Err("Probe requires exactly one bus in each direction".into());
                }
                let port = ports
                    .get(&handle, 0, input, &mut scratch)
                    .ok_or("Could not query audio port")?;
                if !port.flags.contains(AudioPortFlags::IS_MAIN)
                    || !(1..=2).contains(&port.channel_count)
                {
                    return Err("Probe supports only mono/stereo main buses".into());
                }
                Ok(port.channel_count as usize)
            };
            (channels(true)?, channels(false)?)
        };
        let state_before = save_state(&mut instance)?;
        if let Some(state) = &state_before {
            let handle = instance.plugin_handle();
            handle
                .get_extension::<PluginState>()
                .unwrap()
                .load(&handle, &mut state.as_slice())
                .map_err(|e| e.to_string())?;
        }
        pump(&mut instance, &signals);
        let stopped = instance
            .activate(
                |_, _| (),
                PluginAudioConfiguration {
                    sample_rate,
                    min_frames_count: 1,
                    max_frames_count: frames,
                },
            )
            .map_err(|e| e.to_string())?;
        let latency = {
            let handle = instance.plugin_handle();
            handle
                .get_extension::<PluginLatency>()
                .map(|ext| ext.get(&handle))
                .unwrap_or(0)
        };
        // These allocations precede start_processing. The offline worker owns
        // them and returns its stopped processor for main-thread deactivation.
        let mut input = vec![vec![0.125f32; frames as usize]; inputs];
        let mut output = vec![vec![0.0f32; frames as usize]; outputs];
        let mut in_ports = AudioPorts::with_capacity(inputs, 1);
        let mut out_ports = AudioPorts::with_capacity(outputs, 1);
        let (stopped, processed) = std::thread::scope(|scope| {
            let job = scope.spawn(move || {
                let mut processor: clack_host::process::PluginAudioProcessor<Host> = stopped.into();
                let processed = (|| {
                    let started = processor.start_processing().map_err(|e| e.to_string())?;
                    let input_audio = in_ports.with_input_buffers([AudioPortBuffer {
                        latency: 0,
                        channels: AudioPortBufferType::f32_input_only(
                            input.iter_mut().map(InputChannel::variable),
                        ),
                    }]);
                    let mut output_audio = out_ports.with_output_buffers([AudioPortBuffer {
                        latency: 0,
                        channels: AudioPortBufferType::f32_output_only(
                            output.iter_mut().map(|b| b.as_mut_slice()),
                        ),
                    }]);
                    started
                        .process(
                            &input_audio,
                            &mut output_audio,
                            &InputEvents::empty(),
                            &mut OutputEvents::void(),
                            Some(0),
                            None,
                        )
                        .map_err(|e| e.to_string())?;
                    Ok::<_, String>(())
                })();
                if processor.is_started() {
                    processor.stop_processing().unwrap();
                }
                let clack_host::process::PluginAudioProcessor::Stopped(stopped) = processor else {
                    unreachable!()
                };
                (stopped, processed.map(|()| output))
            });
            while !job.is_finished() {
                pump(&mut instance, &signals);
                std::thread::park_timeout(std::time::Duration::from_millis(1));
            }
            job.join()
                .map_err(|_| "Plugin processing worker panicked".to_owned())
        })?;
        instance.deactivate(stopped);
        pump(&mut instance, &signals);
        let audio = processed?;
        if signals.0.restart.load(Ordering::Acquire) {
            return Err(
                "Plugin requested restart; the offline probe stopped and deactivated it".into(),
            );
        }
        let state_after = save_state(&mut instance)?;
        Ok(ProbeReport {
            inputs,
            outputs,
            frames,
            latency,
            audio,
            state_supported: state_before.is_some(),
            state_bytes_after: state_after.as_ref().map(|s| s.len()),
            state_roundtrip_matches: state_before
                .as_ref()
                .zip(state_after.as_ref())
                .map(|(before, after)| before == after),
            process_requested: signals.0.process.load(Ordering::Acquire),
        })
    }
}

fn pump(instance: &mut PluginInstance<Host>, signals: &Callbacks) {
    // One visit per service, however many asks came in: see `Callbacks::took_request`.
    if signals.took_request() {
        instance.call_on_main_thread_callback();
    }
}
fn save_state(instance: &mut PluginInstance<Host>) -> Result<Option<Vec<u8>>, String> {
    let handle = instance.plugin_handle();
    let Some(state) = handle.get_extension::<PluginState>() else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    state.save(&handle, &mut bytes).map_err(|e| e.to_string())?;
    Ok(Some(bytes))
}
#[derive(Debug)]
pub struct ProbeReport {
    pub inputs: usize,
    pub outputs: usize,
    pub frames: u32,
    pub latency: u32,
    pub audio: Vec<Vec<f32>>,
    pub state_supported: bool,
    pub state_bytes_after: Option<usize>,
    /// Byte equality only; plugins may legitimately change state while processing.
    pub state_roundtrip_matches: Option<bool>,
    pub process_requested: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn callbacks_remain_observable_until_the_owner_handles_them() {
        let callbacks = Callbacks::default();
        callbacks.request_callback();
        callbacks.request_restart();
        callbacks.request_process();
        assert!(callbacks.0.callback.swap(false, Ordering::AcqRel));
        assert!(!callbacks.0.callback.load(Ordering::Acquire));
        assert!(callbacks.0.restart.load(Ordering::Acquire));
        assert!(callbacks.0.process.load(Ordering::Acquire));
    }

    /// Asks pile up, visits do not, and the pile is not left behind.
    ///
    /// `pump` visits the plugin once per `service` in which anything was asked, so a
    /// plugin that asked three times while the rack was being edited gets one visit.
    /// That is only fair if the visit covers all three, and it does: the visit is
    /// nice-plug's `on_main_thread`, which pops its task queue until empty
    /// (`wrapper/clap/wrapper.rs:2388`). This test is the half of that fact the flag
    /// itself owns — three asks answer as one visit, and after the visit nothing is owed
    /// until somebody asks again — because the collapse is invisible from the outside:
    /// a host that instead visited once per ask would sound the same here and burn the
    /// main thread instead, and a `swap` changed to a plain load would never stop
    /// visiting. Both are visible only against this expectation.
    #[test]
    fn three_asks_before_a_service_are_one_visit() {
        let callbacks = Callbacks::default();
        assert!(!callbacks.took_request(), "nobody asked");
        callbacks.request_callback();
        callbacks.request_callback();
        callbacks.request_callback();
        assert!(callbacks.took_request(), "the visit this service owes");
        assert!(
            !callbacks.took_request(),
            "the two further asks were covered by that visit, since the visit drains"
        );
        callbacks.request_callback();
        assert!(callbacks.took_request(), "and a new ask is a new visit");
    }
}

#[cfg(test)]
mod change_tests {
    use super::*;
    use clack_host::events::io::OutputEventBuffer;
    use clack_host::events::{
        Event, Pckn,
        event_types::{NoteOnEvent, ParamValueEvent},
    };

    #[test]
    fn dirty_notifications_are_shared_with_the_audio_observer() {
        let signals = Callbacks::default();
        let audio = signals.clone();
        signals.mark_dirty();
        assert!(audio.0.changed.swap(false, Ordering::AcqRel));
        let event = ParamValueEvent::new(0, ClapId::new(3), Pckn::match_all(), 0.5);
        {
            let mut output = OutputChanges::new(&audio.0.changed);
            output.try_push(event.as_unknown()).unwrap();
            assert!(!signals.0.changed.load(Ordering::Acquire));
        }
        assert!(signals.0.changed.load(Ordering::Acquire));
    }
    #[test]
    fn parameter_events_mark_state_dirty_without_audio_thread_allocations() {
        let signals = Callbacks::default();
        let event = ParamValueEvent::new(0, ClapId::new(3), Pckn::match_all(), 0.5);
        let allocations = allocation_counter::measure(|| {
            let mut output = OutputChanges::new(&signals.0.changed);
            for _ in 0..256 {
                output.try_push(event.as_unknown()).unwrap();
            }
        });
        assert_eq!(allocations.count_total, 0);
        assert!(signals.0.changed.load(Ordering::Acquire));
    }
    #[test]
    fn notes_do_not_trigger_state_capture() {
        let signals = Callbacks::default();
        let event = NoteOnEvent::new(0, Pckn::match_all(), 1.0);
        {
            let mut output = OutputChanges::new(&signals.0.changed);
            output.try_push(event.as_unknown()).unwrap();
        }
        assert!(!signals.0.changed.load(Ordering::Acquire));
    }
}
