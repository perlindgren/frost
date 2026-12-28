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
//! The reading side — an instance whose host named inputs and wants the bus — will live
//! beside [`Producer`] when it is built, with its own [`Shared`] and the same ownership rule.

#![allow(
    unsafe_code,
    reason = "a driver's audio path is the host's buffers and the host's function pointers: \
              every access here is one of those two, and each is stated at the line"
)]

use crate::bus::{self, Bus};
use crate::config;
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

impl Halves {
    /// Indexes the pairs [`Plan::planes`] carries.
    ///
    /// # Panics
    ///
    /// If the entries are not an even count of same-channel pairs — which would mean
    /// `createBuffers` wrote the host's array in a shape ASIO does not have.
    fn new(frames: usize, planes: &[(c_long, *const f32)]) -> Self {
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
            *slot = [pair[0].1 as usize, pair[1].1 as usize];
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
        // Ask before telling: `SELECTOR_SUPPORTED` is how a driver finds out whether a host
        // will act on a message or merely return a number
        // (`azo-sys-0.4.1/src/lib.rs:275-309`, and the check every SDK-based driver makes).
        let callbacks = producer.callbacks();
        // SAFETY: `callbacks` is the host's `ASIOCallbacks`, which ASIO keeps alive until
        // `disposeBuffers`; this is the host's own thread at `start`, so calling into it here
        // is no different from any other vtable call it just made.
        producer.notify = unsafe {
            (callbacks.asio_message)(
                message::SELECTOR_SUPPORTED,
                message::OVERLOAD,
                std::ptr::null(),
                std::ptr::null(),
            )
        } != 0;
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
        // SAFETY: live until `disposeBuffers`, per `Plan`. `read_unaligned` because
        // `Callbacks` is `#[repr(C, packed(4))]` and a reference to a packed field would be
        // an unaligned reference.
        unsafe { (self.callbacks as *const Callbacks).read_unaligned() }
    }

    fn overload(&mut self, at: Instant) {
        self.shared.overloads.fetch_add(1, Ordering::Relaxed);
        // And in the page, where a second process can see it. `shared.overloads` is what
        // `kAsioCanReportOverload` is answered with and what the host's own meter reads; the
        // bus's count is what `nice-azo-ctl watch` prints for the person troubleshooting from
        // outside the process that is dropping blocks.
        self.bus.overload();
        if !self.notify {
            return;
        }
        // One message per second at most: a host already missing blocks does not need one per
        // block, and `kAsioOverload` says the host may ignore it anyway
        // (`azo-sys-0.4.1/src/lib.rs:307-309`).
        if self
            .last_notice
            .is_some_and(|then| at.duration_since(then) < NOTICE)
        {
            return;
        }
        self.last_notice = Some(at);
        let callbacks = self.callbacks();
        unsafe {
            // SAFETY: as in `tick`; `kAsioOverload` takes no parameters.
            (callbacks.asio_message)(message::OVERLOAD, 0, std::ptr::null(), std::ptr::null());
        }
    }
}
