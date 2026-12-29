//! The COM object a host builds inside its own process, its vtable, and the exports that
//! let it be built.
//!
//! Three things about this file are worth knowing before reading it:
//!
//! * **The vtable order is the ABI.** [`sys`] declares 24 slots and this file fills all 24
//!   in that order. A method in the wrong place is not a compile error — it is a host
//!   calling `getLatencies` and getting a buffer ladder, in a machine that is now running a
//!   stranger's audio. `tests/abi.rs` is the guard.
//! * **Nothing here may unwind.** A panic that crosses a vtable slot lands in a host's
//!   frame in a language it is not written in; on x86-64 Windows unwinding through a foreign
//!   frame is undefined and in practice is a crash in the host. Every slot therefore goes
//!   through `guarded`, which turns a panic into a refusal plus a trace. The same rule the
//!   repository already applies to a driver callback on the host side
//!   (`nice-common/src/audio_io.rs`, where a plugin panic stops a stream rather than an app).
//! * **One thread in this vtable, one thread in the audio.** `ThreadingModel = Apartment` says
//!   the object belongs to the thread that created it, and ASIO's rule is that a host does not
//!   walk one object's vtable from two threads at once. That is what lets [`State`] be an
//!   `UnsafeCell` instead of a lock: a lock in a driver is either a priority inversion or a wait
//!   inside a callback, and both are audible. The instance *does* have a second thread, the
//!   clock, and it is kept out of `State` entirely — [`crate::stream`] is the part of the audio
//!   path that thread owns outright, and the only thing both touch is
//!   [`State::shared`], which is atomics for exactly that reason. What this file calls into the
//!   host is two functions, `bufferSwitch` and `asioMessage`; a host that answers them by
//!   calling back into this vtable is entitled to ask the questions that read a counter
//!   (`getSamplePosition`), and nothing else, because it is then on the clock's thread and the
//!   premise above is its host's to keep, not ours.

#![allow(
    unsafe_code,
    reason = "this is the driver interface: raw vtables and raw buffers"
)]

use crate::bus;
use crate::config::{DRIVER_NAME, DRIVER_VERSION};
use crate::driver::{Instance, Role};
use crate::stream::{self, Shared};
use crate::sys::{
    self, Bool, BufferInfo, Callbacks, ChannelInfo, ClockSource, DriverVtbl, Guid, HResult,
    IID_ICLASS_FACTORY, IID_IUNKNOWN, ResultCode, Split64,
};
use crate::win::clock::Clock;
use crate::win::register;
use crate::win::section::Section;
use std::cell::UnsafeCell;
use std::ffi::{c_long, c_void};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

/// Live driver objects, for `DllCanUnloadNow`. A host that asks while one is open is told
/// `S_FALSE`: unloading a DLL a host still holds a pointer into is not something this
/// crate gets to decide, but it can refuse to offer it.
static LIVE: AtomicU32 = AtomicU32::new(0);

/// What one host's instance owns. Everything in here is per host: two applications that
/// both selected this device have two of these, two clocks, and one bus between them.
///
/// # Threading
///
/// A vtable call and a clock tick are two threads, and this struct belongs to the first of
/// them. What a tick needs is moved into it at `start` and is not reachable from here
/// afterwards — see [`crate::stream`], whose whole reason to exist is that split. The one
/// thing in both is [`State::shared`], which is atomics for exactly that reason.
pub struct State {
    pub instance: Instance,
    /// The `sysRef` the host passed to `init` — its main window, for a driver that ever
    /// wants to show a dialog. Stored rather than used: see `control_panel`.
    pub window: usize,
    /// The shared page, mapped once per instance. Reference counted by the kernel: the last
    /// process to let go of it is the one that frees it, which is why no protocol here needs
    /// to negotiate who creates it.
    pub section: Option<Section>,
    /// The buffer halves `createBuffers` handed the host, two per channel — ASIO's two
    /// alternating halves — in the order the host named its channels, each paired with the
    /// channel number it belongs to. Owned here until `disposeBuffers`, because ASIO says the
    /// driver allocates them and keeps them until then, and a host that keeps reading freed
    /// halves is a host this device has to assume exists. The pointers written into the host's
    /// `ASIOBufferInfo` are these boxes' first elements, so freeing them is dropping the
    /// boxes: no `Box::from_raw` on a length this file would have to remember.
    pub halves: Vec<(c_long, Box<[f32]>)>,
    /// The output halves of a host that named both directions, kept apart from
    /// [`State::halves`] because the clock must never see them. They are allocated and handed over
    /// like any other half — the host owns addresses that must stay valid until `disposeBuffers` —
    /// and then nothing whatsoever is done with them, which is the difference between a discard
    /// sink and a loopback. Declared where it is so they are freed after the clock has been joined
    /// and before the page they were cut beside goes away.
    ///
    /// See [`Role::ReaderWithSink`] for the hosts this exists for.
    pub sink: Vec<(c_long, Box<[f32]>)>,
    /// This instance's clock, running between `start` and `stop`.
    pub clock: Option<Clock>,
    /// The host's callbacks. `createBuffers` gives a bare pointer with no user data, so it
    /// is kept as it came — and only used on the clock thread, never re-entered from a
    /// callback.
    pub callbacks: *const Callbacks,
    /// The two numbers a host is allowed to ask for while a block is in flight, which is
    /// precisely why they are atomics and not fields of [`State::instance`]: `start` hands a
    /// copy to the clock thread and `getSamplePosition` reads this one from the host's thread.
    /// Replaced wholesale at `createBuffers`, which is what makes a new generation of buffers
    /// start at frame zero without anybody having to reset a counter mid-run.
    pub shared: Arc<Shared>,
}

impl State {
    fn new() -> Self {
        // Read once, here, and never again for this instance. A panel that changed these
        // numbers while a host was streaming must not find the clock ticking at one rate and
        // `getSampleRate` answering another, which is the whole reason the settings have a
        // load point rather than being consulted on every query.
        let settings = crate::settings::Settings::read();
        for line in settings.trace_lines() {
            crate::log::line(&line);
        }
        Self {
            instance: Instance::from_settings(&settings),
            window: 0,
            section: None,
            halves: Vec::new(),
            sink: Vec::new(),
            clock: None,
            callbacks: std::ptr::null(),
            shared: Arc::default(),
        }
    }
}

impl Drop for State {
    fn drop(&mut self) {
        // The clock goes before anything it touches. Rust drops fields in declaration order,
        // and `section` and `halves` are declared above `clock`, so a host that releases its
        // last reference without calling `disposeBuffers` — which every host is entitled to be
        // careless about — would otherwise unmap the page and free the halves while the tick
        // was still running. `Clock::drop` joins the thread, so after this line the audio path
        // is gone rather than merely asked to stop.
        self.clock = None;
    }
}

/// The object. `vtable` first, because that is what a COM caller assumes, and because a C++
/// `this` is a pointer to exactly this.
#[repr(C)]
pub struct Object {
    vtable: *const DriverVtbl,
    refs: AtomicU32,
    state: UnsafeCell<State>,
}

/// The one vtable every instance shares.
///
/// Field-shorthand on purpose: the name on each line is then both the slot and the function,
/// so a slot cannot be filled with the wrong method without the two names disagreeing in
/// print. The order of the *fields* in `sys::DriverVtbl` is what fixes the ABI; `tests/abi.rs`
/// guards its size.
pub static VTABLE: DriverVtbl = DriverVtbl {
    query_interface,
    add_ref,
    release,
    init,
    get_driver_name,
    get_driver_version,
    get_error_message,
    start,
    stop,
    get_channels,
    get_latencies,
    get_buffer_size,
    can_sample_rate,
    get_sample_rate,
    set_sample_rate,
    get_clock_sources,
    set_clock_source,
    get_sample_position,
    get_channel_info,
    create_buffers,
    dispose_buffers,
    control_panel,
    future,
    output_ready,
};

/// Builds one object. Called by the class factory below, and by nothing else: the
/// `CoCreateInstance` route through `DllGetClassObject` is the only way in.
fn create() -> *mut Object {
    let object = Box::into_raw(Box::new(Object {
        vtable: &VTABLE,
        refs: AtomicU32::new(1),
        state: UnsafeCell::new(State::new()),
    }));
    LIVE.fetch_add(1, Ordering::Relaxed);
    object
}

/// Every slot's wrapper: no panic leaves here.
fn guarded<T: Default>(this: *mut c_void, then: impl FnOnce(&mut State) -> T) -> T {
    if this.is_null() {
        return T::default();
    }
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: `this` is a live `Object` for as long as the host holds a reference, and
        // the apartment rule means one thread is inside this vtable at a time.
        unsafe { then(&mut *(*this.cast::<Object>()).state.get()) }
    }));
    match outcome {
        Ok(value) => value,
        Err(_) => {
            crate::win::trace("a driver method panicked; the host got a refusal instead");
            T::default()
        }
    }
}

/// Copies text into a fixed ASIO char buffer, NUL-padded, and never past the end.
fn copy_into(bytes: *mut u8, capacity: usize, text: &str) {
    if bytes.is_null() {
        return;
    }
    // SAFETY: `capacity` is the buffer's documented size (`[u8; 32]` for a name, `[u8; 124]`
    // for an error string) and `bytes` points at it.
    unsafe {
        let buffer = std::slice::from_raw_parts_mut(bytes, capacity);
        for slot in buffer.iter_mut() {
            *slot = 0;
        }
        let take = text.len().min(capacity - 1);
        buffer[..take].copy_from_slice(&text.as_bytes()[..take]);
    }
}

unsafe extern "system" fn query_interface(
    this: *mut c_void,
    iid: *const Guid,
    out: *mut *mut c_void,
) -> HResult {
    if iid.is_null() || out.is_null() {
        return HResult::INVALIDARG;
    }
    // ASIO reuses the class id as the interface id, so a host that has just created the
    // instance asks for *its own CLSID* and expects the driver back: `azo` does
    // (`azo-0.6.1/src/driver.rs:226`), and so does a host built on the SDK. Accepting both
    // that and `IUnknown` is the whole of what an ASIO object has to answer.
    let want = unsafe { *iid };
    if want == IID_IUNKNOWN || want == sys::CLSID_NICE_AZO {
        unsafe {
            *out = this;
            add_ref(this);
        }
        HResult::OK
    } else {
        HResult::NO_INTERFACE
    }
}

unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
    // SAFETY: a live object; the count is atomic so a host that releases from another thread
    // during teardown still gets a coherent last count.
    unsafe { (*this.cast::<Object>()).refs.fetch_add(1, Ordering::AcqRel) + 1 }
}

unsafe extern "system" fn release(this: *mut c_void) -> u32 {
    let object = this.cast::<Object>();
    // SAFETY: as in `add_ref`.
    let left = unsafe { (*object).refs.fetch_sub(1, Ordering::AcqRel) - 1 };
    if left == 0 {
        LIVE.fetch_sub(1, Ordering::Relaxed);
        // SAFETY: the last reference. Dropping the box runs `State`'s destructor, which
        // stops and joins the clock and unmaps the section — in that order, because a
        // callback that fires into an unmapped page is the crash this crate cannot afford.
        drop(unsafe { Box::from_raw(object) });
    }
    left
}

unsafe extern "system" fn init(this: *mut c_void, sys_ref: *mut c_void) -> Bool {
    guarded(this, |state| {
        state.window = sys_ref as usize;
        state.instance.phase = crate::driver::Phase::Ready;
        Bool::TRUE
    })
}

unsafe extern "system" fn get_driver_name(this: *mut c_void, name: *mut u8) {
    guarded(this, |_| {
        copy_into(name, 32, DRIVER_NAME);
    });
}

unsafe extern "system" fn get_driver_version(_this: *mut c_void) -> c_long {
    DRIVER_VERSION
}

unsafe extern "system" fn get_error_message(this: *mut c_void, string: *mut u8) {
    guarded(this, |state| {
        copy_into(string, 124, &state.instance.last_error);
    });
}

unsafe extern "system" fn start(this: *mut c_void) -> ResultCode {
    guarded(this, |state| {
        if state.clock.is_some() {
            // A host that calls `start` twice is not asking for a second clock.
            return ResultCode::OK;
        }
        // The state machine is the one gate for "buffers first": a callback with nowhere to put
        // a block is a crash in whichever host did the asking. Everything below has to undo
        // this move if it fails, which is what [`not_running`] is for.
        let answer = state.instance.start();
        if answer != ResultCode::OK {
            return answer;
        }
        let Some(section) = state.section.as_ref() else {
            return not_running(
                state,
                format!(
                    "{DRIVER_NAME} has no bus mapped, so it has nowhere to publish; create the \
                     buffers again"
                ),
                ResultCode::NOT_PRESENT,
            );
        };
        // Everything the tick needs, gathered into one value and moved into the clock below.
        // The halves travel as addresses on purpose: they stay owned by `State`, the clock
        // thread may touch them, and `disposeBuffers` cannot run before that thread has been
        // joined — see [`crate::stream`]'s module note for the whole argument.
        let rate = state.instance.rate.round() as u32;
        let frames = state.instance.frames;
        let audio = if state.instance.role.is_some_and(Role::reads) {
            Audio::Reading(Box::new(stream::Receiver::start(stream::Listen {
                bus: section.bus(),
                frames,
                rate,
                callbacks: state.callbacks,
                planes: state
                    .halves
                    .iter_mut()
                    .map(|(channel, block)| (*channel, block.as_mut_ptr()))
                    .collect(),
                shared: Arc::clone(&state.shared),
            })))
        } else {
            let plan = stream::Plan {
                bus: section.bus(),
                frames,
                rate,
                callbacks: state.callbacks,
                planes: state
                    .halves
                    .iter()
                    .map(|(channel, block)| (*channel, block.as_ptr()))
                    .collect(),
                shared: Arc::clone(&state.shared),
            };
            match stream::Producer::start(plan) {
                Ok(producer) => Audio::Feeding(producer),
                Err(e) => {
                    return not_running(
                        state,
                        format!("{DRIVER_NAME} lost the bus before it started: {e}"),
                        ResultCode::INVALID_MODE,
                    );
                }
            }
        };
        let (period, frames, rate) = (audio.period(), audio.frames(), audio.rate());
        // SAFETY: the host's `ASIOCallbacks` are live between `createBuffers` and
        // `disposeBuffers` (ASIO's own rule, `azo-0.6.1/src/driver.rs:92-94`), and the half
        // addresses belong to `State::halves`, which outlives this thread for the reason in the
        // note above. The audio path is its only owner, and it is inside `run`.
        unsafe { run(state, audio, period, frames, rate) }
    })
}

/// Which side of the device this instance's clock is going to run. The two paths differ in what
/// a tick owns — a lease and a host that fills halves, or a reader slot and two halves this
/// crate fills — and not in how they are started, stopped or joined, which is why one enum can
/// carry both into [`run`] instead of two near-identical copies of `Clock::start`.
enum Audio {
    Feeding(stream::Producer),
    /// Boxed because a [`stream::Receiver`] carries its resampler inline — 1 536 taps, which is
    /// not a thing to put in every variant of an enum that also holds a producer.
    Reading(Box<stream::Receiver>),
}

impl Audio {
    fn period(&self) -> Duration {
        match self {
            Self::Feeding(producer) => producer.period(),
            Self::Reading(receiver) => receiver.period(),
        }
    }

    fn frames(&self) -> usize {
        match self {
            Self::Feeding(producer) => producer.frames(),
            Self::Reading(receiver) => receiver.frames(),
        }
    }

    fn rate(&self) -> u32 {
        match self {
            Self::Feeding(producer) => producer.rate(),
            Self::Reading(receiver) => receiver.rate(),
        }
    }

    /// One block, either way round.
    ///
    /// # Safety
    ///
    /// The host's `ASIOCallbacks` and every half-buffer address the path was built with must be
    /// live. ASIO guarantees the first between `createBuffers` and `disposeBuffers`; the halves
    /// are alive because `win::object` joins the clock thread before it frees them.
    unsafe fn tick(&mut self) {
        match self {
            // SAFETY: the contract above, which `run`'s caller states and `State`'s
            // `Drop` enforces.
            Self::Feeding(producer) => unsafe { producer.tick() },
            // SAFETY: as above.
            Self::Reading(receiver) => unsafe { receiver.tick() },
        }
    }
}

/// Puts a running instance's audio path on its own clock, and the clock in [`State`].
///
/// The one place that knows how a start ends: a clock that will not start has to take the
/// `Running` phase back with it, because a device claiming it with no thread behind it answers
/// `getSamplePosition` with a frozen number forever — the failure mode a host has no way to
/// notice by itself.
///
/// # Safety
///
/// `tick` is called once per period on the clock's thread, with whatever `audio` owns. See
/// [`Audio::tick`] for what has to be true of the host's pointers for that to hold.
unsafe fn run(
    state: &mut State,
    mut audio: Audio,
    period: Duration,
    frames: usize,
    rate: u32,
) -> ResultCode {
    match Clock::start(period, move || {
        // SAFETY: the contract of this function, restated at the closure that outlives the
        // call: the host's callbacks and the halves are live until this thread is joined, and
        // `stop`, `disposeBuffers` and `Drop` all join it before they release either.
        unsafe { audio.tick() }
    }) {
        Ok(clock) => {
            state.clock = Some(clock);
            crate::win::trace(&format!(
                "{DRIVER_NAME} running: {frames} frames per block, {rate} Hz"
            ));
            ResultCode::OK
        }
        Err(e) => not_running(
            state,
            format!("{DRIVER_NAME} could not start its clock: {e}"),
            ResultCode::NO_CLOCK,
        ),
    }
}

/// A `start` that got as far as [`Instance::start`] and then found it could not run: the phase
/// goes back with the refusal, because a device claiming `Running` with no clock would answer
/// `getSamplePosition` with a frozen number forever — the one failure mode a host has no way to
/// notice by itself.
fn not_running(state: &mut State, message: impl Into<String>, code: ResultCode) -> ResultCode {
    let message = message.into();
    state.instance.stop();
    state.instance.refuse(message, code)
}

unsafe extern "system" fn stop(this: *mut c_void) -> ResultCode {
    guarded(this, |state| {
        // The clock goes first: `Clock::drop` joins its thread, so after this line no callback
        // can be in flight, which is the guarantee a host needs before it starts freeing its own
        // buffers.
        //
        // The bus lease is deliberately *not* given up here. The heartbeat goes stale, which a
        // reader already answers with silence rather than the last block, and `start` re-claims
        // under the same process id — so the epoch, the ring and every reader's cursor survive a
        // transport stop, and a user pressing stop and play does not make every ASIO host on the
        // machine resynchronise. A lease nobody renews lapses by itself within
        // [`bus::LEASE_MS`], which is what keeps a killed rack from holding the device.
        state.clock = None;
        // The other half of granting a discard sink loudly. `position` counts the blocks this
        // instance was switched for, which is exactly how many blocks of the host's own audio it
        // was handed buffers for and threw away — so a person who routed something here by mistake
        // and is wondering whether anything arrived has a number to look at, rather than a device
        // that said OK and then nothing further.
        if state.instance.role.is_some_and(Role::sinks) && !state.sink.is_empty() {
            let frames = state
                .shared
                .position
                .load(std::sync::atomic::Ordering::Relaxed);
            crate::win::trace(&format!(
                "{DRIVER_NAME} stopped: the {} output channels this host was given discarded \
                 {frames} frames of what it wrote there",
                // Two halves per channel, the way `createBuffers` pushed them: this counts
                // channels, because that is the unit a person counting what they routed would use.
                state.sink.chunks(2).count()
            ));
        }
        state.instance.stop()
    })
}

unsafe extern "system" fn get_channels(
    this: *mut c_void,
    inputs: *mut c_long,
    outputs: *mut c_long,
) -> ResultCode {
    guarded(this, |state| {
        let (in_, out) = state.instance.channels();
        if !inputs.is_null() {
            unsafe { *inputs = in_ };
        }
        if !outputs.is_null() {
            unsafe { *outputs = out };
        }
        ResultCode::OK
    })
}

unsafe extern "system" fn get_latencies(
    this: *mut c_void,
    in_latency: *mut c_long,
    out_latency: *mut c_long,
) -> ResultCode {
    guarded(this, |state| {
        let (in_, out) = state.instance.latencies();
        if !in_latency.is_null() {
            unsafe { *in_latency = in_ };
        }
        if !out_latency.is_null() {
            unsafe { *out_latency = out };
        }
        ResultCode::OK
    })
}

unsafe extern "system" fn get_buffer_size(
    this: *mut c_void,
    min: *mut c_long,
    max: *mut c_long,
    preferred: *mut c_long,
    granularity: *mut c_long,
) -> ResultCode {
    guarded(this, |state| {
        let (lo, hi, pref, step) = state.instance.ladder();
        for (slot, value) in [(min, lo), (max, hi), (preferred, pref), (granularity, step)] {
            if !slot.is_null() {
                unsafe { *slot = value };
            }
        }
        ResultCode::OK
    })
}

unsafe extern "system" fn can_sample_rate(this: *mut c_void, sample_rate: f64) -> ResultCode {
    guarded(this, |state| state.instance.can_sample_rate(sample_rate))
}

unsafe extern "system" fn get_sample_rate(this: *mut c_void, sample_rate: *mut f64) -> ResultCode {
    guarded(this, |state| {
        if sample_rate.is_null() {
            return ResultCode::INVALID_PARAMETER;
        }
        unsafe { *sample_rate = state.instance.rate };
        ResultCode::OK
    })
}

unsafe extern "system" fn set_sample_rate(this: *mut c_void, sample_rate: f64) -> ResultCode {
    guarded(this, |state| state.instance.set_sample_rate(sample_rate))
}

unsafe extern "system" fn get_clock_sources(
    this: *mut c_void,
    clocks: *mut ClockSource,
    count: *mut c_long,
) -> ResultCode {
    guarded(this, |state| {
        if count.is_null() {
            return ResultCode::INVALID_PARAMETER;
        }
        let capacity = unsafe { *count };
        unsafe { *count = capacity.min(1) };
        if capacity < 1 || clocks.is_null() {
            return ResultCode::OK;
        }
        let mut name = [0u8; 32];
        name[..8].copy_from_slice(b"Internal");
        unsafe {
            *clocks = ClockSource {
                index: 0,
                associated_channel: -1,
                associated_group: -1,
                is_current: Bool::TRUE,
                name,
            };
        }
        let _ = state;
        ResultCode::OK
    })
}

unsafe extern "system" fn set_clock_source(this: *mut c_void, reference: c_long) -> ResultCode {
    guarded(this, |state| {
        if reference == 0 {
            ResultCode::OK
        } else {
            state.instance.refuse(
                "this device has one clock source, and it is internal",
                ResultCode::INVALID_MODE,
            )
        }
    })
}

unsafe extern "system" fn get_sample_position(
    this: *mut c_void,
    samples: *mut Split64,
    stamp: *mut Split64,
) -> ResultCode {
    guarded(this, |state| {
        if !samples.is_null() {
            // `Acquire` against the `Release` the tick adds with, so a host that reads a
            // position and then reads the samples it was given at that position cannot see the
            // count move backwards against the audio. Staleness is bounded by one block, which
            // is what a hardware device's own counter promises too.
            unsafe {
                *samples = Split64::new(state.shared.position.load(Ordering::Acquire));
            }
        }
        if !stamp.is_null() {
            // The stamp is in nanoseconds and every ASIO host uses it only to plot drift
            // against `samples`; a wall-clock stamp is good enough for that and is the only
            // kind two processes could agree on anyway.
            unsafe { *stamp = Split64::new(bus::now_ns()) };
        }
        ResultCode::OK
    })
}

unsafe extern "system" fn get_channel_info(
    this: *mut c_void,
    info: *mut ChannelInfo,
) -> ResultCode {
    if info.is_null() {
        return ResultCode::INVALID_PARAMETER;
    }
    // Read the host's question before taking the state, because the borrow of `State` cannot
    // straddle a write through the same pointer the host is looking at.
    let (channel, is_input, group) = unsafe {
        (
            (*info).channel,
            (*info).is_input == Bool::TRUE,
            (*info).channel_group,
        )
    };
    guarded(this, |state| {
        if group != 0 {
            return ResultCode::NOT_PRESENT;
        }
        match state.instance.channel_info(channel, is_input) {
            Ok((name, sample_type)) => {
                let mut buffer = [0u8; 32];
                let take = name.len().min(31);
                buffer[..take].copy_from_slice(&name.as_bytes()[..take]);
                unsafe {
                    (*info).is_active = Bool::TRUE;
                    (*info).sample_type = sample_type;
                    (*info).name = buffer;
                }
                ResultCode::OK
            }
            Err(code) => code,
        }
    })
}

/// The five steps of cutting buffers, in the order that lets each one still say no:
///
/// 1. [`crate::driver::Instance::plan`] with the channels and size the host named, which
///    decides the [`crate::driver::Role`] and refuses a second `createBuffers`.
/// 2. [`Section::open_or_create`], then — for a producer only — a lease on it. The lease is
///    claimed *here* and not at `start`, because "another process already feeds this device" is
///    a fact this call can state and a state a host can only discover by hearing nothing; a
///    reader claims no lease, because a reader that took the producer's lease would stop the
///    rack, but it does say here what will not work later about the page itself.
/// 3. One `Box<[f32]>` of `frames` floats per half-buffer, two per channel, written back into
///    the `ASIOBufferInfo` the host is holding and pushed onto [`State::halves`] with the
///    channel number they belong to. Zeroed, because ASIO lets a host start without ever
///    filling a half and garbage in a half-buffer is a click in somebody's recording.
/// 4. Nothing else. For a producer, `start` will build [`crate::stream::Producer`] from these
///    halves; for a reader, [`crate::stream::Receiver`] and the [`crate::consume`] pair behind
///    it, which needs the producer's rate and so is built on the clock thread the first block
///    the rack has published one.
/// 5. [`crate::driver::Instance::commit`] last, because that is the moment the instance has
///    buffers, and every step above is a step that can still say no.
///
/// The clock is deliberately not among them: it is built at `start`, from what is decided
/// here, and [`crate::stream`] is where what happens next lives.
unsafe extern "system" fn create_buffers(
    this: *mut c_void,
    infos: *mut BufferInfo,
    channels: c_long,
    buffer_size: c_long,
    callbacks: *mut Callbacks,
) -> ResultCode {
    let frames = buffer_size.max(0) as u32;
    // The request as it arrived, before anything in here decides. This is the only place a driver
    // of this shape ever sees the whole of a host's demand — the host's own log line ends at
    // something like "can't create i/o buffers", and `getErrorMessage` is one 124-byte sentence —
    // so the directions and the size go out on the trace on the way in, not only on the way out.
    if infos.is_null() || channels <= 0 {
        crate::win::trace(&format!(
            "{DRIVER_NAME} was asked for {channels} buffers at {frames} frames and there is no \
             request to read out of that"
        ));
    } else {
        let asked: Vec<String> = (0..channels as usize)
            // SAFETY: `channels` is the count the host passed with this array, and the array is
            // not null. Reading the two words this needs is what the call below does anyway.
            .map(|index| unsafe {
                let info = *infos.add(index);
                format!(
                    "{}{}",
                    if info.is_input == Bool::TRUE {
                        "in"
                    } else {
                        "out"
                    },
                    info.channel_num
                )
            })
            .collect();
        crate::win::trace(&format!(
            "{DRIVER_NAME} was asked for {channels} buffers at {frames} frames: {}",
            asked.join(", ")
        ));
    }
    if infos.is_null() || callbacks.is_null() || channels <= 0 {
        return ResultCode::INVALID_PARAMETER;
    }
    // The host's array is read into a value before `State` is borrowed: the borrow of this
    // object must not straddle a read through a pointer the host still owns, and the answer
    // `plan` needs is a list of channel numbers rather than a list of host pointers.
    let mut named = Vec::with_capacity(channels as usize);
    for index in 0..channels as usize {
        // SAFETY: `channels` is the count the host passed with this array.
        let info = unsafe { *infos.add(index) };
        named.push((index, info.channel_num, info.is_input == Bool::TRUE));
    }
    let frames = buffer_size.max(0) as u32;
    guarded(this, |state| {
        let inputs: Vec<c_long> = named
            .iter()
            .filter(|(_, _, input)| *input)
            .map(|(_, channel, _)| *channel)
            .collect();
        let outputs: Vec<c_long> = named
            .iter()
            .filter(|(_, _, input)| !*input)
            .map(|(_, channel, _)| *channel)
            .collect();
        let role = match state.instance.plan(&inputs, &outputs, frames) {
            Ok(role) => role,
            Err(code) => {
                // `plan` puts a sentence in `last_error` for the one refusal it can name — a second
                // `createBuffers` on an instance that still has buffers — and answers a bare code
                // for the three that are nothing but numbers: no channel named, a channel that does
                // not exist here, a size off the ladder. A bare code is not something a person can
                // act on, and it is the whole of what `getErrorMessage` would otherwise hand back,
                // so the limits go in as words for that family. `INVALID_MODE` is the named one and
                // keeps its own sentence.
                if code == ResultCode::INVALID_PARAMETER {
                    return state.instance.refuse(
                        format!(
                            "{DRIVER_NAME} wants at least one channel, numbered 0 or 1 either side, \
                             and {} to {} frames per block",
                            crate::config::MIN_FRAMES,
                            crate::config::MAX_FRAMES
                        ),
                        code,
                    );
                }
                return code;
            }
        };
        // No refusal for a host that named both directions. [`Instance::plan`] answers that with
        // [`Role::ReaderWithSink`] — the bus on the inputs, and the outputs as a discard sink —
        // because the measurement that used to justify the refusal (`in0, in1, out0, out1`, on every
        // call a host could make it, from OBS 33.0.3 through to its upstream ASIO host) turned out to
        // describe a whole family of hosts rather than one confused one. What the host is *given* is
        // spelled out on the trace below, in the same sentence as the channel count, so the grant
        // cannot be mistaken for a loopback that works.
        let rate = state.instance.rate.round() as u32;
        let section = match Section::open_or_create() {
            Ok(section) => section,
            Err(e) => {
                return state.instance.refuse(
                    format!("{DRIVER_NAME} could not map its bus: {e}"),
                    ResultCode::HW_MALFUNCTION,
                );
            }
        };
        if role.reads() {
            // No lease: a reader that took the producer's lease would be a reader that stops
            // the rack. It takes one of the page's reader slots instead, and that happens on
            // the clock thread because it needs the producer's rate to build a resampler.
            //
            // What this call *can* say is the machine-level part: the section exists from the
            // moment any process opens it, so a header with somebody else's magic, or one that
            // speaks an older layout, is a fact about this machine that will still be true in a
            // block. A page with no header in it at all — which is what `magic: 0` means, and
            // this program may have made the section itself — is the ordinary state of a host
            // that got here before the rack, and is not a refusal.
            // One question, so one `if`: is the page somebody else's, or spoken in a dialect
            // this build cannot read? A headerless page is neither, and the `&&` below is the
            // half that says so.
            if let Err(e) = section.bus().report()
                && !matches!(e, bus::Error::NotOurs { magic: 0 })
            {
                return state.instance.refuse(
                    format!("{DRIVER_NAME} found its bus saying: {e}"),
                    ResultCode::HW_MALFUNCTION,
                );
            }
        } else {
            // A handle for the claim alone, dropped here: what the clock gets at `start` is its
            // own, derived from the same mapping, and exactly one of the two exists at a time.
            let claimed = {
                let mut handle = section.bus();
                handle
                    .writer(std::process::id(), rate, frames)
                    .map(|_| ())
                    .map_err(|e| e.to_string())
            };
            if let Err(e) = claimed {
                // `INVALID_MODE` and not `NOT_PRESENT`, which a host reads as "this device has no
                // such channels" and may grey out the whole driver over; and not
                // `HW_MALFUNCTION`, which invites an error dialog about a machine that is
                // perfectly healthy and merely has two hosts wanting one pair of speakers. The
                // sentence names the process holding the device, which is the part a user can act
                // on. `getErrorMessage` has 124 bytes; a pid is nowhere near the limit.
                return state.instance.refuse(
                    format!("{DRIVER_NAME} could not take the bus: {e}"),
                    ResultCode::INVALID_MODE,
                );
            }
        }
        state.section = Some(section);
        for (index, channel, input) in named {
            let mut buffers = [std::ptr::null_mut(); 2];
            for slot in buffers.iter_mut() {
                let mut block = vec![0.0f32; frames as usize].into_boxed_slice();
                *slot = block.as_mut_ptr().cast();
                // `push` moves the `Box` and not the block, so the address written below stays
                // the address of the allocation for as long as this `Vec` holds it.
                //
                // The split is the whole of the discard sink. `start` hands `halves` to whichever
                // side of the device runs, so a host that named both directions must not find its
                // output halves in there — that would be the loopback this device refuses to be —
                // while still being owed addresses that stay valid until `disposeBuffers`.
                if role.sinks() && !input {
                    state.sink.push((channel, block));
                } else {
                    state.halves.push((channel, block));
                }
            }
            // SAFETY: `index` is below the count the host passed with this array, and a driver
            // owns the answer half of an `ASIOBufferInfo`.
            unsafe { (*infos.add(index)).buffers = buffers };
        }
        state.callbacks = callbacks;
        state.shared = Arc::default();
        state.instance.commit(role, frames);
        let (count, side) = if role.reads() {
            (inputs.len(), "input")
        } else {
            (outputs.len(), "output")
        };
        crate::win::trace(&format!(
            "{DRIVER_NAME} cut {count} {side} channels at {frames} frames, {rate} Hz"
        ));
        if role.sinks() {
            // Loud, because what this host got is not what it asked for: it asked to send audio
            // somewhere as well as hear it, and it can only learn at the other end of a silent
            // recording that nothing goes anywhere. The sentence is on the trace, next to the one
            // above, for the person who goes looking — and see `stop`, which counts what was thrown
            // away.
            crate::win::trace(&format!(
                "{DRIVER_NAME} also cut {} output channels that GO NOWHERE: this host named both \
                 directions, so it hears the rack on its inputs and anything it writes to those \
                 outputs is discarded, not looped back",
                outputs.len()
            ));
        }
        ResultCode::OK
    })
}

unsafe extern "system" fn dispose_buffers(this: *mut c_void) -> ResultCode {
    guarded(this, |state| {
        // The clock first, then the buffers: `Clock::drop` joins its thread, so after this
        // line no callback can be in flight and the halves below cannot be read again. Dropping
        // the boxes is the free — see `State::halves` for why no raw pointer is involved.
        state.clock = None;
        state.halves.clear();
        state.sink.clear();
        state.section = None;
        state.callbacks = std::ptr::null();
        // A new generation of buffers starts at frame zero, and the way to say that without
        // writing to a counter a running tick owns is to hand the instance a fresh set of them:
        // any `Arc` still held by the thread that was just joined goes away with it.
        state.shared = Arc::default();
        state.instance.dispose();
        ResultCode::OK
    })
}

/// The panel's executable name, as a sibling of this DLL. Cargo puts both in the same
/// `target/<profile>` directory, and an installed device puts both in its one directory, so
/// "next to me" is the rule that needs no installation step to be told where things went.
#[cfg(windows)]
const PANEL_EXE: &str = "nice-azo-panel.exe";

/// Names a panel to launch, overriding the sibling lookup. The point is not convenience for a
/// developer - it is that the leg which proves this call launches something can name
/// *something else*, and see it happen, instead of trusting that a window appeared.
#[cfg(windows)]
pub const PANEL_ENV: &str = "NICE_AZO_PANEL";

/// The command line [`control_panel`] hands `CreateProcessW`, and the DLL path it names.
///
/// The override is used verbatim, so it may carry arguments. Otherwise the sibling of this
/// DLL is named, quoted, because a build directory under `C:\Users\Per Lindgren\` has spaces
/// in it and an unquoted path there is a command line that runs `C:\Users\Per` .
///
/// The `--dll` argument is the reason this is not just `CreateProcessW(exe, "")`: a panel that
/// went looking for the driver through the registry would report the file the *registry*
/// points at, which on a machine with two checkouts of this repository is a different question
/// from the one the person in front of a host's Control Panel button just asked.
#[cfg(windows)]
fn panel_command() -> (String, std::path::PathBuf) {
    let dll = module_path();
    let named = std::env::var(PANEL_ENV).unwrap_or_default();
    let command = if !named.trim().is_empty() {
        // Verbatim, arguments and all: a command line somebody typed is complete, and appending
        // this function's own idea of an argument to it would change the thing they asked to
        // run - which matters most to the leg that names something other than the panel.
        named
    } else {
        let sibling = dll
            .parent()
            .map(|dir| dir.join(PANEL_EXE))
            .unwrap_or_default();
        format!("\"{}\" --dll \"{}\"", sibling.display(), dll.display())
    };
    (command, dll)
}
/// Starts the panel as its own process.
///
/// The panel is a separate *process* on purpose, and the reason is the same one the old
/// refusal gave: a window needs a message loop, and a message loop inside a host's process is
/// a second opinion about threads in an apartment this object does not own. Launching one is
/// the version of the same idea that lets a person see the state.
#[cfg(windows)]
fn launch_panel() -> Result<(), String> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        CreateProcessW, PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, STARTUPINFOW,
    };
    use windows::core::PWSTR;

    let (command, _) = panel_command();
    let mut line: Vec<u16> = command.encode_utf16().chain(std::iter::once(0)).collect();
    let startup = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut info = PROCESS_INFORMATION::default();
    let started = unsafe {
        // SAFETY: `line` is a live, NUL-terminated buffer that `CreateProcessW` is allowed to
        // write into (it parses a copy, and may modify the caller's), `startup.cb` is set to
        // the struct's size as the API requires, and `info` is a writable out-parameter this
        // function reads before anything else touches it.
        CreateProcessW(
            None,
            Some(PWSTR(line.as_mut_ptr())),
            None,
            None,
            false,
            // No flags: the panel is a window, and a host that pressed the button to see one.
            PROCESS_CREATION_FLAGS(0),
            None,
            None,
            &startup,
            &mut info,
        )
    };
    if let Err(error) = started {
        // The code, spelled out: "there is no panel beside the DLL" and "policy will not let
        // it start" arrive as different sentences, and whoever reads this in a trace file is
        // usually deciding between exactly those two.
        return Err(format!("CreateProcessW: {error} ({command})"));
    }
    unsafe {
        // SAFETY: both handles came from the successful call above and are closed here. The
        // process is deliberately left running: it is the panel, and it outlives this call.
        let _ = CloseHandle(info.hThread);
        let _ = CloseHandle(info.hProcess);
    }
    Ok(())
}

/// The device's control panel, which is a separate program.
///
/// A dialog is a window, a window needs a message loop, and a message loop inside a host's
/// process is a second opinion about threads in an apartment this object does not own - so the
/// answer to this call is to start `nice-azo-panel.exe` and let it own its own loop. The state
/// it shows is in the bus, in the page both the rack and every host already share, so nothing
/// about the launch has to survive a crash: a panel that dies mid-look costs a look.
///
/// What `OK` claims is only that a process was started. A host that showed this button is
/// done with the call by the time the panel has drawn, and OBS discards the answer entirely
/// (`asio-device.c:99-105`), so the one thing that must not happen is this call blocking on
/// the window it launched.
unsafe extern "system" fn control_panel(this: *mut c_void) -> ResultCode {
    guarded(this, |state| {
        #[cfg(windows)]
        {
            match launch_panel() {
                Ok(()) => {
                    let (command, _) = panel_command();
                    crate::log::line(&format!("Nice Azo opened its control panel: {command}"));
                    state.instance.clear_error();
                    ResultCode::OK
                }
                Err(why) => {
                    crate::log::line(&format!("Nice Azo could not open its control panel: {why}"));
                    state.instance.refuse(why, ResultCode::NOT_PRESENT)
                }
            }
        }
        #[cfg(not(windows))]
        {
            state.instance.refuse(
                "nice-azo has no control panel on this platform; run `nice-azo-ctl status`",
                ResultCode::NOT_PRESENT,
            )
        }
    })
}

unsafe extern "system" fn future(
    this: *mut c_void,
    selector: c_long,
    _opt: *mut c_void,
) -> ResultCode {
    guarded(this, |state| state.instance.future(selector))
}

unsafe extern "system" fn output_ready(this: *mut c_void) -> ResultCode {
    guarded(this, |state| {
        // "The output is already filled": for a driver with hardware DSP, an early hint.
        // Here it changes nothing — the block is taken at `bufferSwitch` either way — but it
        // must answer `OK`, because `nice-common`'s own host notes what a refusal costs
        // (`asio_io.rs:77-86`) and a device that says no to a question it understands would
        // be a device a host stops asking.
        let _ = state;
        ResultCode::OK
    })
}

// ---------------------------------------------------------------------------
// The class factory, and the four exports that make this DLL loadable.
// ---------------------------------------------------------------------------

/// `IClassFactory`, declared the same hand-written way as the driver's own vtable: five
/// slots, in the order COM defines.
#[repr(C)]
pub struct FactoryVtbl {
    pub query_interface: unsafe extern "system" fn(
        this: *mut c_void,
        iid: *const Guid,
        out: *mut *mut c_void,
    ) -> HResult,
    pub add_ref: unsafe extern "system" fn(this: *mut c_void) -> u32,
    pub release: unsafe extern "system" fn(this: *mut c_void) -> u32,
    pub create_instance: unsafe extern "system" fn(
        this: *mut c_void,
        outer: *mut c_void,
        iid: *const Guid,
        out: *mut *mut c_void,
    ) -> HResult,
    pub lock_server: unsafe extern "system" fn(this: *mut c_void, lock: Bool) -> HResult,
}

/// The factory. One per process, forever: it owns nothing and allocates nothing, so there is
/// nothing to be wrong about its lifetime and nothing to count but politeness.
#[repr(C)]
pub struct Factory {
    /// A `&'static` rather than a `*const`, for the same layout at offset zero: it lets this
    /// type be `static` without an `unsafe impl Sync`, which is the only reason a raw pointer
    /// would be here. The vtable is a table of function pointers, and those are `Sync`.
    vtable: &'static FactoryVtbl,
    refs: AtomicU32,
}

static FACTORY: Factory = Factory {
    vtable: &FactoryVtbl {
        query_interface: factory_query_interface,
        add_ref: factory_add_ref,
        release: factory_release,
        create_instance: factory_create_instance,
        lock_server: factory_lock_server,
    },
    refs: AtomicU32::new(1),
};

unsafe extern "system" fn factory_query_interface(
    this: *mut c_void,
    iid: *const Guid,
    out: *mut *mut c_void,
) -> HResult {
    if iid.is_null() || out.is_null() {
        return HResult::INVALIDARG;
    }
    let want = unsafe { *iid };
    if want == IID_IUNKNOWN || want == IID_ICLASS_FACTORY {
        unsafe {
            *out = this;
            factory_add_ref(this);
        }
        HResult::OK
    } else {
        // COM's rule, and the reason a host that ignores the return value crashes on a null
        // pointer rather than on this object's vtable: the out-parameter is only ever written
        // with something the caller owns a reference to.
        unsafe { *out = std::ptr::null_mut() };
        HResult::NO_INTERFACE
    }
}

unsafe extern "system" fn factory_add_ref(this: *mut c_void) -> u32 {
    unsafe {
        (*this.cast::<Factory>())
            .refs
            .fetch_add(1, Ordering::AcqRel)
            + 1
    }
}

unsafe extern "system" fn factory_release(this: *mut c_void) -> u32 {
    // The static factory is never freed: a host that drops its last factory reference is
    // still holding a pointer into this image, and `DllCanUnloadNow` is the API that decides
    // whether the image goes away.
    unsafe {
        (*this.cast::<Factory>())
            .refs
            .fetch_sub(1, Ordering::AcqRel)
            - 1
    }
}

unsafe extern "system" fn factory_create_instance(
    _this: *mut c_void,
    outer: *mut c_void,
    iid: *const Guid,
    out: *mut *mut c_void,
) -> HResult {
    if !outer.is_null() {
        // Aggregation: ASIO hosts do not aggregate, and implementing it would mean forwarding
        // every slot through a pointer a stranger handed us.
        return HResult::NO_INTERFACE;
    }
    if iid.is_null() || out.is_null() {
        return HResult::INVALIDARG;
    }
    let object = create();
    let answer = unsafe {
        // SAFETY: `object` is the live object this frame made, and `iid`/`out` were checked
        // above.
        query_interface(object.cast(), iid, out)
    };
    unsafe {
        // SAFETY: `create` started the count at one — the factory's own temporary, which is
        // not a reference the factory keeps. After this, a host that was handed the object
        // holds exactly one and a host that was refused holds none, which is when the box is
        // freed.
        release(object.cast());
    }
    answer
}

unsafe extern "system" fn factory_lock_server(_this: *mut c_void, _lock: Bool) -> HResult {
    // The server outlives every lock: see `DllCanUnloadNow`.
    HResult::OK
}

/// `DllGetClassObject`: the door `CoCreateInstance` walks through after reading the CLSID out
/// of the registry.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllGetClassObject(
    rclsid: *const Guid,
    riid: *const Guid,
    out: *mut *mut c_void,
) -> HResult {
    if rclsid.is_null() || riid.is_null() || out.is_null() {
        return HResult::INVALIDARG;
    }
    unsafe { *out = std::ptr::null_mut() };
    if unsafe { *rclsid } != sys::CLSID_NICE_AZO {
        return HResult::CLASS_NOT_REGISTERED;
    }
    // The factory is a `static`, so the pointer handed to the caller is a `*mut` derived from a
    // shared reference: legal to form, and never used to write anything but the reference count,
    // which is an `AtomicU32` and therefore allowed through a shared reference.
    let factory = std::ptr::from_ref(&FACTORY).cast_mut().cast::<c_void>();
    unsafe {
        // SAFETY: `factory` addresses the one static factory this image has, and `riid`/`out`
        // were checked above.
        factory_query_interface(factory, riid, out)
    }
}

/// `DllCanUnloadNow`. `S_FALSE` while an object is alive.
#[unsafe(no_mangle)]
pub extern "system" fn DllCanUnloadNow() -> HResult {
    if LIVE.load(Ordering::Relaxed) == 0 {
        HResult::OK
    } else {
        HResult::S_FALSE
    }
}

/// `DllRegisterServer`, for `regsvr32 niceazo.dll`. The alternative is
/// `nice-azo-ctl install`, which is what the release will ship; this exists because
/// `regsvr32` is how every ASIO driver on this machine was probably registered, and a user
/// reaching for the familiar command should not be surprised.
#[unsafe(no_mangle)]
pub extern "system" fn DllRegisterServer() -> HResult {
    // `E_ACCESSDENIED`: the one failure of this function that a user can do something about,
    // and `regsvr32` reports it as "access denied" in the box that pops up.
    register::install(&module_path())
        .map(|_| HResult::OK)
        .unwrap_or(HResult(0x8007_0005u32 as i32))
}

/// `DllUnregisterServer`.
#[unsafe(no_mangle)]
pub extern "system" fn DllUnregisterServer() -> HResult {
    match register::uninstall() {
        Ok(()) => HResult::OK,
        Err(_) => HResult(0x8007_0005u32 as i32),
    }
}

/// The legacy entry point some hosts and every installer script of a certain age look for.
/// It takes the `HINSTANCE` and answers "this DLL speaks ASIO", which is true and costs one
/// store.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn ASIODriverMain(_instance: *mut c_void) -> c_long {
    1
}

/// This DLL's own path, which is **not** what `GetModuleFileNameW(None, …)` answers: with a
/// null module the API names the *executable of the process*, so registering from inside a
/// DAW would point the CLSID at `reaper.exe`. Asking for the module that contains this
/// function's address is the only question with the right answer.
pub fn module_path() -> std::path::PathBuf {
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        GetModuleFileNameW, GetModuleHandleExW,
    };
    use windows::core::PCWSTR;
    // Any address inside this image will do, and the most honest one to name is an export of
    // this DLL: it cannot be optimised away, inlined into the caller, or moved to another
    // module by link-time layout.
    let anchor = DllCanUnloadNow as *const () as usize;
    let mut module = HMODULE::default();
    let ok = unsafe {
        // SAFETY: `anchor` is an address in this image, which is what `FROM_ADDRESS` asks for,
        // and `module` is a writable out-parameter.
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(anchor as *const u16),
            &mut module,
        )
    };
    if ok.is_err() {
        return std::path::PathBuf::new();
    }
    // `MAX_PATH` × 2 in characters: long paths are the norm under a build directory on a
    // network share, and `GetModuleFileNameW` answers `ERROR_MORE_DATA` rather than truncating,
    // which this reports as "no path" — the conservative answer, since a truncated DLL path in
    // the registry is worse than no registration at all.
    let mut buffer = vec![0u16; 1024];
    let len = unsafe {
        // SAFETY: the buffer and its length in characters are passed together.
        GetModuleFileNameW(Some(module), &mut buffer)
    };
    if len == 0 || len as usize >= buffer.len() {
        return std::path::PathBuf::new();
    }
    std::path::PathBuf::from(String::from_utf16_lossy(&buffer[..len as usize]))
}
