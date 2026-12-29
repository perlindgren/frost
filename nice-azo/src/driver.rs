//! One instance's state machine, with no Windows and no vtable in it.
//!
//! Everything a host can ask a driver that is *not* about its buffers or its clock lives
//! here: which channels exist, which rates are claimed, what the latencies are, what a
//! refusal meant. Keeping it out of `win` is what lets the Linux leg of the gate assert
//! the answers a DAW depends on — including the ones a mistake in would make a host show
//! a greyed-out device with no explanation.
//!
//! # Role
//!
//! A driver instance is told what it is by what its host asks for in `createBuffers`
//! ([`Role`]). There is no ASIO way to say "I am the producer", and none is needed: the
//! rack, which has audio to give, asks only for output channels (`nice-common`'s copy
//! "never opens a second driver's inputs at all", `asio_io.rs:419-421`), and an observer
//! such as OBS asks only for inputs.

use crate::config;
use crate::sys::{self, ResultCode, SampleType};
use std::ffi::c_long;

/// How far a host has taken this instance. Not a state machine for its own sake: each
/// edge is an ASIO rule about what may be asked yet, and the refusal that follows from
/// breaking it.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// `CoCreateInstance` returned. Nothing may be asked except `init`.
    #[default]
    Created,
    /// `init` answered true. Channel, rate and ladder questions are answerable; buffers
    /// may be cut.
    Ready,
    /// `createBuffers` succeeded. The host owns the halves and may be asked to fill them.
    Prepared,
    /// `start` succeeded. Callbacks are running.
    Running,
    /// `disposeBuffers` ran, or the buffers were never cut and are going away. A callback
    /// that arrives now must touch nothing, which is the reason this is a phase and not
    /// an absence of one.
    Detached,
}

/// What this instance's host asked for, decided at `createBuffers`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Output channels only: the host has audio for the bus. The rack.
    Producer,
    /// Input channels only: the host wants the bus. A DAW tracking the rack, an OBS input, a
    /// recorder — anything that listens.
    Reader,
    /// Both directions named in one `createBuffers`, which a great many hosts do and not because
    /// they are confused. Measured, not assumed: OBS 33.0.3 asked for `in0, in1, out0, out1` on all
    /// three of its calls — the probe, the stream and the retry — every time its ASIO source was
    /// pointed at this device (pid 33400, 2026-12-28 21:06:49, in `target\tmp\obs-trace.txt`), and
    /// its upstream ASIO host builds that request from [`Instance::channels`], so it asks for both
    /// whenever a device says it has both. Refusing that was a wall in front of a whole family of
    /// hosts, so it is granted — as the reading side, plus a **discard sink**:
    ///
    /// * the inputs are served exactly as a [`Role::Reader`]'s are, because that is the audio the
    ///   host came for and the only direction this device can actually deliver;
    /// * the outputs are allocated, handed over zero-filled, and then never read or written again,
    ///   because publishing them to the page these same inputs read would be an echo with a gain of
    ///   one and the rack holds the producer's lease in any case, so the claim would be refused
    ///   anyway.
    ///
    /// Nothing about that is hidden from the person using it: `createBuffers` traces the grant in
    /// the same breath as the channel count, and `stop` traces how many blocks were thrown away.
    /// A host that genuinely wants to *feed* the bus names only its outputs and gets
    /// [`Role::Producer`], which is the answer that actually carries audio.
    ReaderWithSink,
}

impl Role {
    /// Whether this instance's clock publishes the host's blocks to the bus.
    pub fn feeds(self) -> bool {
        matches!(self, Self::Producer)
    }

    /// Whether this instance's clock fills the host's input halves from the bus.
    pub fn reads(self) -> bool {
        matches!(self, Self::Reader | Self::ReaderWithSink)
    }

    /// Whether this instance cut output buffers that go nowhere. Their existence is a concession to
    /// hosts that cannot ask for one direction, and the whole point of naming them here is that
    /// every place a decision shows up — the trace, the legs, this type — should say so.
    pub fn sinks(self) -> bool {
        matches!(self, Self::ReaderWithSink)
    }
}

/// One driver object, as a host left it.
///
/// Note what is *not* here: the frame position and the overload count. Both belong to the
/// clock thread, which publishes them block by block while a host's UI thread reads them
/// through `getSamplePosition`, so they live in [`crate::stream::Shared`] as atomics. Kept
/// out of this struct, then, for the same reason the whole state machine is kept out of the
/// vtable — a plain `u64` in here would be a data race with a tick, and `Instance` would stop
/// being a value that can be built and asserted in a test with no threads at all.
#[derive(Debug, Clone)]
pub struct Instance {
    pub phase: Phase,
    /// The rate this instance runs at. A reader's is its own; a producer's is also the
    /// rate stamped into the bus for readers to resample against.
    pub rate: f64,
    /// Frames per block, per ASIO's `createBuffers` answer.
    pub frames: u32,
    /// The size [`Instance::ladder`] names as preferred, which is what the *device* offers
    /// rather than what this host was given: a host that asked for 32 leaves this where the
    /// settings put it, so the next host is offered the same thing this one was.
    pub preferred: u32,
    pub role: Option<Role>,
    /// The last refusal, in words. `getErrorMessage` has 124 bytes for it, so refusals
    /// are written to be read by whoever is troubleshooting a device list.
    pub last_error: String,
}

impl Default for Instance {
    fn default() -> Self {
        Self {
            phase: Phase::Created,
            rate: config::DEFAULT_RATE as f64,
            frames: config::PREFERRED_FRAMES,
            preferred: config::PREFERRED_FRAMES,
            role: None,
            last_error: String::new(),
        }
    }
}

impl Instance {
    /// An instance as the machine's settings make it: the rate a host gets if it asks for
    /// none, and the block size the ladder prefers. Everything else is the same as
    /// [`Default::default`], including the phase - a setting is not a host, and nothing here
    /// has been *asked* yet.
    ///
    /// This is the only place [`crate::settings`] reaches the state machine, and it is called
    /// once, when a host makes an object. Reading it anywhere later would let a panel change
    /// the numbers under a stream whose clock is already ticking at the old ones.
    pub fn from_settings(settings: &crate::settings::Settings) -> Self {
        Self {
            rate: settings.rate as f64,
            frames: settings.frames,
            preferred: settings.frames,
            ..Self::default()
        }
    }
    /// Why the last call failed, for `getErrorMessage`.
    pub fn refuse(&mut self, message: impl Into<String>, code: ResultCode) -> ResultCode {
        self.last_error = message.into();
        code
    }

    /// Clears a refusal that has been overtaken by a successful call: a stale sentence on
    /// a working device is worse than no sentence.
    pub fn clear_error(&mut self) {
        self.last_error.clear();
    }

    /// `getChannels`. Two and two, always: ASIO asks this before `createBuffers`, so an
    /// answer that depended on the bus being fed would have to be wrong half the time.
    ///
    /// The symmetry is load-bearing in a way this note used to miss. A host builds its
    /// `createBuffers` request out of these two numbers, so saying two-and-two is what makes
    /// OBS-shaped hosts ask for four buffers — and they do, every call, which was measured rather
    /// than argued about ([`Role::ReaderWithSink`]). The honest alternative, answering `2, 0`,
    /// would make OBS work unmodified but would hide the one direction a host can *feed* the rack
    /// through, so the symmetry stays and the four-buffer request is served instead of refused.
    pub fn channels(&self) -> (c_long, c_long) {
        (sys::CHANNELS_PER_SIDE, sys::CHANNELS_PER_SIDE)
    }

    /// `getBufferSize`. See [`config`] for why the granularity is 1, and
    /// [`Instance::preferred`] for why the preferred size is a field rather than
    /// [`config::PREFERRED_FRAMES`]: it is the one number on this ladder a person is allowed
    /// to choose, through [`crate::settings`].
    pub fn ladder(&self) -> (c_long, c_long, c_long, c_long) {
        (
            config::MIN_FRAMES as c_long,
            config::MAX_FRAMES as c_long,
            self.preferred as c_long,
            config::GRANULARITY,
        )
    }

    /// `getLatencies`, in frames, for the current block size. Both directions carry the bridge:
    /// a block is written into a half-buffer, crosses the bus, and is read out of another
    /// half-buffer. Understating this is how a user ends up recording a DAW with a compensation
    /// window the wrong size, so it is computed and not guessed.
    ///
    /// The input side carries one thing more, and it is not a rounding: a reader's blocks wait
    /// for [`crate::consume::CUSHION_BLOCKS`] of the host's own blocks to stand in the queue
    /// before a frame is delivered, because that cushion is what absorbs the jitter between two
    /// crystals. A host cannot see that delay from its own buffer size, and a DAW that was not
    /// told about it will place a recording early by exactly that much. It is stated
    /// unconditionally, before and after `createBuffers` alike, because `getLatencies` may be
    /// asked at either time and the answer must not be a guess about which side the host is on:
    /// a producer with no inputs is unaffected by a number it will never route anything through.
    pub fn latencies(&self) -> (c_long, c_long) {
        let bridge = config::latency_frames(self.frames);
        let cushion = crate::consume::CUSHION_BLOCKS as u32;
        (
            bridge.saturating_add(cushion.saturating_mul(self.frames)) as c_long,
            bridge as c_long,
        )
    }

    /// `canSampleRate`. Silence about a rate means no: `NO_CLOCK` is what `azo`-class
    /// hosts test as "not OK" (`azo-sys` names the value; a host only compares against
    /// `OK`).
    pub fn can_sample_rate(&self, rate: f64) -> ResultCode {
        if config::rate_supported(rate) {
            ResultCode::OK
        } else {
            ResultCode::NO_CLOCK
        }
    }

    /// `setSampleRate`. Refused once buffers are cut, and that refusal is the device
    /// behaving: ASIO has a `sampleRateDidChange` callback for a driver that changes the
    /// rate under a host, and a virtual device that does it on request has no reason to.
    /// A host that wants another rate stops, sets, and starts — or simply reopens, which
    /// is what every host of this repository's own does.
    pub fn set_sample_rate(&mut self, rate: f64) -> ResultCode {
        match self.can_sample_rate(rate) {
            ResultCode::OK if matches!(self.phase, Phase::Running | Phase::Prepared) => self.refuse(
                format!(
                    "the device is running at {} Hz; dispose the buffers before changing the rate",
                    self.rate as u32
                ),
                ResultCode::INVALID_MODE,
            ),
            ResultCode::OK => {
                self.rate = rate;
                self.clear_error();
                ResultCode::OK
            }
            _ => self.refuse(
                format!(
                    "{} Hz is not one of {:?}",
                    rate,
                    config::RATES
                ),
                ResultCode::NO_CLOCK,
            ),
        }
    }

    /// `getChannelInfo`. Channel group 0 only, and the names say which side they are on,
    /// because a host's channel list shows exactly this text and an observer choosing
    /// "Azo In 1" over "Azo Out 1" is the difference between a recording and a hum.
    pub fn channel_info(
        &self,
        channel: c_long,
        is_input: bool,
    ) -> Result<(&'static str, SampleType), ResultCode> {
        if !(0..sys::CHANNELS_PER_SIDE).contains(&channel) {
            return Err(ResultCode::INVALID_PARAMETER);
        }
        let name = match (is_input, channel) {
            (true, 0) => "Azo In L",
            (true, _) => "Azo In R",
            (false, 0) => "Azo Out L",
            (false, _) => "Azo Out R",
        };
        Ok((name, sys::SAMPLE_TYPE_F32_LSB))
    }

    /// `createBuffers`, as far as the state machine is concerned: what the host asked for,
    /// whether this instance can honour it, and what it therefore is. The caller then
    /// allocates the halves; nothing here can allocate, which is what lets the same
    /// function be the answer to a `createBuffers` and the assertion in a test.
    ///
    /// `inputs` and `outputs` are the channel numbers the host named, in the order it
    /// named them. ASIO allows a host to name input 1 and no other; this device serves
    /// whichever subset it is given, so a reader that wants the right channel only does
    /// not pay for the left one.
    ///
    /// Changes nothing except [`Instance::last_error`], on purpose. `createBuffers` can still
    /// fail after this succeeds — the buffers themselves are not allocated by the time the
    /// decision is made — and an instance that had already moved to [`Phase::Prepared`] would
    /// then be an instance that believes it has buffers it does not have, which is a `start`
    /// away from a clock with nowhere to put a block. Ask with [`Instance::plan`], and
    /// [`Instance::commit`] once the halves exist.
    pub fn plan(
        &mut self,
        inputs: &[c_long],
        outputs: &[c_long],
        frames: u32,
    ) -> Result<Role, ResultCode> {
        if inputs.is_empty() && outputs.is_empty() {
            return Err(ResultCode::INVALID_PARAMETER);
        }
        for c in inputs.iter().chain(outputs) {
            if !(0..sys::CHANNELS_PER_SIDE).contains(c) {
                return Err(ResultCode::INVALID_PARAMETER);
            }
        }
        if !config::size_supported(frames) {
            return Err(ResultCode::INVALID_PARAMETER);
        }
        if matches!(self.phase, Phase::Prepared | Phase::Running) {
            // A second `createBuffers` on one instance is the seam cpal's ASIO bugs live
            // on (`asio_io.rs:13-27`). The device refuses it in words.
            return Err(self.refuse(
                "this instance already has buffers; dispose them before creating new ones",
                ResultCode::INVALID_MODE,
            ));
        }
        Ok(match (inputs.is_empty(), outputs.is_empty()) {
            (true, false) => Role::Producer,
            (false, true) => Role::Reader,
            // Both lists named: the reading side wins, and the outputs become a sink. See
            // [`Role::ReaderWithSink`] for why this is a grant rather than the refusal it used to
            // be, and for what the host is told it got.
            _ => Role::ReaderWithSink,
        })
    }

    /// The state change [`Instance::plan`] allowed, applied when the buffers it was asked about
    /// are real. Separate because the two things happen at different points in `createBuffers`,
    /// and because a driver that has committed cannot take it back without telling the host.
    ///
    /// This is also the point where a fresh generation begins, so the caller resets the frame
    /// position with it — by making a new [`crate::stream::Shared`], not by a field here, since
    /// the count belongs to the thread that will produce it.
    pub fn commit(&mut self, role: Role, frames: u32) {
        self.frames = frames;
        self.role = Some(role);
        self.phase = Phase::Prepared;
        self.clear_error();
    }

    /// `disposeBuffers`. Idempotent, because a host that is shutting a driver down is
    /// allowed to be careless about the order.
    pub fn dispose(&mut self) {
        self.phase = Phase::Detached;
        self.role = None;
    }

    /// `start`. Buffers first: a callback with nowhere to put a block is a crash in
    /// whichever host did the asking.
    pub fn start(&mut self) -> ResultCode {
        if self.phase != Phase::Prepared {
            return self.refuse(
                "the device was started before its buffers were created",
                ResultCode::NOT_PRESENT,
            );
        }
        self.phase = Phase::Running;
        self.clear_error();
        ResultCode::OK
    }

    /// `stop`. Answers OK even from `Prepared`: a host that stops a device it never
    /// started is not wrong about the state it wants.
    pub fn stop(&mut self) -> ResultCode {
        if matches!(self.phase, Phase::Prepared | Phase::Running) {
            self.phase = Phase::Prepared;
            self.clear_error();
            ResultCode::OK
        } else {
            ResultCode::NOT_PRESENT
        }
    }

    /// `future`, for the selectors this device has an opinion about. Anything else is
    /// `INVALID_PARAMETER`, which is what a 2.0 host is told and what cwASIO's own driver
    /// skeleton answers for an unknown selector.
    pub fn future(&self, selector: c_long) -> ResultCode {
        use sys::future as f;
        match selector {
            // No time code, and no input monitor: the rack's own bypass is the monitoring
            // path, and a second one inside the bus would be a second opinion about delay.
            f::CAN_TIME_INFO | f::CAN_TIME_CODE | f::CAN_INPUT_MONITOR => {
                ResultCode::INVALID_PARAMETER
            }
            f::ENABLE_TIME_CODE_READ | f::DISABLE_TIME_CODE_READ | f::SET_INPUT_MONITOR => {
                ResultCode::INVALID_PARAMETER
            }
            // Counted, so the device says yes: `stream::Shared::overloads` is real and every
            // tick measures its own deadline, and an instance that reported nothing would
            // answer `OK` falsely.
            f::CAN_REPORT_OVERLOAD => ResultCode::OK,
            // The bus is not an internal buffer a host can ask the size of; the answer it
            // needs is `getLatencies`.
            f::GET_INTERNAL_BUFFER_SAMPLES => ResultCode::INVALID_PARAMETER,
            _ => ResultCode::INVALID_PARAMETER,
        }
    }
}
