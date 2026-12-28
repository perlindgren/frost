//! The tick: what a host wrote reaches the bus, in order, and what a late host costs.
//!
//! This is milestone 1's round trip — the one `tests/bus.rs` says it cannot do, because
//! publishing and reading need a producer and a reader alive over one region at the same time,
//! which is what a [`Bus`] handle makes expressible without a borrow cycle.
//!
//! No Windows and no thread is needed to say it: `Bus::new` wraps an aligned heap block, and a
//! clock thread exists only to call [`Producer::tick`] at an interval, so the test calls it
//! directly. What is *not* faked is the interface to the host — real `unsafe extern "system"`
//! callbacks with no user-data field, exactly as ASIO declares them, which is why the state a
//! callback needs has to be process-global. That is the same constraint
//! `nice-common/src/asio_io.rs:475-479` ran into from the host side, and it has the same
//! consequence here: one set of callbacks per process, so these tests take turns.

#![allow(
    unsafe_code,
    reason = "the fake host writes the driver's half-buffers through the addresses it was \
              handed, which is the one thing a host does and the reason this file exists"
)]

use niceazo::bus::{self, Bus, Delivered, Reader, SECTION_BYTES};
use niceazo::stream::{Plan, Producer, Shared};
use niceazo::sys::{Bool, Callbacks, Time, message};
use std::ffi::c_long;
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::MutexGuard;
use std::time::Duration;

/// What the bus asks its mapping for, and the alignment it asks for it: the same two
/// requirements `tests/bus.rs` checks, met the same way.
const ALIGN: usize = align_of::<bus::Region>();

/// A region's worth of aligned bytes, which is all a [`Bus`] needs and all a mapping gives.
struct Page {
    raw: Vec<u8>,
    offset: usize,
}

impl Page {
    fn new() -> Self {
        let raw = vec![0u8; SECTION_BYTES + ALIGN];
        let offset = (ALIGN - (raw.as_ptr() as usize % ALIGN)) % ALIGN;
        Self { raw, offset }
    }

    /// A handle to this region. The `Page` outlives every handle a test takes, because the
    /// handles are locals and the page is declared first.
    ///
    /// # Panics
    ///
    /// Never: a non-empty `Vec`'s buffer is always a live address.
    fn bus(&mut self) -> Bus {
        let base = NonNull::new(unsafe { self.raw.as_mut_ptr().add(self.offset) })
            .expect("a non-empty Vec always has an address");
        // SAFETY: `base` is `offset` bytes into a live allocation of `SECTION_BYTES + ALIGN`,
        // and `offset` was chosen so it is a multiple of `align_of::<Region>()` — so the region
        // fits and every field the protocol reads is aligned. The page lives until the test
        // that made it ends, which is after every handle and every tick.
        unsafe { Bus::new(base, SECTION_BYTES) }
    }

    fn view(&self) -> &[u8] {
        &self.raw[self.offset..self.offset + SECTION_BYTES]
    }
}

/// The half-buffers one `createBuffers` would have cut, in the shape `win::State::halves` keeps
/// them: two boxes per channel with the channel number beside each.
struct Cut {
    /// The allocations. Dropped at the end of a test, which is what `disposeBuffers` is.
    _blocks: Vec<(c_long, Box<[f32]>)>,
    /// What goes into [`Plan::planes`].
    planes: Vec<(c_long, *const f32)>,
    /// What the host was handed: its channel and the addresses of its two halves.
    given: Vec<(c_long, [usize; 2])>,
}

fn cut(frames: u32, channels: &[c_long]) -> Cut {
    let mut cut = Cut {
        _blocks: Vec::new(),
        planes: Vec::new(),
        given: Vec::new(),
    };
    for channel in channels {
        let mut halves = [0usize; 2];
        for slot in halves.iter_mut() {
            // `-1.0` rather than zeros: a half the host never filled has to be *silence* on the
            // bus, and a zero-filled test buffer cannot tell that apart from a pass.
            let mut block = vec![-1.0f32; frames as usize].into_boxed_slice();
            *slot = block.as_mut_ptr() as usize;
            cut.planes.push((*channel, block.as_ptr()));
            cut._blocks.push((*channel, block));
        }
        cut.given.push((*channel, halves));
    }
    cut
}

/// The host's side of the exchange: what it was asked, and what it wrote when asked.
#[derive(Clone)]
struct Host {
    /// Every `(index, direct_process)` in the order it arrived, exactly as the driver's
    /// `bufferSwitch` call spelled them.
    switches: Vec<(c_long, bool)>,
    /// Where to write, in the order `createBuffers` named the channels.
    given: Vec<(c_long, [usize; 2])>,
    frames: usize,
    /// Whether this host claims to act on `kAsioOverload`.
    understands_overload: bool,
    /// Every driver-to-host message it received, in order.
    messages: Vec<c_long>,
}

impl Host {
    const fn idle() -> Self {
        Self {
            switches: Vec::new(),
            given: Vec::new(),
            frames: 0,
            understands_overload: false,
            messages: Vec::new(),
        }
    }
}

static HOST: Mutex<Host> = Mutex::new(Host::idle());

/// ASIO gives a driver four bare function pointers with no user data, so the address of the
/// `Callbacks` is the only thing distinguishing one host from another. This file has one set,
/// therefore, and its tests take turns on it — the same trade `nice-common` makes by compiling
/// one callback per slot (`asio_io.rs:475-479`), at one slot's cost.
static TURN: Mutex<()> = Mutex::new(());

/// One test's turn at the callbacks, held for its whole body.
fn turn() -> MutexGuard<'static, ()> {
    // A test that panicked while holding the exchange has corrupted its own counters and
    // nobody else's, so the poison is crossed rather than propagated: the remaining tests are
    // each a separate question, and one refused answer should not silence them.
    TURN.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Installs a host for the current turn.
fn install(cut: &Cut, frames: u32, understands_overload: bool) {
    let mut host = HOST.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    *host = Host {
        switches: Vec::new(),
        given: cut.given.clone(),
        frames: frames as usize,
        understands_overload,
        messages: Vec::new(),
    };
}

/// The value a host writes, so a frame read back out of the ring says which channel, which
/// block and which frame it was: three numbers that cannot collide inside a test.
fn pattern(channel: c_long, block: usize, frame: usize) -> f32 {
    channel as f32 * 1_000_000.0 + block as f32 * 1_000.0 + frame as f32
}

unsafe extern "system" fn buffer_switch(index: c_long, direct: Bool) {
    let mut host = HOST.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let block = host.switches.len();
    host.switches.push((index, direct == Bool::TRUE));
    let frames = host.frames;
    for (channel, halves) in host.given.iter() {
        let address = halves[index as usize % 2];
        if address == 0 {
            continue;
        }
        // SAFETY: the half-buffers this test allocated in `cut` and handed over the way
        // `createBuffers` hands them over, and every caller keeps its `Cut` alive across the
        // ticks that use them.
        let plane = unsafe { std::slice::from_raw_parts_mut(address as *mut f32, frames) };
        for (frame, sample) in plane.iter_mut().enumerate() {
            *sample = pattern(*channel, block, frame);
        }
    }
}

unsafe extern "system" fn sample_rate_did_change(_hertz: f64) {}

unsafe extern "system" fn asio_message(
    selector: c_long,
    value: c_long,
    _message: *const std::ffi::c_void,
    _opt: *const f64,
) -> c_long {
    let mut host = HOST.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if selector == message::SELECTOR_SUPPORTED {
        // The honest host's answer, and the question a driver has to ask first: this fake only
        // claims to act on the overload message when the test asked it to.
        return (value == message::OVERLOAD && host.understands_overload) as c_long;
    }
    host.messages.push(selector);
    0
}

unsafe extern "system" fn buffer_switch_time_info(
    params: *mut Time,
    _index: c_long,
    _direct: Bool,
) -> *mut Time {
    params
}

/// The one `Callbacks` this process has. A static because a driver is given its *address* and
/// nothing else: the address of a temporary would dangle the first time the clock used it.
static CALLBACKS: Callbacks = Callbacks {
    buffer_switch,
    sample_rate_did_change,
    asio_message,
    buffer_switch_time_info,
};

/// A [`Plan`] for a page and a cut, at 48 kHz, which every test but the late-tick ones run at.
fn plan(page: &mut Page, cut: &Cut, frames: u32, rate: u32, shared: Arc<Shared>) -> Plan {
    Plan {
        bus: page.bus(),
        frames,
        rate,
        callbacks: std::ptr::addr_of!(CALLBACKS),
        planes: cut.planes.clone(),
        shared,
    }
}

/// What the bus says about itself, read the way `nice-azo-ctl` reads it, so the assertions are
/// about the protocol and not about a handle the test happens to hold.
fn observed(page: &Page) -> bus::Report {
    bus::report(page.view()).expect("a claimed bus is a bus")
}

#[test]
fn what_the_host_wrote_is_what_the_bus_carries() {
    let _turn = turn();
    let frames = 4;
    let mut page = Page::new();
    let cut = cut(frames, &[0, 1]);
    install(&cut, frames, false);
    let shared: Arc<Shared> = Arc::default();
    let mut producer = Producer::start(plan(&mut page, &cut, frames, 48_000, Arc::clone(&shared)))
        .expect("nobody else feeds this bus");
    let one_block = Duration::from_secs_f64(f64::from(frames) / 48_000.0);
    assert_eq!(
        producer.period(),
        one_block,
        "the clock is armed at exactly the block rate the host asked for"
    );

    // SAFETY: `CALLBACKS` and every half address live until the end of this test, which is
    // after `cut`, `page` and `producer` have all gone.
    unsafe { producer.tick() };
    unsafe { producer.tick() };
    assert_eq!(producer.published(), 2);
    let host = HOST.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    assert_eq!(
        host.switches,
        vec![(0, false), (1, false)],
        "ASIO's two halves, alternating, and never `directProcess` while there is a second \
         half to publish"
    );
    assert_eq!(
        host.messages,
        Vec::<c_long>::new(),
        "a host that was never asked is never told"
    );
    drop(host);
    assert_eq!(
        shared.position.load(std::sync::atomic::Ordering::Acquire),
        8,
        "two blocks of four frames"
    );

    // The other end of the same bytes: what a reader in another process sees.
    let mut reader = Reader::attach(page.view(), 4242).expect("a slot for a reader");
    assert_eq!(
        reader.rate(),
        Some(48_000),
        "the rate a reader's resampler is built against"
    );
    let mut first = [0.0f32; 8];
    assert_eq!(reader.read(4, &mut first), Delivered::Live);
    let mut second = [0.0f32; 8];
    assert_eq!(reader.read(4, &mut second), Delivered::Live);
    for frame in 0..frames as usize {
        assert_eq!(
            first[frame * 2],
            pattern(0, 0, frame),
            "left channel, first block"
        );
        assert_eq!(
            first[frame * 2 + 1],
            pattern(1, 0, frame),
            "right channel, first block"
        );
        assert_eq!(second[frame * 2], pattern(0, 1, frame), "in order");
        assert_eq!(
            second[frame * 2 + 1],
            pattern(1, 1, frame),
            "and interleaved, which is the ring's own order"
        );
    }
    let seen = observed(&page);
    assert_eq!(seen.written, 8, "the bus's own count of what it carries");
    assert_eq!(seen.blocks, 2);
    assert_eq!(seen.block, 4);
    assert_eq!(
        seen.epoch, 1,
        "one producer, so no reader has to resynchronise"
    );
    assert_eq!(
        seen.readers.len(),
        1,
        "a reader's slot is visible while it holds one, which is what `nice-azo-ctl watch` \
         prints about a stranger's application"
    );
    assert_eq!(seen.readers[0].1, 8, "frames that reader consumed");
    assert_eq!(seen.readers[0].2, 0, "and it was never pulled forward");
    assert_eq!(seen.readers[0].3, 0, "and never had to be given silence");
}

#[test]
fn a_channel_the_host_never_named_publishes_silence() {
    // ASIO lets a host cut one channel of a stereo pair. The bus is still stereo, and the half
    // of it nobody filled is zeros — not whatever the allocator happened to leave behind, which
    // in this file is `-1.0` on purpose so the two cannot be confused.
    let _turn = turn();
    let frames = 4;
    let mut page = Page::new();
    let cut = cut(frames, &[1]);
    install(&cut, frames, false);
    let mut producer =
        Producer::start(plan(&mut page, &cut, frames, 48_000, Arc::default())).expect("free");
    // SAFETY: as in the test above.
    unsafe { producer.tick() };
    let mut reader = Reader::attach(page.view(), 7).expect("a slot");
    let mut block = [0.0f32; 8];
    assert_eq!(reader.read(4, &mut block), Delivered::Live);
    for frame in 0..frames as usize {
        assert_eq!(block[frame * 2], 0.0, "the channel nobody cut is silence");
        assert_eq!(block[frame * 2 + 1], pattern(1, 0, frame));
    }
}

#[test]
fn a_host_that_is_late_costs_an_overload_and_one_message_a_second() {
    let _turn = turn();
    let frames = 32;
    let mut page = Page::new();
    let cut = cut(frames, &[0, 1]);
    install(&cut, frames, true);
    let shared: Arc<Shared> = Arc::default();
    // 96 kHz with a 32-frame block is a third of a millisecond, so an ordinary sleep makes the
    // next tick late: the condition under test, arrived at rather than simulated.
    let mut producer =
        Producer::start(plan(&mut page, &cut, frames, 96_000, Arc::clone(&shared))).expect("free");
    // SAFETY: as in the first test.
    unsafe { producer.tick() };
    std::thread::sleep(Duration::from_millis(20));
    unsafe { producer.tick() };
    std::thread::sleep(Duration::from_millis(20));
    unsafe { producer.tick() };
    assert_eq!(
        shared.overloads.load(std::sync::atomic::Ordering::Relaxed),
        2,
        "the first block has no deadline to miss; the two that slept do"
    );
    assert_eq!(
        HOST.lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .messages,
        vec![message::OVERLOAD],
        "counted every time, told the host once: a host already missing its deadline does not \
         need one message per block"
    );
    assert_eq!(producer.published(), 3, "a late block is still a block");
    assert_eq!(observed(&page).blocks, 3);
    assert_eq!(
        observed(&page).overloads,
        2,
        "and the count is in the page, where a second process can see a feed that is arriving \
         too late — the host's own meter is the only other place it exists, and the person \
         troubleshooting is usually in neither"
    );
}

#[test]
fn a_host_that_never_asked_to_be_told_is_still_counted() {
    let _turn = turn();
    let frames = 32;
    let mut page = Page::new();
    let cut = cut(frames, &[0, 1]);
    install(&cut, frames, false);
    let shared: Arc<Shared> = Arc::default();
    let mut producer =
        Producer::start(plan(&mut page, &cut, frames, 96_000, Arc::clone(&shared))).expect("free");
    // SAFETY: as in the first test.
    unsafe { producer.tick() };
    std::thread::sleep(Duration::from_millis(20));
    unsafe { producer.tick() };
    assert_eq!(
        shared.overloads.load(std::sync::atomic::Ordering::Relaxed),
        1,
        "`future(kAsioCanReportOverload)` answers `OK` because this is counted, whatever the \
         host chose to be told about it"
    );
    assert!(
        HOST.lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .messages
            .is_empty(),
        "a host that answered `kAsioSelectorSupported(kAsioOverload)` with no is not sent the \
         message it said it would ignore"
    );
    assert_eq!(
        observed(&page).overloads,
        1,
        "but the page counts it anyway: whether the host wanted to be told has nothing to do \
         with whether audio was late, and `nice-azo-ctl watch` has to be able to say so"
    );
}

#[test]
fn another_host_taking_the_device_is_an_overload_and_not_a_publish() {
    // The rack was killed and another host opened the device. This instance has no business
    // writing frames into somebody else's stream, so it stops publishing and says so in the one
    // channel a driver has left: the overload count a host is allowed to ask for.
    let _turn = turn();
    // A long block on purpose: 256 frames at 44.1 kHz is a 5.8 ms deadline, so the bookkeeping
    // below — two handles, a relinquish, a report — cannot be mistaken for a late host. Without
    // that, this test would count two overloads and would not say which one it was proving.
    let frames = 256;
    let mut page = Page::new();
    let cut = cut(frames, &[0, 1]);
    install(&cut, frames, false);
    let shared: Arc<Shared> = Arc::default();
    let mut producer =
        Producer::start(plan(&mut page, &cut, frames, 44_100, Arc::clone(&shared))).expect("free");
    // SAFETY: as in the first test.
    unsafe { producer.tick() };
    assert_eq!(observed(&page).written, frames as u64);

    // A stranger takes over, sequentially and one handle at a time — the rule the `Bus` type
    // note states, kept even in a test: this instance gives the lease up, then the stranger
    // claims it, which is what a *live* takeover looks like from the header's point of view.
    {
        let mut handle = page.bus();
        handle
            .writer(std::process::id(), 44_100, frames)
            .expect("this instance still holds it")
            .relinquish();
    }
    {
        let mut handle = page.bus();
        handle
            .writer(999_999, 44_100, 64)
            .expect("a free lease is somebody's to take");
    }
    let taken = observed(&page);
    assert_eq!(taken.producer_pid, 999_999);
    assert_eq!(
        taken.epoch, 2,
        "a new stream, and every reader must be told"
    );
    assert_eq!(taken.takeovers, 1);
    assert_eq!(taken.written, 0, "and the count starts again");
    assert_eq!(
        taken.overloads, 0,
        "and so does the drop-out count: the old stream's late blocks are not this one's"
    );

    // SAFETY: as in the first test.
    unsafe { producer.tick() };
    let after = observed(&page);
    assert_eq!(
        after.written, 0,
        "nothing was published into the stranger's stream"
    );
    assert_eq!(
        after.rate, 44_100,
        "and readers are told the new producer's clock"
    );
    assert_eq!(
        shared.position.load(std::sync::atomic::Ordering::Relaxed),
        frames as u64,
        "the position the host is told stops where the lease did, instead of running on"
    );
    assert_eq!(
        producer.published(),
        1,
        "one block, the one this instance was entitled to publish"
    );
    assert_eq!(
        shared.overloads.load(std::sync::atomic::Ordering::Relaxed),
        1,
        "the tick found the bus somebody else's, and counted that"
    );
    assert_eq!(
        after.overloads, 1,
        "and counted it where the next process to look can see it, one — the epoch's own \
         count, not this instance's history"
    );
}

#[test]
fn a_stop_and_a_start_keep_the_epoch_and_every_reader_where_it_was() {
    // `stop` does not give the lease up, so pausing transport does not make every ASIO host on
    // the machine resynchronise. All the bus sees is a heartbeat that goes quiet.
    let _turn = turn();
    let frames = 4;
    let mut page = Page::new();
    let cut = cut(frames, &[0, 1]);
    install(&cut, frames, false);
    let dropped =
        Producer::start(plan(&mut page, &cut, frames, 48_000, Arc::default())).expect("free");
    drop(dropped);
    let between = observed(&page);
    assert_eq!(between.epoch, 1, "dropping a producer is not a new stream");
    assert_eq!(
        between.producer_pid,
        std::process::id(),
        "the lease is still this process's, which is what makes the next `start` free"
    );
    let again =
        Producer::start(plan(&mut page, &cut, frames, 48_000, Arc::default())).expect("still ours");
    let after = observed(&page);
    assert_eq!(
        after.epoch, 1,
        "re-claiming under the same id is not a takeover"
    );
    assert_eq!(after.takeovers, 0);
    assert_eq!(after.written, 0, "nothing was published in between");
    assert_eq!(
        again.published(),
        0,
        "but a new run counts its own blocks, which is the number `published` is"
    );
}

#[test]
fn a_second_producer_is_refused_while_the_first_is_alive() {
    // The refusal a host hears at `createBuffers`, with no clock and no vtable in the way. This
    // is the sentence a user gets when they point two applications at one pair of speakers.
    let _turn = turn();
    let frames = 4;
    let mut page = Page::new();
    let cut = cut(frames, &[0, 1]);
    install(&cut, frames, false);
    let mut producer =
        Producer::start(plan(&mut page, &cut, frames, 48_000, Arc::default())).expect("free");
    // SAFETY: as in the first test.
    unsafe { producer.tick() };
    let error = {
        let mut stranger = page.bus();
        // Bound rather than matched in place: `attempt` is declared after `stranger`, so it is
        // dropped before it, which is what lets the `Err` arm move the reason out — and is the
        // same ordering rule `Bus` exists to make easy.
        let attempt = stranger.writer(999_998, 48_000, frames);
        match attempt {
            Err(error) => error,
            Ok(_) => panic!("a live producer's lease is not free"),
        }
    };
    assert_eq!(
        error.to_string(),
        format!(
            "process {} is already feeding this device and is still alive",
            std::process::id()
        ),
        "the one sentence on this path that names what to do about it"
    );
    assert_eq!(
        observed(&page).written,
        frames as u64,
        "and a refused producer changed nothing"
    );
    assert_eq!(producer.published(), 1, "least of all the running one");
}
