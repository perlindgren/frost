//! Plugin-independent stereo transport, on two roads. The worker road:
//! device callbacks own no plugin handles, DSP runs on an application
//! thread, and shutdown never depends on another device callback. The
//! graphed road ([`open_graphed`]): the chain runs inside the callback
//! itself, on the driver's thread, for the settings where one clock
//! provably carries both directions — and even there the ledger, the
//! freshness policy and the recovery story are this module's, shared by
//! both roads word for word.
use crate::{
    OutputChannels, Preferences, Settings,
    resample::{Monitor, StereoFrame},
};
// The two roads this module can carry traffic on, and a Windows build is built
// with one of them: cpal is a `cfg(not(windows))` dependency of this crate
// (`Cargo.toml`), so everything below that speaks cpal is compiled away rather
// than answering "no host" at run time. On Windows the road is
// [`crate::asio_io`], and the code that could open a WASAPI stream is not linked
// in to be asked.
#[cfg(not(windows))]
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
#[cfg(not(windows))]
use cpal::{Device, SampleFormat, Stream, StreamConfig, SupportedStreamConfigRange};
#[cfg(not(windows))]
use crossbeam::channel::Sender;
use crossbeam::channel::{Receiver, bounded};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

#[cfg(target_os = "linux")]
mod jack_io;

#[derive(Default)]
pub struct Counters {
    pub input: AtomicU64,
    pub output: AtomicU64,
    /// Input frames discarded by a capture callback: the rack's worker had
    /// not drained the ring, so what arrived was thrown away. The rack was
    /// not listening.
    pub overflows: AtomicU64,
    /// Output frames the device received as silence because the worker's
    /// ring ran dry after audio had flowed. The listener heard nothing.
    pub dropouts: AtomicU64,
    /// Input frames that stood above the allowance the transport may honestly
    /// be late by, which [`Endpoints::trim_stale`] discarded oldest-first.
    /// The name is the policy: audio inside the allowance is slack the chain
    /// will still hear, and only what overflows it spills. A faithful replay
    /// of that overflow and a skip have the same listener at the same clock;
    /// this counts the skips the policy chose on purpose, because a replay is
    /// the latency the dial does not show.
    pub spill: AtomicU64,
    /// Output frames the graphed transport played as silence because their
    /// input had not arrived by the block that owed them. [`Self::dropouts`]
    /// is the worker path's word for a listener left with nothing; this is
    /// the same misfortune arriving from the input side, one clock short.
    pub gaps: AtomicU64,
    /// The faults above counted as events instead of frames: how many
    /// times a readout ran dry, which is the number a player knows as an
    /// xrun. The frame counters say how much silence was played; this says
    /// how many times the silence began — one for a callback whose input
    /// arrived short, one for a callback that drained its ring, one for a
    /// block the driver itself reports dropping. The silence a road owes
    /// nobody — a cushion still filling before its first play — is not
    /// counted here either.
    pub xruns: AtomicU64,
    /// Output frames the fixed cushion's drain threw away because they stood
    /// above the chosen cushion: audio the chain had already made, which
    /// would have reached the listener later than the latency the operator
    /// counted out. [`Self::dropouts`] counts audio the ring never had;
    /// this counts audio it had too much of, and is the price of the same
    /// incident seen from the other side: a lap that arrived late enough to
    /// starve the ring also left its own output standing too high to play.
    pub surplus: AtomicU64,
    /// How many callbacks trimmed a surplus away: the event beside the frame
    /// count, one per callback however many frames it discarded, which is
    /// [`Self::xruns`]' shape applied to the overfed side. This is the
    /// counter that says the latency contract was broken and repaired, and
    /// it is the number to read beside `xruns` when the dial and the ear
    /// disagree about how far ahead the sound is.
    pub resyncs: AtomicU64,
    /// Times the chain's worker slept the full length of its backstop
    /// rather than waking on the transport's doorbell ([`Wake`]). This is
    /// the health readout of the wake path itself: beside a running
    /// transport, where every block ends in a bell, it should never move
    /// — a signal that was missed would surface here first, as one
    /// backstop's worth of extra latency rather than as a mystery. An idle
    /// or stopped transport walks it up at the backstop's pace and is
    /// saying nothing but that nothing came.
    pub backstops: AtomicU64,
    /// Frames standing in the output ring when the device last came around,
    /// and the lowest and highest that reading reached within the current
    /// window of callbacks. The counts are raw frames; [`Self::out_cushion`]
    /// is the share they are read against. A smoothed DSP load can sit at
    /// fifty percent while one block in a thousand misses its deadline and
    /// drains this ring toward zero — these are the numbers that see the
    /// drain coming before the dropouts counter has anything to report.
    /// The high is read *before* the fixed cushion's trim, because a fill
    /// that has been steered back to the cushion no longer shows how far it
    /// had strayed: the low is how close the crack came, the high is how
    /// much the chain ran ahead of the latency it promised.
    pub out_fill: AtomicU64,
    pub out_worst: AtomicU64,
    pub out_high: AtomicU64,
    /// The callback index each extreme's window opened at, counted on
    /// [`Self::output`]: the windows are lengths of transport, not of wall
    /// time, so they mean the same thing on every driver. They are kept
    /// apart on purpose — a healthy fill oscillates, which would keep a
    /// shared window open forever and pin the low at its all-time value
    /// instead of the last second's.
    pub out_worst_at: AtomicU64,
    pub out_high_at: AtomicU64,
    /// The monitor's standing cushion in frames — what a healthy fill sits
    /// at — published by the first callback that had a monitor to ask.
    /// Zero says no worker-path monitor ever ran, and a reader that has no
    /// cushion has no ratio to show either.
    pub out_cushion: AtomicU64,
    /// Frames standing in the *input* ring when the capture callback last
    /// came around, and the highest that reading reached within the current
    /// window. The mirror of the fill family above, and the other half of
    /// the latency the dial owes: audio standing here is as late as audio
    /// standing in the output ring, and an input allowance without a reading
    /// on top of it is exactly the lie the output fill was added to end.
    /// There is no low extreme on this side on purpose: an empty input ring
    /// is a chain fully caught up, which is the wish rather than the warning,
    /// while an empty output ring is a crack. Only the high has a failure to
    /// witness here — the backlog growing past the allowance, which spilled.
    pub in_fill: AtomicU64,
    pub in_high: AtomicU64,
    /// The high's window anchor, kept on its own for [`Self::out_high_at`]'s
    /// reason: an extreme whose window the other extreme reopens pins itself.
    pub in_high_at: AtomicU64,
    /// The backlog this transport spills past, in frames — the input-side
    /// ceiling [`Endpoints::trim_stale`] honours, published from the
    /// producing side so the dial can show a lagging chain's latency while
    /// the chain itself is the thing not moving. Zero says no capture
    /// callback ever ran, and a fill without its allowance is a frame count
    /// with no share to read against.
    pub in_allowance: AtomicU64,
}

impl Counters {
    /// One callback's report on the output ring it is about to drain. The
    /// window is 256 callbacks wide — at any driver's ordinary period that
    /// is well under a second to a few — and reopens on the first block
    /// after it ages out, so a healed stall stops being quoted. Every call
    /// here is a handful of relaxed atomics on the callback's own thread.
    pub fn note_output_fill(&self, fill: usize, cushion: usize) {
        self.out_fill.store(fill as u64, Ordering::Relaxed);
        if self.out_cushion.load(Ordering::Relaxed) == 0 {
            self.out_cushion.store(cushion as u64, Ordering::Relaxed);
        }
        const WINDOW: u64 = 256;
        let block = self.output.load(Ordering::Relaxed);
        let since = self.out_worst_at.load(Ordering::Relaxed);
        let reopened = since == 0 || block.saturating_sub(since) >= WINDOW;
        if reopened || (fill as u64) <= self.out_worst.load(Ordering::Relaxed) {
            self.out_worst.store(fill as u64, Ordering::Relaxed);
            self.out_worst_at.store(block.max(1), Ordering::Relaxed);
        }
        // The same window's rule, the other edge of the fill. A ring the
        // fixed cushion trims never stands high at the end of a callback, so
        // the chain's worst overstep is only visible in this reading, taken
        // as it arrived; a road that never oversteps shows the fill's own
        // ceiling. Its anchor is its own, so a fill that keeps making new
        // highs cannot keep the low's window open.
        let since_high = self.out_high_at.load(Ordering::Relaxed);
        let reopened = since_high == 0 || block.saturating_sub(since_high) >= WINDOW;
        if reopened || (fill as u64) >= self.out_high.load(Ordering::Relaxed) {
            self.out_high.store(fill as u64, Ordering::Relaxed);
            self.out_high_at.store(block.max(1), Ordering::Relaxed);
        }
    }
    /// One capture callback's report on the input ring it has just pushed
    /// into: the backlog the chain has not reached yet, against the
    /// allowance the transport spills past, and the window's high — the
    /// failure on this side is a growing backlog, so only the high is kept
    /// ([`Self::in_fill`] says why no low is). Called from the producing
    /// end rather than the consuming one for the same reason a stall cannot
    /// report its own stall: a worker that has stopped is a gauge that has
    /// stopped, and the backlog is the one thing to see while that is true.
    pub fn note_input_fill(&self, fill: usize, allowance: usize) {
        self.in_fill.store(fill as u64, Ordering::Relaxed);
        if self.in_allowance.load(Ordering::Relaxed) == 0 {
            self.in_allowance.store(allowance as u64, Ordering::Relaxed);
        }
        const WINDOW: u64 = 256;
        let block = self.input.load(Ordering::Relaxed);
        let since = self.in_high_at.load(Ordering::Relaxed);
        let reopened = since == 0 || block.saturating_sub(since) >= WINDOW;
        if reopened || (fill as u64) >= self.in_high.load(Ordering::Relaxed) {
            self.in_high.store(fill as u64, Ordering::Relaxed);
            self.in_high_at.store(block.max(1), Ordering::Relaxed);
        }
    }
    /// One callback's dry read on the output side, in frames: `dropouts`
    /// counts the silence the listener was handed, and `xruns` counts the
    /// callback that began it — one event however many frames it starved.
    /// Zero frames spent is a healthy callback and moves nothing.
    pub fn note_dry_frames(&self, starved: u64) {
        self.dropouts.fetch_add(starved, Ordering::Relaxed);
        if starved > 0 {
            self.xruns.fetch_add(1, Ordering::Relaxed);
        }
    }
}
/// A chain the transport runs itself. A worker-path rack processes on a
/// thread of its own and meets the device through rings; a graphed rack
/// hands this trait to [`open_graphed`] and its chain runs inside the
/// device's own callback, on the driver's thread, at the driver's priority.
/// One clock carries both directions, so the promise is simple: the frames
/// handed in are the frames due out, same count, same block.
///
/// The callback that calls this is the hardest thread in the building —
/// on Windows it is the ASIO driver's, on macOS CoreAudio's IO thread, on
/// JACK's a server RT thread — so the rules are the ones a DAW hands a
/// plugin's `process`: no allocation, no locks that can wait, no syscalls
/// with unbounded time. A panic is caught at this boundary and answered
/// like a plugin that died: silence out, the chain comes down, and
/// [`GraphHandle::panicked`] says so.
pub trait Graph: Send {
    /// Process `left`/`right` — always the same length — into
    /// `out_left`/`out_right`, which arrive zeroed. Returning `false` says
    /// the chain has finished: the transport keeps carrying silence, and
    /// [`GraphHandle::finished`] reads true until the owner takes the chain
    /// back.
    fn process(
        &mut self,
        left: &[f32],
        right: &[f32],
        out_left: &mut [f32],
        out_right: &mut [f32],
    ) -> bool;
}
/// The chain's resting place: shared by every callback that runs it and
/// by the owner that installs and reclaims it, so a handover is a lock,
/// bounded by one block from either side.
type GraphSlot = Arc<Mutex<Option<Box<dyn Graph>>>>;
/// A flag the callback raises and the owner reads between blocks.
type Flag = Arc<AtomicBool>;
/// The one-way door between an owner that builds chains and a graphed
/// transport that runs one. Installing is how a chain gets on the devices;
/// reclaiming is how it comes off — at any moment, from any thread, because
/// the callback holds the same lock only while it is inside the chain, so a
/// reclaim either waits out one block or finds the slot already resting.
/// That is what lets a graphed rack retire its plugins on its own thread
/// while the driver keeps cycling, with no worker to join and no ring to
/// hand back.
///
/// Cloning a handle copies the door, not the chain: every clone opens the
/// same slot and reads the same two flags, which is what lets a caller who is
/// not the owner — a plugin's `process`, say, on the host's audio thread —
/// hold a way to run the chain while the thread that builds chains keeps the
/// right to take it back.
#[derive(Clone)]
pub struct GraphHandle {
    slot: GraphSlot,
    finished: Flag,
    panicked: Flag,
}
impl GraphHandle {
    /// The pair a graphed open needs: the handle stays with the owner, the
    /// rest travels into the transport's callbacks.
    fn new() -> (GraphSlot, Flag, Flag, Self) {
        let slot = Arc::new(Mutex::new(None));
        let finished = Arc::new(AtomicBool::new(false));
        let panicked = Arc::new(AtomicBool::new(false));
        let handle = Self {
            slot: slot.clone(),
            finished: finished.clone(),
            panicked: panicked.clone(),
        };
        (slot, finished, panicked, handle)
    }
    /// The same slot, with no transport behind it — for a chain whose caller is
    /// not a device. A rack running inside a host has a callback already: the
    /// host's `process`, which promises the driver's rules of its own caller,
    /// so the chain needs no stream, no rate handed to it and no clock of its
    /// own. It needs only somewhere to rest between the calls, and the same
    /// handover a graphed rack has always had: a lock held for one block, from
    /// either side, and silence out of an empty slot.
    pub fn borrowed() -> Self {
        // The handle holds its own clone of each half, so the copies `new`
        // returns are simply what the transport would have kept.
        let (_slot, _finished, _panicked, handle) = Self::new();
        handle
    }
    /// Run the chain over a caller's frames, the way a transport's callback runs
    /// it over the device's. Every path out of here — a slot at rest, a chain
    /// that has already answered its stop, a chain that died mid-block — still
    /// writes the whole span, as silence: a caller that found nothing written
    /// back would play its own buffers instead. `true` says the chain spoke.
    ///
    /// A device-backed handle answers the same way, and that is safe rather
    /// than merely allowed: the transport's callback holds this same lock only
    /// while it is inside the chain, so a drive from elsewhere steals one block
    /// from the driver and breaks nothing. It is still the caller's clock this
    /// runs on, and a host that stops calling stops the chain.
    pub fn drive(
        &self,
        left: &[f32],
        right: &[f32],
        out_left: &mut [f32],
        out_right: &mut [f32],
    ) -> bool {
        let frames = left
            .len()
            .min(right.len())
            .min(out_left.len())
            .min(out_right.len());
        out_left[..frames].fill(0.0);
        out_right[..frames].fill(0.0);
        if self.finished.load(Ordering::Acquire) {
            return false;
        }
        // Poison read through, exactly as `Pull` and `install` and `reclaim`
        // read it: a slot where a chain died is a slot to put the next one on.
        let mut slot = self
            .slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(graph) = slot.as_mut() else {
            return false;
        };
        // The caller's thread is a driver's thread by promise, so a panic gets
        // the same answer the driver's gets: silence out, the chain down, and
        // `panicked` raised for the owner to say which word it was.
        let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            graph.process(
                &left[..frames],
                &right[..frames],
                &mut out_left[..frames],
                &mut out_right[..frames],
            )
        }));
        match ran {
            Ok(true) => true,
            Ok(false) => {
                self.finished.store(true, Ordering::Release);
                false
            }
            Err(_) => {
                self.panicked.store(true, Ordering::Release);
                self.finished.store(true, Ordering::Release);
                false
            }
        }
    }
    /// Put a chain on the transport — including over an empty slot, which is
    /// how a freshly opened transport waits: silence out, until a chain
    /// arrives. Clearing the stop flags is deliberate: a handle that carried
    /// a finished chain opens the door to the next one.
    pub fn install(&self, graph: Box<dyn Graph>) {
        // The poisoned slot is read through, not refused, for the same
        // reason `reclaim` reads it through: the owner is entitled to put
        // a new chain where an old one died.
        let mut slot = self
            .slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *slot = Some(graph);
        self.finished.store(false, Ordering::Release);
        self.panicked.store(false, Ordering::Release);
    }
    /// Take the chain back, or `None` if none is running. The dropped chain
    /// lands on the caller's thread, which is the point: native plugin
    /// handles are retired where the rack can see them.
    pub fn reclaim(&self) -> Option<Box<dyn Graph>> {
        match self.slot.lock() {
            Ok(mut slot) => slot.take(),
            // A poisoned slot means a chain unwound inside the callback;
            // `Pull` has already said so on `panicked`. The chain in there,
            // if any, is whatever survived — the owner gets it, or its husk,
            // and gets to decide nothing about a panic it can see coming.
            Err(poisoned) => poisoned.into_inner().take(),
        }
    }
    /// The chain asked to come down — it answered a stop with
    /// [`Graph::process`]'s `false`. The transport has been carrying silence
    /// since; the owner has not yet come for the pieces.
    pub fn finished(&self) -> bool {
        self.finished.load(Ordering::Acquire)
    }
    /// A chain unwound inside the callback. Silence is out, the chain is
    /// finished, and the rack says which word — panic or stop — when it
    /// tells the operator the chain came down.
    pub fn panicked(&self) -> bool {
        self.panicked.load(Ordering::Acquire)
    }
}
/// The graphed transport's other half of the callback: what the worker loop
/// does for its thread, this does inside the driver's own — drain the
/// capture, keep the freshness policy, run the chain, hold the result for
/// the backend to route. It lives in the output callback (for ASIO and JACK,
/// the same call as the input; for cpal, the sibling callback on the same
/// device thread), because that is where the block size and the deadline
/// are known.
///
/// The capture ring stays: the input legs of all three backends already
/// feed it, and for a same-clock device it is a handoff of one block, not
/// an elastic store. `stale_limit`/`stale_keep` are the same policy the
/// worker reads from `Endpoints`: a chain that misses block after block
/// should skip to the present, not ride the drift. Shortfalls count
/// [`Counters::gaps`]: the block was owed audio and got silence, whether
/// the chain was slow or the capture was late is a detail of one clock.
pub(super) struct Pull {
    input: rtrb::Consumer<[f32; 2]>,
    slot: GraphSlot,
    finished: Flag,
    panicked: Flag,
    counters: Arc<Counters>,
    stale_limit: usize,
    stale_keep: usize,
    in_left: Vec<f32>,
    in_right: Vec<f32>,
    out_left: Vec<f32>,
    out_right: Vec<f32>,
    frames: usize,
}
/// The scratch each backend asks for is its own callback's block, but a
/// server may raise one above this — JACK's is its block size, cpal's the
/// device's nominal frame count — so the drain loops in spans this wide.
const PULL_SPAN: usize = 4096;
impl Pull {
    fn new(
        input: rtrb::Consumer<[f32; 2]>,
        slot: GraphSlot,
        finished: Flag,
        panicked: Flag,
        counters: Arc<Counters>,
        stale_limit: usize,
        stale_keep: usize,
    ) -> Self {
        Self {
            input,
            slot,
            finished,
            panicked,
            counters,
            stale_limit,
            stale_keep,
            in_left: vec![0.0; PULL_SPAN],
            in_right: vec![0.0; PULL_SPAN],
            out_left: vec![0.0; PULL_SPAN],
            out_right: vec![0.0; PULL_SPAN],
            frames: 0,
        }
    }
    /// The last span's worth of chain output, exactly [`Self::frames`] long,
    /// for the backend to route to its device.
    fn output(&self) -> (&[f32], &[f32]) {
        (
            &self.out_left[..self.frames],
            &self.out_right[..self.frames],
        )
    }
    /// One callback's worth, in spans: freshness, drain, run. Every path
    /// through this — a missing graph, a finished graph, a chain that
    /// panicked — still writes the whole span out, as silence; a callback
    /// that wrote nothing would play a device's garbage.
    fn process(&mut self, frames: usize) {
        let frames = frames.min(PULL_SPAN);
        self.frames = frames;
        self.out_left[..frames].fill(0.0);
        self.out_right[..frames].fill(0.0);
        // The freshness policy of `Endpoints::trim_stale`, one `slots` read
        // on the quiet path: a backlog the chain cannot eat in a block is a
        // replay nobody asked for.
        let backlog = self.input.slots();
        if backlog > self.stale_limit {
            let mut dropped = 0;
            for _ in 0..backlog - self.stale_keep {
                if self.input.pop().is_err() {
                    break;
                }
                dropped += 1;
            }
            if dropped > 0 {
                self.counters.spill.fetch_add(dropped, Ordering::Relaxed);
            }
        }
        let mut arrived = 0;
        for slot in 0..frames {
            match self.input.pop() {
                Ok([left, right]) => {
                    self.in_left[slot] = left;
                    self.in_right[slot] = right;
                    arrived += 1;
                }
                Err(_) => {
                    self.in_left[slot] = 0.0;
                    self.in_right[slot] = 0.0;
                }
            }
        }
        if arrived < frames {
            self.counters
                .gaps
                .fetch_add((frames - arrived) as u64, Ordering::Relaxed);
            // One callback whose input ran short is one xrun, whatever
            // the block's length: the event is the run, the frames are
            // its size.
            self.counters.xruns.fetch_add(1, Ordering::Relaxed);
        }
        if self.finished.load(Ordering::Acquire) {
            return;
        }
        // Poison is read through, as everywhere else on this slot: an
        // install after a death must actually run.
        let mut slot = self
            .slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(graph) = slot.as_mut() else {
            return;
        };
        // The driver's thread is not where a panic gets to travel: across an
        // ASIO `bufferSwitch` it is UB, and on every backend it is a dead
        // audio service. Caught like a plugin that died mid-block.
        let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            graph.process(
                &self.in_left[..frames],
                &self.in_right[..frames],
                &mut self.out_left[..frames],
                &mut self.out_right[..frames],
            )
        }));
        match ran {
            Ok(true) => {}
            Ok(false) => self.finished.store(true, Ordering::Release),
            Err(_) => {
                self.panicked.store(true, Ordering::Release);
                self.finished.store(true, Ordering::Release);
            }
        }
    }
}
/// The doorbell between the device's callbacks and the chain's worker:
/// the callback rings it when there is something to look at, and the
/// worker sleeps behind it instead of re-reading the rings at a fixed
/// pace. It is not an event queue — the rings and the counters are the
/// state, and the worker re-reads them whenever it wakes — so several
/// rings coalescing into one stored permit costs nothing: a predicate,
/// not a message.
///
/// # The two promises, and where each is kept
///
/// *A bell always ends the sleep.* std's parking permit makes a lost
/// wakeup impossible by construction: `Thread::unpark` stores the permit
/// whether or not the target is parked yet, and a park that finds a
/// permit stored returns without blocking ([`Wake::wait`]). On this
/// target the machinery underneath is std's futex parker —
/// `sys/sync/thread_parking/mod.rs` selects `thread_parking::futex` for
/// `windows` with `not(target_vendor = "win7")`, and its `unpark` (see
/// the installed `rust-src` at
/// `library/std/src/sys/sync/thread_parking/futex.rs`) is an
/// `swap(NOTIFIED, Release)` plus a `WakeByAddressSingle` *only when the
/// sleeper was actually parked*: no lock on that path, which is what
/// lets a driver callback ring it. (The keyed-event variant, whose
/// release call can block until a waiter arrives, is compiled only for
/// the `win7` vendor and not into this target.) What remains is the
/// window before the park instruction — a push that lands after the
/// worker's last check but whose bell arrives while the worker is
/// between that check and its park — and it is closed case by case at
/// [`Wake::register`] and [`Wake::signal`], with the 250 µs backstop of
/// [`Wake::wait`] as the observable floor: a missed bell would show up
/// as a moved [`Counters::backstops`] beside a running transport, which
/// is the proof by measurement that the proof by construction holds.
#[derive(Default)]
pub struct Wake {
    /// The sleeper, replaced — never emptied — when a rebuilt chain
    /// brings a new worker thread to the same rings. A bell rung at a
    /// retired generation's handle is harmless: it sets a permit no one
    /// will park behind again, and `Thread` is safe to unpark after its
    /// thread has finished.
    sleeper: Mutex<Option<std::thread::Thread>>,
}

impl Wake {
    /// A bell with nobody behind it yet — which is the state every road
    /// starts in, and the permanent state of the roads whose callbacks
    /// do not ring: their workers keep the backstop as their whole
    /// sleep, exactly the polling pace those roads had before this
    /// existed.
    pub fn new() -> Arc<Wake> {
        Arc::new(Wake::default())
    }

    /// The chain's worker names itself, once per worker generation,
    /// before its first look at the rings. That order is the first arm
    /// of the case split that makes a missed bell impossible: a
    /// callback whose push races the worker's first check has rung —
    /// or contended and skipped — *before* that check ran, because the
    /// registration completed before it and the bell is only skipped
    /// while the registration holds the lock. The check therefore sees
    /// the push, and the worker never sleeps on something that already
    /// arrived.
    ///
    /// The lock can wait only for another registration — callbacks
    /// never hold it ([`Self::signal`] `try_lock`s) — and registrations
    /// run once per worker thread, before its loop. No driver thread
    /// can ever be made to wait here, and no worker for longer than one
    /// swap of one handle.
    pub fn register(&self) {
        let mut sleeper = self
            .sleeper
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *sleeper = Some(std::thread::current());
        drop(sleeper);
        // And the registration must not sit in this thread's store
        // buffer while the check reads the rings: paired with the fence
        // in `signal`, this is the classic two-variable argument — a
        // check that misses a push forces that push's bell to see this
        // registration.
        std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
    }

    /// Ring. From a device callback: takes no lock that can wait —
    /// `try_lock` is one call that answers immediately, `TryLockSRWLock`
    /// on Windows — and the only state it can find the lock in is a
    /// registration in progress, which the arm above already covers: a
    /// skipped bell necessarily overlapped the registration, which
    /// completed before that worker's first check, so the check sees
    /// the push. Against a worker that is running rather than parked,
    /// `unpark` stores the permit and returns; the worker's next park
    /// consumes it and returns without blocking, which is precisely the
    /// guarantee that the sleep about to start will not swallow a
    /// signal already given.
    pub fn signal(&self) {
        // Paired with `register`: the push is visible before the bell
        // is rung, and a bell that does not see the registration forces
        // the check after it to see the push.
        std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
        let sleeper = match self.sleeper.try_lock() {
            Ok(sleeper) => sleeper,
            Err(std::sync::TryLockError::WouldBlock) => return,
            Err(std::sync::TryLockError::Poisoned(sleeper)) => sleeper.into_inner(),
        };
        if let Some(sleeper) = &*sleeper {
            sleeper.unpark();
        }
    }

    /// The sleep itself: parked until a bell rings or `backstop` runs
    /// out. The backstop is kept for the states no callback signals —
    /// a chain that asked to stop while its worker slept, a transport
    /// that stopped calling — and callers that count it ([`Endpoints`]
    /// does, into [`Counters::backstops`]) keep the difference between
    /// *"nothing arrived"* and *"the bell failed"* as a number.
    pub fn wait(&self, backstop: std::time::Duration) {
        std::thread::park_timeout(backstop);
    }
}

pub struct Endpoints {
    pub input: rtrb::Consumer<[f32; 2]>,
    pub output: rtrb::Producer<StereoFrame>,
    /// The same ledger the device callbacks report to, shared so the
    /// worker's deliberate discards land beside the transport's accidents.
    pub counters: Arc<Counters>,
    /// The transport's bell for this thread: the worker road parks on it
    /// ([`Self::wait_for_wake`]) instead of re-reading the rings on a
    /// timer, and roads whose callbacks do not ring it (cpal, JACK)
    /// leave it silent, which leaves the sleeper's backstop as exactly
    /// the pace those roads used before it existed.
    pub wake: Arc<Wake>,
    /// Backlog beyond which the next [`Self::trim_stale`] fires, counted by
    /// whichever road opened the transport. On the elastic road it is the
    /// settings page's input latency — a declared ceiling on the
    /// application's queueing — plus a callback or two of arrival slack,
    /// because audio the application queues past it has already missed its
    /// purpose: it is dropped audio that happens to still be readable, and
    /// the faithful thing is to say so rather than replay it minutes later
    /// at inflated latency. On the fixed cushion's road it equals the chosen
    /// cushion exactly, so the machine is never more than twice the latency
    /// the dial quotes and the second half of that stands in a ring the
    /// ledger reads.
    pub stale_limit: usize,
    /// How much backlog a trim keeps. The fixed cushion's road keeps the
    /// whole allowance and spills only what overflowed it, which spends one
    /// splice at a fixed distance behind the live edge per overflow instead
    /// of one deep hole wherever a stall was noticed; a keep of less (the
    /// elastic road's target, or zero) replays less audio and splices from
    /// wherever the trim happened to land.
    pub stale_keep: usize,
    /// The fixed cushion this transport steers its output ring to, on the
    /// one road that has a fixed cushion at all. It is the transport's own
    /// arithmetic — the depth the operator counted out, and the device
    /// block it was counted in — handed to the application's worker so a
    /// lap can be bounded by the queue that has to absorb it without
    /// knowing anything about the driver underneath. `None` is the other
    /// roads: the elastic monitor, whose standing fill *is* its answer to
    /// two clocks running at different rates, and whose backlog is therefore
    /// the mechanism rather than the accident this road treats it as.
    pub cushion: Option<Cushion>,
}
/// The two numbers of a fixed cushion, in frames: the standing queue and the
/// device block it was counted out in. The block is the floor of the first,
/// because a road whose queue is one callback deep is the driver's callback
/// wearing a different name, and a worker told to stay inside a queue
/// smaller than one block would be told to do nothing.
pub struct Cushion {
    /// Frames the output ring stands at, between the chain and silence.
    pub frames: usize,
    /// One device callback's worth of frames, in each direction: the
    /// smallest piece of work that reaches the driver, so the smallest
    /// bound a lap may be given and still be given something.
    pub block: usize,
}
impl Endpoints {
    /// The freshness policy of a live chain: when the input backlog has
    /// grown past [`Self::stale_limit`] — a stalled worker, a provider that
    /// buffered and replayed — discard the stale head down to
    /// [`Self::stale_keep`] and count what went. A stutter now beats
    /// minutes of faithful audio that arrived too late to matter; the
    /// alternative is bleeding the surplus through the graph and out the
    /// monitor at its correction clamp, which for a 200 ms stall is a two
    /// minute exile in inflated latency. Returns the frames discarded; the
    /// worker calls this once per lap, where it is one `slots` read on the
    /// quiet path.
    pub fn trim_stale(&mut self) -> u64 {
        let backlog = self.input.slots();
        if backlog <= self.stale_limit {
            return 0;
        }
        let mut dropped = 0;
        for _ in 0..backlog - self.stale_keep {
            if self.input.pop().is_err() {
                break;
            }
            dropped += 1;
        }
        if dropped > 0 {
            self.counters.spill.fetch_add(dropped, Ordering::Relaxed);
        }
        dropped
    }
    /// The worker's sleep, in the one call each idle place in its loop
    /// makes: park on the transport's doorbell — rung by the capture
    /// callback the moment a block is readable, and by the drain
    /// callback the moment the output fill is re-published — with the
    /// `backstop` kept for the states no callback signals. Counts a
    /// sleep that ran its full length into [`Counters::backstops`],
    /// which beside a running transport is the number that would move
    /// if a bell were ever missed.
    pub fn wait_for_wake(&self, backstop: std::time::Duration) {
        let since = std::time::Instant::now();
        self.wake.wait(backstop);
        if since.elapsed() >= backstop {
            self.counters.backstops.fetch_add(1, Ordering::Relaxed);
        }
    }
    /// The most output one lap of the chain may be worth, on the fixed
    /// cushion's road: one device block. `None` says this is a road with no
    /// fixed cushion to stay inside, where a long lap is allowed on purpose.
    ///
    /// The standing queue is what absorbs a late lap, so the bound on the
    /// lap itself is not sized for absorption — it is sized for decision
    /// frequency. A worker bounded to a block reconsiders the freshness
    /// policy and the drain's fill every callback, and a lap the scheduler
    /// loses costs exactly one block of surplus: the piece the next callback
    /// already knows how to discard, at the depth the operator chose. A
    /// bound sized by the whole cushion instead let one late lap carry the
    /// entire queue's worth of audio in a single burst — the same lateness
    /// in aggregate, delivered without a decision point inside it, on a
    /// callback deadline that then had to survive the largest lap rather
    /// than the smallest.
    pub fn lap_budget(&self) -> Option<usize> {
        self.cushion.as_ref().map(|cushion| cushion.block)
    }
    /// Whether the output ring stands above the cushion right now, on the
    /// word of the callback that owns it: the frames this lap would produce
    /// are late enough that the next callback will discard them rather than
    /// play them late. Only the fixed cushion's road answers `true`, and it
    /// answers `false` while the device is not coming around, because the
    /// callback is what ends this state: a worker that sat idle on a fill
    /// reported by a transport that has stopped would never be told
    /// otherwise. `transport_running` is that question, answered by whoever
    /// has watched the transport's own block count move.
    pub fn overfed(&self, transport_running: bool) -> bool {
        transport_running
            && self.cushion.as_ref().is_some_and(|cushion| {
                self.counters.out_fill.load(Ordering::Relaxed) > cushion.frames as u64
            })
    }
}
/// Owner of whatever carries the two rings. The variants differ only in who
/// runs the callbacks; both sides of the transport and the application DSP
/// owner are identical, so recovery does not depend on the backend.
enum Streams {
    /// Two `cpal::Stream`s, one per direction. This crate declares no cpal on
    /// Windows, so there is nothing for this variant to hold: the transport it
    /// stands for is not compiled there, rather than refused at run time.
    #[cfg(not(windows))]
    Cpal { _input: Stream, _output: Stream },
    /// One driver carrying both directions, with its callbacks on the driver's
    /// own thread. The value owns the process's one ASIO slot and the guard that
    /// keeps the settings page from loading that driver behind its back, so it
    /// is an owner even where only [`DeviceStreams::failure`] reads it.
    #[cfg(all(windows, feature = "asio-host"))]
    Asio(crate::asio_io::Transport),
    #[cfg(target_os = "linux")]
    Jack(Box<jack_io::Transport>),
}
pub struct DeviceStreams {
    /// Never read as audio on purpose: owning these streams *is* what keeps the
    /// device callbacks running, and dropping this value is what stops them.
    /// Only the JACK and ASIO branches of `failure` below reach into the field,
    /// and each only where it is compiled — so on a plain WASAPI or ALSA build the
    /// linter sees an unread field where there is really an owner. The gate never
    /// noticed, because its one runner is Linux; the first Windows
    /// `--features standalone` clippy of any plugin is what surfaced it.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    streams: Streams,
    errors: Receiver<String>,
    pub counters: Arc<Counters>,
}
impl DeviceStreams {
    pub fn failure(&self) -> Option<String> {
        // A `match` rather than a chain of `if let`s, because on Windows this
        // enum has exactly one variant left: an `if let` in front of the only
        // thing a value can be is a pattern the compiler calls irrefutable, and
        // the gate's clippy runs with `-D warnings`.
        match &self.streams {
            #[cfg(target_os = "linux")]
            Streams::Jack(streams) => streams.failure().or_else(|| self.errors.try_recv().ok()),
            // The ASIO transport distinguishes two kinds of news on its one
            // channel: a stream the driver has made unusable, and one block the
            // driver dropped. Only the first is a reason to reopen, and this
            // transport's caller reopens on anything it hears
            // (`nice-rack/src/runtime.rs:467-476`), while cpal delivered both
            // through one error callback and could not tell them apart
            // (`cpal-0.18.2/src/host/asio/stream.rs:1036-1042`). So a dropped
            // block is counted here as the dropout it is — one frame of
            // silence, one xrun — and the channel drained to the first
            // message that means the stream has to go.
            #[cfg(all(windows, feature = "asio-host"))]
            Streams::Asio(stream) => {
                while let Some(failure) = stream.failure() {
                    if failure.invalidated {
                        return Some(failure.message);
                    }
                    self.counters.note_dry_frames(1);
                }
                self.errors.try_recv().ok()
            }
            #[cfg(not(windows))]
            Streams::Cpal { .. } => self.errors.try_recv().ok(),
        }
    }
}
// Everything between here and `rings` is one host's idea of a device: a `Host`
// to enumerate, a `Device` to ask for configurations, a `Stream` to build per
// sample format. None of it exists on Windows, where the equivalents are
// `azo`'s driver and [`crate::asio_io::open`].
#[cfg(not(windows))]
fn device(host: &cpal::Host, name: &str, input: bool) -> Result<Device, String> {
    let devices = if input {
        host.input_devices()
    } else {
        host.output_devices()
    }
    .map_err(|e| e.to_string())?;
    devices
        .into_iter()
        .find(|device| {
            device
                .description()
                .ok()
                .is_some_and(|description| description.name() == name)
        })
        .ok_or_else(|| {
            format!("Device '{name}' reports no audio channels, or is no longer available")
        })
}
#[cfg(not(windows))]
fn config(
    device: &Device,
    input: bool,
    settings: &Settings<impl Preferences>,
) -> Result<(StreamConfig, SampleFormat), String> {
    let rate = if input {
        settings.sample_rate
    } else {
        settings.output_sample_rate
    }
    .ok_or("Missing sample rate")?;
    let frames = if input {
        settings.period_size
    } else {
        settings.output_period_size
    }
    .ok_or("Missing buffer size")?;
    let count = if input {
        settings.input_channel.unwrap_or(1)
    } else {
        settings
            .output_channels
            .ok_or("Missing output channels")?
            .required_channels()
    };
    let configurations: Vec<SupportedStreamConfigRange> = if input {
        device
            .supported_input_configs()
            .map(|configs| configs.collect())
    } else {
        device
            .supported_output_configs()
            .map(|configs| configs.collect())
    }
    .map_err(|e| e.to_string())?;
    let selected = configurations.iter().filter(|candidate| {
        candidate.channels() as u32 >= count
            && rate >= candidate.min_sample_rate() as f32 && rate <= candidate.max_sample_rate() as f32
            && match candidate.buffer_size() { cpal::SupportedBufferSize::Range { min, max } => frames >= *min && frames <= *max, cpal::SupportedBufferSize::Unknown => true }
            && matches!(candidate.sample_format(), SampleFormat::F32 | SampleFormat::F64 | SampleFormat::I8 | SampleFormat::I16 | SampleFormat::I32 | SampleFormat::I64 | SampleFormat::U8 | SampleFormat::U16 | SampleFormat::U32 | SampleFormat::U64)
    }).min_by_key(|candidate| (candidate.sample_format() != SampleFormat::F32, candidate.channels())).ok_or_else(|| format!("The device does not support the selected channels at {rate} Hz with a buffer of {frames} frames"))?;
    Ok((
        StreamConfig {
            channels: selected.channels(),
            sample_rate: rate as u32,
            buffer_size: cpal::BufferSize::Fixed(frames),
        },
        selected.sample_format(),
    ))
}

/// cpal's one error channel per stream, worded the way this module's callers
/// already read `failure()`. The ASIO transport reports on a channel of its own
/// instead, with the two kinds of news kept apart
/// ([`DeviceStreams::failure`]), which is why this sits with the cpal half.
#[cfg(not(windows))]
fn errors(
    sender: Sender<String>,
    direction: &'static str,
    name: String,
) -> impl FnMut(cpal::Error) + Send + 'static {
    move |error| {
        let _ = sender.try_send(format!("{direction} device '{name}': {error}"));
    }
}
#[cfg(not(windows))]
fn capture<T: cpal::SizedSample>(
    device: &Device,
    config: &StreamConfig,
    selected: usize,
    mut queue: rtrb::Producer<[f32; 2]>,
    counter: Arc<Counters>,
    errors_sender: Sender<String>,
    name: String,
) -> Result<Stream, String>
where
    f32: cpal::FromSample<T>,
{
    let channels = config.channels as usize;
    device
        .build_input_stream(
            *config,
            move |data: &[T], _| {
                for frame in data.chunks_exact(channels) {
                    let sample = <f32 as cpal::FromSample<T>>::from_sample_(frame[selected]);
                    if queue.push([sample, sample]).is_err() {
                        counter.overflows.fetch_add(1, Ordering::Relaxed);
                    }
                }
                counter.input.fetch_add(1, Ordering::Release);
            },
            errors(errors_sender, "Input", name),
            None,
        )
        .map_err(|error| error.to_string())
}
#[cfg(not(windows))]
fn playback<T: cpal::SizedSample + cpal::FromSample<f32>>(
    device: &Device,
    config: &StreamConfig,
    mut body: Body,
    route: OutputChannels,
    counter: Arc<Counters>,
    errors_sender: Sender<String>,
    name: String,
) -> Result<Stream, String> {
    let channels = config.channels as usize;
    device
        .build_output_stream(
            *config,
            move |data: &mut [T], _| {
                data.fill(T::EQUILIBRIUM);
                match &mut body {
                    Body::Monitor(monitor) => {
                        monitor.begin_block();
                        for frame in data.chunks_exact_mut(channels) {
                            let [l, r] = monitor.next_sample().0;
                            match route {
                                OutputChannels::Mono(channel) => {
                                    frame[channel as usize - 1] = T::from_sample_((l + r) * 0.5)
                                }
                                OutputChannels::Stereo([a, b]) => {
                                    frame[a as usize - 1] = T::from_sample_(l);
                                    frame[b as usize - 1] = T::from_sample_(r);
                                }
                            }
                        }
                        counter.note_dry_frames(monitor.take_starved());
                        counter.note_output_fill(monitor.fill(), monitor.cushion());
                    }
                    // The graphed chain runs on this thread, at this
                    // callback's deadline, in spans the scratch can hold —
                    // a cpal block is the device's nominal size, which the
                    // settings cap well under one span, and the loop is the
                    // belt for a host that ignores the cap.
                    Body::Graphed(pull) => {
                        for block in data.chunks_mut(channels * PULL_SPAN) {
                            let frames = block.len() / channels;
                            pull.process(frames);
                            let (out_left, out_right) = pull.output();
                            for (index, frame) in block.chunks_exact_mut(channels).enumerate() {
                                let [l, r] = [out_left[index], out_right[index]];
                                match route {
                                    OutputChannels::Mono(channel) => {
                                        frame[channel as usize - 1] = T::from_sample_((l + r) * 0.5)
                                    }
                                    OutputChannels::Stereo([a, b]) => {
                                        frame[a as usize - 1] = T::from_sample_(l);
                                        frame[b as usize - 1] = T::from_sample_(r);
                                    }
                                }
                            }
                        }
                    }
                    // Two clocks under cpal, so the fixed cushion's
                    // one-clock promise cannot be made here at all:
                    // `open_cushioned` refuses before any body is built.
                    Body::Cushioned(_) => {
                        unreachable!("the fixed cushion is an ASIO road: cpal never builds one")
                    }
                }
                counter.output.fetch_add(1, Ordering::Release);
            },
            errors(errors_sender, "Output", name),
            None,
        )
        .map_err(|error| error.to_string())
}
/// Which loop a backend's output callback carries: the worker path's
/// resampling drain of the output ring, a graphed chain's block run, or —
/// on the single-clock ASIO road only — the fixed cushion's plain drain.
/// One enum rather than two callbacks per backend, so the route, the
/// sample-format conversions and the counters stay written once — the
/// difference between the two lives here, where it is read.
enum Body {
    // The monitor's reconstruction buffers are the bulk of this enum; the
    // pull is boxed for the same reason it is a `Pull` and not four
    // scratch vectors loose in the callback: one allocation when the
    // stream opens, none while it runs.
    Monitor(Box<Monitor<StereoFrame>>),
    // The pull is boxed for the same reason it is a `Pull` and not four
    // scratch vectors loose in the callback: one allocation when the
    // stream opens, none while it runs.
    Graphed(Box<Pull>),
    // The fixed cushion's callback side: too small to box.
    Cushioned(Cushioned),
}
/// The fixed-cushion transport's callback half: a plain output ring drained
/// at the device's exact rate, and the count of frames the ring must hold
/// before the drain starts. No resampler and no drift correction live here,
/// because one clock has nothing to reconcile — what the chain pushed in
/// order, the device plays in order, one frame per callback slot.
///
/// In steady state the ring's standing fill *is* the latency: chosen in
/// device blocks at open, never renegotiated. That fill is also the
/// cushion — when the chain's thread loses a lap to a DPC storm or a
/// solver marathon, the callback spends the standing queue instead of the
/// silence the worker road counts as a dropout. The same depth is a ceiling
/// as well as a floor: what stands above it is audio that would reach the
/// listener later than the latency it was made for, and the drain ends that
/// rather than playing it. Silence arrives only when the whole cushion is
/// gone, and the ledger sees it coming: the fill is reported every callback,
/// against the cushion, in the same row `Monitor` reports from.
struct Cushioned {
    drain: rtrb::Consumer<StereoFrame>,
    counters: Arc<Counters>,
    /// Frames the ring must hold before the first play, and forever after
    /// the fill's denominator: the chosen cushion.
    cushion: usize,
    primed: bool,
    /// Whether some pop since the last report found the ring dry: the
    /// block-level fact the xrun is counted from, one per callback however
    /// many frames of the block went out silent.
    dry: bool,
}
/// The fixed cushion's plain drain: it keeps the ring at the depth the
/// operator counted out, from both sides. Below the cushion the chain is
/// late and the callback spends what stands there, counting the silence
/// when there is nothing left to spend; above it the chain is early, and the
/// frames above have already missed the latency they were made for — so the
/// oldest of them go, counted, and the next callback reads the ring at the
/// chosen depth. That is the re-anchor, and it is the drain's own job: the
/// surplus can only be removed from the reading end, which belongs to this
/// thread, and the chain on the other end cannot see the clock it is ahead
/// of. One `slots` read and a discard loop bounded by what the chain
/// overproduced, which [`Endpoints::lap_budget`] keeps to one block.
impl Cushioned {
    /// This callback slot's frame, or silence with its reason counted:
    /// before priming the ring is still filling and nothing is owed; after
    /// priming an empty ring means the chain fell out of the cushion, and
    /// that is a dropout by name.
    fn pop(&mut self) -> Option<StereoFrame> {
        if !self.primed {
            if self.drain.slots() < self.cushion {
                return None;
            }
            // The queue has reached its depth — and the chain may be well
            // past it, having run ahead while the ring filled or through a
            // stall this drain never saw. Playing from the head of that
            // surplus would begin the session at the latency the cushion
            // exists to prevent, so the stale head goes first and the first
            // frame the listener hears is the freshest of what has arrived.
            self.trim_surplus();
            self.primed = true;
        }
        match self.drain.pop() {
            Ok(frame) => Some(frame),
            Err(_) => {
                self.counters.dropouts.fetch_add(1, Ordering::Relaxed);
                self.dry = true;
                None
            }
        }
    }
    /// Discard the frames standing above the cushion, oldest first, and
    /// count what went: the latency the dial does not show, ended in this
    /// callback rather than ridden out at the listener's expense. Returns
    /// the frames discarded, which is zero on every healthy callback — the
    /// two `slots` reads are the whole cost of asking.
    fn trim_surplus(&mut self) -> u64 {
        let fill = self.drain.slots();
        if fill <= self.cushion {
            return 0;
        }
        let mut dropped = 0u64;
        for _ in 0..fill - self.cushion {
            if self.drain.pop().is_err() {
                break;
            }
            dropped += 1;
        }
        if dropped > 0 {
            self.counters.surplus.fetch_add(dropped, Ordering::Relaxed);
            self.counters.resyncs.fetch_add(1, Ordering::Relaxed);
        }
        dropped
    }
    /// Once the block has been written: the fill the ledger's ring row
    /// reads, against the cushion the operator chose, and — if any slot
    /// of the block went out silent — the one xrun the block owes. The
    /// fill is reported as it arrived, before the surplus is steered away,
    /// so the row can show a ring standing at three times the cushion
    /// rather than the tidy depth left behind the trim.
    fn report(&mut self) {
        if std::mem::take(&mut self.dry) {
            self.counters.xruns.fetch_add(1, Ordering::Relaxed);
        }
        self.counters
            .note_output_fill(self.drain.slots(), self.cushion);
        self.trim_surplus();
    }
}
/// Whether a settings' device can carry the fixed cushion: the single-clock
/// promise [`graph_eligible`] already tests, narrowed to the ASIO transport,
/// which is the one this drain was written for. JACK is born on one clock
/// too, and could grow the same road; it has not.
pub fn cushion_eligible<P: Preferences>(settings: &Settings<P>) -> bool {
    settings.backend.as_deref() == Some("asio") && graph_eligible(settings)
}
/// Open the single-clock ASIO road with a fixed cushion: the chain on the
/// application's worker thread, the callback a pure pump, and exactly
/// `blocks` device blocks — at least one, at most
/// [`crate::settings::CUSHION_MAX_BLOCKS`] — standing in the output ring as
/// the chosen, deterministic latency. The answer is [`Endpoints`], which is
/// what [`spawn_dsp`] drives on any worker road; the freshness policy
/// allows the input ring exactly the same depth and spills only what
/// overflows it, so the machine is never more than twice the chosen latency
/// late — and each half of that stands in a ring the ledger reads.
pub fn open_cushioned<P: Preferences>(
    settings: &Settings<P>,
    blocks: u32,
) -> Result<(DeviceStreams, Endpoints), String> {
    if !cushion_eligible(settings) {
        return Err(
            "The fixed cushion needs one ASIO device at one rate and one block for both directions"
                .into(),
        );
    }
    if !(1..=crate::settings::CUSHION_MAX_BLOCKS).contains(&blocks) {
        return Err(format!(
            "The output cushion must be between 1 and {} device blocks",
            crate::settings::CUSHION_MAX_BLOCKS
        ));
    }
    open_cushioned_end(settings, blocks)
}
/// The cushion the settings ask for as a road, if they ask for one at all:
/// more than one block standing, on a device that can carry it. `None`
/// covers both meanings of absence — a `1` is the driver's callback as it
/// has always been, and a cushion named against two clocks is a number
/// with no meaning, so the elastic roads decide those between themselves.
pub fn cushion_requested<P: Preferences>(settings: &Settings<P>) -> Option<u32> {
    settings
        .output_cushion
        .filter(|blocks| *blocks > 1)
        .filter(|_| cushion_eligible(settings))
}
#[cfg(all(windows, feature = "asio-host"))]
fn open_cushioned_end<P: Preferences>(
    settings: &Settings<P>,
    blocks: u32,
) -> Result<(DeviceStreams, Endpoints), String> {
    match open_asio(settings, AsioBody::Cushioned { blocks })? {
        (streams, OpenEnd::Rings(endpoints)) => Ok((streams, endpoints)),
        _ => unreachable!("the cushion always answers rings"),
    }
}
#[cfg(not(all(windows, feature = "asio-host")))]
fn open_cushioned_end<P: Preferences>(
    _settings: &Settings<P>,
    _blocks: u32,
) -> Result<(DeviceStreams, Endpoints), String> {
    // A build without the ASIO host has no fixed drain to hand a driver,
    // and says so rather than quietly opening a road the settings did not
    // ask for.
    Err(
        "The fixed cushion is the Windows ASIO transport's road: no other backend builds one"
            .into(),
    )
}
/// Ask the calling thread for real-time audio priority, where the OS can
/// be asked. The worker DSP thread does this once, at thread top: it is
/// the chain's one defence against the UI, the browser and whatever else
/// wakes on the box — the graphed road inherits the driver thread's own
/// standing, but a worker that never asks runs at the same rank as the
/// file indexer. Answers whether the ask succeeded; a transport that
/// could not get priority still runs, at whatever rank it had.
pub fn raise_thread_priority() -> bool {
    #[cfg(windows)]
    {
        use windows::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL,
        };
        // The one FFI the audio thread is allowed to make about itself,
        // on a handle that cannot be invalid, before any audio flows.
        // SAFETY: `GetCurrentThread` answers a pseudo-handle that always
        // refers to this thread, and `SetThreadPriority` on it takes no
        // ownership and touches no other object; the return is the answer,
        // not a resource to close.
        #[allow(unsafe_code)] // SAFETY: stated at the call.
        {
            unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL) }.is_ok()
        }
    }
    #[cfg(not(windows))]
    {
        false
    }
}
/// The application-side end of an open transport: the rings for a worker,
/// or the slot a chain gets installed into. Which one a backend hands back
/// is decided once, by whether the caller came through [`open`] or
/// [`open_graphed`].
enum OpenEnd {
    Rings(Endpoints),
    Graph(GraphHandle),
}
/// The two rings and the converter between them, sized from the same numbers
/// every backend must answer: the two rates, the two quanta, and the
/// application's input-latency target. Backend owners hand these to their
/// callbacks; the application owns the other ends through `Endpoints`, or
/// the chain's slot through [`GraphHandle`].
pub(super) struct Rings {
    pub capture: rtrb::Producer<[f32; 2]>,
    pub input: rtrb::Consumer<[f32; 2]>,
    pub output: rtrb::Producer<StereoFrame>,
    pub monitor: Monitor<StereoFrame>,
    /// Backlog beyond which the worker skips input rather than replay it:
    /// the monitor's standing cushion plus two device callbacks of slack,
    /// so ordinary arrival jitter never trips it but anything a live player
    /// would feel as lag does.
    pub stale_limit: usize,
    /// How much of a skipped backlog survives: the freshest cushion, which
    /// is exactly the latency the settings page declared acceptable.
    pub stale_keep: usize,
}
pub(super) fn rings(
    input_rate: f64,
    output_rate: f64,
    input_frames: u32,
    output_frames: u32,
    input_latency: Option<f32>,
) -> Result<Rings, String> {
    let (input_frames, output_frames) = (input_frames as usize, output_frames as usize);
    if !(1..=65536).contains(&input_frames) || !(1..=65536).contains(&output_frames) {
        return Err("Buffer sizes must be between 1 and 65536 frames".into());
    }
    let tolerance =
        input_frames.max((output_frames as f64 * input_rate / output_rate).ceil() as usize);
    let target = tolerance
        + (input_latency
            .unwrap_or(crate::settings::OUR_INPUT_LATENCY_DEFAULT)
            .clamp(0.001, 0.5) as f64
            * input_rate) as usize;
    let capacity = (target * 8)
        .max(input_rate as usize / 2)
        .next_power_of_two();
    if capacity > 4 * 1024 * 1024 {
        return Err("Audio transport buffer budget exceeded".into());
    }
    let (capture, input) = rtrb::RingBuffer::new(capacity);
    let (output, drain) = rtrb::RingBuffer::new(capacity);
    let monitor = Monitor::new(drain, input_rate, output_rate, target, tolerance);
    Ok(Rings {
        capture,
        input,
        output,
        monitor,
        stale_limit: target + 2 * tolerance,
        stale_keep: target,
    })
}
/// The two rings of the fixed cushion, sized by the number the operator
/// counted — device blocks standing in the output ring — rather than by
/// the elastic road's seconds. No [`crate::resample::Monitor`] is built:
/// one clock has nothing to reconcile, and a converter that drifted here
/// would be inventing latency the settings dial never promised.
///
/// The capacity is not arbitrary. The worker pushes what it pulls, a block
/// at a time; after a stall, [`Endpoints::trim_stale`] hands it at most a
/// `stale_limit` backlog to work through at one block a lap, and the device
/// has taken at most a callback out of the standing fill since — so the
/// output ring can stand no higher than the cushion it holds plus that
/// allowance of catch-up. Twice the cushion plus eight quanta covers that
/// worst case with room to spare — which is what makes an output ring on
/// this road *never* fill, and what lets the worker loops' silent
/// `let _ = push` stay silent forever. The drain's own ceiling
/// ([`Cushioned::trim_surplus`]) keeps the standing fill at the cushion,
/// but it is not what the sizing leans on: a bound the callback enforces
/// after the fact cannot be trusted to be the reason a push fits.
#[cfg(all(windows, feature = "asio-host"))]
pub(super) struct FixedRings {
    pub capture: rtrb::Producer<[f32; 2]>,
    pub input: rtrb::Consumer<[f32; 2]>,
    pub output: rtrb::Producer<StereoFrame>,
    pub drain: rtrb::Consumer<StereoFrame>,
    /// Frames the drain will not read before, and will not stand above: the
    /// chosen cushion, in the device block it was counted out in, and the
    /// fill's denominator in the ledger's ring row forever after.
    pub cushion: Cushion,
    pub stale_limit: usize,
    pub stale_keep: usize,
}
#[cfg(all(windows, feature = "asio-host"))]
pub(super) fn fixed_rings(
    input_frames: u32,
    output_frames: u32,
    blocks: u32,
) -> Result<FixedRings, String> {
    let (input_frames, output_frames) = (input_frames as usize, output_frames as usize);
    if !(1..=65536).contains(&input_frames) || !(1..=65536).contains(&output_frames) {
        return Err("Buffer sizes must be between 1 and 65536 frames".into());
    }
    // One callback of either direction is the smallest piece of work there
    // is, so it is the floor of the queue counted above it: a cushion of one
    // block is the driver's own callback under another name, and a lap bound
    // below a block would be a bound to do nothing.
    let block = input_frames.max(output_frames);
    let cushion = Cushion {
        frames: blocks as usize * output_frames,
        block,
    };
    // The quantum the ring's *capacity* is measured against: a callback of
    // either direction, and one worker block. The transport does not know
    // its application's loop — this file's own `PULL_SPAN` is the widest
    // block any of them pushes in one lap (the rack's is a quarter of
    // it), and the eightfold margin is not spent on guessing smaller.
    let quantum = block.max(PULL_SPAN);
    // The input allowance, symmetric with the output cushion it equals: the
    // capture ring may stand this deep, because audio inside the allowance is
    // slack the chain will still hear — late, and shown as late by the dial's
    // backlog row — and a sagging chain whose sag stays inside it spills
    // nothing at all. What stands above the allowance is the lie this road
    // refuses: audio that would enter the chain later than the latency the
    // operator counted out, spilled oldest-first and counted as `spill`.
    // Keeping the allowance instead of dropping the whole backlog pins the
    // splice at a fixed distance behind the live edge — one hole boundary
    // that never moves, where a drop-to-zero splices wherever the stall
    // happened to be noticed — and spends one small hole per overflow rather
    // than one deep one per stall.
    let stale_limit = cushion.frames;
    let stale_keep = cushion.frames;
    let capacity = (2 * cushion.frames + 8 * quantum)
        .next_power_of_two()
        .max(2 * quantum);
    if capacity > 4 * 1024 * 1024 {
        return Err("Audio transport buffer budget exceeded".into());
    }
    let (capture, input) = rtrb::RingBuffer::new(capacity);
    let (output, drain) = rtrb::RingBuffer::new(capacity);
    Ok(FixedRings {
        capture,
        input,
        output,
        drain,
        cushion,
        stale_limit,
        stale_keep,
    })
}
/// The device ends of the two rings, filled from the driver's own thread.
///
/// cpal gave each direction its own callback, its own sample type and its own
/// conversion; [`crate::asio_io`] converts the driver's bytes once, on the way
/// in and on the way out, and hands both directions as interleaved `f32`. So
/// this is the whole bridge, for both directions at once — which is also the
/// whole reason it can be one object: ASIO runs the input and the output off one
/// clock, in one callback, and the two `cpal::Stream`s it replaces were two
/// clocks pretending to be one.
#[cfg(all(windows, feature = "asio-host"))]
struct Driver {
    capture: rtrb::Producer<[f32; 2]>,
    /// The capture ring's capacity, taken as this fresh ring's whole
    /// writable headroom — nothing has been pushed or read at open, so
    /// one `slots()` read here is the denominator of every backlog
    /// reading after it: `capacity − headroom` is exactly what the
    /// consuming end will find readable.
    capture_capacity: usize,
    body: Body,
    route: OutputChannels,
    counters: Arc<Counters>,
    /// The backlog this transport spills past, in frames: the same number
    /// [`Endpoints::trim_stale`] honours from the consuming end of the same
    /// ring, published from this end so a lagging chain's latency shows on
    /// the dial while the chain itself is the thing not moving.
    allowance: usize,
    /// The same bell the application's end carries: rung at the end of
    /// each leg, after that leg's facts are in the rings and the
    /// counters, so a woken worker never wakes to a state the callback
    /// had not finished publishing. Roads without a worker (the graphed
    /// chain) leave it unregistered, and ringing it is one fence and one
    /// unanswered `try_lock`.
    wake: Arc<Wake>,
    /// The settings page's 1-based input channel, minus one: the index into each
    /// frame of the block, which carries `inputs` channels.
    selected: usize,
    inputs: usize,
    outputs: usize,
}

#[cfg(all(windows, feature = "asio-host"))]
impl crate::asio_io::Pump for Driver {
    fn input(&mut self, interleaved: &[f32]) {
        for frame in interleaved.chunks_exact(self.inputs) {
            let sample = frame[self.selected];
            if self.capture.push([sample, sample]).is_err() {
                self.counters.overflows.fetch_add(1, Ordering::Relaxed);
            }
        }
        // The backlog the chain has not reached, from the producing end —
        // the ring's capacity minus its current writable headroom is
        // exactly the readable count, one atomic load and a subtraction.
        // The worker road's freshness policy trims this same queue and
        // counts what spills; this says how deep it stands, which is the
        // other half of the latency promise and the half a stalled worker
        // cannot report about itself.
        let backlog = self.capture_capacity - self.capture.slots();
        self.counters.note_input_fill(backlog, self.allowance);
        self.counters.input.fetch_add(1, Ordering::Release);
        // The block is readable — the ring published it before this line
        // was reached — so ring, and the worker that was sleeping on it
        // wakes now rather than at its next polling date. Earliest time
        // anyone could have learned of this block is the push itself;
        // the bell is the next statement.
        self.wake.signal();
    }

    fn output(&mut self, interleaved: &mut [f32]) {
        match &mut self.body {
            Body::Monitor(monitor) => {
                monitor.begin_block();
                for frame in interleaved.chunks_exact_mut(self.outputs) {
                    let [l, r] = monitor.next_sample().0;
                    match self.route {
                        // A channel this route does not name keeps the zero the
                        // transport put there before asking: zero is silence in every
                        // format it writes. cpal filled its whole buffer with
                        // `T::EQUILIBRIUM` for the same reason
                        // (`cpal-0.18.2/src/host/asio/stream.rs:648`).
                        OutputChannels::Mono(channel) => {
                            frame[channel as usize - 1] = (l + r) * 0.5
                        }
                        OutputChannels::Stereo([a, b]) => {
                            frame[a as usize - 1] = l;
                            frame[b as usize - 1] = r;
                        }
                    }
                }
                self.counters.note_dry_frames(monitor.take_starved());
                self.counters
                    .note_output_fill(monitor.fill(), monitor.cushion());
            }
            // The graphed chain on the driver's own thread: this call and
            // `input` above are the same `bufferSwitch`, so a block pushed in
            // one is waiting in the ring when the other asks for it. The
            // whole journey of the worker path's rings, measured in
            // nanoseconds, and the deadline is the driver's own.
            //
            // `chunks_mut`, not `chunks_exact_mut`, and this is the difference
            // between a chain and a silence: a driver's block is one callback
            // — every buffer size the settings name is shorter than a span —
            // and an exact split answers a block shorter than its span with
            // no chunks at all. cpal's callback splits the same way for the
            // same reason.
            Body::Graphed(pull) => {
                for block in interleaved.chunks_mut(self.outputs * PULL_SPAN) {
                    let frames = block.len() / self.outputs;
                    pull.process(frames);
                    let (out_left, out_right) = pull.output();
                    for (index, frame) in block.chunks_exact_mut(self.outputs).enumerate() {
                        let [l, r] = [out_left[index], out_right[index]];
                        match self.route {
                            OutputChannels::Mono(channel) => {
                                frame[channel as usize - 1] = (l + r) * 0.5
                            }
                            OutputChannels::Stereo([a, b]) => {
                                frame[a as usize - 1] = l;
                                frame[b as usize - 1] = r;
                            }
                        }
                    }
                }
            }
            // The fixed cushion's plain drain. The chain lives on a worker
            // of the application's own, so this callback — the same
            // `bufferSwitch` that pushed the input — only reads what is
            // standing: silence before the ring has filled to the chosen
            // depth, the standing queue's next frame after that, and only
            // when the whole cushion is gone does this owe the driver a
            // zero and the ledger a dropout.
            Body::Cushioned(cushioned) => {
                for frame in interleaved.chunks_exact_mut(self.outputs) {
                    if let Some(StereoFrame([l, r])) = cushioned.pop() {
                        match self.route {
                            OutputChannels::Mono(channel) => {
                                frame[channel as usize - 1] = (l + r) * 0.5
                            }
                            OutputChannels::Stereo([a, b]) => {
                                frame[a as usize - 1] = l;
                                frame[b as usize - 1] = r;
                            }
                        }
                    }
                }
                cushioned.report();
            }
        }
        self.counters.output.fetch_add(1, Ordering::Release);
        // The drain's facts — the fill it reported, the surplus it
        // trimmed, the silence it spent — are published, so a worker
        // waiting on `overfed` wakes on the first state in which the
        // wait may be over. This `bufferSwitch` already rang once from
        // `input`; two bells that coalesce into one permit cost the
        // sleeping worker one wake and the running one nothing, and the
        // second is the one that speaks for the output side.
        self.wake.signal();
    }
}

/// Open the one ASIO driver both directions name, on the settings page's rate
/// and period.
///
/// Nothing here is chosen. [`crate::asio_io::open`] takes the rate and the buffer
/// it is handed or refuses in words, so what is left is the two translations the
/// settings page's choices need — a 1-based input channel into a count of channels
/// to open, a 1-based output route into a count — and the rings, sized from the
/// same four numbers before the driver starts because the pump carries them in.
#[cfg(all(windows, feature = "asio-host"))]
/// Which loop an ASIO open puts between the driver's callback and the
/// application: the elastic rings' monitor drain (the worker road as it
/// has always been), a graphed chain run in the callback itself, or the
/// fixed cushion's plain drain with the chain on a thread of the
/// application's own.
enum AsioBody {
    Rings,
    Graphed,
    Cushioned { blocks: u32 },
}
#[cfg(all(windows, feature = "asio-host"))]
fn open_asio<P: Preferences>(
    settings: &Settings<P>,
    road: AsioBody,
) -> Result<(DeviceStreams, OpenEnd), String> {
    let input_name = settings
        .input_device
        .as_deref()
        .ok_or("Select an input device")?;
    let output_name = settings
        .output_device
        .as_deref()
        .ok_or("Select an output device")?;
    let selected = settings
        .input_channel
        .ok_or("Select an input channel")?
        .checked_sub(1)
        .ok_or("Input channels start at 1")?;
    let route = settings.output_channels.ok_or("Select output channels")?;
    let wanted = crate::asio_io::Wanted {
        input: input_name,
        output: output_name,
        input_rate: settings.sample_rate.ok_or("Missing sample rate")? as u32,
        output_rate: settings
            .output_sample_rate
            .ok_or("Missing output sample rate")? as u32,
        input_frames: settings.period_size.ok_or("Missing buffer size")?,
        output_frames: settings
            .output_period_size
            .ok_or("Select output buffer size")?,
        inputs: selected + 1,
        outputs: route.required_channels(),
        // The settings page's second output pair, if it picked one: the transport
        // opens those channels too and hands the same block to them, so nothing
        // here — not the route, not the pump's block — gets wider. The driver named
        // with it, if any, carries that copy on an interface of its own.
        second_output: settings.asio_second_output,
        second_device: settings.asio_second_device.as_deref(),
    };
    // `fits` is not redundant here even though `outputs` was derived from the
    // route: a hand-edited settings file can name channel 0, or the same channel
    // twice, and `required_channels` of `[0, 0]` is `0` — which would open a
    // driver with no outputs and then index `frame[0 - 1]`.
    if !route.fits(wanted.outputs) {
        return Err("Output route is outside the device layout".into());
    }
    let counters = Arc::new(Counters::default());
    // The pump has to know the shape of the block it will be handed, and `wanted`
    // is taken by `open` — so the two counts it implies are read out first.
    let (inputs, outputs) = (wanted.inputs as usize, wanted.outputs as usize);
    // One driver carries both directions on one clock, so this is the one
    // backend where the graphed promise is literally the hardware's: the
    // input leg and the chain run back to back inside a single
    // `bufferSwitch`, on the driver's thread, at the driver's priority.
    // The cushion takes the same driver and hands the chain to a thread of
    // the application's — the rings built below are that road's whole
    // distance between the two, and the only elastic in it is the one the
    // operator counted out in blocks.
    // The fourth member is each road's input allowance: the freshness
    // policy's own ceiling, handed to the capture side too so the dial can
    // show a backlog as a share of the depth that spills it.
    let wake = Wake::new();
    let (capture_queue, body, end, allowance) = match road {
        AsioBody::Graphed => {
            // The monitor drain is built and let go: what a graphed chain
            // needs of the rings is the capture handoff and the freshness
            // policy, not the converter.
            let Rings {
                capture: capture_queue,
                input: input_queue,
                output: _output_queue,
                monitor: _monitor,
                stale_limit,
                stale_keep,
            } = rings(
                wanted.input_rate as f64,
                wanted.output_rate as f64,
                wanted.input_frames,
                wanted.output_frames,
                settings.input_latency,
            )?;
            let (slot, finished, panicked, handle) = GraphHandle::new();
            (
                capture_queue,
                Body::Graphed(Box::new(Pull::new(
                    input_queue,
                    slot,
                    finished,
                    panicked,
                    counters.clone(),
                    stale_limit,
                    stale_keep,
                ))),
                OpenEnd::Graph(handle),
                stale_limit,
            )
        }
        AsioBody::Rings => {
            let Rings {
                capture: capture_queue,
                input: input_queue,
                output: output_queue,
                monitor,
                stale_limit,
                stale_keep,
            } = rings(
                wanted.input_rate as f64,
                wanted.output_rate as f64,
                wanted.input_frames,
                wanted.output_frames,
                settings.input_latency,
            )?;
            (
                capture_queue,
                Body::Monitor(Box::new(monitor)),
                OpenEnd::Rings(Endpoints {
                    input: input_queue,
                    output: output_queue,
                    counters: counters.clone(),
                    wake: wake.clone(),
                    stale_limit,
                    stale_keep,
                    // The elastic road: its standing fill is the answer to
                    // two clocks, not a queue chosen in device blocks, so it
                    // sets no bound on a lap and reports no surplus.
                    cushion: None,
                }),
                stale_limit,
            )
        }
        AsioBody::Cushioned { blocks } => {
            let FixedRings {
                capture: capture_queue,
                input: input_queue,
                output: output_queue,
                drain,
                cushion,
                stale_limit,
                stale_keep,
            } = fixed_rings(wanted.input_frames, wanted.output_frames, blocks)?;
            (
                capture_queue,
                Body::Cushioned(Cushioned {
                    drain,
                    counters: counters.clone(),
                    cushion: cushion.frames,
                    primed: false,
                    dry: false,
                }),
                OpenEnd::Rings(Endpoints {
                    input: input_queue,
                    output: output_queue,
                    counters: counters.clone(),
                    wake: wake.clone(),
                    stale_limit,
                    stale_keep,
                    cushion: Some(cushion),
                }),
                stale_limit,
            )
        }
    };
    let stream = crate::asio_io::open(
        wanted,
        Driver {
            // Read before `capture_queue` moves: a fresh ring's writable
            // headroom is its capacity.
            capture_capacity: capture_queue.slots(),
            capture: capture_queue,
            body,
            route,
            counters: counters.clone(),
            allowance,
            wake,
            selected: selected as usize,
            inputs,
            outputs,
        },
    )
    .map_err(|error| format!("Attempt to open ASIO driver '{input_name}' failed: {error}"))?;
    Ok((
        DeviceStreams {
            streams: Streams::Asio(stream),
            // The ASIO transport reports on its own channel, held by
            // `crate::asio_io::Transport`. This end is left with no sender, the
            // same way the JACK transport leaves it
            // (`audio_io/jack_io.rs:218`), so `failure` answers `None` from here
            // for as long as the stream lives.
            errors: bounded(16).1,
            counters,
        },
        end,
    ))
}

/// Call off the UI thread. Settings must already be resolved against a snapshot.
/// Capture selects a physical input channel and duplicates it into the rack's
/// stereo input. The graph's stereo output is routed without mono downmixing
/// unless an explicit mono destination is selected.
///
/// The fixed cushion asks for this door too — a settings' own choice of a
/// standing queue outranks the elastic road, so the worker hosts need not
/// know the cushion exists to honour it.
pub fn open<P: Preferences>(settings: &Settings<P>) -> Result<(DeviceStreams, Endpoints), String> {
    if let Some(blocks) = cushion_requested(settings) {
        return open_cushioned(settings, blocks);
    }
    match open_end(settings, false)? {
        (streams, OpenEnd::Rings(endpoints)) => Ok((streams, endpoints)),
        // Unreachable by construction: only `graphed` answers a graph, and
        // this call says `false`.
        _ => unreachable!("a worker open cannot answer a chain slot"),
    }
}
/// Open the transport so the chain runs inside the device callback rather
/// than on a worker between two rings — the settings' own promise of one
/// clock, taken at its word. The transport starts empty: silence out, until
/// [`GraphHandle::install`] puts a chain on it, which is also how a chain is
/// swapped (reclaim, install) without the driver ever stopping. The
/// capture-side ring stays — it is the handoff from the input leg, not an
/// elastic store — and with it the freshness policy and the whole ledger;
/// what is gone is the worker, its poll, and the resampler that reconciled
/// two clocks that were never really two.
///
/// Refuses the split-clock settings this mode cannot honour; the caller
/// falls back to [`open`] and its worker for those.
pub fn open_graphed<P: Preferences>(
    settings: &Settings<P>,
) -> Result<(DeviceStreams, GraphHandle), String> {
    if !graph_eligible(settings) {
        return Err(
            "Graphed transport needs one device at one rate and block for both directions".into(),
        );
    }
    match open_end(settings, true)? {
        (streams, OpenEnd::Graph(handle)) => Ok((streams, handle)),
        _ => unreachable!("a graphed open cannot answer rings"),
    }
}
/// Whether a chain could run inside this settings' device callback: one
/// clock has to carry both directions, and only two arrangements can say
/// so. A JACK client is born on the server's single clock whatever its
/// ports are named; every other backend has to name the same device both
/// ways, at one rate and one block — the pairs a settings page keeps
/// matched when the names agree ([`crate::settings::buffers_must_match`]),
/// stated here as the transport's own precondition rather than the page's
/// habit. The rule is deliberately one that never infers: differently
/// named entries over one hardware clock — a laptop's mic and speakers —
/// stay on the worker road. Widening it from the macOS HAL's own clock-
/// domain knowledge is analysed, unimplemented, in
/// `docs/macos-single-clock-pairing.md`.
pub fn graph_eligible<P: Preferences>(settings: &Settings<P>) -> bool {
    match settings.backend.as_deref() {
        Some("jack") => cfg!(target_os = "linux"),
        Some("dummy") => false,
        _ => {
            let one_device = settings.input_device.as_deref().is_some_and(|input| {
                !input.is_empty() && settings.output_device.as_deref() == Some(input)
            });
            one_device
                && settings.sample_rate.is_some()
                && settings.sample_rate == settings.output_sample_rate
                && settings.period_size.is_some()
                && settings.period_size == settings.output_period_size
        }
    }
}
fn open_end<P: Preferences>(
    settings: &Settings<P>,
    graphed: bool,
) -> Result<(DeviceStreams, OpenEnd), String> {
    let backend = settings
        .backend
        .as_deref()
        .ok_or("Select an audio backend")?;
    if backend == "jack" {
        #[cfg(target_os = "linux")]
        return jack_io::open(settings, graphed);
        #[cfg(not(target_os = "linux"))]
        return Err("JACK is offered by the Linux settings page only".into());
    }
    if backend == "dummy" {
        return Err("The dummy backend opens no devices; leave audio off instead".into());
    }
    if backend == "asio" {
        // One driver, both directions, no cpal in the path: see `open_asio`.
        #[cfg(all(windows, feature = "asio-host"))]
        return open_asio(
            settings,
            if graphed {
                AsioBody::Graphed
            } else {
                AsioBody::Rings
            },
        );
        #[cfg(not(all(windows, feature = "asio-host")))]
        return Err("ASIO is offered by the Windows standalone build only".into());
    }
    #[cfg(not(windows))]
    return open_cpal(settings, graphed);
    // And there is no third transport to fall back on. This crate declares no
    // cpal on Windows (`Cargo.toml`), so a key that is neither
    // `asio` nor `dummy` names a host this binary does not contain — a settings
    // file from another platform, or one edited by hand — rather than a device
    // this process could go and look for.
    #[cfg(windows)]
    return Err(format!(
        "Audio backend '{backend}' is not built into a Windows host: this platform speaks ASIO or nothing"
    ));
}

/// The two streams of the platform that has cpal: one device per direction, each
/// with its own clock, its own sample format and its own error callback, with
/// [`crate::resample::Monitor`] between them.
#[cfg(not(windows))]
fn open_cpal<P: Preferences>(
    settings: &Settings<P>,
    graphed: bool,
) -> Result<(DeviceStreams, OpenEnd), String> {
    let backend = settings
        .backend
        .as_deref()
        .ok_or("Select an audio backend")?;
    let host = crate::devices::open_host(backend).ok_or("Audio backend is unavailable")?;
    let input_name = settings
        .input_device
        .as_deref()
        .ok_or("Select an input device")?;
    let output_name = settings
        .output_device
        .as_deref()
        .ok_or("Select an output device")?;
    let input = device(&host, input_name, true)?;
    let output = device(&host, output_name, false)?;
    let (input_config, input_format) = config(&input, true, settings)
        .map_err(|error| format!("Attempt to open input device '{input_name}' failed: {error}"))?;
    let (output_config, output_format) = config(&output, false, settings).map_err(|error| {
        format!("Attempt to open output device '{output_name}' failed: {error}")
    })?;
    let selected = settings
        .input_channel
        .ok_or("Select an input channel")?
        .checked_sub(1)
        .ok_or("Input channels start at 1")? as usize;
    if selected >= input_config.channels as usize {
        return Err("Input channel is outside the device layout".into());
    }
    let route = settings.output_channels.ok_or("Select output channels")?;
    if !route.fits(output_config.channels as u32) {
        return Err("Output route is outside the device layout".into());
    }
    let input_frames = settings.period_size.ok_or("Select input buffer size")?;
    let output_frames = settings
        .output_period_size
        .ok_or("Select output buffer size")?;
    let Rings {
        capture: capture_queue,
        input: input_queue,
        output: output_queue,
        monitor,
        stale_limit,
        stale_keep,
    } = rings(
        input_config.sample_rate as f64,
        output_config.sample_rate as f64,
        input_frames,
        output_frames,
        settings.input_latency,
    )?;
    let counter = Arc::new(Counters::default());
    let (sender, receiver) = bounded(16);
    // The graphed chain lives in the output callback's body; the worker
    // path's monitor does the same. On one device at one rate and block the
    // two `cpal::Stream`s share the device's IO thread and its clock, so
    // the ring the input callback feeds is a handoff of one block, not a
    // store — the `Monitor` that reconciled two clocks stays in the other
    // branch, for the settings that really do run two.
    let (body, end) = if graphed {
        let (slot, finished, panicked, handle) = GraphHandle::new();
        (
            Body::Graphed(Box::new(Pull::new(
                input_queue,
                slot,
                finished,
                panicked,
                counter.clone(),
                stale_limit,
                stale_keep,
            ))),
            OpenEnd::Graph(handle),
        )
    } else {
        (
            Body::Monitor(Box::new(monitor)),
            OpenEnd::Rings(Endpoints {
                input: input_queue,
                output: output_queue,
                counters: counter.clone(),
                // A cpal callback ring that does not ring: this road's
                // worker keeps the backstop as its whole sleep, which is
                // the pace it had before the bell existed.
                wake: Wake::new(),
                stale_limit,
                stale_keep,
                // Two clocks under cpal: no fixed cushion to bound a lap by.
                cushion: None,
            }),
        )
    };
    macro_rules! output_stream {
        ($t:ty) => {
            playback::<$t>(
                &output,
                &output_config,
                body,
                route,
                counter.clone(),
                sender.clone(),
                output_name.into(),
            )
        };
    }
    let output_stream = match output_format {
        SampleFormat::F32 => output_stream!(f32),
        SampleFormat::F64 => output_stream!(f64),
        SampleFormat::I8 => output_stream!(i8),
        SampleFormat::I16 => output_stream!(i16),
        SampleFormat::I32 => output_stream!(i32),
        SampleFormat::I64 => output_stream!(i64),
        SampleFormat::U8 => output_stream!(u8),
        SampleFormat::U16 => output_stream!(u16),
        SampleFormat::U32 => output_stream!(u32),
        SampleFormat::U64 => output_stream!(u64),
        _ => return Err("Unsupported output sample format".into()),
    }
    .map_err(|error| format!("Attempt to open output device '{output_name}' failed: {error}"))?;
    macro_rules! input_stream {
        ($t:ty) => {
            capture::<$t>(
                &input,
                &input_config,
                selected,
                capture_queue,
                counter.clone(),
                sender.clone(),
                input_name.into(),
            )
        };
    }
    let input_stream = match input_format {
        SampleFormat::F32 => input_stream!(f32),
        SampleFormat::F64 => input_stream!(f64),
        SampleFormat::I8 => input_stream!(i8),
        SampleFormat::I16 => input_stream!(i16),
        SampleFormat::I32 => input_stream!(i32),
        SampleFormat::I64 => input_stream!(i64),
        SampleFormat::U8 => input_stream!(u8),
        SampleFormat::U16 => input_stream!(u16),
        SampleFormat::U32 => input_stream!(u32),
        SampleFormat::U64 => input_stream!(u64),
        _ => return Err("Unsupported input sample format".into()),
    }
    .map_err(|error| format!("Attempt to open input device '{input_name}' failed: {error}"))?;
    output_stream.play().map_err(|error| {
        format!("Attempt to start output device '{output_name}' failed: {error}")
    })?;
    input_stream
        .play()
        .map_err(|error| format!("Attempt to start input device '{input_name}' failed: {error}"))?;
    Ok((
        DeviceStreams {
            streams: Streams::Cpal {
                _input: input_stream,
                _output: output_stream,
            },
            errors: receiver,
            counters: counter,
        },
        end,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn endpoints(limit: usize, keep: usize) -> (Endpoints, rtrb::Producer<[f32; 2]>) {
        let (mut capture, input) = rtrb::RingBuffer::new(8192);
        for frame in 0..500 {
            capture.push([frame as f32, 0.0]).unwrap();
        }
        (
            Endpoints {
                input,
                output: rtrb::RingBuffer::new(8192).0,
                counters: Arc::new(Counters::default()),
                wake: Wake::new(),
                stale_limit: limit,
                stale_keep: keep,
                cushion: None,
            },
            capture,
        )
    }
    /// The ledger's own eyes on the output ring: the fill the device last
    /// found, the lowest of the current window, and the cushion they are
    /// read against. A watch nobody has written to says so with a zero
    /// cushion, which is a reader's cue to say nothing rather than quote a
    /// ratio off a denominator that never existed.
    #[test]
    fn the_ring_watch_keeps_the_lowest_fill_of_its_window() {
        let counters = Counters::default();
        assert_eq!(counters.out_cushion.load(Ordering::Relaxed), 0);
        counters.output.store(10, Ordering::Relaxed);
        counters.note_output_fill(200, 256);
        assert_eq!(counters.out_cushion.load(Ordering::Relaxed), 256);
        assert_eq!(counters.out_fill.load(Ordering::Relaxed), 200);
        assert_eq!(counters.out_worst.load(Ordering::Relaxed), 200);
        // A sag inside the window is the window's news: the current fill
        // moves on, the low stays where the ring actually came closest to
        // silence.
        counters.output.store(11, Ordering::Relaxed);
        counters.note_output_fill(120, 256);
        assert_eq!(counters.out_worst.load(Ordering::Relaxed), 120);
        counters.output.store(12, Ordering::Relaxed);
        counters.note_output_fill(240, 256);
        assert_eq!(counters.out_fill.load(Ordering::Relaxed), 240);
        assert_eq!(
            counters.out_worst.load(Ordering::Relaxed),
            120,
            "a recovered fill does not forgive the window it sagged in"
        );
        // The window ages on transport, not on the wall: once it has held
        // its callbacks, the block that proves it ages the fill back into
        // the lead, so a healed drain stops being quoted.
        counters.output.store(12 + 256, Ordering::Relaxed);
        counters.note_output_fill(240, 256);
        assert_eq!(
            counters.out_worst.load(Ordering::Relaxed),
            240,
            "the aged window belongs to the callback that reopened it"
        );
        // And the cushion is said once: a later callback with a different
        // idea of it does not move the denominator under the readings.
        counters.note_output_fill(240, 512);
        assert_eq!(counters.out_cushion.load(Ordering::Relaxed), 256);
    }
    /// The fixed cushion's pre-roll is silence without blame: the chain
    /// runs ahead of the driver while the standing queue fills, and the
    /// dropout counting begins only once that queue exists and owes the
    /// device a frame every callback. The fill is reported against the
    /// cushion the operator counted, which is the denominator the ledger
    /// ring row divides by — so a marathon that spends half the standing
    /// queue reads as half, whatever the block sizes are.
    #[test]
    fn the_cushion_is_silent_until_full_and_blamed_only_when_it_runs_dry() {
        let (mut fill, drain) = rtrb::RingBuffer::new(64);
        let counters = Arc::new(Counters::default());
        let mut cushioned = Cushioned {
            drain,
            counters: counters.clone(),
            cushion: 4,
            primed: false,
            dry: false,
        };
        // Nothing has arrived: the first callbacks are owed nothing.
        for _ in 0..3 {
            assert!(cushioned.pop().is_none());
        }
        assert_eq!(
            counters.dropouts.load(Ordering::Relaxed),
            0,
            "a filling ring is not a starving chain"
        );
        for frame in 1..4 {
            fill.push(StereoFrame([frame as f32, 0.0])).unwrap();
        }
        assert!(cushioned.pop().is_none(), "three of four is still filling");
        assert_eq!(counters.dropouts.load(Ordering::Relaxed), 0);
        fill.push(StereoFrame([4.0, 0.0])).unwrap();
        // The queue stands at its chosen depth: from here the callback
        // plays what the chain pushed, in the order it was pushed.
        assert_eq!(cushioned.pop().unwrap().0, [1.0, 0.0]);
        for frame in 2..=4 {
            assert_eq!(cushioned.pop().unwrap().0, [frame as f32, 0.0]);
        }
        // The queue is spent and the chain has not refilled it: that is
        // starvation by name, one counted frame at a time.
        assert!(cushioned.pop().is_none());
        assert_eq!(counters.dropouts.load(Ordering::Relaxed), 1);
        // Not a frame of silence has been reported as an xrun yet: the
        // block is not over, and the run is counted with the block. It
        // ends at the report — one event, whatever the block's length —
        // and a block that starved twice over still owes only the one.
        assert_eq!(counters.xruns.load(Ordering::Relaxed), 0);
        assert!(cushioned.pop().is_none());
        assert_eq!(counters.dropouts.load(Ordering::Relaxed), 2);
        cushioned.report();
        assert_eq!(counters.xruns.load(Ordering::Relaxed), 1);
        // And the ring row sees an empty drain against the full cushion —
        // the deepest the ledger has ever seen it sag, read as the whole
        // price of the chosen latency spent at once.
        cushioned.report();
        assert_eq!(counters.out_fill.load(Ordering::Relaxed), 0);
        assert_eq!(counters.out_cushion.load(Ordering::Relaxed), 4);
        assert_eq!(counters.out_worst.load(Ordering::Relaxed), 0);
        // A clean report, with no dry pop before it, owes no second run.
        assert_eq!(counters.xruns.load(Ordering::Relaxed), 1);
    }
    /// The cushion's other edge. A chain that loses a lap does not only
    /// leave the ring short: whatever it then catches up with stands above
    /// the chosen queue, and every frame up there is audio that would reach
    /// the listener later than the latency the dial promises. The drain ends
    /// that in the callback that sees it — the surplus can only be removed
    /// from the reading end, and that end belongs to this thread, which is
    /// why the chain on the writing end cannot do it — and counts what it
    /// threw away, because a latency repaired in silence cannot be told
    /// apart from a machine that never strayed until the next crack.
    #[test]
    fn a_surplus_above_the_cushion_is_ended_rather_than_played() {
        let (mut fill, drain) = rtrb::RingBuffer::new(64);
        let counters = Arc::new(Counters::default());
        let mut cushioned = Cushioned {
            drain,
            counters: counters.clone(),
            cushion: 4,
            primed: false,
            dry: false,
        };
        // A lap's worth of catch-up, ten frames into a queue of four.
        for frame in 1..=10 {
            fill.push(StereoFrame([frame as f32, 0.0])).unwrap();
        }
        for frame in 7..=10 {
            assert_eq!(
                cushioned.pop().unwrap().0,
                [frame as f32, 0.0],
                "the six frames that stood above the queue are gone and the freshest four are played"
            );
        }
        assert_eq!(
            counters.surplus.load(Ordering::Relaxed),
            6,
            "the surplus is counted in frames, the way a dropout is"
        );
        assert_eq!(counters.resyncs.load(Ordering::Relaxed), 1);
        assert_eq!(
            counters.dropouts.load(Ordering::Relaxed),
            0,
            "nothing went out silent: this is the same accident seen from the full side"
        );
        cushioned.report();
        assert_eq!(
            counters.surplus.load(Ordering::Relaxed),
            6,
            "a ring at or below its depth asks the question in one read and moves nothing"
        );
        assert_eq!(counters.resyncs.load(Ordering::Relaxed), 1);
        // A second overstep is a second event, and the ledger is told what
        // stood there rather than what the trim left behind: a row that can
        // only ever say 100% cannot show that the chain ran at twice the
        // promised latency for a block, which is the fact the next
        // conversation about the dial needs.
        for frame in 11..=18 {
            fill.push(StereoFrame([frame as f32, 0.0])).unwrap();
        }
        cushioned.report();
        assert_eq!(counters.out_fill.load(Ordering::Relaxed), 8);
        assert_eq!(counters.out_high.load(Ordering::Relaxed), 8);
        assert_eq!(counters.surplus.load(Ordering::Relaxed), 10);
        assert_eq!(counters.resyncs.load(Ordering::Relaxed), 2);
        assert_eq!(
            counters.out_worst.load(Ordering::Relaxed),
            0,
            "the low of the window still belongs to the emptiness the first report found"
        );
        for frame in 15..=18 {
            assert_eq!(cushioned.pop().unwrap().0, [frame as f32, 0.0]);
        }
    }
    /// The prime is the ordinary case, and the overstep above is the
    /// exception to it: a queue that reaches its chosen depth plays its
    /// head in order, throws nothing away and moves no counter — at the
    /// start of a session too, where the silence before the queue exists
    /// is the chain running ahead of the driver rather than a fault.
    #[test]
    fn priming_at_the_chosen_depth_plays_the_head_in_order() {
        let (mut fill, drain) = rtrb::RingBuffer::new(64);
        let counters = Arc::new(Counters::default());
        let mut cushioned = Cushioned {
            drain,
            counters: counters.clone(),
            cushion: 4,
            primed: false,
            dry: false,
        };
        for frame in 1..=4 {
            fill.push(StereoFrame([frame as f32, 0.0])).unwrap();
        }
        for frame in 1..=4 {
            assert_eq!(cushioned.pop().unwrap().0, [frame as f32, 0.0]);
        }
        cushioned.report();
        assert_eq!(counters.surplus.load(Ordering::Relaxed), 0);
        assert_eq!(counters.resyncs.load(Ordering::Relaxed), 0);
        assert_eq!(counters.xruns.load(Ordering::Relaxed), 0);
    }
    /// What the transport tells the chain's thread about the queue it feeds,
    /// so a lap can be bounded by the clock it runs against instead of by a
    /// block size chosen for the plugin's arithmetic: the most one lap may
    /// be worth, and whether the next block it would make is already too
    /// late to play. The elastic road answers neither way, because there
    /// a deep ring and a long lap are the mechanism for two clocks rather
    /// than an accident of one.
    #[test]
    fn the_transport_bounds_its_workers_lap_at_one_device_block() {
        let (elastic, _backlog) = endpoints(usize::MAX, 0);
        assert_eq!(
            elastic.lap_budget(),
            None,
            "the road that exists to absorb a moving backlog sets no bound on a lap"
        );
        assert!(
            !elastic.overfed(true),
            "…and a fill above its nominal level is its working depth, not a surplus"
        );
        let counters = Arc::new(Counters::default());
        let fixed = Endpoints {
            input: rtrb::RingBuffer::new(1024).1,
            output: rtrb::RingBuffer::new(1024).0,
            counters: counters.clone(),
            wake: Wake::new(),
            stale_limit: 4096,
            stale_keep: 0,
            cushion: Some(Cushion {
                frames: 128,
                block: 64,
            }),
        };
        assert_eq!(
            fixed.lap_budget(),
            Some(64),
            "one device block, so the worker reconsiders the freshness policy and the drain's fill every callback — and a lost lap costs one block of surplus, the piece the next callback already discards"
        );
        let thin = Endpoints {
            cushion: Some(Cushion {
                frames: 32,
                block: 64,
            }),
            ..fixed
        };
        assert_eq!(
            thin.lap_budget(),
            Some(64),
            "the queue absorbs and the block decides: a cushion thinner than a callback changes the absorb side, not the piece one lap may carry"
        );
    }
    /// The worker's one cheap look at the clock it cannot see: the callback
    /// publishes the fill it last found, and a fill above the cushion means
    /// the frames this lap would make are late enough to be discarded before
    /// they are played. The answer is refused when the device is not coming
    /// around, because the callback is what ends that state and a worker that
    /// believed a stale reading would wait on it forever.
    #[test]
    fn a_worker_told_to_wait_still_works_when_the_transport_goes() {
        let counters = Arc::new(Counters::default());
        let fixed = Endpoints {
            input: rtrb::RingBuffer::new(1024).1,
            output: rtrb::RingBuffer::new(1024).0,
            counters: counters.clone(),
            wake: Wake::new(),
            stale_limit: 4096,
            stale_keep: 0,
            cushion: Some(Cushion {
                frames: 128,
                block: 64,
            }),
        };
        counters.out_fill.store(200, Ordering::Relaxed);
        assert!(fixed.overfed(true));
        assert!(
            !fixed.overfed(false),
            "a transport that is not calling cannot trim what it reported, so the worker works on"
        );
        counters.out_fill.store(128, Ordering::Relaxed);
        assert!(
            !fixed.overfed(true),
            "standing at the chosen depth is the latency, not a sign to stop"
        );
    }
    /// The fixed cushion's ring capacity is an argument, not a guess. The
    /// worker loop's push is silent when the ring is full — a dropped
    /// frame there would be a click inside the cushion, which the whole
    /// road exists to prevent — so the ring is sized so that even the
    /// worst recovery cannot fill it: the standing cushion, the most a
    /// stalled chain's allowance can hand back as catch-up after one lap
    /// was drained, one worker block in progress, and a callback of
    /// arrival jitter on top.
    #[test]
    #[cfg(all(windows, feature = "asio-host"))]
    fn the_cushion_ring_cannot_be_filled_by_the_burst_it_sized_for() {
        // Four blocks of 64 on a 48 kHz road: the settings' ×4 step.
        let rings = fixed_rings(64, 64, 4).unwrap();
        assert_eq!(
            rings.cushion.frames, 256,
            "four 64-frame blocks stand filled"
        );
        assert_eq!(
            rings.cushion.block, 64,
            "the queue's unit is the callback that plays it"
        );
        assert_eq!(
            rings.stale_limit, rings.cushion.frames,
            "the input allowance equals the output cushion: the machine is never more than twice the dial's latency late, and both halves stand in rings the ledger reads"
        );
        assert_eq!(
            rings.stale_keep, rings.cushion.frames,
            "a trim keeps the whole allowance and spills only the overflow — one splice pinned a fixed distance behind the live edge, rather than one deep hole wherever the stall was noticed"
        );
        // The ring's true capacity, measured the way the worker will
        // meet it: push until it refuses and count what fit.
        let mut producer = rings.output;
        let mut capacity = 0;
        while producer.push(StereoFrame([0.0, 0.0])).is_ok() {
            capacity += 1;
        }
        // The worst lap named above, with both span allowances the worker
        // loop's size could demand.
        let worst = rings.cushion.frames + rings.stale_limit + 2 * PULL_SPAN;
        assert!(
            capacity > worst,
            "a road that drops frames at a full ring has no cushion: capacity {capacity} ≤ worst burst {worst}"
        );
        // And the elastic road's own guard still holds here: the ring is
        // memory, and a dial cannot ask for more than the transport's
        // standing budget.
        assert!(capacity <= 4 * 1024 * 1024);
    }
    /// The cushion becomes a road on two promises only: one clock can
    /// carry it, and the count is more than one. A `1` is the driver's
    /// callback the settings would ride anyway — the unset draft and an
    /// explicit ×1 are the same choice — and a depth named against two
    /// clocks is a number the elastic road has no use for.
    #[test]
    fn the_cushion_is_a_road_only_for_one_clock_and_only_when_counted() {
        let mut one = crate::settings::Settings::<crate::settings::NoPreferences> {
            backend: Some("asio".into()),
            input_device: Some("ONE".into()),
            output_device: Some("ONE".into()),
            sample_rate: Some(48000.0),
            output_sample_rate: Some(48000.0),
            period_size: Some(64),
            output_period_size: Some(64),
            ..Default::default()
        };
        assert_eq!(
            cushion_requested(&one),
            None,
            "an unset cushion is today's callback road"
        );
        one.output_cushion = Some(1);
        assert_eq!(
            cushion_requested(&one),
            None,
            "×1 is the callback, not a standing queue"
        );
        one.output_cushion = Some(4);
        assert_eq!(cushion_requested(&one), Some(4));
        // Two clocks: the number means nothing there, and says so by
        // disappearing rather than by refusing.
        one.output_device = Some("TWO".into());
        assert_eq!(cushion_requested(&one), None);
        one.output_device = Some("ONE".into());
        // One block named for input, another for output, is one clock no
        // more — the same test `graph_eligible` makes of a graph.
        one.output_period_size = Some(128);
        assert_eq!(cushion_requested(&one), None);
        one.output_period_size = Some(64);
        // And a depth past the dial's top is refused in words at the open,
        // not clamped into silence behind the operator's back.
        assert!(open_cushioned(&one, crate::settings::CUSHION_MAX_BLOCKS + 1).is_err());
    }

    #[test]
    fn a_backlog_past_the_limit_keeps_only_the_freshest_frames() {
        let (mut io, mut capture) = endpoints(100, 10);
        // The ring holds 500 frames, the newest of which ends at 499.
        assert_eq!(io.trim_stale(), 490);
        assert_eq!(io.input.slots(), 10);
        assert_eq!(io.counters.spill.load(Ordering::Relaxed), 490);
        // The kept frames are the freshest: the replay jumps to the present.
        for expected in 490..500 {
            assert_eq!(io.input.pop().unwrap()[0], expected as f32);
        }
        // A quiet ring earns no discards, and the second take is empty.
        capture.push([500.0, 0.0]).unwrap();
        assert_eq!(io.trim_stale(), 0);
        assert_eq!(io.counters.spill.load(Ordering::Relaxed), 490);
    }
    #[test]
    fn a_backlog_inside_the_deadband_is_played_in_full() {
        let (mut io, _) = endpoints(500, 10);
        // Exactly at the limit is inside the policy's trust: nothing goes.
        assert_eq!(io.trim_stale(), 0);
        assert_eq!(io.input.slots(), 500);
    }
    /// The fixed cushion's allowance as the `fixed_rings` policy sets it:
    /// limit and keep the same number, so the trim is a rim the backlog
    /// spills past, not a reset to the live edge. A sagging chain whose sag
    /// stays inside the allowance hears everything; one past it loses the
    /// excess and nothing else, at a splice pinned to a fixed distance
    /// behind the present rather than wherever the stall happened to be
    /// noticed.
    #[test]
    fn the_input_allowance_spills_only_what_overflows_it() {
        let (mut io, mut capture) = endpoints(128, 128);
        // Five hundred frames arrived while the chain was gone, an
        // allowance of one hundred twenty-eight: the excess goes — 372 of
        // it — and what stands is exactly the allowance deep.
        assert_eq!(io.trim_stale(), 372);
        assert_eq!(
            io.input.slots(),
            128,
            "the ring stands back at the allowance, which is latency the dial reads"
        );
        assert_eq!(io.counters.spill.load(Ordering::Relaxed), 372);
        // The splice is pinned: the first survivor is the frame that stood
        // an allowance behind the newest, not the newest itself.
        assert_eq!(io.input.pop().unwrap()[0], 372.0);
        // Filling back up to the allowance spills nothing — the allowance
        // is trust, not a warning — and only what crosses its rim goes.
        capture.push([500.0, 500.0]).unwrap();
        assert_eq!(
            io.trim_stale(),
            0,
            "a ring standing at the allowance is the policy's own depth"
        );
        capture.push([501.0, 501.0]).unwrap();
        assert_eq!(
            io.trim_stale(),
            1,
            "one frame past the allowance, one frame spills"
        );
        assert_eq!(io.input.slots(), 128);
        assert_eq!(io.counters.spill.load(Ordering::Relaxed), 373);
        // Still the same fixed distance behind the live edge: the newest
        // frame in hand is 501, and the oldest heard is 374.
        assert_eq!(io.input.pop().unwrap()[0], 374.0);
    }
    /// The arm of the doorbell's argument that rests on std's parking
    /// permit: a bell rung while the sleeper has registered but not yet
    /// parked must still end the sleep that starts a moment later. The
    /// permit is stored, not broadcast — so this leg is the one that a
    /// plain condition variable would fail, and the reason the
    /// transport's wake does not need a sequence number of its own.
    #[test]
    fn a_bell_rung_before_the_sleep_still_ends_it() {
        let wake = Wake::new();
        let (tx, rx) = std::sync::mpsc::channel();
        let sleeper = wake.clone();
        let worker = std::thread::spawn(move || {
            sleeper.register();
            tx.send(()).unwrap();
            let slept = std::time::Instant::now();
            sleeper.wait(std::time::Duration::from_secs(5));
            slept.elapsed()
        });
        rx.recv().unwrap();
        wake.signal();
        let slept = worker.join().unwrap();
        assert!(
            slept < std::time::Duration::from_secs(1),
            "the bell arrived before the park began; the stored permit must end that park, and it instead waited {slept:?}"
        );
    }
    /// The other arm: the worker is parked when the bell rings, and the
    /// wake lands now — inside the callback's own moment — rather than
    /// at the backstop's date. This is the number that used to be a
    /// uniform nothing-to-see for half of 250 µs before a block was
    /// noticed.
    #[test]
    fn a_bell_rung_during_the_sleep_ends_the_sleep() {
        let wake = Wake::new();
        let (tx, rx) = std::sync::mpsc::channel();
        let sleeper = wake.clone();
        let worker = std::thread::spawn(move || {
            sleeper.register();
            tx.send(()).unwrap();
            let slept = std::time::Instant::now();
            sleeper.wait(std::time::Duration::from_secs(5));
            slept.elapsed()
        });
        rx.recv().unwrap();
        // Long enough that the worker is certainly parked by now, so
        // the wake is from the bell and not the permit fast path.
        std::thread::sleep(std::time::Duration::from_millis(20));
        wake.signal();
        let slept = worker.join().unwrap();
        assert!(
            slept < std::time::Duration::from_secs(1),
            "a parked worker must wake on the bell, not on its backstop; it waited {slept:?}"
        );
    }
    /// A bell before anyone has registered, and a bell at a chain that
    /// has come down, are nothing at all: no panic, nothing blocked,
    /// nobody woken — which is what lets every road, including the
    /// graphed one with no worker to name, carry the same doorbell.
    #[test]
    fn a_bell_with_nobody_behind_it_is_harmless() {
        let wake = Wake::new();
        wake.signal();
        wake.register();
        wake.signal();
    }
    /// The backstop counts itself, so that beside a running transport —
    /// where every block ends in a bell — a sleep that ran its full
    /// length is a visible event rather than an invisible half-tenth
    /// of a millisecond.
    #[test]
    fn a_sleep_that_ran_its_full_length_is_counted() {
        let (io, _capture) = endpoints(usize::MAX, 0);
        io.wake.register();
        // A park may wake spuriously — that is allowed and free; the
        // claim here is that a sleep which runs its full length is
        // counted, and eight five-millisecond tries will contain one
        // such unless the counter itself is broken.
        for _ in 0..8 {
            io.wait_for_wake(std::time::Duration::from_millis(5));
            if io.counters.backstops.load(Ordering::Relaxed) == 1 {
                break;
            }
        }
        assert_eq!(io.counters.backstops.load(Ordering::Relaxed), 1);
        // And a bell held ready ends the next sleep without a count:
        // the permit is the fast path, the backstop the fallback.
        io.wake.signal();
        io.wait_for_wake(std::time::Duration::from_secs(5));
        assert_eq!(
            io.counters.backstops.load(Ordering::Relaxed),
            1,
            "a sleep ended by the bell did not run out"
        );
    }
    /// A [`Graph`] that hands back what it was given — right channel offset
    /// by one — so a test can see exactly which frames arrived, in order.
    struct Echo {
        stopped: bool,
        panics: bool,
        heard: Arc<Mutex<Vec<f32>>>,
    }
    impl Graph for Echo {
        fn process(
            &mut self,
            left: &[f32],
            right: &[f32],
            out_left: &mut [f32],
            out_right: &mut [f32],
        ) -> bool {
            if self.panics {
                panic!("the chain died mid-block");
            }
            self.heard.lock().unwrap().extend(left.iter().copied());
            out_left.copy_from_slice(left);
            for (slot, sample) in out_right.iter_mut().enumerate() {
                *sample = right[slot] + 1.0;
            }
            !self.stopped
        }
    }
    /// Everything a graphed transport needs but the device, and the
    /// handles a test reads afterwards.
    type Harness = (
        Pull,
        rtrb::Producer<[f32; 2]>,
        GraphHandle,
        Arc<Counters>,
        Arc<Mutex<Vec<f32>>>,
    );
    /// A graphed transport with 300 frames already in the handoff and an
    /// echoing chain installed — everything but the device.
    fn pull(limit: usize, keep: usize) -> Harness {
        let (mut capture, input) = rtrb::RingBuffer::new(1024);
        for frame in 0..300 {
            capture.push([frame as f32, frame as f32]).unwrap();
        }
        let counters = Arc::new(Counters::default());
        let (slot, finished, panicked, handle) = GraphHandle::new();
        let heard = Arc::new(Mutex::new(Vec::new()));
        handle.install(Box::new(Echo {
            stopped: false,
            panics: false,
            heard: heard.clone(),
        }));
        let pull = Pull::new(
            input,
            slot,
            finished,
            panicked,
            counters.clone(),
            limit,
            keep,
        );
        (pull, capture, handle, counters, heard)
    }
    #[test]
    fn a_graphed_block_gets_its_own_frames_and_owes_its_own_silence() {
        let (mut io, capture, _, counters, heard) = pull(usize::MAX, 0);
        io.process(4);
        assert_eq!(io.output().0, [0.0, 1.0, 2.0, 3.0]);
        assert_eq!(io.output().1, [1.0, 2.0, 3.0, 4.0]);
        // The producer is gone; the ring still has 296, and every block
        // rides them faithfully — no monitor, no pool, frame for frame.
        drop(capture);
        io.process(296);
        assert_eq!(&io.output().0[..4], &[4.0, 5.0, 6.0, 7.0]);
        assert_eq!(io.output().0[295], 299.0);
        // The store is empty now: silence out, and a gap for every frame
        // the block was owed.
        io.process(4);
        assert_eq!(io.output().0, [0.0, 0.0, 0.0, 0.0]);
        assert_eq!(counters.gaps.load(Ordering::Relaxed), 4);
        // Four frames short in one block is one run, not four: the xrun
        // counts the times the readout ran dry, the gap counts the price.
        assert_eq!(counters.xruns.load(Ordering::Relaxed), 1);
        // Every frame handed out came from the ring in order — the echo
        // hears the zero-filled tail too, so 304 for 304 frames run.
        let heard = heard.lock().unwrap();
        assert_eq!(heard.len(), 304);
        assert!(
            heard
                .iter()
                .take(300)
                .copied()
                .eq((0..300).map(|frame| frame as f32))
        );
        assert_eq!(&heard[300..], &[0.0, 0.0, 0.0, 0.0]);
    }
    #[test]
    fn a_graphed_backlog_skips_to_the_present_like_a_worker_would() {
        // 300 frames in the handoff, a policy that trusts only 10: the
        // head goes — all 290 of it — and the freshest ten answer the
        // next block, same policy and same arithmetic as the worker's.
        let (mut io, _, _, counters, heard) = pull(10, 10);
        io.process(4);
        assert_eq!(io.output().0, [290.0, 291.0, 292.0, 293.0]);
        assert_eq!(counters.spill.load(Ordering::Relaxed), 290);
        assert_eq!(*heard.lock().unwrap(), vec![290.0, 291.0, 292.0, 293.0]);
    }
    /// The driver's hand, not the test's: an ASIO `bufferSwitch` hands the
    /// pump its own block — `outputs × frames`, and every buffer size the
    /// settings can name is shorter than one [`PULL_SPAN`] — so the span
    /// split must keep the remainder the way cpal's `chunks_mut` does. A
    /// `chunks_exact_mut` there answers a 512-frame block with zero chunks:
    /// the chain never runs, the state's pre-zeroed scratch goes out as
    /// silence, and every counter still smiles. Through the [`Pump`] the
    /// driver actually calls, capture leg first, the whole `bufferSwitch`
    /// in order: the block must run, and be routed at the route's stride.
    #[cfg(all(windows, feature = "asio-host"))]
    #[test]
    fn a_driver_block_shorter_than_a_span_still_runs_the_chain() {
        use crate::asio_io::Pump as _;
        const FRAMES: usize = 512;
        let (capture, input) = rtrb::RingBuffer::new(2 * FRAMES);
        let counters = Arc::new(Counters::default());
        let (slot, finished, panicked, handle) = GraphHandle::new();
        let heard = Arc::new(Mutex::new(Vec::new()));
        handle.install(Box::new(Echo {
            stopped: false,
            panics: false,
            heard: heard.clone(),
        }));
        // The pump one of the settings' own opens would build: the device
        // carries one input lane and the stereo pair out.
        let mut driver = Driver {
            // The fresh ring's whole headroom is its capacity, same
            // arithmetic as the open path's.
            capture_capacity: capture.slots(),
            capture,
            body: Body::Graphed(Box::new(Pull::new(
                input,
                slot,
                finished,
                panicked,
                counters.clone(),
                usize::MAX,
                0,
            ))),
            route: OutputChannels::Stereo([1, 2]),
            counters: counters.clone(),
            allowance: usize::MAX,
            wake: Wake::new(),
            selected: 0,
            inputs: 1,
            outputs: 2,
        };
        let block: Vec<f32> = (0..FRAMES).map(|frame| frame as f32).collect();
        driver.input(&block);
        let mut out = vec![0.0; FRAMES * 2];
        driver.output(&mut out);
        let listened = heard.lock().unwrap();
        assert_eq!(
            listened.len(),
            FRAMES,
            "a block shorter than a span must still reach the chain"
        );
        assert!(
            listened.iter().copied().eq((0..FRAMES).map(|f| f as f32)),
            "the capture leg of the same switch arrives whole and in order"
        );
        drop(listened);
        for frame in 0..FRAMES {
            assert_eq!(out[frame * 2], frame as f32, "left at the route's stride");
            assert_eq!(
                out[frame * 2 + 1],
                frame as f32 + 1.0,
                "right, offset by the chain, at the route's stride"
            );
        }
        assert_eq!(counters.output.load(Ordering::Relaxed), 1);
    }
    #[test]
    fn an_empty_slot_and_a_taken_one_both_play_silence() {
        let (mut io, capture, handle, _, _) = pull(usize::MAX, 0);
        drop(capture);
        while io.input.pop().is_ok() {}
        // Reclaiming from outside the callback takes the chain to the
        // owner's thread; the transport keeps cycling, silent and counted.
        assert!(handle.reclaim().is_some());
        assert!(handle.reclaim().is_none());
        io.process(2);
        assert_eq!(io.output().0, [0.0, 0.0]);
        assert!(!handle.finished(), "an empty slot is resting, not finished");
    }
    #[test]
    fn a_stopping_chain_finishes_the_transport_for_its_owner() {
        let (mut io, _, handle, _, _) = pull(usize::MAX, 0);
        let heard = Arc::new(Mutex::new(Vec::new()));
        handle.install(Box::new(Echo {
            stopped: true,
            panics: false,
            heard,
        }));
        io.process(2);
        assert!(handle.finished(), "the chain said it was done");
        assert!(!handle.panicked());
    }
    #[test]
    fn a_panicked_chain_is_caught_silenced_and_reported() {
        // A chain unwinding inside the callback must not travel: silence
        // out, the finished flag for the owner, and one honest extra word.
        let (mut io, capture, handle, _, _) = pull(usize::MAX, 0);
        drop(capture);
        while io.input.pop().is_ok() {}
        let heard = Arc::new(Mutex::new(Vec::new()));
        handle.install(Box::new(Echo {
            stopped: false,
            panics: true,
            heard,
        }));
        io.process(2);
        assert_eq!(io.output().0, [0.0, 0.0]);
        assert!(handle.finished());
        assert!(handle.panicked());
        // The next install opens the door again: same handle, new chain.
        handle.install(Box::new(Echo {
            stopped: false,
            panics: false,
            heard: Arc::new(Mutex::new(Vec::new())),
        }));
        io.process(2);
        assert!(!handle.finished());
    }

    /// A slot with no transport: the same chain, run by a caller instead of a
    /// driver. Nothing here opens a device or a thread, so what is being tested
    /// is the handover alone — a chain that arrives, speaks on the caller's
    /// frames, comes back out, and leaves silence where it stood.
    #[test]
    fn a_borrowed_slot_runs_a_chain_and_hands_it_back() {
        let handle = GraphHandle::borrowed();
        // An empty slot is not an error, it is the state a transport opens in:
        // the caller's buffers come back as silence, never as their own
        // contents, which is what a rack inside a host would otherwise play.
        let mut out_l = [7.0; 4];
        let mut out_r = [9.0; 4];
        assert!(!handle.drive(&[1.0; 4], &[2.0; 4], &mut out_l, &mut out_r));
        assert_eq!(out_l, [0.0; 4]);
        assert_eq!(out_r, [0.0; 4]);
        let heard = Arc::new(Mutex::new(Vec::new()));
        handle.install(Box::new(Echo {
            stopped: false,
            panics: false,
            heard: heard.clone(),
        }));
        let mut out_l = [0.0; 4];
        let mut out_r = [0.0; 4];
        assert!(handle.drive(
            &[1.0, 2.0, 3.0, 4.0],
            &[10.0, 20.0, 30.0, 40.0],
            &mut out_l,
            &mut out_r
        ));
        assert_eq!(out_l, [1.0, 2.0, 3.0, 4.0]);
        // The offset one is the fixture's mark that this block really went
        // through the chain rather than past it.
        assert_eq!(out_r, [11.0, 21.0, 31.0, 41.0]);
        assert_eq!(*heard.lock().unwrap(), [1.0, 2.0, 3.0, 4.0]);
        // Reclaiming is the owner's way back: the chain lands on this thread,
        // and the slot rests again.
        assert!(handle.reclaim().is_some());
        let mut out_l = [7.0; 2];
        let mut out_r = [9.0; 2];
        assert!(!handle.drive(&[0.0; 2], &[0.0; 2], &mut out_l, &mut out_r));
        assert_eq!(out_l, [0.0; 2]);
    }

    /// A borrowed chain answers a stop and a death exactly as a chain inside a
    /// driver does, because the caller of a rack's chain has the same standing
    /// as the driver: the flags rise, the panic does not travel, and the next
    /// install opens the door again.
    #[test]
    fn a_borrowed_slot_answers_stop_and_death_as_a_driver_would() {
        let handle = GraphHandle::borrowed();
        handle.install(Box::new(Echo {
            stopped: true,
            panics: false,
            heard: Arc::new(Mutex::new(Vec::new())),
        }));
        let mut out_l = [0.0; 2];
        let mut out_r = [0.0; 2];
        assert!(
            !handle.drive(&[1.0, 2.0], &[1.0, 2.0], &mut out_l, &mut out_r),
            "the chain said it was done"
        );
        assert!(handle.finished());
        assert!(!handle.panicked());
        // Finished is a resting state, not a call to run again: the next block
        // is silence whether or not the caller keeps asking.
        let mut out_l = [7.0; 2];
        let mut out_r = [7.0; 2];
        assert!(!handle.drive(&[1.0, 2.0], &[1.0, 2.0], &mut out_l, &mut out_r));
        assert_eq!(out_l, [0.0; 2]);
        handle.install(Box::new(Echo {
            stopped: false,
            panics: true,
            heard: Arc::new(Mutex::new(Vec::new())),
        }));
        let mut out_l = [7.0; 2];
        let mut out_r = [7.0; 2];
        assert!(!handle.drive(&[1.0, 2.0], &[1.0, 2.0], &mut out_l, &mut out_r));
        assert_eq!(out_l, [0.0; 2], "a dead chain's block is silence");
        assert!(handle.panicked());
        // Poison read through: the owner is entitled to put a new chain where
        // an old one died, on the same handle.
        handle.install(Box::new(Echo {
            stopped: false,
            panics: false,
            heard: Arc::new(Mutex::new(Vec::new())),
        }));
        let mut out_l = [0.0; 2];
        let mut out_r = [0.0; 2];
        assert!(handle.drive(&[1.0, 2.0], &[1.0, 2.0], &mut out_l, &mut out_r));
        assert!(!handle.finished());
    }
}
