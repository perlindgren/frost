//! The audio path of one running instance, and the one thread that owns it.
//!
//! A host calls `bufferSwitch` only when this crate's clock calls it, so an instance has
//! three parties and not two: the host's thread, which makes the vtable calls; the clock
//! thread, which moves blocks; and the bus, which every other process on the machine can
//! read. Two of those three must not touch the same bytes at the same time, and the answer
//! here is not a lock — it is that the clock thread *owns* everything a tick needs, and the
//! vtable thread keeps only counters that are safe to read mid-block.
//!
//! # What is where
//!
//! * [`Producer`] is built at `start`, moved into the clock closure, and dropped when the
//!   clock is joined. Nothing in `win::object` reaches it afterwards and nothing here is
//!   `Sync`, so there is no second path to it to race with.
//! * [`Shared`] is what survives that move and is what a vtable call reads: a frame count
//!   and an overload count, both atomics.
//!
//! That split is also why the half-buffer and callback addresses inside [`Producer`] are
//! `usize`. A `*mut` would make the type `!Send` and need a second hand-written `Send`
//! promise beside the one in [`crate::bus::Bus`]; an address is `Send` by derivation, and it
//! becomes a slice inside `Halves::plane`, beside the sentence about why it is live.
//!
//! The reading side is [`Receiver`], the mirror of [`Producer`] with the same ownership rule
//! and the same [`Shared`]: built at `start`, moved into the clock's closure, joined at
//! `stop`. What differs is direction and nothing else — a host that named inputs gets blocks
//! written by *this* thread out of the page, at its own rate, through [`crate::consume`].

#![allow(
    unsafe_code,
    reason = "a driver's audio path is the host's buffers and the host's function pointers: \
              every access here is one of those two, and each is stated at the line"
)]

use crate::bus::{self, Bus};
use crate::config;
use crate::consume::{self, Feeder, Tap};
use crate::sys::{Bool, CHANNELS_PER_SIDE, Callbacks, message};
use std::ffi::c_long;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// ASIO's two alternating halves of one channel's buffer.
const HALVES: usize = 2;

/// Silence for a channel the host did not name. The device offers a stereo pair and ASIO
/// lets a host cut one channel of it, so the other half of the bus is zeros.
/// [`config::MAX_FRAMES`] is the largest block the ladder admits, which makes this long
/// enough for any block a tick can be asked to publish.
const SILENCE: [f32; config::MAX_FRAMES as usize] = [0.0; config::MAX_FRAMES as usize];

/// How far past a block's deadline counts as a host being late rather than a scheduler being
/// late: a third of a block. One late wake-up from Windows is not something to tell a host
/// about; a host that needs a third of a block more than it asked for, every block, is.
///
/// This is also why there is no "still busy" flag here. Such a flag only means something if
/// a *second* thread can find it set, and this design has one thread for the audio path on
/// purpose. Lateness is therefore measured, not inferred from a lock somebody failed to take.
const LATE: u32 = 3;

/// How often [`message::OVERLOAD`] may be sent at most.
const NOTICE: Duration = Duration::from_secs(1);

/// What a running instance shares with the thread a host calls on.
#[derive(Debug, Default)]
pub struct Shared {
    /// Frames published since the buffers were cut. `getSamplePosition` answers with it, and
    /// it is an atomic precisely because a host's UI thread asks while the clock publishes.
    pub position: AtomicU64,
    /// Blocks the host was late for. The count that makes `kAsioCanReportOverload` an honest
    /// `OK` rather than a promise; see [`crate::driver::Instance::future`].
    pub overloads: AtomicU64,
}

/// Everything `createBuffers` decided, in the shape [`Producer::start`] works from.
///
/// Built and consumed on the thread the host called on, so the pointers here stay `!Send`:
/// they become addresses inside the `Producer`, which is what crosses the boundary.
pub struct Plan {
    /// A handle to the bus this instance feeds, derived from the instance's mapping.
    pub bus: Bus,
    /// Frames per block, as the host asked and [`crate::driver::Instance::plan`] allowed.
    pub frames: u32,
    /// Hertz, as the instance has them. Also the number stamped into the bus for readers to
    /// resample against.
    pub rate: u32,
    /// The host's callbacks, as `createBuffers` received them. ASIO requires them to outlive
    /// the buffers (`azo-0.6.1/src/driver.rs:92-94`).
    pub callbacks: *const Callbacks,
    /// The half-buffers, two per channel, in the order the host named them: entries `2 * k`
    /// and `2 * k + 1` are channel `k`'s two halves, and both carry its channel number. The
    /// instance's `State::halves` (`crate::win::object`) owns the memory; it lives until
    /// `disposeBuffers`, which cannot run before the clock thread has been joined. Shared
    /// pointers because this side only ever reads what the host wrote: the host holds the
    /// writable address.
    pub planes: Vec<(c_long, *const f32)>,
    /// The counters the host's thread will read.
    pub shared: Arc<Shared>,
}

/// The half-buffers of one instance: where they are, how long they are, and which half the
/// host was last told about. Its own type so a tick can borrow the halves to read them while
/// the bus is borrowed to write them — two fields, two disjoint borrows, no unsafe lifetime.
pub struct Halves {
    frames: usize,
    /// `[channel][half]`, as addresses; 0 for a channel the host did not name.
    planes: [[usize; HALVES]; CHANNELS_PER_SIDE as usize],
    /// The half the host was last handed. Flipped at the top of every tick, so the half being
    /// filled now is the one that was live last block.
    live: usize,
}

/// The two shapes a half-buffer's address arrives in: `*const` from [`Plan`], whose side only
/// ever reads what the host wrote, and `*mut` from [`Listen`], whose side does the writing.
/// The table below stores addresses either way, so the difference is kept where it is a
/// claim about use rather than a second copy of a pointer type.
trait Address: Copy {
    fn address(self) -> usize;
}

impl Address for *const f32 {
    fn address(self) -> usize {
        self as usize
    }
}

impl Address for *mut f32 {
    fn address(self) -> usize {
        self as usize
    }
}

impl Halves {
    /// Indexes the pairs [`Plan::planes`] or [`Listen::planes`] carries.
    ///
    /// # Panics
    ///
    /// If the entries are not an even count of same-channel pairs — which would mean
    /// `createBuffers` wrote the host's array in a shape ASIO does not have.
    fn new<T: Address>(frames: usize, planes: &[(c_long, T)]) -> Self {
        assert!(
            planes.len().is_multiple_of(HALVES),
            "half-buffers come in pairs, {} is not a pair count",
            planes.len()
        );
        let mut table = [[0; HALVES]; CHANNELS_PER_SIDE as usize];
        for pair in planes.as_chunks::<HALVES>().0 {
            assert_eq!(
                pair[0].0, pair[1].0,
                "channel {} and {} are not one pair",
                pair[0].0, pair[1].0
            );
            let index = usize::try_from(pair[0].0).unwrap_or(usize::MAX);
            let Some(slot) = table.get_mut(index) else {
                // [`crate::driver::Instance::plan`] refused this channel number already; it is
                // checked again here because this table is indexed by a number a host wrote.
                continue;
            };
            *slot = [pair[0].1.address(), pair[1].1.address()];
        }
        Self {
            frames,
            planes: table,
            live: 1,
        }
    }

    /// Names the half the host is about to be told about, and makes it the live one.
    fn flip(&mut self) -> c_long {
        self.live ^= 1;
        self.live as c_long
    }

    /// One channel's live half as the `frames` floats it holds, or silence for a channel the
    /// host never named.
    fn plane(&self, channel: usize) -> &[f32] {
        let address = self.planes[channel][self.live];
        if address == 0 {
            return &SILENCE[..self.frames];
        }
        // SAFETY: `createBuffers` allocated `frames` floats at this address and
        // `State::halves` owns them until `disposeBuffers`, which cannot run while the clock
        // thread is alive. The host wrote through the same address moments ago on this thread
        // and that call has returned, so this read follows every write the host made to it.
        unsafe { std::slice::from_raw_parts(address as *const f32, self.frames) }
    }

    /// Writes one interleaved block into both channels' live halves — the input direction, in
    /// which this crate owns the writes and the host only ever reads what it was given.
    ///
    /// One call for both channels rather than one method returning two `&mut [f32]`: the two
    /// halves are separate allocations that cannot alias, which is a fact this function can
    /// state and a signature returning two mutable slices from one `&mut self` could not.
    ///
    /// A channel the host never named has no address and is skipped, which is the right answer
    /// rather than a lazily-written one: `createBuffers` zeroed that half, no host reads it,
    /// and there is nothing else that writes an input buffer.
    fn write(&mut self, interleaved: &[f32]) {
        debug_assert_eq!(
            interleaved.len(),
            self.frames * 2,
            "a block is the two channels of every frame in it"
        );
        let (frames, live) = (self.frames, self.live);
        for (channel, halves) in self.planes.iter().enumerate() {
            let address = halves[live];
            if address == 0 {
                continue;
            }
            let plane = address as *mut f32;
            for frame in 0..frames {
                // The read is bounds-checked and the write is not, which is the pair round
                // the way it should be: a `frame` past the caller's block becomes silence
                // rather than a read past somebody's buffer, and no value of `frame` can
                // write outside the allocation because the loop is the allocation's own
                // length — the length `createBuffers` allocated at this address, which
                // `State::halves` owns until `disposeBuffers`, and `disposeBuffers` cannot
                // run while this thread is alive.
                let sample = interleaved
                    .get(frame * 2 + channel)
                    .copied()
                    .unwrap_or_default();
                // SAFETY: `plane` is one of the two addresses `createBuffers` wrote into the
                // host's `ASIOBufferInfo`, for `frames` floats, and the sentence above is why
                // `frame < frames` here. The two channels' halves are separate allocations, so
                // the two passes of this outer loop cannot write to one another's bytes.
                unsafe { plane.add(frame).write(sample) };
            }
        }
    }
}

/// The feeding side: a bus lease, a host that fills half-buffers when asked, and a counter.
/// Owned by one thread, the clock's.
pub struct Producer {
    bus: Bus,
    halves: Halves,
    pid: u32,
    rate: u32,
    /// The host's `ASIOCallbacks`, as an address. See the module note.
    callbacks: usize,
    period: Duration,
    last: Option<Instant>,
    /// Whether the host said it acts on [`message::OVERLOAD`].
    notify: bool,
    last_notice: Option<Instant>,
    shared: Arc<Shared>,
    published: u64,
}

impl Producer {
    /// Builds the feeding side and claims the bus once, so a refused lease is a sentence the
    /// host hears at `start` rather than silence forty blocks later.
    pub fn start(plan: Plan) -> Result<Self, bus::Error> {
        let frames = plan.frames.max(1) as usize;
        let rate = plan.rate.max(1);
        let mut producer = Self {
            bus: plan.bus,
            halves: Halves::new(frames, &plan.planes),
            pid: std::process::id(),
            rate,
            callbacks: plan.callbacks as usize,
            period: Duration::from_secs_f64(frames as f64 / f64::from(rate)),
            last: None,
            notify: false,
            last_notice: None,
            shared: plan.shared,
            published: 0,
        };
        // Ask before telling: a host that never heard of `kAsioOverload` is a host that wants
        // a count and not a callback.
        producer.notify = host_reports_overload(producer.callbacks);
        producer.claim()?;
        Ok(producer)
    }

    /// One block: hand the host the half that just became free, take what it wrote, publish
    /// it, and notice whether the host was late.
    ///
    /// # Safety of the callers
    ///
    /// The host's `ASIOCallbacks` and every half address must be live. ASIO guarantees the
    /// first between `createBuffers` and `disposeBuffers`; the halves are alive because
    /// `win::object` joins the clock thread before it frees them.
    pub unsafe fn tick(&mut self) {
        let now = Instant::now();
        let callbacks = self.callbacks();
        let index = self.halves.flip();
        unsafe {
            // SAFETY: the host's own function pointer, called on this thread and no other.
            // `direct_process` is false: there is a second half, and it is the one published
            // below.
            (callbacks.buffer_switch)(index, Bool::FALSE);
        }
        match self.block() {
            Ok(frames) => {
                // `Release`: a host that reads this count with `Acquire` and then reads the
                // samples it was given with it cannot see the position move ahead of the audio
                // or behind it. The bus has its own, separate publication order
                // (`Header::written`), which is the one another *process* synchronises on.
                self.shared.position.fetch_add(frames, Ordering::Release);
                self.published += 1;
            }
            // Somebody else feeds the device now: the rack was killed and another host took
            // the lease. An overload is the only honest signal left to this instance, and it
            // is the one a host is told about.
            Err(_) => self.overload(now),
        }
        if self
            .last
            .is_some_and(|last| now.duration_since(last) > self.period + self.period / LATE)
        {
            self.overload(now);
        }
        self.last = Some(now);
    }

    /// The counters a host's thread reads, for `getSamplePosition`.
    pub fn shared(&self) -> Arc<Shared> {
        Arc::clone(&self.shared)
    }

    /// The interval this instance's clock should fire at, for `win::clock::Clock::start`.
    pub fn period(&self) -> Duration {
        self.period
    }

    /// The frames per block this instance publishes, for a trace line and for tests.
    pub fn frames(&self) -> usize {
        self.halves.frames
    }

    /// The hertz stamped into the bus, for the same two readers of it.
    pub fn rate(&self) -> u32 {
        self.rate
    }

    /// Blocks this instance has published. The bus keeps its own count, which is the one
    /// `nice-azo-ctl` sees: this one is per run of the stream, that one per epoch.
    pub fn published(&self) -> u64 {
        self.published
    }

    /// Hands the host's block to the bus. `Err` when the lease is not ours any more.
    ///
    /// Its own method for one reason other than tidiness: the borrow of `bus` that a
    /// [`bus::Writer`] carries must not be live in the caller's `Err` arm, where `tick` wants
    /// to call `&mut self`.
    fn block(&mut self) -> Result<u64, bus::Error> {
        let mut writer = self
            .bus
            .writer(self.pid, self.rate, self.halves.frames as u32)?;
        let (left, right) = (self.halves.plane(0), self.halves.plane(1));
        Ok(writer.publish_planar(left, right).frames)
    }

    /// Re-claims the lease, which for the owner is a heartbeat and a refresh of the two
    /// numbers readers resample against. It is not a no-op: [`bus::Writer::claim`] stamps
    /// `rate` and `block` on every call, and the bus's own heartbeat is what tells a reader
    /// that the producer on the other end of a stopped stream is paused rather than gone.
    fn claim(&mut self) -> Result<(), bus::Error> {
        self.bus
            .writer(self.pid, self.rate, self.halves.frames as u32)
            .map(|_| ())
    }

    /// The host's callbacks, copied out of the structure it points at.
    fn callbacks(&self) -> Callbacks {
        callbacks_at(self.callbacks)
    }

    fn overload(&mut self, at: Instant) {
        self.shared.overloads.fetch_add(1, Ordering::Relaxed);
        // And in the page, where a second process can see it. `shared.overloads` is what
        // `kAsioCanReportOverload` is answered with and what the host's own meter reads; the
        // bus's count is what `nice-azo-ctl watch` prints for the person troubleshooting from
        // outside the process that is dropping blocks.
        self.bus.overload();
        notify_host(self.callbacks, self.notify, &mut self.last_notice, at);
    }
}

/// The host's callbacks, copied out of the structure at this address.
fn callbacks_at(address: usize) -> Callbacks {
    // SAFETY: the address is the `ASIOCallbacks` the host handed to `createBuffers`, which
    // ASIO keeps alive until `disposeBuffers` (`azo-0.6.1/src/driver.rs:92-94`), and this
    // crate only reads it from the thread that owns the instance's audio path.
    // `read_unaligned` because `Callbacks` is `#[repr(C, packed(4))]` and a reference to a
    // packed field would be an unaligned reference.
    unsafe { (address as *const Callbacks).read_unaligned() }
}

/// Whether this host acts on [`message::OVERLOAD`] rather than merely returning a number for
/// it. Both sides ask once, at `start`: a message is only worth sending to a host that said it
/// would read it, and `SELECTOR_SUPPORTED` is how a driver finds that out
/// (`azo-sys-0.4.1/src/lib.rs:275-309`, and the check every SDK-based driver makes).
fn host_reports_overload(address: usize) -> bool {
    let callbacks = callbacks_at(address);
    // SAFETY: live until `disposeBuffers`, per `callbacks_at`, and this runs on the host's own
    // thread inside its `start` call — no different from the vtable call it just made.
    unsafe {
        (callbacks.asio_message)(
            message::SELECTOR_SUPPORTED,
            message::OVERLOAD,
            std::ptr::null(),
            std::ptr::null(),
        ) != 0
    }
}

/// Tells a host about a late block, if it asked to be told, at most once a second: a host
/// already missing blocks does not need one message per block, and `kAsioOverload` warns that
/// it may ignore the one it gets (`azo-sys-0.4.1/src/lib.rs:307-309`).
fn notify_host(address: usize, notify: bool, last: &mut Option<Instant>, at: Instant) {
    if !notify || last.is_some_and(|then| at.duration_since(then) < NOTICE) {
        return;
    }
    *last = Some(at);
    let callbacks = callbacks_at(address);
    // SAFETY: as in `host_reports_overload`; `kAsioOverload` takes no parameters.
    unsafe { (callbacks.asio_message)(message::OVERLOAD, 0, std::ptr::null(), std::ptr::null()) };
}

/// The most a block is ever staged for, in frames of bus audio per frame of host audio. The
/// ladder admits 96 000 Hz over 44 100 Hz, just over two, so three is the widest ratio the
/// device can be asked for plus a frame of rounding — and it makes the staging buffer a
/// multiple of the block, which needs no division by a rate that could change under it.
const SUPPLY: usize = 3;

/// Everything `createBuffers` decided for a host that named inputs, in the shape
/// [`Receiver::start`] works from.
///
/// The mirror of [`Plan`], with one difference that is ASIO's input rule written in a type:
/// these half-buffers are written by *this* crate and only read by the host, so they arrive as
/// `*mut`. In [`Plan`] the two pointers are `*const` because there the host holds the writable
/// address and this side merely takes what it wrote.
pub struct Listen {
    /// A handle to the bus this instance reads, derived from the instance's mapping. Reading
    /// claims no lease: the producer's lease belongs to whoever feeds the device, and a reader
    /// takes one of the [`crate::bus::READERS`] slots instead.
    pub bus: Bus,
    /// Frames per block, as the host asked and [`crate::driver::Instance::plan`] allowed. This
    /// is the block the *host* is served, which need not be the block the producer publishes.
    pub frames: u32,
    /// Hertz the host chose, and the rate its half-buffers are filled at. Not the rate the
    /// frames were written at: [`crate::consume`] reads the bus's own for that.
    pub rate: u32,
    /// The host's callbacks, as `createBuffers` received them.
    pub callbacks: *const Callbacks,
    /// The half-buffers, two per channel, in the order the host named them, each paired with
    /// the channel number it belongs to. Owned by `State::halves`; this side writes them.
    pub planes: Vec<(c_long, *mut f32)>,
    /// The counters the host's thread will read.
    pub shared: Arc<Shared>,
}

/// The reading side: a slot in the page's reader table, a resampler, a clock of the host's
/// choosing, and two half-buffers this thread writes. Owned by one thread, the clock's, exactly
/// as [`Producer`] is.
///
/// It is built *without* a connection to the page on purpose. A host that selects this device
/// in a settings panel before the rack is running has asked a reasonable question, and
/// [`bus::Reader::attach`] needs the producer's rate only to build the resampler — so the pair
/// is built by `connect` as soon as the page names a producer, and until then the
/// host is served the one honest answer there is: silence, and a count of it.
pub struct Receiver {
    bus: Bus,
    halves: Halves,
    pid: u32,
    rate: u32,
    /// The host's `ASIOCallbacks`, as an address. See the module note.
    callbacks: usize,
    period: Duration,
    last: Option<Instant>,
    /// Whether the host said it acts on [`message::OVERLOAD`].
    notify: bool,
    last_notice: Option<Instant>,
    shared: Arc<Shared>,
    /// The page reader and the resampler, once the page names a producer to read from.
    link: Option<(Feeder, Tap)>,
    /// One buffer, three uses, in that order and never overlapping: the bus reader's
    /// interleaved block, then the resampler's output block, then the source for
    /// [`Halves::write`]. Sized for [`SUPPLY`] so the widest legal rate pair still fits.
    stage: Box<[f32]>,
    /// The part of a frame the block's frame count could not pay for, in
    /// `frames * producer_rate` units modulo the reader's rate. See [`Receiver::tick`].
    carry: u64,
    delivered: u64,
    /// Frames handed to the host as silence after audio had been flowing — the tap running dry,
    /// which is this instance's own dropout count as distinct from the page's, where a reader's
    /// slippage and the frames it could not get from the ring are counted per slot.
    starved: u64,
}

impl Receiver {
    /// Builds the reading side, which cannot fail: reading a bus nobody is feeding is a defined
    /// operation (silence, and a count), and a host that opened its inputs before the rack was
    /// started is not a host to refuse. Everything that *can* fail — the page not being this
    /// device's bus, every reader slot being held — fails into [`Receiver::connected`] staying
    /// false and is retried in a block, which is also when the rate to resample against first
    /// becomes knowable.
    pub fn start(listen: Listen) -> Self {
        let frames = listen.frames.max(1) as usize;
        let rate = listen.rate.max(1);
        let mut receiver = Self {
            bus: listen.bus,
            halves: Halves::new(frames, &listen.planes),
            pid: std::process::id(),
            rate,
            callbacks: listen.callbacks as usize,
            period: Duration::from_secs_f64(frames as f64 / f64::from(rate)),
            last: None,
            notify: false,
            last_notice: None,
            shared: listen.shared,
            link: None,
            stage: vec![0.0; frames * SUPPLY * 2].into_boxed_slice(),
            carry: 0,
            delivered: 0,
            starved: 0,
        };
        receiver.notify = host_reports_overload(receiver.callbacks);
        receiver
    }

    /// One block of input: take what the page has, hand the resampler's block to the half that
    /// is about to become live, and only then name it.
    ///
    /// That order is ASIO's input rule, and it is the mirror of [`Producer::tick`]: the half
    /// `bufferSwitch` names is the one holding what the driver captured last block, so the
    /// write happens first and the half it writes is the one the host read a block ago — never
    /// the one it is still holding.
    ///
    /// # Safety of the callers
    ///
    /// As in [`Producer::tick`]: the host's `ASIOCallbacks` and every half address must be
    /// live, which `win::object` guarantees by joining this thread before it frees either.
    pub unsafe fn tick(&mut self) {
        let now = Instant::now();
        // A producer that restarted at *another* rate has left a `Tap` steering against a
        // number the page no longer states, and a `Monitor` is not rebuilt in place: drop the
        // pair, which frees the reader slot with it, and let `connect` build the new one. A
        // producer with the same rate needs nothing here, because `bus::Reader` notices the
        // epoch itself and pulls its cursor to where the new stream starts.
        if self
            .link
            .as_mut()
            .is_some_and(|(feeder, _)| feeder.rate_changed().is_some())
        {
            self.link = None;
            self.carry = 0;
        }
        self.connect();
        let index = self.halves.flip();
        let frames = self.halves.frames;
        let block = frames * 2;
        match self.link.as_mut() {
            Some((feeder, tap)) => {
                // What the page owes this block is `frames` of the host's rate stated in the
                // producer's, with the remainder carried to the next block rather than rounded
                // away. Rounding is wrong in both directions — a frame short every block starves
                // the tap once per block, a frame over every block fills the queue until it
                // drops — and both take a while to blame on this line.
                self.carry += frames as u64 * u64::from(feeder.declared_rate);
                let want =
                    (self.carry / u64::from(self.rate)).min((frames * SUPPLY) as u64) as usize;
                self.carry %= u64::from(self.rate);
                feeder.pump(want, &mut self.stage[..want * 2]);
                tap.fill(&mut self.stage[..block]);
                self.starved += tap.take_starved();
            }
            // Nothing to read from yet: zeros, which is what a device with nothing plugged in
            // says, and the halves get them every block rather than once — a half that kept the
            // previous link's audio after the producer went away would be the held-over frame
            // `bus::Reader` refuses for exactly that reason.
            None => self.stage[..block].fill(0.0),
        }
        self.halves.write(&self.stage[..block]);
        let callbacks = self.callbacks();
        unsafe {
            // SAFETY: the host's own function pointer, called on this thread and no other.
            // `direct_process` is false: the other half is the one the host read last block.
            (callbacks.buffer_switch)(index, Bool::FALSE);
        }
        // `Release`, as on the feeding side: a host that reads a position and then the buffers
        // it was given at that position cannot see the count move ahead of the audio it
        // describes. For this side the number is frames *delivered*, which is the one a host
        // can line a recording up against.
        self.shared
            .position
            .fetch_add(frames as u64, Ordering::Release);
        self.delivered += 1;
        if self
            .last
            .is_some_and(|last| now.duration_since(last) > self.period + self.period / LATE)
        {
            self.overload(now);
        }
        self.last = Some(now);
    }

    /// Builds the page reader and the tap, if they are not built and the page names a producer.
    ///
    /// Allocates — a queue, and a filter bank if the two rates differ — so it belongs here, on
    /// the clock thread, and not in a vtable call. The failure it expects is
    /// [`consume::Error::NoProducer`], the state of a machine whose rack is not running; every
    /// other failure is a page that is not this device's bus or a table full of readers, both
    /// of which are asked about again next block because both can stop being true on their own.
    fn connect(&mut self) {
        if self.link.is_some() {
            return;
        }
        // SAFETY: `bus` is this instance's handle to a mapping its own `Section` owns, and
        // `win::object`'s `Drop for State` joins the thread that holds this value before it
        // unmaps — the promise `consume::link` and `Bus::reader_static` both ask for.
        if let Ok(link) =
            unsafe { consume::link(&self.bus, self.pid, self.rate, self.halves.frames) }
        {
            self.link = Some(link);
        }
    }

    /// The counters a host's thread reads, for `getSamplePosition`.
    pub fn shared(&self) -> Arc<Shared> {
        Arc::clone(&self.shared)
    }

    /// The interval this instance's clock should fire at, for `win::clock::Clock::start`.
    pub fn period(&self) -> Duration {
        self.period
    }

    /// The frames per block this instance delivers, for a trace line and for tests.
    pub fn frames(&self) -> usize {
        self.halves.frames
    }

    /// The hertz the host chose, which is the rate its halves are filled at.
    pub fn rate(&self) -> u32 {
        self.rate
    }

    /// Blocks this instance has handed its host.
    pub fn delivered(&self) -> u64 {
        self.delivered
    }

    /// Whether this instance is reading the bus. False until something feeds it, and false from
    /// then on only if every reader slot is held or the page is not this device's bus.
    pub fn connected(&self) -> bool {
        self.link.is_some()
    }

    /// Frames of silence this instance has handed out after audio had been flowing. The number
    /// that says a host is hearing gaps, as opposed to hearing the silence the bus is carrying.
    pub fn starved(&self) -> u64 {
        self.starved
    }

    /// Frames readable in the queue, for a test or a panel that wants to see a reader holding
    /// its cushion rather than riding its own tail.
    pub fn queued(&self) -> usize {
        self.link.as_ref().map_or(0, |(_, tap)| tap.fill_level())
    }

    /// A block arrived too late to be a block. Counted for the host, and told to it if it asked
    /// — but not put in the page: `Header::overloads` belongs to whoever *publishes*, and a
    /// reader whose own thread was descheduled has not made the rack late for anything.
    fn overload(&mut self, at: Instant) {
        self.shared.overloads.fetch_add(1, Ordering::Relaxed);
        notify_host(self.callbacks, self.notify, &mut self.last_notice, at);
    }

    /// The host's callbacks, copied out of the structure it points at.
    fn callbacks(&self) -> Callbacks {
        callbacks_at(self.callbacks)
    }
}
